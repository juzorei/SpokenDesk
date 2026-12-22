use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_STT_BASE_URL: &str = "https://api.openai.com/v1";
pub const DEFAULT_STT_MODEL: &str = "whisper-1";
pub const DEFAULT_STT_API_KEY_ENV: &str = "SPOKENDESK_STT_API_KEY";
pub const FALLBACK_API_KEY_ENV: &str = "SPOKENDESK_API_KEY";
const MAX_ERROR_SNIPPET_CHARS: usize = 500;

#[derive(Debug, Clone)]
pub struct SttConfig {
    pub base_url: String,
    pub model: String,
    pub api_key_env: String,
    /// Optional local command template. If set, it is used instead of the HTTP API.
    pub command: Option<String>,
}

impl SttConfig {
    #[cfg(test)]
    pub fn new(base_url: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            model: model.into(),
            api_key_env: DEFAULT_STT_API_KEY_ENV.to_string(),
            command: None,
        }
    }
}

/// Returns `true` when the bytes start with a RIFF/WAVE header.
pub fn has_wav_header(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE"
}

pub fn validate_wav_bytes(bytes: &[u8]) -> Result<()> {
    if bytes.is_empty() {
        bail!("WAV file is empty");
    }
    if !has_wav_header(bytes) {
        bail!("invalid WAV header: expected RIFF/WAVE signature");
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptionRequest {
    pub url: String,
    pub model: String,
    pub response_format: &'static str,
    pub filename: String,
    pub content_type: &'static str,
}

/// Build non-secret metadata for an OpenAI-compatible transcription request.
pub fn build_transcription_request(
    base_url: &str,
    model: &str,
    path: &Path,
) -> TranscriptionRequest {
    let model = model.trim();
    let model = if model.is_empty() {
        DEFAULT_STT_MODEL.to_string()
    } else {
        model.to_string()
    };
    let filename = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "audio.wav".to_string());
    TranscriptionRequest {
        url: transcriptions_url(base_url),
        model,
        response_format: "json",
        filename,
        content_type: "audio/wav",
    }
}

pub fn transcriptions_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/audio/transcriptions") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/audio/transcriptions")
    }
}

pub fn extract_transcript(value: &Value) -> Result<String> {
    value
        .get("text")
        .and_then(Value::as_str)
        .map(|text| text.trim().to_string())
        .ok_or_else(|| anyhow!("transcription response did not contain a text field"))
}

pub fn parse_transcription_response(status: u16, body: &str) -> Result<String> {
    if !(200..=299).contains(&status) {
        let snippet: String = body.trim().chars().take(MAX_ERROR_SNIPPET_CHARS).collect();
        bail!("transcription error {status}: {snippet}");
    }
    let value: Value = serde_json::from_str(body).context("invalid transcription JSON")?;
    extract_transcript(&value)
}

/// Transcribe a WAV file using either a local command template or an
/// OpenAI-compatible `/audio/transcriptions` endpoint.
pub async fn transcribe_file(config: &SttConfig, path: &Path) -> Result<String> {
    let audio = std::fs::read(path)
        .with_context(|| format!("failed to read WAV file {}", path.display()))?;
    validate_wav_bytes(&audio)?;

    if let Some(template) = config
        .command
        .as_deref()
        .map(str::trim)
        .filter(|template| !template.is_empty())
    {
        return transcribe_with_command(template, &audio);
    }

    let api_key =
        env_non_empty(&config.api_key_env).or_else(|| env_non_empty(FALLBACK_API_KEY_ENV));
    let request = build_transcription_request(&config.base_url, &config.model, path);
    let file_part = reqwest::multipart::Part::bytes(audio)
        .file_name(request.filename.clone())
        .mime_str(request.content_type)
        .context("failed to set WAV content type")?;
    let form = reqwest::multipart::Form::new()
        .part("file", file_part)
        .text("model", request.model.clone())
        .text("response_format", request.response_format);

    let client = reqwest::Client::builder()
        .user_agent(concat!("spokendesk/", env!("CARGO_PKG_VERSION")))
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .context("failed to build HTTP client")?;
    let mut http_request = client.post(&request.url).multipart(form);
    if let Some(api_key) = api_key {
        http_request = http_request.bearer_auth(api_key);
    }
    let response = http_request
        .send()
        .await
        .with_context(|| format!("request to {} failed", request.url))?;
    let status = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    parse_transcription_response(status, &body)
}

fn transcribe_with_command(template: &str, wav_bytes: &[u8]) -> Result<String> {
    let mut temp_path: Option<PathBuf> = None;
    let rendered = if template.contains("{wav}") {
        let path = unique_temp_wav_path();
        std::fs::write(&path, wav_bytes)
            .with_context(|| format!("failed to write temporary WAV {}", path.display()))?;
        let quoted = quote_for_shell(&path);
        temp_path = Some(path);
        template.replace("{wav}", &quoted)
    } else {
        template.to_string()
    };
    let output = run_shell(&rendered);
    if let Some(path) = temp_path {
        let _ = std::fs::remove_file(path);
    }
    let output = output.with_context(|| format!("failed to run STT command {template:?}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let snippet: String = stderr
            .trim()
            .chars()
            .take(MAX_ERROR_SNIPPET_CHARS)
            .collect();
        bail!("STT command exited with {}: {snippet}", output.status);
    }
    let transcript = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if transcript.is_empty() {
        bail!("STT command returned an empty transcript");
    }
    Ok(transcript)
}

fn run_shell(command: &str) -> std::io::Result<std::process::Output> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = Command::new("cmd");
        cmd.arg("/C").raw_arg(command);
        cmd.output()
    }
    #[cfg(not(windows))]
    {
        Command::new("sh").arg("-c").arg(command).output()
    }
}

fn quote_for_shell(path: &Path) -> String {
    let display = path.to_string_lossy();
    #[cfg(windows)]
    {
        format!("\"{}\"", display.replace('"', "\"\""))
    }
    #[cfg(not(windows))]
    {
        format!("'{}'", display.replace('\'', "'\\''"))
    }
}

fn unique_temp_wav_path() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("spokendesk-{}-{nanos}.wav", std::process::id()))
}

fn env_non_empty(name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::wav_bytes;

    fn sample_wav() -> Vec<u8> {
        wav_bytes(16_000, 1, &[1, -1, 2, -2])
    }

    #[test]
    fn validates_riff_wave_header() {
        let wav = sample_wav();
        assert!(has_wav_header(&wav));
        assert!(validate_wav_bytes(&wav).is_ok());
        assert!(!has_wav_header(&wav[..11]));
        assert!(validate_wav_bytes(&wav[..11]).is_err());
        assert!(validate_wav_bytes(b"").is_err());
        let mut not_wave = wav.clone();
        not_wave[8..12].copy_from_slice(b"AVI ");
        assert!(!has_wav_header(&not_wave));
    }

    #[test]
    fn builds_transcription_request_metadata() {
        let request = build_transcription_request(
            "https://api.example.com/v1/",
            "whisper-1",
            Path::new("dir/voice.wav"),
        );
        assert_eq!(
            request.url,
            "https://api.example.com/v1/audio/transcriptions"
        );
        assert_eq!(request.model, "whisper-1");
        assert_eq!(request.response_format, "json");
        assert_eq!(request.filename, "voice.wav");
        assert_eq!(request.content_type, "audio/wav");
        assert_eq!(
            transcriptions_url("http://localhost:8000/v1/audio/transcriptions"),
            "http://localhost:8000/v1/audio/transcriptions"
        );
    }

    #[test]
    fn falls_back_to_default_model_and_filename() {
        let request = build_transcription_request(DEFAULT_STT_BASE_URL, "  ", Path::new(""));
        assert_eq!(request.model, DEFAULT_STT_MODEL);
        assert_eq!(request.filename, "audio.wav");
        assert_eq!(
            request.url,
            "https://api.openai.com/v1/audio/transcriptions"
        );
    }

    #[test]
    fn parses_transcription_responses() {
        assert_eq!(
            parse_transcription_response(200, r#"{"text":"open settings"}"#).unwrap(),
            "open settings"
        );
        assert_eq!(
            extract_transcript(&serde_json::json!({"text":" hello "})).unwrap(),
            "hello"
        );
        let err = parse_transcription_response(401, "unauthorized").unwrap_err();
        assert!(err.to_string().contains("401"));
        assert!(err.to_string().contains("unauthorized"));
        assert!(parse_transcription_response(200, "not json").is_err());
        assert!(parse_transcription_response(200, r#"{"other":"value"}"#).is_err());
    }

    #[test]
    fn runs_command_backend_without_api_key() {
        let dir = tempfile::tempdir().unwrap();
        let wav_path = dir.path().join("voice.wav");
        std::fs::write(&wav_path, sample_wav()).unwrap();
        let mut config = SttConfig::new(DEFAULT_STT_BASE_URL, DEFAULT_STT_MODEL);
        config.command = Some("echo open the settings".to_string());
        let transcript =
            transcribe_with_command(config.command.as_deref().unwrap(), &sample_wav()).unwrap();
        assert_eq!(transcript, "open the settings");
    }

    #[test]
    fn command_backend_quotes_wav_placeholder() {
        let wav = sample_wav();
        let mut config = SttConfig::new(DEFAULT_STT_BASE_URL, DEFAULT_STT_MODEL);
        config.command = Some("echo {wav}".to_string());
        let transcript = transcribe_with_command(config.command.as_deref().unwrap(), &wav).unwrap();
        let trimmed = transcript.trim_matches('"');
        assert!(trimmed.contains("spokendesk-"));
        assert!(trimmed.ends_with(".wav"), "transcript={transcript:?}");
        // The temporary WAV is removed after the command finishes.
        let leaked: Vec<_> = std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("spokendesk-")
            })
            .collect();
        assert!(leaked.is_empty());
    }

    #[test]
    fn command_backend_reports_failures_and_empty_output() {
        assert!(transcribe_with_command("exit 7", &sample_wav()).is_err());
        #[cfg(windows)]
        let empty = "rem";
        #[cfg(not(windows))]
        let empty = "true";
        assert!(transcribe_with_command(empty, &sample_wav()).is_err());
    }
}
