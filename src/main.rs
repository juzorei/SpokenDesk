mod agent;
mod audio;
mod capture;
mod input;
mod preview;
mod provider;
mod stt;
mod tts;

use agent::{run_agent, AgentOptions, LiveScreen, ScreenSource, StaticScreen};
use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use input::{EnigoExecutor, InputExecutor, NoopInput};
use provider::{ProviderClient, ProviderConfig};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use stt::SttConfig;

const DEFAULT_MAX_STEPS: u8 = 15;
const MAX_STEPS_LIMIT: i64 = 50;
const DEFAULT_IMAGE_WIDTH: u32 = 1280;
const MIN_IMAGE_WIDTH: i64 = 320;
const MAX_IMAGE_WIDTH: i64 = 4096;
const DEFAULT_TIMEOUT_SECS: u64 = 120;
const MAX_TIMEOUT_SECS: u64 = 600;

#[derive(Debug, Parser)]
#[command(
    name = "spokendesk",
    version,
    about = "Voice-driven desktop agent for Windows and Linux",
    long_about = "Speak or type a task, and SpokenDesk looks at the screen and operates desktop applications with the mouse and keyboard using a vision-language model."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run a task from text, optionally with a recorded WAV command.
    Do(DoArgs),
    /// Talk to the agent with push-to-talk microphone input.
    Voice(VoiceArgs),
    /// Review a saved JSON plan offline without executing any actions.
    Preview {
        /// JSON result from do --dry-run --json or an array of actions.
        plan: PathBuf,
        /// Create a new VoiceLens annotations file without overwriting anything.
        #[arg(long, value_name = "PATH")]
        annotations: Option<PathBuf>,
    },
    /// Capture a monitor screenshot to a PNG file.
    Capture(CaptureArgs),
    /// Transcribe a WAV file with the configured speech-to-text backend.
    Transcribe(TranscribeArgs),
    /// List available monitors and audio input devices.
    Devices,
}

#[derive(Debug, Clone, Args)]
struct ModelArgs {
    /// OpenAI-compatible API base URL (for example Ollama, LM Studio, vLLM or a cloud API).
    #[arg(long, env = "SPOKENDESK_BASE_URL", default_value = provider::DEFAULT_BASE_URL)]
    base_url: String,
    /// Vision-language model name.
    #[arg(long, env = "SPOKENDESK_MODEL", default_value = provider::DEFAULT_MODEL)]
    model: String,
    /// Model request timeout in seconds.
    #[arg(
        long,
        default_value_t = DEFAULT_TIMEOUT_SECS,
        value_parser = clap::value_parser!(u64).range(1..=MAX_TIMEOUT_SECS)
    )]
    timeout: u64,
    /// Name of the environment variable holding the model API key (optional).
    #[arg(long, default_value = provider::DEFAULT_API_KEY_ENV)]
    api_key_env: String,
}

#[derive(Debug, Clone, Args)]
struct SttArgs {
    /// OpenAI-compatible speech-to-text API base URL.
    #[arg(
        long,
        env = "SPOKENDESK_STT_BASE_URL",
        default_value = stt::DEFAULT_STT_BASE_URL
    )]
    stt_base_url: String,
    /// Speech-to-text model name.
    #[arg(
        long,
        env = "SPOKENDESK_STT_MODEL",
        default_value = stt::DEFAULT_STT_MODEL
    )]
    stt_model: String,
    /// Name of the environment variable holding the STT API key.
    #[arg(long, default_value = stt::DEFAULT_STT_API_KEY_ENV)]
    stt_api_key_env: String,
    /// Local command template for speech-to-text instead of the HTTP API.
    /// Receives a temporary WAV path as {wav} and must print the transcript to stdout.
    #[arg(long, env = "SPOKENDESK_STT_COMMAND", value_name = "COMMAND")]
    stt_command: Option<String>,
}

impl SttArgs {
    fn to_config(&self) -> SttConfig {
        SttConfig {
            base_url: self.stt_base_url.clone(),
            model: self.stt_model.clone(),
            api_key_env: self.stt_api_key_env.clone(),
            command: self.stt_command.clone(),
        }
    }
}

#[derive(Debug, Clone, Args)]
struct AgentArgs {
    #[command(flatten)]
    model: ModelArgs,
    /// Monitor index to capture.
    #[arg(long, default_value_t = 0)]
    monitor: usize,
    /// Maximum number of model/action steps per task.
    #[arg(
        long,
        default_value_t = DEFAULT_MAX_STEPS,
        value_parser = clap::value_parser!(u8).range(1..=MAX_STEPS_LIMIT)
    )]
    max_steps: u8,
    /// Downscale screenshots so the longest side is at most this many pixels.
    #[arg(
        long,
        default_value_t = DEFAULT_IMAGE_WIDTH,
        value_parser = clap::value_parser!(u32).range(MIN_IMAGE_WIDTH..=MAX_IMAGE_WIDTH)
    )]
    image_width: u32,
    /// Plan only: print actions without moving the mouse, clicking, typing or waiting.
    #[arg(long)]
    dry_run: bool,
    /// Ask for confirmation before executing each action.
    #[arg(long)]
    confirm: bool,
    /// Plan from a static image instead of a live monitor (requires --dry-run).
    #[arg(long, value_name = "PATH", requires = "dry_run")]
    image: Option<PathBuf>,
    /// Emit the result as JSON on stdout (progress still goes to stderr).
    #[arg(long)]
    json: bool,
    /// Speak the final summary using the system speech synthesizer or --tts-command.
    #[arg(long)]
    speak: bool,
    /// Custom command that speaks text from stdin (may also use {text}).
    #[arg(long, env = "SPOKENDESK_TTS_COMMAND", value_name = "COMMAND")]
    tts_command: Option<String>,
}

#[derive(Debug, Args)]
struct DoArgs {
    /// Task description for the agent.
    #[arg(value_name = "TASK", required_unless_present = "audio")]
    task: Option<String>,
    /// Optional WAV file with a spoken task (transcript is appended to TASK when both are set).
    #[arg(long, value_name = "WAV")]
    audio: Option<PathBuf>,
    #[command(flatten)]
    stt: SttArgs,
    #[command(flatten)]
    agent: AgentArgs,
}

#[derive(Debug, Args)]
struct VoiceArgs {
    #[command(flatten)]
    stt: SttArgs,
    #[command(flatten)]
    agent: AgentArgs,
    /// Record for this many seconds after pressing Enter instead of stopping on Enter again.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=120))]
    seconds: Option<u64>,
    /// Process one utterance (or --audio file) and exit.
    #[arg(long)]
    once: bool,
    /// Process an existing WAV file once instead of recording from the microphone.
    #[arg(long, value_name = "WAV")]
    audio: Option<PathBuf>,
    /// Directory in which to keep recordings (default: temporary files removed after each turn).
    #[arg(long, value_name = "DIR")]
    save_audio: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct CaptureArgs {
    /// Destination PNG path.
    #[arg(long, value_name = "PATH")]
    output: PathBuf,
    /// Monitor index to capture.
    #[arg(long, default_value_t = 0)]
    monitor: usize,
}

#[derive(Debug, Args)]
struct TranscribeArgs {
    /// WAV file to transcribe.
    #[arg(long, value_name = "WAV")]
    audio: PathBuf,
    #[command(flatten)]
    stt: SttArgs,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Do(args) => cmd_do(args).await,
        Command::Voice(args) => cmd_voice(args).await,
        Command::Preview { plan, annotations } => preview::run(&plan, annotations.as_deref()),
        Command::Capture(args) => {
            let (width, height, bytes) = capture::capture_png_to_file(args.monitor, &args.output)?;
            println!(
                "captured {width}x{height} monitor {} -> {} ({bytes} bytes)",
                args.monitor,
                args.output.display()
            );
            Ok(())
        }
        Command::Transcribe(args) => {
            let config = args.stt.to_config();
            let transcript = stt::transcribe_file(&config, &args.audio).await?;
            println!("{transcript}");
            Ok(())
        }
        Command::Devices => cmd_devices(),
    }
}

async fn cmd_do(args: DoArgs) -> Result<()> {
    let transcript = match &args.audio {
        Some(path) => {
            let config = args.stt.to_config();
            let transcript = stt::transcribe_file(&config, path).await?;
            let transcript = transcript.trim().to_string();
            if transcript.is_empty() {
                bail!("transcription returned empty text");
            }
            eprintln!("Transcript: {transcript}");
            Some(transcript)
        }
        None => None,
    };
    let task = compose_task(args.task.as_deref(), transcript.as_deref())?;
    run_task(&args.agent, &task).await
}

fn compose_task(task: Option<&str>, transcript: Option<&str>) -> Result<String> {
    let task = task.unwrap_or("").trim();
    let transcript = transcript.unwrap_or("").trim();
    let combined = match (task.is_empty(), transcript.is_empty()) {
        (true, true) => String::new(),
        (true, false) => transcript.to_string(),
        (false, true) => task.to_string(),
        (false, false) => format!("{task} {transcript}"),
    };
    if combined.is_empty() {
        bail!("task must not be empty");
    }
    Ok(combined)
}

async fn cmd_voice(args: VoiceArgs) -> Result<()> {
    let stt_config = args.stt.to_config();
    if let Some(path) = &args.audio {
        let transcript = stt::transcribe_file(&stt_config, path).await?;
        let transcript = transcript.trim().to_string();
        if transcript.is_empty() {
            bail!("transcription returned empty text");
        }
        eprintln!("Transcript: {transcript}");
        return run_task(&args.agent, &transcript).await;
    }

    loop {
        eprint!("Press Enter to speak (or type q and press Enter to quit): ");
        io::stderr().flush().ok();
        let mut line = String::new();
        let read = io::stdin().read_line(&mut line)?;
        if read == 0 {
            break;
        }
        let choice = line.trim();
        if choice.eq_ignore_ascii_case("q")
            || choice.eq_ignore_ascii_case("quit")
            || choice.eq_ignore_ascii_case("exit")
        {
            break;
        }

        let recorded = match record_interactive(args.seconds) {
            Ok(recorded) => recorded,
            Err(err) => {
                eprintln!("Recording failed: {err:#}");
                if args.once {
                    return Err(err);
                }
                continue;
            }
        };
        eprintln!("Recorded {:.1}s of audio.", recorded.duration_secs());
        if recorded.samples.is_empty() {
            eprintln!("No audio captured.");
            if args.once {
                bail!("no audio captured from the microphone");
            }
            continue;
        }
        let (audio_path, remove_after) = match recording_path(args.save_audio.as_deref()) {
            Ok(path) => path,
            Err(err) => {
                eprintln!("Could not prepare recording path: {err:#}");
                if args.once {
                    return Err(err);
                }
                continue;
            }
        };
        if let Err(err) = recorded.write_wav(&audio_path) {
            eprintln!("Could not save recording: {err:#}");
            if remove_after {
                let _ = std::fs::remove_file(&audio_path);
            }
            if args.once {
                return Err(err);
            }
            continue;
        }

        let transcription = stt::transcribe_file(&stt_config, &audio_path).await;
        if remove_after {
            let _ = std::fs::remove_file(&audio_path);
        }
        let transcript = match transcription {
            Ok(transcript) => transcript.trim().to_string(),
            Err(err) => {
                eprintln!("Transcription failed: {err:#}");
                if args.once {
                    return Err(err);
                }
                continue;
            }
        };
        if transcript.is_empty() {
            eprintln!("No speech recognized.");
            if args.once {
                bail!("no speech recognized");
            }
            continue;
        }
        eprintln!("Transcript: {transcript}");
        match run_task(&args.agent, &transcript).await {
            Ok(()) => {
                if args.once {
                    break;
                }
            }
            Err(err) => {
                eprintln!("error: {err:#}");
                if args.once {
                    return Err(err);
                }
            }
        }
    }
    Ok(())
}

fn record_interactive(seconds: Option<u64>) -> Result<audio::RecordedAudio> {
    let recorder = audio::Recorder::start_default()?;
    match seconds {
        Some(seconds) => {
            eprintln!("Recording for {seconds} second(s)...");
            std::thread::sleep(Duration::from_secs(seconds));
        }
        None => {
            eprintln!("Recording... press Enter to stop.");
            let mut line = String::new();
            let _ = io::stdin().read_line(&mut line)?;
        }
    }
    recorder.stop()
}

/// Returns the recording path and whether it is temporary and should be removed.
fn recording_path(save_dir: Option<&Path>) -> Result<(PathBuf, bool)> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let filename = format!("spokendesk-{}-{nanos}.wav", std::process::id());
    match save_dir {
        Some(dir) => {
            if !dir.as_os_str().is_empty() {
                std::fs::create_dir_all(dir)
                    .with_context(|| format!("failed to create {}", dir.display()))?;
            }
            Ok((dir.join(filename), false))
        }
        None => Ok((std::env::temp_dir().join(filename), true)),
    }
}

async fn run_task(agent_args: &AgentArgs, task: &str) -> Result<()> {
    let task = task.trim();
    if task.is_empty() {
        bail!("task must not be empty");
    }
    let provider_config = ProviderConfig {
        base_url: agent_args.model.base_url.clone(),
        model: agent_args.model.model.clone(),
        timeout_secs: agent_args.model.timeout,
        api_key_env: agent_args.model.api_key_env.clone(),
    };
    let provider = ProviderClient::new(provider_config)?;
    let mut screen: Box<dyn ScreenSource> = match &agent_args.image {
        Some(path) => Box::new(StaticScreen::load(path, agent_args.image_width)?),
        None => Box::new(LiveScreen {
            monitor: agent_args.monitor,
            max_width: agent_args.image_width,
        }),
    };
    let mut executor: Box<dyn InputExecutor> = if agent_args.dry_run {
        Box::new(NoopInput)
    } else {
        Box::new(EnigoExecutor::new()?)
    };
    let options = AgentOptions {
        max_steps: agent_args.max_steps,
        dry_run: agent_args.dry_run,
        confirm: agent_args.confirm,
    };
    let outcome = run_agent(
        task,
        &options,
        &provider,
        screen.as_mut(),
        executor.as_mut(),
        |record| {
            let suffix = if agent_args.dry_run {
                " (dry-run)"
            } else if !record.executed {
                " (not executed)"
            } else {
                ""
            };
            eprintln!(
                "[step {}/{}] {}{}",
                record.step,
                agent_args.max_steps,
                record.action.describe(),
                suffix
            );
        },
    )
    .await?;

    if agent_args.json {
        println!("{}", serde_json::to_string_pretty(&outcome)?);
    } else {
        println!("{}", outcome.summary);
    }
    if agent_args.speak {
        if let Err(err) = tts::speak(&outcome.summary, agent_args.tts_command.as_deref()) {
            eprintln!("warning: could not speak summary: {err:#}");
        }
    }
    Ok(())
}

fn cmd_devices() -> Result<()> {
    println!("Monitors:");
    match capture::list_monitors() {
        Ok(monitors) if !monitors.is_empty() => {
            for monitor in monitors {
                let position = match monitor.geometry {
                    Some(g) => format!("{}x{} at ({}, {})", g.width, g.height, g.x, g.y),
                    None => "input geometry unavailable".to_string(),
                };
                println!(
                    "  [{}] {} {position}{}",
                    monitor.index,
                    monitor.name,
                    if monitor.primary { " (primary)" } else { "" }
                );
            }
        }
        Ok(_) => println!("  (none found)"),
        Err(err) => println!("  error: {err:#}"),
    }
    println!("Audio input devices:");
    match audio::list_input_devices() {
        Ok(devices) if !devices.is_empty() => {
            for device in devices {
                println!("  {device}");
            }
        }
        Ok(_) => println!("  (none found)"),
        Err(err) => println!("  error: {err:#}"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> std::result::Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("spokendesk").chain(args.iter().copied()))
    }

    #[test]
    fn parses_do_defaults() {
        let cli = parse(&["do", "open settings"]).unwrap();
        match cli.command {
            Command::Do(args) => {
                assert_eq!(args.task.as_deref(), Some("open settings"));
                assert!(args.audio.is_none());
                assert_eq!(args.agent.max_steps, 15);
                assert_eq!(args.agent.image_width, 1280);
                assert_eq!(args.agent.monitor, 0);
                assert!(!args.agent.dry_run);
                assert!(!args.agent.json);
                assert_eq!(args.agent.model.model, provider::DEFAULT_MODEL);
                assert_eq!(args.agent.model.base_url, provider::DEFAULT_BASE_URL);
                assert_eq!(args.stt.stt_model, stt::DEFAULT_STT_MODEL);
            }
            _ => panic!("expected do"),
        }
    }

    #[test]
    fn parses_do_options_and_audio() {
        let cli = parse(&[
            "do",
            "--audio",
            "cmd.wav",
            "--dry-run",
            "--json",
            "--max-steps",
            "4",
            "--image-width",
            "800",
            "--monitor",
            "1",
            "--base-url",
            "http://example.test/v1",
            "--model",
            "vision-model",
            "--stt-command",
            "whisper-cli -f {wav} -nt",
            "--tts-command",
            "espeak-ng --stdin",
            "--speak",
        ])
        .unwrap();
        match cli.command {
            Command::Do(args) => {
                assert_eq!(args.audio, Some(PathBuf::from("cmd.wav")));
                assert!(args.agent.dry_run);
                assert!(args.agent.json);
                assert_eq!(args.agent.max_steps, 4);
                assert_eq!(args.agent.image_width, 800);
                assert_eq!(args.agent.monitor, 1);
                assert_eq!(args.agent.model.model, "vision-model");
                assert_eq!(
                    args.stt.stt_command.as_deref(),
                    Some("whisper-cli -f {wav} -nt")
                );
            }
            _ => panic!("expected do"),
        }
    }

    #[test]
    fn static_images_require_explicit_planning_even_with_confirmation() {
        for mut args in [vec!["do", "task"], vec!["voice", "--once"]] {
            args.extend(["--image", "fixture.png", "--confirm"]);
            let err = parse(&args).expect_err("an unbound image must not drive the desktop");
            assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
            assert!(err.to_string().contains("--dry-run"));
            args.extend(["--dry-run", "--json"]);
            assert!(parse(&args).is_ok());
        }
    }

    #[test]
    fn do_requires_task_or_audio() {
        assert!(parse(&["do"]).is_err());
        assert!(parse(&["do", "--audio", "a.wav"]).is_ok());
    }

    #[test]
    fn rejects_out_of_range_options() {
        assert!(parse(&["do", "task", "--max-steps", "0"]).is_err());
        assert!(parse(&["do", "task", "--max-steps", "51"]).is_err());
        assert!(parse(&["do", "task", "--image-width", "100"]).is_err());
        assert!(parse(&["do", "task", "--timeout", "0"]).is_err());
        assert!(parse(&["voice", "--seconds", "0"]).is_err());
        assert!(parse(&["voice", "--seconds", "121"]).is_err());
    }

    #[test]
    fn parses_voice_and_utility_commands() {
        let cli = parse(&["voice", "--once", "--seconds", "3", "--audio", "x.wav"]).unwrap();
        match cli.command {
            Command::Voice(args) => {
                assert!(args.once);
                assert_eq!(args.seconds, Some(3));
                assert_eq!(args.audio, Some(PathBuf::from("x.wav")));
            }
            _ => panic!("expected voice"),
        }
        assert!(matches!(
            parse(&["capture", "--output", "shot.png"]).unwrap().command,
            Command::Capture(_)
        ));
        assert!(matches!(
            parse(&["transcribe", "--audio", "a.wav"]).unwrap().command,
            Command::Transcribe(_)
        ));
        assert!(matches!(
            parse(&["devices"]).unwrap().command,
            Command::Devices
        ));
    }

    #[test]
    fn preview_accepts_only_a_plan_and_optional_annotations() {
        assert!(parse(&["preview", "plan.json"]).is_ok());
        assert!(parse(&["preview", "plan.json", "--annotations", "marks.json"]).is_ok());
        assert!(parse(&["preview"]).is_err());
        for flag in ["--confirm", "--speak", "--dry-run", "--execute", "--json"] {
            assert!(parse(&["preview", "plan.json", flag]).is_err());
        }
        for flag in [
            "--audio",
            "--image",
            "--model",
            "--base-url",
            "--stt-command",
        ] {
            assert!(parse(&["preview", "plan.json", flag, "unused"]).is_err());
        }
    }

    #[test]
    fn composes_tasks() {
        assert_eq!(
            compose_task(Some("open"), Some("settings")).unwrap(),
            "open settings"
        );
        assert_eq!(
            compose_task(None, Some("open settings")).unwrap(),
            "open settings"
        );
        assert_eq!(
            compose_task(Some("open settings"), None).unwrap(),
            "open settings"
        );
        assert!(compose_task(None, None).is_err());
        assert!(compose_task(Some("  "), Some(" ")).is_err());
    }
}
