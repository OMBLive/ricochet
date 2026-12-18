# Testing Ricochet

Run the automated checks first:

```sh
cargo fmt -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
./target/release/ricochet --self-test
```

`cargo test` includes unit tests for sample conversion, DSP/effects, limiter ceiling, resampling, spool commits/recovery/truncation/quarantine, engine start/pause/resume/stop/overflow/watchdog, export cancellation/limits, playback rendering/lifecycle and (when `ffmpeg`/`ffprobe` are installed) a full decode-validation of every format and preset. The one test that opens a real output device is opt-in for headless CI; run it on a desktop with:

```sh
RICOCHET_RUN_AUDIO_TESTS=1 cargo test --lib playback::tests::real_playback -- --nocapture
```

## Manual hardware checklist

Use the release build on a real desktop session. At least one PipeWire test source and, if available, an ALSA-only environment.

### Recording and controls

- [ ] Launch: default source is selected, preview waveform and peak meter respond to sound; turning Live preview off stops capture; Record still works with preview off.
- [ ] Switch input while idle: preview restarts; gain, effect and limiter still apply.
- [ ] Move gain while speaking: meter changes, slider resets to 0 dB, no clicks at start/stop.
- [ ] Each effect at several amounts plus Bypass: clearly audible in playback; changing effect during recording does not click and is reflected in the saved take.
- [ ] Limiter on: loud signal never exceeds −1 dBFS in output. Limiter off: loud signal shows clipping warning and save panel warns before save.
- [ ] Noise reduction Light and Strong: preview and recorded waveform show less hiss between words; speech stays intelligible; switching Off/Light/Strong live does not click; Strong softens very quiet speech noticeably.
- [ ] Pause: waveform dims, timer stops, audio spoken while paused is absent from the take, Resume continues without clicks.
- [ ] Stop with Slapback Echo: echo tail decays naturally; Stop without effect ends after the short fade.
- [ ] Very short take (< 0.1 s): saves normally or discard works; zero-frame Stop shows nothing recorded and leaves no draft.

### Playback and save

- [ ] Review: Play/Pause, Start, click and drag seek on the waveform; time readout and playhead agree; playback at end rewinds.
- [ ] Volume control changes loudness only; saved file is unaffected.
- [ ] Normalize to −1 dBFS: gain readout matches recorded peak; preview playback is louder/quieter by the same amount; saved WAV/FLAC/MP3/Opus peaks land at −1 dBFS (within codec tolerance); unchecking it restores the recorded level. A near-silent take shows the +30 dB cap note and is not blown up further.
- [ ] Edit: drag-select part of the waveform shows the amber range and timing; Cut selection removes exactly that range, timer and waveform update, playback seeks from the join; Trim to selection keeps only the range; Clear removes the selection; Undo last edit restores the previous take and waveform. After leaving Review the undo is no longer offered and the edited take is what saves.
- [ ] Edit edge cases: a click without dragging only seeks; a drag covering the whole waveform disables Cut/Trim; cutting nearly everything still leaves a valid playable take; saving after an edit includes the edit.
- [ ] Save each format and preset (WAV Standard/Studio, FLAC Standard/Studio, MP3 Voice/Standard/High, Opus Voice/Standard/High); each opens in `ffplay`/VLC and matches duration within a fraction of a second.
- [ ] Mono source stays mono; stereo source saves stereo unless Downmix to mono is checked; Voice presets force mono.
- [ ] Filename with spaces, Unicode, leading/trailing spaces, missing extension and a typed wrong extension all produce the expected sanitised name and extension.
- [ ] Existing destination prompts Replace; Cancel returns to the save panel; Replace overwrites atomically after successful export.
- [ ] Cancel export mid-way: progress stops, no `.part` or final file remains, draft is still in Review and playable.
- [ ] Destination on a read-only folder shows an actionable error and keeps the draft.
- [ ] After save: Open folder launches the file manager at the file's folder; playback stays available; New recording removes the draft cache and restarts preview.
- [ ] Close via window X in Review: Save/Discard/Cancel prompt. Cancel stays; Save then closes; Discard then closes.
- [ ] Close while saving: Cancel export & close cancels the export, keeps the draft on disk and closes; Keep saving continues.

### Device and failure handling

- [ ] Unplug the active input while idle: error banner appears, another default source is selected and preview resumes (or a clear empty state is shown).
- [ ] Unplug the active input while recording: take is finalized and opened in Review with a warning; Listen/Play works; Save works.
- [ ] Device stops delivering audio (e.g. suspend the machine or freeze the source for > 1.5 s): take finalizes automatically with an interruption note.
- [ ] Suspend/resume during a long take: recording continues or is finalized with a warning; no corrupt file.
- [ ] `kill -9` Ricochet during recording, relaunch: Recover drafts lists the take; Recover loads waveform; Discard deletes it; Not now keeps it for next launch.
- [ ] Fill a small tmpfs used as `RICOCHET_STATE_DIR`: recording stops gracefully with the committed prefix recoverable, not a silent loss.
- [ ] State directory made unwritable: Record shows a clear error naming the folder; preview still works.
- [ ] Read-only or corrupt `settings.json`: corrupt file is backed up, defaults load, notice appears.
- [ ] Run two instances: both can record/play; drafts do not collide.

### Desktop and accessibility

- [ ] Wayland session: window opens, app id grouping/icon works under a compositor that maps it; X11 session: window opens with normal decorations.
- [ ] Light and Dark themes: text, placeholder text, disabled controls, warnings, waveform and playhead remain legible.
- [ ] Minimum window size (880×700): content scrolls; no control is unreachable; Save button reachable.
- [ ] HiDPI scale 150–200 %: no clipped labels or misplaced waveform elements.
- [ ] Keyboard-only pass: Tab reaches every control, Space/Enter operate buttons, sliders adjust with arrows, Esc closes dialogs (except prompts needing a decision), focus is visible.
- [ ] About, footer links, and error dialogs show only OMB.live as project credit; third-party notices are present in the source/distribution.
- [ ] Minimise window during recording: recording continues; CPU use drops while hidden.
- [ ] Long soak: 30+ minute take at 48 kHz stereo; memory stays bounded, save progress completes, output decodes.

Report the operating system, desktop session, audio backend/device and result for each item in a pull request that touches audio or lifecycle code.
