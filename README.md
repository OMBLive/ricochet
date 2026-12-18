# Ricochet

**A free, lightweight sound recorder by [OMB.live](https://omb.live).**

Ricochet was built for the OMB development toolset and is released generously to the community. Pick an input, set gain, add a voice or tone effect if you want, press Record, watch the live waveform, listen back, and save in a format that plays everywhere.

It is a single native window written in Rust. No account, no telemetry, no network calls, no background service, and no audio ever leaves your computer unless you save and share it yourself.

> Copyright (c) 2026 OMB.live · MIT License · [github.com/OMBLive/ricochet](https://github.com/OMBLive/ricochet)

## What it does

- **Input selection** — lists real capture sources through PipeWire (ALSA fallback), with live preview, refresh, and graceful fallback if a device disappears.
- **Gain** — −24 dB to +24 dB with 0.1 dB steps, numeric entry, reset, and click-free live ramping.
- **Curated effects** — each with an Amount control and Bypass:
  - **Clean Voice** — high-pass, gentle compression, auto makeup and presence lift.
  - **Warm Tone** — low cut, low-shelf warmth and a softer top end.
  - **Bright Tone** — low cut with added presence and air.
  - **Slapback Echo** — short filtered echo with light feedback; the tail is flushed when you stop.
- **Noise reduction** — Off / Light / Strong basic hiss cleaner: high-pass, gentle high-shelf tuck and a downward expander that lowers noise between words. Usable in live preview and recorded into the take.
- **Peak normalization** — optional (on by default in the save panel) single-gain normalization to −1 dBFS, capped at +30 dB of boost so silence is never amplified. Preview playback follows the same gain.
- **Cut parts out** — drag across the Review waveform to select a range, then **Cut selection** to remove it or **Trim to selection** to keep only that part. The latest edit can be undone before leaving the take (one-level undo).
- **Safety limiter** — peak limiter at −1 dBFS, on by default. Turn it off for raw levels; Ricochet warns you before clipping on save.
- **Record / Pause / Resume / Stop** — pause discards paused audio and excludes it from the take. The input is locked while recording; gain, effect and limiter can change live.
- **Live waveform** — scrolling post-gain, post-effect waveform with peak meter, limiter gain reduction, clipping and interruption warnings.
- **Review & playback** — full-take overview waveform, click/drag to seek, Play/Pause, Start, separate playback volume, and playback through the system default output (with rate conversion when needed).
- **Crash-safe drafts** — audio is spooled continuously to a private draft folder. A crash, power loss or disconnected device does not lose the committed take; the next launch offers **Recover drafts**.
- **Formats & presets** — WAV, FLAC, MP3 and Ogg Opus, with a small set of sensible presets:

| Format | Preset | Output |
|---|---|---|
| WAV | Standard | Source rate, 16-bit PCM, TPDF dither |
| WAV | Studio | Source rate, 24-bit PCM, TPDF dither |
| FLAC | Standard | Source rate, 16-bit, compression level 5 |
| FLAC | Studio | Source rate, 24-bit, compression level 5 |
| MP3 | Voice | 44.1 kHz, mono, 64 kbps CBR |
| MP3 | Standard | 44.1 kHz, VBR V2 (~190 kbps stereo) |
| MP3 | High | 44.1 kHz, 320 kbps stereo / 192 kbps mono CBR |
| Ogg Opus | Voice | 48 kHz, mono, 32 kbps VBR |
| Ogg Opus | Standard | 48 kHz, 48 kbps mono / 96 kbps stereo VBR |
| Ogg Opus | High | 48 kHz, 64 kbps mono / 160 kbps stereo VBR |

- First-run default: **FLAC · Standard**. The last-used format and each format's last preset are remembered.
- Lengths, channels and rates are always shown before saving. Voice presets downmix to mono; other presets follow the source unless **Downmix to mono** is checked.
- Mono sources stay mono. A device with more than two channels uses channels 1–2 for stereo with a note, or averages all kept channels when downmixed.
- Writes go to a hidden `.part` file in the destination folder, are flushed, then renamed into place. Failures and cancellations never damage an existing file or the draft.
- Standard WAV is limited to 4 GiB; Ricochet tells you before saving and suggests FLAC or Opus. Drafts themselves have no 4 GiB limit.

## Download and run

Official builds target **Linux x86_64** (Wayland and X11). Other platforms are welcome as contributions; the code keeps platform-specific pieces isolated.

1. Download `ricochet-0.2.0-linux-x86_64.tar.gz` from the [Releases page](https://github.com/OMBLive/ricochet/releases).
2. Verify the checksum:
   ```sh
   sha256sum -c SHA256SUMS
   ```
3. Extract and run:
   ```sh
   tar xzf ricochet-0.2.0-linux-x86_64.tar.gz
   cd ricochet-0.2.0-linux-x86_64
   ./install-local.sh        # optional: installs into ~/.local
   ricochet
   ```

The release binary links dynamically against the system PipeWire, ALSA and LAME libraries (libopus is compiled in from its BSD-licensed source). The tarball bundles the unmodified `libFLAC`/`libogg` runtime libraries it was built against in `lib/`, because FLAC's SONAME differs between distributions; Ricochet finds them next to the binary and after `install-local.sh`. On Debian/Ubuntu install the system libraries with:

```sh
# Ubuntu 24.04 and newer:
sudo apt install libpipewire-0.3-0t64 libasound2t64 libmp3lame0
# Debian and pre-24.04 Ubuntu use the pre-t64 names:
# sudo apt install libpipewire-0.3-0 libasound2 libmp3lame0
```

Package names vary by distribution and release. PipeWire is used when available; ALSA is the fallback. No root privileges are needed to run Ricochet.

### Command line

```text
ricochet                 Launch the recorder
ricochet --list-devices  List inputs Ricochet can see, then exit
ricochet --self-test     Run the offline record → draft → export pipeline
ricochet --reset-settings  Back up settings and restore defaults
ricochet --version       Print version
ricochet --help          Show help
```

Environment overrides: `RICOCHET_STATE_DIR` (drafts and logs) and `RICOCHET_CONFIG_DIR` (preferences).

## How to use it

1. Pick your **input** at the top. Leave **Live preview** on to see input level and shape before recording, or turn it off if you prefer the microphone to stay idle until Record.
2. Adjust **Gain**, choose an **Effect** and its amount, or bypass it. Pick **Noise reduction** (start with Light; use Strong in noisy rooms). Leave the limiter on unless you specifically need raw levels.
3. Press **Record**. The waveform scrolls, the timer counts captured audio, and warnings appear if the signal clips (limiter off), pauses, or if audio delivery is interrupted.
4. **Pause** discards audio while paused; **Resume** continues the same take. **Stop** fades the ending, flushes an echo tail if present, and opens **Review**.
5. In Review, press **Play**, or click the waveform to seek. Playback uses the lossless draft and never modifies it. Adjust **Playback volume** separately from recording gain.
6. To **cut parts out**, drag across the waveform to select a range (the selection is highlighted and timed), then press **Cut selection** to remove it or **Trim to selection** to keep only it. **Undo last edit** restores the previous version of the take while you remain in Review. Cuts are hard joins without crossfades.
7. Scroll to **Save recording**, choose folder, filename, format, preset, optional **Downmix to mono** and **Normalize peak to −1 dBFS**, then press **Save recording**. Normalization shows its gain (or notes when the +30 dB cap is reached) and is reflected in Review playback. Use **Discard** to throw the take away.
8. After saving, the file path is shown with **Open folder** and **New recording**. Starting a new recording or closing Ricochet removes the temporary draft cache.

Closing, discarding or starting a new take while audio is unsaved always asks **Save / Discard / Cancel** (or **Replace** for an existing file). Nothing silently deletes a recording.

### Where things are stored

| What | Default location |
|---|---|
| Drafts and logs | `$XDG_STATE_HOME/ricochet` (`~/.local/state/ricochet`) |
| Preferences | `$XDG_CONFIG_HOME/ricochet/settings.json` (`~/.config/ricochet`) |
| Saved recordings | `$XDG_MUSIC_DIR/Ricochet`, or `~/Recordings/Ricochet` when no Music folder is configured |

Draft folders are owner-only (`0700`; files `0600`). Settings are written atomically; a corrupt settings file is backed up with a `.bak-<timestamp>` suffix and defaults are restored. Logs contain errors and device events, never audio. Ricochet makes no network requests and contains no analytics, accounts or update checker.

### Good to know

- **Edits are applied to the draft before saving.** Cut/Trim rewrites the draft spool (the original spool is kept for one-level undo until you leave Review). Peak normalization is a single gain computed from the take peak, applied at save and previewed in playback; it is not a compressor or loudness (LUFS) matcher.
- **Noise reduction** is a basic real-time cleaner, not a spectral denoiser and not a noise-profile tool. Light is for quiet rooms; Strong may soften very quiet speech as it pulls down the noise floor.
- **Playback output** follows the system default output. There is no output-device picker in v0.1. If playback is unavailable, the take can still be saved and played in any other player.
- **No speaker monitoring while recording** — input is visualized, not routed to your speakers, so Ricochet cannot create a feedback loop on its own. Input preview stops while you are in Review and Saved.
- **Interruptions** — if the capture ring overflows or the device stops delivering audio, Ricochet inserts silence where needed to preserve the timeline, marks the take, and shows how many interruptions occurred. A stream that stops for 1.5 s is finalized automatically and preserved.
- **Not in v0.2:** multitrack, crossfades/fades or fine waveform zoom, spectral denoise/noise-profile learning, loudness normalization, tags/ID3 metadata, plugins, output-device selection, live monitoring, cloud upload, mobile or official Windows/macOS binaries.
- **MP3 licensing note:** MP3 encoding uses the system LAME library, dynamically linked, under LGPL-3.0. Ricochet itself remains MIT-licensed. See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for third-party licence notices.

## Build from source

Requirements: Rust **1.95 or newer**, `pkg-config`, a C compiler, and development packages for ALSA, PipeWire, FLAC, LAME and Opus. On Debian/Ubuntu:

```sh
sudo apt install build-essential pkg-config libasound2-dev libpipewire-0.3-dev \
  libflac-dev libmp3lame-dev libopus-dev
cargo build --release
./target/release/ricochet
```

Run the checks:

```sh
cargo fmt -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets          # includes ffprobe/ffmpeg validation when installed
./target/release/ricochet --self-test
```

Architecture notes live in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md); the manual hardware checklist is in [docs/TESTING.md](docs/TESTING.md).

### Porting to other platforms

The core (`src/dsp.rs`, `src/engine.rs`, `src/spool.rs`, `src/export.rs`, `src/playback.rs`, `src/config.rs`) is UI- and OS-independent. Capture and playback go through CPAL; the capture host preference for PipeWire/ALSA is behind `cfg(target_os = "linux")`. The UI is `eframe`/`egui` and builds on the desktop targets eframe supports. Contributions for Windows, macOS, BSD, packaging and PulseAudio are welcome — see [CONTRIBUTING.md](CONTRIBUTING.md).

## Contributing

Ricochet needs contributors: codec and backend work, platform builds, packaging, accessibility, translations, documentation and careful testing. Start with [CONTRIBUTING.md](CONTRIBUTING.md), look for `good first issue` or `help wanted`, and open an issue before a large change.

- No CLA. By opening a pull request you agree your contribution is licensed under the project's MIT License (inbound = outbound).
- Public credits and bylines name **OMB.live** only. Contributors are not listed in the app or README; Git history and GitHub's own contributor graph are platform records.
- Please keep the app lightweight: no webview, telemetry, accounts or unnecessary dependencies.
- Be decent to each other; see [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).
- Security reports: see [SECURITY.md](SECURITY.md).

## Licence

Ricochet is free software under the [MIT License](LICENSE): **Copyright (c) 2026 OMB.live**.

Third-party libraries and system codecs remain under their own licences; their notices are collected in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). Those notices are legal compliance, not credits for authorship of Ricochet.

---

Built and released by [OMB.live](https://omb.live).
