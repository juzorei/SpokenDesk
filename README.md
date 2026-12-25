# SpokenDesk

[![CI](https://github.com/juzorei/SpokenDesk/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/juzorei/SpokenDesk/actions/workflows/ci.yml)
[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-stable-orange.svg)](https://www.rust-lang.org/)

Voice-driven desktop agent for Windows and Linux. Speak or type a task, and SpokenDesk captures the screen, sends it with the action history to an OpenAI-compatible vision-language model, and operates desktop applications with the mouse and keyboard.

## Why SpokenDesk

- Hands-free desktop automation with push-to-talk voice commands.
- Works with local models through Ollama/LM Studio or any OpenAI-compatible vision API.
- One Rust binary: screen capture, audio recording, speech-to-text, model calls, input injection and optional speech synthesis.
- Review-first controls: `--dry-run` plans every action without touching the desktop, `--confirm` asks before each action, and `--json` emits a machine-readable result.
- No telemetry and no hosted backend.

## Features

- Observe-plan-act loop: screenshot → model → one validated action → inject → repeat until `done` or `--max-steps`.
- Actions: `click` (left/right/middle, optional click count), `double_click`, `right_click`, `move`, `drag`, `scroll`, `type`, `key` with modifiers, `wait` and `done`.
- Normalized 0..1 coordinates mapped to the selected monitor's desktop origin, so multi-monitor setups with offsets and negative coordinates work.
- Monitor screenshot capture via `xcap`, downscaled and JPEG-encoded before sending to the model (`--image-width`, default 1280).
- OpenAI-compatible chat completions client with optional Bearer key read only from an environment variable (never from CLI arguments or logs).
- Push-to-talk microphone recording via `cpal`; Enter starts recording, Enter again stops it, or `--seconds N` sets a fixed duration.
- Speech-to-text through an OpenAI-compatible `/audio/transcriptions` endpoint or a local command template such as `whisper-cli -f {wav} -nt`.
- Optional spoken summaries through the system speech synthesizer (Windows SAPI, Linux `espeak-ng`/`espeak`/`spd-say`) or a custom `--tts-command`.
- Useful utilities: `capture` (PNG screenshot), `transcribe` (WAV to text), `devices` (monitors and audio input devices).
- Stop anytime with `--max-steps` (default 15, range 1..50) and short per-action history to keep model context small.

## Requirements

- Rust 1.89 or newer to build from source.
- Windows 10/11 or Linux with a graphical session. Live input on Linux requires X11 with a single X root and XRandR monitor information.
- A vision-language model endpoint. Default: local Ollama at `http://127.0.0.1:11434/v1` with model `qwen2.5vl:7b`.
- Optional for voice mode: a microphone and either a speech-to-text API key or a local `whisper-cli`/`whisper.cpp` installation.
- Linux build packages: ALSA headers (`libasound2-dev`) and X11/XCB development libraries (for example `libxcb1-dev`, `libxcb-randr0-dev`, `libpipewire-0.3-dev` depending on distribution).

## Quick start

```bash
git clone https://github.com/juzorei/SpokenDesk.git
cd SpokenDesk
cargo build --release
```

### Local vision model with Ollama (free, offline)

```bash
# In another terminal, if Ollama is not already running:
ollama pull qwen2.5vl:7b
ollama serve

# Plan without executing any input, then inspect the steps:
./target/release/spokendesk do "Open the Settings app and turn on dark mode" --dry-run

# Plan against a saved image without capturing or controlling the desktop:
./target/release/spokendesk do "Find the Settings button" --image screenshot.png --dry-run --json

# Execute with confirmation before each action:
./target/release/spokendesk do "Open the Settings app and turn on dark mode" --confirm

# Execute automatically:
./target/release/spokendesk do "Open the Settings app and turn on dark mode"
```

### Any OpenAI-compatible vision API

```bash
export SPOKENDESK_BASE_URL="https://api.openai.com/v1"
export SPOKENDESK_API_KEY="your-api-key"
export SPOKENDESK_MODEL="gpt-4o-mini"

./target/release/spokendesk do "Summarize the notifications on screen" --dry-run
```

`--api-key-env NAME` lets you read the key from a different environment variable (default `SPOKENDESK_API_KEY`). If the named variable is unset or empty, no `Authorization` header is sent, which is convenient for local servers that do not require a key.

### Voice mode

```bash
# Use an OpenAI-compatible speech-to-text endpoint:
export SPOKENDESK_STT_BASE_URL="https://api.openai.com/v1"
export SPOKENDESK_STT_API_KEY="your-stt-key"   # falls back to SPOKENDESK_API_KEY
export SPOKENDESK_STT_MODEL="whisper-1"

# Push-to-talk loop: press Enter to start, Enter again to stop, q + Enter to quit
./target/release/spokendesk voice --speak

# Or use a local whisper.cpp command template (no STT API key needed):
./target/release/spokendesk voice \
  --stt-command "whisper-cli -m models/ggml-base.en.bin -f {wav} -nt" \
  --speak
```

The `{wav}` placeholder is replaced with a safely quoted path to a temporary WAV file. The command must print the transcript to stdout. `--stt-command` can also be set with the `SPOKENDESK_STT_COMMAND` environment variable.

If the microphone stream reports an error, SpokenDesk discards that recording at stop, even if it already contains samples. It does not save the failed turn, transcribe it or run the agent. Interactive mode prompts again; `--once` exits with an error.

Other voice shortcuts:

```bash
# One utterance with a fixed 5 second recording, then exit:
./target/release/spokendesk voice --once --seconds 5

# Process an existing WAV file once (no microphone needed):
./target/release/spokendesk voice --audio command.wav --dry-run

# Keep recordings in a directory instead of deleting temporary files:
./target/release/spokendesk voice --save-audio recordings/
```

## Commands

| Command | Description |
| --- | --- |
| `do <TASK> [--audio WAV]` | Run a desktop task from text; with `--audio`, transcribe the WAV first and append it to `TASK` (or use alone). |
| `voice [--once] [--seconds N] [--audio WAV] [--save-audio DIR]` | Push-to-talk microphone loop, or process one WAV with `--audio`. `--once` exits after one utterance. |
| `preview <PLAN> [--annotations PATH]` | Review a saved plan offline and optionally create a new VoiceLens annotations file. |
| `capture --output PATH [--monitor N]` | Save a full-resolution PNG screenshot of one monitor. |
| `transcribe --audio WAV` | Transcribe a WAV file with the configured STT backend and print the text. |
| `devices` | List detected monitors (index, size, position, primary flag) and audio input devices. |

### Review a saved plan offline

Unlike `do --dry-run`, `preview` never calls a model or uses the network, desktop, devices, audio or speech services. It does not execute actions or wait. Use a local JSON file saved from `do --dry-run --json` (flat action fields in `steps`) or a plain array such as `[{"action":"click","x":0.28,"y":0.33}]`.

```bash
spokendesk preview plan.json
spokendesk preview plan.json --annotations marks.json

# Optional: run VoiceLens separately with the matching screenshot.
voicelens svg --annotations marks.json --image screen.png --output review.svg
```

The file must be at most 1 MiB and contain 1–50 actions. Coordinates must be in `0..=1`; `scroll` takes both `x` and `y` or neither. The whole plan is checked before output. Unknown or incomplete actions are rejected: for example, `type`, `key` and `done` need nonempty text, a key and a summary, respectively.

`preview` numbers steps from 1 in array order, ignoring saved step numbers. Only fixed action labels and coordinates appear in the summary, not the task, typed text, key names, modifiers or model messages. Keep the original plan private: `--json` still includes those details.

With `--annotations`, `preview` still prints the summary to stdout and atomically creates a **new file** in the destination directory. It refuses any existing path, including the plan itself or a link to it. For the sample click, the VoiceLens JSON is:

```json
{
  "answer": "Preview only, no actions executed.\n1. Left click at (0.28, 0.33)",
  "annotations": [
    {"kind":"circle","x":0.26,"y":0.31,"w":0.04,"h":0.04,"text":"1"}
  ]
}
```

`answer` omits stdout's final newline. Circle `x` and `y` are the top-left corner, not the center. Circles center on clicks, moves and positioned scrolls, shifting inward at the edges. A drag at step 2 gets `2a` at the start and `2b` at the end. Steps without positions appear only in the summary.

### Agent and model options

These options are accepted by `do` and `voice`:

| Option | Default | Description |
| --- | --- | --- |
| `--base-url <URL>` | `http://127.0.0.1:11434/v1` | OpenAI-compatible API root (env `SPOKENDESK_BASE_URL`). A full `/chat/completions` URL is also accepted. |
| `--model <NAME>` | `qwen2.5vl:7b` | Vision-language model name (env `SPOKENDESK_MODEL`). |
| `--api-key-env <NAME>` | `SPOKENDESK_API_KEY` | Environment variable containing the optional model API key. |
| `--timeout <SECONDS>` | `120` | Per-request HTTP timeout, 1..=600. |
| `--monitor <INDEX>` | `0` | Monitor to capture (use `devices` to list indexes). |
| `--max-steps <N>` | `15` | Maximum model/action steps per task, 1..=50. |
| `--image-width <PIXELS>` | `1280` | Downscale screenshots so the longest side is at most this value, 320..=4096. |
| `--dry-run` | off | Plan only: log actions without moving the mouse, clicking, typing or waiting. |
| `--confirm` | off | Ask `Execute ...? [y/N]` before each action. |
| `--image <PATH>` | off | Replay a static image for planning only. Requires `--dry-run` for both `do` and `voice`; `--confirm` does not enable execution. |
| `--json` | off | Print the final result as JSON on stdout; progress stays on stderr. |
| `--speak` | off | Speak the final summary using system TTS or `--tts-command`. |
| `--tts-command <COMMAND>` | env `SPOKENDESK_TTS_COMMAND` | Command that speaks text received on stdin (may also contain `{text}`). |

### Speech-to-text options

Accepted by `do` (with `--audio`), `voice` and `transcribe`:

| Option | Default | Description |
| --- | --- | --- |
| `--stt-base-url <URL>` | `https://api.openai.com/v1` | OpenAI-compatible transcription API root (env `SPOKENDESK_STT_BASE_URL`). |
| `--stt-model <NAME>` | `whisper-1` | Transcription model name (env `SPOKENDESK_STT_MODEL`). |
| `--stt-api-key-env <NAME>` | `SPOKENDESK_STT_API_KEY` | Environment variable with the STT API key; falls back to `SPOKENDESK_API_KEY`. |
| `--stt-command <COMMAND>` | unset | Run a local command instead of the HTTP STT API. Receives `{wav}` and must print the transcript to stdout (env `SPOKENDESK_STT_COMMAND`). |

## How it works

1. SpokenDesk captures the selected monitor or loads `--image`, then resizes and encodes a JPEG for the model. The prompt reports the original image size. Only a live frame with a known monitor origin and valid dimensions can drive input. If that mapping is unavailable, execution stops; `--dry-run` can still plan from the image.
2. It sends the screenshot plus the task, current step and previous action summaries to the configured model using the OpenAI chat completions format with an `image_url` data URL.
3. The model must return one JSON action object. Common aliases are normalized (`right_click`, `doubleclick`, `write`, `press_key`, `hotkey`, `finish`, and others).
4. SpokenDesk validates the action, logs it to stderr, and (unless `--dry-run`) executes it:
   - clicks, moves, both drag points and positioned scrolls use the live monitor size, not the resized JPEG. Each rounded local coordinate is clamped to `0..size-1` before adding the signed desktop origin. Windows uses physical desktop coordinates;
   - typing maps characters and newlines to Unicode/Return keys;
   - special keys (Enter, Tab, Escape, arrows, Home/End, PageUp/PageDown, Insert, Delete, CapsLock, PrintScreen, F1–F12) and modifiers (`ctrl`, `shift`, `alt`, `meta`/`win`) are supported;
   - drag presses the left button, moves to the end point and releases it;
   - scroll uses positive `dy` for down and negative `dy` for up.
5. When the model returns `{"action":"done","summary":"..."}`, the loop stops and prints the summary (or the full JSON result with `--json`).

Example JSON result (`--json`):

```json
{
  "task": "Open settings",
  "summary": "Opened the Settings app and enabled dark mode.",
  "steps": [
    { "step": 1, "executed": true, "action": "click", "x": 0.52, "y": 0.31, "button": "left" },
    { "step": 2, "executed": true, "action": "wait", "seconds": 1.0 },
    { "step": 3, "executed": false, "action": "done", "summary": "Opened the Settings app and enabled dark mode." }
  ],
  "reached_max_steps": false,
  "cancelled": false
}
```

Model API errors include the HTTP status and a truncated response snippet, but never include API keys. If the step limit is reached, the result has `reached_max_steps: true` and an explanatory summary.

## Model provider notes

- The endpoint must implement OpenAI-compatible `POST {base-url}/chat/completions` and accept `image_url` content parts with `data:image/jpeg;base64,...` URLs.
- Tested patterns: Ollama `http://127.0.0.1:11434/v1`, LM Studio's local server, vLLM OpenAI server, OpenRouter, and OpenAI itself.
- Vision model quality matters: use a model with strong screenshot grounding (for example Qwen2.5-VL, LLaVA, or a recent GPT-4o-class model). Small text-heavy UIs may need a larger model or a narrower task.
- Local models can take several seconds per step; raise `--timeout` if a model needs longer.

## Safety and privacy

- `do` and `voice` without `--dry-run` inject real mouse and keyboard input into the active desktop with your user's permissions. There is no sandbox.
- Start with `--dry-run` to inspect planned actions, or use `--confirm` for step-by-step approval. A dry run skips input, waits and confirmation prompts, but still calls the configured model and any requested speech services. Use `--image` to avoid live capture; the same image is reused at every step and JSON actions report `executed: false`.
- Screenshots, task text and action history are sent only to the configured model endpoint; audio and transcripts are sent only to the configured STT endpoint or local command. There is no telemetry.
- API keys are read from environment variables named by `--api-key-env` / `--stt-api-key-env` and are never printed, logged or included in errors.
- Temporary WAV recordings are deleted after transcription unless `--save-audio DIR` is used.
- The model prompt instructs the agent not to enter passwords or secrets unless you explicitly included them in the task, but model instructions are not a security boundary. Review actions when working with sensitive applications.

## Platform support and limitations

- On X11, SpokenDesk uses the selected output's physical XRandR rectangle for XTest input. It does not multiply the truncated logical coordinates from `xcap` by `Xft.dpi/96`: at 2× scale, for example, that could turn a physical origin of 1921 into 1920.
- Detected Wayland sessions, multiple X roots, missing or ambiguous output mappings and coordinates outside XTest's range disable live input. If capture works, use `--dry-run` for planning. `devices` marks unavailable input geometry explicitly.
- No built-in vision model or speech model is bundled. You provide an OpenAI-compatible endpoint or a local STT command; local model setup is outside the binary.
- Voice input is push-to-talk (Enter start/stop or fixed `--seconds`), not continuous wake-word listening.
- Only the current screenshot is sent on each step; previous context is compacted to action summaries, so tasks that require comparing many historical screens may need smaller steps or a model with strong reasoning.
- No browser DOM, accessibility-tree or OCR-based grounding: actions are chosen from the screenshot by the model.
- Typing uses Unicode key events; some applications or keyboard layouts may require different input methods.
- The same output, origin and size must be reported before and after capture, and the original pixel dimensions must match. This check does not detect layout changes made later, while the model is planning.
- No macOS support target, no audio playback/capture streaming, no clipboard integration and no file-transfer tools yet.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features --locked -- -D warnings
cargo test --locked --workspace --all-features
```

Tests include unit coverage for action parsing, coordinate mapping, capture resizing, WAV encoding, STT request/response handling, shell command quoting, and integration tests using a scripted mock model server with `--dry-run` (no real screen or microphone required).

## License

AGPL-3.0-only. See [`LICENSE`](LICENSE).
