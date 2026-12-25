# Changelog

All notable changes to SpokenDesk are documented in this file.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- `spokendesk preview <PLAN> [--annotations PATH]` reviews saved dry-run JSON or an action array offline without executing anything. It prints a numbered summary without free-form input and can create a new VoiceLens annotations file without overwriting existing files.

### Fixed

- Separate source image size and resized model JPEGs from live monitor geometry. `do --image` and `voice --image` now require `--dry-run`, even with `--confirm`. Missing live geometry also blocks execution.
- Keep pointer coordinates on the selected monitor, including its last pixel, negative desktop offsets and both ends of a drag. Positive `dy` now scrolls down with Enigo 0.6.1.
- Resolve physical X11 coordinates by XRandR output ID instead of reversing `xcap`'s DPI rounding. Refuse input if the mapping is ambiguous, changes during capture or does not match the original pixels; planning remains available with `--dry-run`.
- Report microphone stream failures and discard the entire failed recording before saving, transcription or agent execution.

## [1.0.0] - 2026-12-23

### Added
- Voice-driven desktop agent loop for Windows and Linux: screenshot capture, OpenAI-compatible vision-language model calls, action parsing and mouse/keyboard injection.
- Actions: click (left/right/middle with optional count), double click, right click, move, drag, scroll, type, key with modifiers, wait and done.
- Normalized coordinate mapping with monitor offsets for multi-monitor desktops.
- JPEG screenshot downscaling before each model request.
- Microphone recording with `cpal`: push-to-talk loop, fixed duration recording and existing WAV input.
- Speech-to-text via OpenAI-compatible `/audio/transcriptions` API or local command template (`whisper.cpp` style).
- Optional spoken summaries via system TTS (Windows SAPI, Linux espeak-ng/espeak/spd-say) or custom command.
- CLI commands: `do`, `voice`, `capture`, `transcribe`, `devices`.
- Safe defaults and review controls: `--dry-run`, `--confirm`, `--max-steps`, `--json`, static `--image` replay, `--api-key-env` indirection so keys never appear in CLI arguments.
- Integration tests with a scripted mock model server and unit tests for parsing, capture, audio, STT, TTS and input helpers.
- CI and release workflows building Windows and Linux binaries.

## [0.1.0] - 2026-12-22

### Added
- Initial project scaffold.
