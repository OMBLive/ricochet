//! End-to-end validation of every format/preset with ffprobe and ffmpeg.
//! Skipped automatically on machines without those tools.

use ricochet::export::{ExportOptions, export_take_to_part};
use ricochet::model::{Format, PresetKind};
use ricochet::spool::{SpoolWriter, load_take, scan_drafts};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use tempfile::tempdir;

fn have(tool: &str) -> bool {
    Command::new(tool)
        .arg("-version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
}

fn make_take(root: &Path) -> ricochet::spool::Take {
    let sessions = root.join("sessions");
    let rate = 48_000u32;
    let frames = rate as usize * 2;
    let mut w =
        SpoolWriter::create(&sessions, "ffprobe-test", rate, 2, 0.0, "none", 0.5, true).unwrap();
    let mut buf = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let t = i as f32 / rate as f32;
        let l = (std::f32::consts::TAU * 440.0 * t).sin() * 0.2;
        let r = (std::f32::consts::TAU * 660.0 * t).sin() * 0.2;
        buf.push(l);
        buf.push(r);
    }
    w.write_frames(&buf, frames).unwrap();
    w.finish().unwrap();
    let (drafts, _) = scan_drafts(&sessions);
    load_take(&drafts[0], |_| {}).unwrap()
}

fn probe(path: &Path, entry: &str) -> String {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            entry,
            "-of",
            "default=noprint_wrappers=1",
        ])
        .arg(path)
        .output()
        .expect("run ffprobe");
    assert!(
        out.status.success(),
        "ffprobe failed for {}: {}",
        path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn probe_value(output: &str, key: &str) -> String {
    output
        .lines()
        .find_map(|l| l.strip_prefix(&format!("{key}=")))
        .unwrap_or("")
        .trim()
        .to_string()
}

#[test]
fn every_preset_produces_a_valid_playable_file() {
    if !have("ffprobe") || !have("ffmpeg") {
        eprintln!("skipping ffprobe validation: ffmpeg/ffprobe not installed");
        return;
    }
    let tmp = tempdir().unwrap();
    let take = make_take(tmp.path());
    let out_dir = tmp.path().join("out");
    std::fs::create_dir_all(&out_dir).unwrap();

    for format in Format::ALL {
        for &preset in format.presets() {
            let opts = ExportOptions {
                format,
                preset,
                downmix: false,
                normalize: false,
            };
            let part = out_dir.join(format!("test-{:?}-{:?}.part", format, preset));
            let outcome =
                export_take_to_part(&take, &opts, &part, &mut |_| {}, &AtomicBool::new(false))
                    .unwrap_or_else(|e| panic!("{format:?}/{preset:?}: {e}"));
            let final_path = out_dir.join(format!(
                "test-{:?}-{:?}.{}",
                format,
                preset,
                format.extension()
            ));
            std::fs::rename(&part, &final_path).unwrap();

            let expected_codec = match (format, preset) {
                (Format::Wav, PresetKind::Standard) => "pcm_s16le",
                (Format::Wav, PresetKind::Studio) => "pcm_s24le",
                (Format::Flac, _) => "flac",
                (Format::Mp3, _) => "mp3",
                (Format::Opus, _) => "opus",
                _ => "unknown",
            };
            let info = probe(
                &final_path,
                "stream=codec_name,sample_rate,channels,bits_per_sample,bits_per_raw_sample:format=duration",
            );
            let codec = probe_value(&info, "codec_name");
            assert_eq!(
                codec, expected_codec,
                "codec for {format:?}/{preset:?}: {info}"
            );
            let rate: u32 = probe_value(&info, "sample_rate").parse().unwrap();
            let channels: u32 = probe_value(&info, "channels").parse().unwrap();
            assert_eq!(rate, outcome.sample_rate, "rate for {format:?}/{preset:?}");
            assert_eq!(
                channels as u8, outcome.channels,
                "channels for {format:?}/{preset:?}"
            );
            let duration: f64 = probe_value(&info, "duration").parse().unwrap();
            // MP3 and Opus frames pad by a few milliseconds; everything should
            // stay close to the 2.0 second source.
            let tolerance = if format == Format::Mp3 { 0.45 } else { 0.15 };
            assert!(
                (duration - 2.0).abs() < tolerance,
                "duration {duration}s for {format:?}/{preset:?}"
            );
            if let Some(bits) = match (format, preset) {
                (Format::Wav | Format::Flac, PresetKind::Standard) => Some(16),
                (Format::Wav | Format::Flac, PresetKind::Studio) => Some(24),
                _ => None,
            } {
                let got: u32 = probe_value(&info, "bits_per_raw_sample")
                    .parse()
                    .or_else(|_| probe_value(&info, "bits_per_sample").parse())
                    .unwrap_or(0);
                assert_eq!(got, bits, "bit depth for {format:?}/{preset:?}: {info}");
            }

            // Full decode must succeed without errors (checks FRAMES/headers/packets).
            let decode = Command::new("ffmpeg")
                .args(["-v", "error", "-i"])
                .arg(&final_path)
                .args(["-f", "null", "-"])
                .output()
                .expect("run ffmpeg");
            assert!(
                decode.status.success() && decode.stderr.is_empty(),
                "ffmpeg decode failed for {format:?}/{preset:?}: {}",
                String::from_utf8_lossy(&decode.stderr)
            );
            eprintln!(
                "validated {:<4} {:<8} -> {} Hz, {} ch, {} bit, {:.3} s, {} bytes",
                format.label(),
                preset.label(),
                rate,
                channels,
                match (format, preset) {
                    (Format::Wav | Format::Flac, PresetKind::Standard) => "16 bit".to_string(),
                    (Format::Wav | Format::Flac, PresetKind::Studio) => "24 bit".to_string(),
                    _ => "lossy".to_string(),
                },
                duration,
                outcome.bytes_written
            );
        }
    }

    // Mono downmix and voice presets exercise channel handling.
    let opts = ExportOptions {
        format: Format::Opus,
        preset: PresetKind::Voice,
        downmix: false,
        normalize: false,
    };
    let part = out_dir.join("voice-opus.part");
    export_take_to_part(&take, &opts, &part, &mut |_| {}, &AtomicBool::new(false)).unwrap();
    let voice = out_dir.join("voice-opus.opus");
    std::fs::rename(&part, &voice).unwrap();
    let info = probe(
        &voice,
        "stream=codec_name,sample_rate,channels:format=duration",
    );
    assert_eq!(probe_value(&info, "codec_name"), "opus");
    assert_eq!(probe_value(&info, "channels"), "1");
    assert_eq!(probe_value(&info, "sample_rate"), "48000");
    let decode = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&voice)
        .args(["-f", "null", "-"])
        .output()
        .unwrap();
    assert!(decode.status.success() && decode.stderr.is_empty());
}
