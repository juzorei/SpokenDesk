use anyhow::{bail, Context, Result};
use std::io::Write;
use std::process::{Command, Output, Stdio};

const MAX_ERROR_SNIPPET_CHARS: usize = 500;

/// Speak `text` using a custom command template (receives text on stdin and
/// may also contain `{text}`) or the platform default speech synthesizer.
pub fn speak(text: &str, command: Option<&str>) -> Result<()> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(());
    }
    if let Some(template) = command.map(str::trim).filter(|value| !value.is_empty()) {
        return speak_with_command(template, text);
    }
    speak_default(text)
}

fn speak_with_command(template: &str, text: &str) -> Result<()> {
    let rendered = template.replace("{text}", &quote_for_shell(text));
    let output = run_shell_with_stdin(&rendered, text)
        .with_context(|| format!("failed to run TTS command {template:?}"))?;
    ensure_success("TTS", output)
}

fn speak_default(text: &str) -> Result<()> {
    #[cfg(windows)]
    {
        let script = "$ErrorActionPreference='Stop'; Add-Type -AssemblyName System.Speech; $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; $t = [Console]::In.ReadToEnd(); if ($t.Trim().Length -gt 0) { $s.Speak($t) }";
        let output = run_program_with_stdin(
            "powershell",
            &["-NoProfile", "-NonInteractive", "-Command", script],
            text,
        )
        .context("failed to start PowerShell speech synthesis")?;
        ensure_success("Windows speech synthesis", output)
    }
    #[cfg(target_os = "linux")]
    {
        let mut last_error: Option<String> = None;
        for program in ["espeak-ng", "espeak"] {
            match run_program_with_stdin(program, &["--stdin"], text) {
                Ok(output) if output.status.success() => return Ok(()),
                Ok(output) => {
                    last_error = Some(format!(
                        "{program} exited with {}: {}",
                        output.status,
                        stderr_snippet(&output)
                    ));
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => last_error = Some(format!("{program}: {err}")),
            }
        }
        match Command::new("spd-say").arg(text).output() {
            Ok(output) if output.status.success() => return Ok(()),
            Ok(output) => {
                last_error = Some(format!(
                    "spd-say exited with {}: {}",
                    output.status,
                    stderr_snippet(&output)
                ));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => last_error = Some(format!("spd-say: {err}")),
        }
        bail!(
            "no speech synthesizer available ({}); install espeak-ng or pass --tts-command",
            last_error.unwrap_or_else(|| "espeak-ng, espeak and spd-say not found".to_string())
        );
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = text;
        bail!("no default speech synthesizer for this platform; pass --tts-command");
    }
}

fn ensure_success(label: &str, output: Output) -> Result<()> {
    if output.status.success() {
        return Ok(());
    }
    bail!(
        "{label} exited with {}: {}",
        output.status,
        stderr_snippet(&output)
    )
}

fn stderr_snippet(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr.trim();
    let stderr = if stderr.is_empty() {
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    } else {
        stderr.to_string()
    };
    stderr.chars().take(MAX_ERROR_SNIPPET_CHARS).collect()
}

fn run_program_with_stdin(program: &str, args: &[&str], text: &str) -> std::io::Result<Output> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    child.wait_with_output()
}

fn run_shell_with_stdin(command: &str, text: &str) -> std::io::Result<Output> {
    #[cfg(windows)]
    let mut child = {
        use std::os::windows::process::CommandExt;
        let mut cmd = Command::new("cmd");
        cmd.arg("/C")
            .raw_arg(command)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        cmd.spawn()?
    };
    #[cfg(not(windows))]
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(command)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    child.wait_with_output()
}

fn quote_for_shell(text: &str) -> String {
    #[cfg(windows)]
    {
        format!("\"{}\"", text.replace('"', "\"\""))
    }
    #[cfg(not(windows))]
    {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_text_for_shell() {
        #[cfg(windows)]
        assert_eq!(quote_for_shell("a \"b\""), "\"a \"\"b\"\"\"");
        #[cfg(not(windows))]
        assert_eq!(quote_for_shell("it's"), "'it'\\''s'");
    }

    #[test]
    fn custom_command_succeeds_and_propagates_failure() {
        #[cfg(windows)]
        let ok_command = "exit /B 0";
        #[cfg(not(windows))]
        let ok_command = "true";
        assert!(speak("hello", Some(ok_command)).is_ok());

        #[cfg(windows)]
        let bad_command = "exit /B 3";
        #[cfg(not(windows))]
        let bad_command = "exit 3";
        assert!(speak("hello", Some(bad_command)).is_err());
    }

    #[test]
    fn empty_text_is_a_noop() {
        assert!(speak("   ", Some("false")).is_ok());
    }
}
