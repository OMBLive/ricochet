# Changelog

All notable changes to Ricochet are documented here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses [Semantic Versioning](https://semver.org/).

## [0.2.0] — 2026-12-18

Adds cleaning and basic editing tools to the Review screen.

### Added

- **Noise reduction** (Off / Light / Strong): an 80 Hz high-pass, gentle high-shelf hiss tuck and a downward expander that pulls down hiss and room noise in pauses and tails; usable live with preview and recorded into the take.
- **Peak normalization**: optional (on by default in the save panel) single-gain normalization to −1 dBFS, capped at +30 dB of boost. Applied to the saved file and previewed consistently through Review playback.
- **Cut parts out**: drag across the Review waveform to select a range; **Cut selection** removes it and **Trim to selection** keeps only it. Selection overlay, duration readout and Clear control included; one click/drag still seeks.
- **One-level undo** for the latest Cut/Trim edit while the take stays in Review.
- Hard-splice edits rewrite the draft spool safely with an atomic manifest update; peak normalization now applies to WAV, FLAC, MP3 and Opus exports.

### Changed

- Save panel shows the normalization gain (or why the +30 dB boost cap was reached) and adapts clipping warnings when normalization is active.
- Peak meter, waveform, playback and saved output all reflect the edited draft.

### Notes

- Cut/Trim uses hard joins (no crossfades or fades yet). Noise reduction is a basic real-time cleaner, not a spectral denoiser; use Light for quiet rooms and Strong for noisy rooms where very quiet speech can be softened.

## [0.1.0] — 2026-12-18

The first public release of Ricochet, a free sound recorder by OMB.live for Linux x86_64.

### Added

- Single-window recorder built with Rust, `eframe`/`egui`, and `cpal`.
- Input selection with native PipeWire capture and ALSA fallback; live input preview can be switched off.
- Input gain from −24 dB to +24 dB with click-free ramping and reset.
- Curated effects with Amount and Bypass: Clean Voice, Warm Tone, Bright Tone, Slapback Echo.
- Safety peak limiter at −1 dBFS (on by default), with clipping warnings when off.
- Record, Pause, Resume and Stop, with automatic echo-tail flush and fade-out.
- Live scrolling waveform, peak meter, limiter gain-reduction readout, clipping and interruption warnings.
- Crash-safe lossless draft spool with atomic manifests, recovery UI on launch, quarantine for corrupt manifests and private file permissions.
- Review screen with whole-take waveform, click/drag seek, Play/Pause, Start and separate playback volume.
- In-app playback through the system default output, with fade-in/out and on-the-fly resampling when the output rate differs.
- Export to WAV (16/24-bit), FLAC (16/24-bit), MP3 (Voice, Standard VBR, High) and Ogg Opus (Voice, Standard, High) with TPDF dither where PCM bit depth is reduced.
- Streaming resampler, hidden `.part` output files, atomic rename, overwrite confirmation and cancellation.
- Automatic 30-second free-space preflight and graceful handling of full disks, disconnected inputs and stalled streams.
- Settings, per-format preset memory, light/dark themes, original icon and desktop metadata.
- CLI helpers: `--list-devices`, `--self-test`, `--reset-settings`, `--version`, `--help`.
- Automated tests for DSP, resampling, spooling/recovery, engine lifecycle, playback rendering and export; ffprobe/ffmpeg validation when available.

### Known limits

- Official binary is Linux x86_64 only.
- No live speaker monitoring, output-device picker, trimming/editing, tags, noise reduction or translations yet.
- Standard WAV export is limited to 4 GiB (FLAC and Opus have no practical limit).

[0.2.0]: https://github.com/OMBLive/ricochet/releases/tag/v0.2.0
[0.1.0]: https://github.com/OMBLive/ricochet/releases/tag/v0.1.0
