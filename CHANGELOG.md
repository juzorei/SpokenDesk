# Changelog

All notable changes to SpokenDesk are documented in this file.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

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
