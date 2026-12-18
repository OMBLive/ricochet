# Contributing to Ricochet

Thanks for helping make Ricochet better. It is a small, deliberately lightweight project, and thoughtful contributions of every size are welcome.

## Ground rules

- **Licence:** Ricochet is MIT-licensed. By opening a pull request you agree that your contribution is provided under the MIT License (inbound = outbound). There is **no CLA** and no sign-off requirement.
- **Credits:** the app, README, release notes and licence name **OMB.live** only. Contributors are not listed in the product or README. Git commits and GitHub's contributor graph are platform records and are not controlled by these guidelines.
- **Keep it light:** no webview, telemetry, accounts, network calls, auto-updaters or heavy frameworks without prior discussion.
- **Be decent:** read [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).
- **Security issues:** do not open a public issue; follow [SECURITY.md](SECURITY.md).

## Good places to help

Look for issues labelled `good first issue` or `help wanted`. Useful areas include:

- Build testing and packaging on other Linux distributions, BSD, Windows and macOS.
- PulseAudio capture/output support; improvements to PipeWire and ALSA device handling on unusual hardware.
- Accessibility review (keyboard-only use, screen readers via AccessKit, contrast, text scaling).
- Translations and localisation groundwork (English only in v0.1).
- Additional preset tuning with measured evidence, extra export formats with permissive codecs, metadata/tagging support.
- Tests: device-edge cases, fault injection, long-duration and memory checks, waveform/UI tests.
- Documentation: clearer explanations, troubleshooting, architecture notes.

Open an issue to discuss anything large (new codecs, UI redesign, new dependency trees) before writing lots of code.

## Development setup

```sh
sudo apt install build-essential pkg-config libasound2-dev libpipewire-0.3-dev \
  libflac-dev libmp3lame-dev libopus-dev ffmpeg
cargo build
cargo test --all-targets
```

The project targets Rust 1.95+ (2024 edition). Keep `Cargo.lock` committed.

Before submitting a pull request:

```sh
cargo fmt
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
./target/debug/ricochet --self-test
```

Then run the parts of [docs/TESTING.md](docs/TESTING.md) that your change touches. Audio, DSP, capture, playback, export and UI-flow changes need a short manual test note (what you tested, on which source/device, and what happened).

## Code guidelines

- Keep audio-callback code allocation-free, lock-free, panic-free and I/O-free. The callback only converts samples and pushes frames into the lock-free ring.
- Put UI-independent logic in the library modules, not in egui closures. State transitions and edge cases belong in testable methods.
- No new dependency without a permissive, compatible licence and a clear reason. Run `cargo deny check` when available. Update THIRD_PARTY_NOTICES.md if dependencies change.
- User-facing strings: plain language, say what happened and what to do next. Never silently discard or overwrite recordings.
- Errors from devices, files and encoders should be actionable; log details locally with `log_line` and show a concise message in the UI.
- Do not add individual names, handles or third-party branding to the app, README, desktop metadata or release notes.

## Commit and PR style

- Small, focused commits with a clear summary. Conventional prefixes (`fix:`, `feat:`, `docs:`, `test:`) are welcome but not required.
- One topic per pull request. Include tests for logic changes and screenshots or screen recordings for visible UI changes.
- Describe how you tested, including the audio hardware and desktop session when relevant.
- Be ready for review comments; maintainers may push small fixups to keep the project moving.

## Reporting bugs

Use the bug report form and include:

- Ricochet version (`ricochet --version`), distribution/version, architecture, desktop session (Wayland/X11), and audio backend (PipeWire or ALSA).
- Steps to reproduce, what you expected, and what happened.
- Relevant local log lines (default `~/.local/state/ricochet/logs/ricochet.log`) and the output of `ricochet --list-devices`.
- Do not upload private recordings. A synthetic test or short description is enough.

## Adding a format or backend

Formats live in `src/export.rs` with presets in `src/model.rs`; a new format needs a streaming encoder, a plan/validation path, preset tests and ffprobe/ffmpeg verification. New capture or output backends should stay behind the existing engine/playback boundaries and keep the callback rules above.

---

Thank you for helping. — OMB.live
