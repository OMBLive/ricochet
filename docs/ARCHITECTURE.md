# Architecture

Ricochet is a single Rust crate with a UI-independent library and a thin desktop binary.

```text
src/
  main.rs        entry point, CLI helpers (--list-devices, --self-test, --reset-settings)
  lib.rs         module exports and local file logging
  app.rs         application state machine, lifecycle, save/recovery/close logic
  ui.rs          egui layout, custom waveform painter and dialogs (included into app.rs)
  model.rs       formats, presets, effects, processing settings and shared formatting
  capture.rs     CPAL input enumeration and raw stream callbacks (PipeWire first, ALSA fallback)
  dsp.rs         biquads, effects, click-free ramps, safety limiter and Processor
  engine.rs      audio worker thread: capture ring consumer, preview/record pipeline, spool writer
  spool.rs       crash-safe draft storage, atomic manifest commits, recovery scanner, peak loader
  resample.rs    windowed-sinc streaming resampler used for export
  export.rs      export pipeline, WAV writer, FLAC/LAME FFI encoders, Ogg Opus muxer
  playback.rs    playback worker, output callback, random-access resampled playback
  config.rs      settings persistence, XDG paths, filename sanitisation and path rules
```

## Audio path

```text
PipeWire/ALSA device
  → CPAL raw callback (all common sample formats → stereo f32 frames, no allocation/locks/IO)
  → lock-free ArrayQueue<[f32; 2]>  (~2.7 s at 192 kHz, drops counted per whole frame)
  → engine thread
      preview: Processor → 50 peaks/s into telemetry scope ring
      record:  gain ramp → effect (dry crossfade on type change) → noise reduction
               → limiter
               → 5 ms fade-in → 10 ms hold-back buffer → spool (f32 LE PCM) + waveform peaks
  → save:    spool → optional downmix → optional sinc resample → encoder → .part → fsync → rename
```

### Threading and ownership

- **UI thread** owns capture/output streams and `cpal::Stream` objects, sends commands, reads a small telemetry snapshot and polls events. It never touches audio in real time.
- **Audio engine thread** is the only consumer of the capture ring. It owns the preview processor, the active take, the spool writer and the `Processor`. Commands arrive on a channel; capture frames arrive through the ring. If no work is pending it sleeps up to 3 ms or wakes on a command.
- **Capture callback** only converts samples into stereo frames and pushes them. Ring overflow is counted per frame; the engine inserts an equal amount of digital silence into the timeline and marks the take as interrupted. Frames are atomic, so stereo never desynchronises.
- **Playback thread** owns the output stream. The output callback pops stereo frames from a ring at the device rate, applies an atomic volume and a short fade envelope, and writes the device's native sample format. The worker renders blocks of output on demand with random-access file reads and windowed-sinc resampling, so seeking never decodes from the beginning.
- **Export thread** is spawned per save. It reads the immutable finished draft, streams blocks through mapping/resampling/encoder, and reports progress. The UI can cancel; the draft is untouched until the final rename succeeds.

### Draft lifecycle

A draft lives in `<state>/sessions/<id>/` with `take.pcm` (raw f32 LE) and `manifest.json` (version, rate, channels, committed frames, complete, saved_to, interrupted, settings). The writer commits at most once per second: flush PCM → `sync_data` → atomically replace manifest. Recovery therefore trusts only the committed prefix (at most about one second is lost on a crash). A saved draft is marked `saved_to` and becomes a disposable playback cache, cleaned up on the next start; an unsaved draft is never auto-deleted. Unreadable manifests are moved to `<state>/quarantine/`.

At Stop the engine drains what is already queued, fades the 10 ms hold-back buffer so the true ending is click-free, and (for an active Slapback Echo) feeds zeros until the echo tail has decayed below −80 dBFS (at most one second). Pause does the same fade, commits, discards paused input and resets DSP state for Resume. A 1.5 s no-frame watchdog finalizes stalled takes.

### Export details

- `plan_export` resolves target channels/rate, rejects zero-frame takes, invalid presets and WAV files above the standard 4 GiB RIFF limit.
- PCM conversion uses deterministic TPDF dither at 1 LSB peak-to-peak for 16/24-bit WAV and FLAC. FLAC uses libFLAC's file stream encoder at compression level 5. WAV is written directly with a placeholder header patched at finish.
- MP3 uses system `libmp3lame` dynamically (mono/stereo, CBR or VBR V2, no automatic ID3 tags). Ogg Opus uses `libopus` 20 ms frames with OpusHead/OpusTags pages and exact final granule position for trimming; files are `.opus`.
- All encoders write to a caller-supplied `.part`; on error or cancellation it is removed. The UI creates the destination directory, confirms overwrite, renames on success, fsyncs the directory and only then marks the draft saved.

### Playback details

Playback reads the post-effect draft in stereo: mono sources are dual-mono; mono output devices receive an equal blend. The output stream uses the system default output device (PipeWire first, then ALSA), the device default rate and a supported format. A dedicated windowed-sinc renderer provides random access at arbitrary rates; ring underruns go silent and recover on the next block. Natural end stops the stream, rewinds and stays loaded. Output errors stop playback at the current position, surface a message, and never affect the draft or saving.

### Noise reduction, normalization and editing

- **Noise reduction** (`dsp::NoiseSuppressor`) sits between the effect and limiter: an 80 Hz high-pass, a gentle high-shelf tuck at 7 kHz and a peak-envelope downward expander. Light uses a −44 dBFS threshold, 2:1 expansion and −14 dB floor with −2 dB shelf; Strong uses −36 dBFS, 3.5:1 and −32 dB floor with −4 dB shelf. Gain opens in ~1.5 ms and closes in ~120 ms. It is deliberately a basic real-time cleaner, not spectral subtraction.
- **Peak normalization** is a linear gain computed from `take.peak_abs` to place the peak at −1 dBFS (`normalization_gain`, capped at +30 dB of boost). Export applies it after reading the spool and before mapping/resampling; playback applies the same gain in the output callback so Review preview matches the saved file.
- **Cut/Trim** is a draft-level destructive edit with one-level undo: `rewrite_spool_ranges` streams only the kept frame ranges into a temporary spool, hard-links the previous `take.pcm` to `take.undo.pcm`, atomically replaces the spool, rewrites the manifest, and the app reloads peaks, metadata and playback. Cuts are hard joins (no crossfade). `undo_spool_edit` restores the undo copy and previous frame count; after leaving Review or relaunching, the edit is simply the take.

### Design invariants

- No silent data loss: unsaved audio is either in Review or marked for recovery; destructive choices always confirm.
- Audio callback and per-frame DSP code do not allocate, lock, log or perform I/O.
- Duration is always derived from captured frames, never wall-clock time.
- All device/sample-format differences are normalised at the boundary; core DSP works on interleaved f32.
- No telemetry, accounts, network code or background service.
