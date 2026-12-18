//! Ricochet entry point and small diagnostic CLI.

use eframe::egui;
use ricochet::capture::list_sources;
use ricochet::config::{AppSettings, load_settings, save_settings, settings_path};
use ricochet::export::{ExportOptions, export_take_to_part};
use ricochet::model::{APP_ID, APP_NAME, COPYRIGHT, EffectKind, Format, ProcessingSettings};
use ricochet::spool::{SpoolWriter, new_session_id, scan_drafts};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

const HELP: &str = "\
Ricochet — a free, lightweight sound recorder from OMB.live

Usage:
  ricochet [OPTIONS]

Options:
  --list-devices     List input sources Ricochet can see, then exit
  --self-test        Run the offline record → draft → export pipeline on synthetic audio
  --reset-settings   Back up and reset saved preferences to defaults
  --version, -V      Print the version
  --help, -h         Show this help

Environment:
  RICOCHET_STATE_DIR   Override the draft/log directory (default: $XDG_STATE_HOME/ricochet)
  RICOCHET_CONFIG_DIR  Override the settings directory (default: $XDG_CONFIG_HOME/ricochet)

Ricochet is free software under the MIT License. Copyright (c) 2026 OMB.live.
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("{APP_NAME} {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    match args.first().map(String::as_str) {
        Some("--list-devices") => cmd_list_devices(),
        Some("--self-test") => cmd_self_test(),
        Some("--reset-settings") => cmd_reset_settings(),
        Some(other) => {
            eprintln!("Unknown option: {other}\n\n{HELP}");
            ExitCode::from(2)
        }
        None => run_gui(),
    }
}

fn cmd_list_devices() -> ExitCode {
    let list = list_sources();
    if list.sources.is_empty() {
        println!("No input sources found (backend: {}).", list.backend);
        if let Some(err) = list.error {
            println!("{err}");
        }
        return ExitCode::SUCCESS;
    }
    println!("Backend: {}", list.backend);
    for s in &list.sources {
        println!("{} {}", if s.is_default { "*" } else { " " }, s.name);
        println!("    id: {}", s.id);
    }
    ExitCode::SUCCESS
}

fn cmd_reset_settings() -> ExitCode {
    let path = settings_path();
    if !path.exists() {
        println!("No settings file exists at {}.", path.display());
        return ExitCode::SUCCESS;
    }
    let backup = path.with_extension(format!("json.reset-{}", ricochet::spool::now_unix()));
    match std::fs::rename(&path, &backup) {
        Ok(()) => {
            if let Err(e) = save_settings(&AppSettings::default()) {
                eprintln!(
                    "Old settings moved to {}, but defaults could not be written: {e}",
                    backup.display()
                );
                return ExitCode::FAILURE;
            }
            println!(
                "Settings reset. Previous file moved to {}.",
                backup.display()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Could not reset settings: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_self_test() -> ExitCode {
    match run_self_test() {
        Ok(lines) => {
            for l in lines {
                println!("{l}");
            }
            println!("Self-test passed.");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Self-test failed: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Offline pipeline check: write synthetic audio through the spool, recover
/// the draft, then export every format/preset and verify basic file markers.
fn run_self_test() -> Result<Vec<String>, String> {
    let root = std::env::temp_dir().join(format!(
        "ricochet-self-test-{}-{}",
        std::process::id(),
        ricochet::spool::now_unix()
    ));
    let sessions = root.join("sessions");
    let out_dir = root.join("out");
    std::fs::create_dir_all(&out_dir).map_err(|e| format!("create temp dir: {e}"))?;
    let mut lines = Vec::new();
    let result = (|| -> Result<(), String> {
        let rate = 48_000u32;
        let frames = rate as usize * 2; // two seconds of stereo 440 Hz + 660 Hz
        let mut writer = SpoolWriter::create(
            &sessions,
            &new_session_id(),
            rate,
            2,
            0.0,
            "CleanVoice",
            0.6,
            true,
        )
        .map_err(|e| format!("create spool: {e}"))?;
        let mut buf = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f32 / rate as f32;
            let l = (std::f32::consts::TAU * 440.0 * t).sin() * 0.25
                + (std::f32::consts::TAU * 660.0 * t).sin() * 0.08;
            let r = (std::f32::consts::TAU * 440.0 * t).sin() * 0.25
                - (std::f32::consts::TAU * 660.0 * t).sin() * 0.08;
            buf.push(l);
            buf.push(r);
        }
        writer
            .write_frames(&buf, frames)
            .map_err(|e| format!("write spool: {e}"))?;
        writer.finish().map_err(|e| format!("finish spool: {e}"))?;
        let (drafts, warnings) = scan_drafts(&sessions);
        if !warnings.is_empty() {
            lines.push(format!("scan warnings: {}", warnings.join("; ")));
        }
        let entry = drafts
            .first()
            .ok_or_else(|| "no draft recovered after writing".to_string())?;
        let take =
            ricochet::spool::load_take(entry, |_| {}).map_err(|e| format!("load take: {e}"))?;
        if take.frames as usize != frames {
            return Err(format!(
                "expected {frames} frames, recovered {}",
                take.frames
            ));
        }
        for format in Format::ALL {
            for &preset in format.presets() {
                let opts = ExportOptions {
                    format,
                    preset,
                    downmix: false,
                    normalize: true,
                };
                let part = out_dir.join(format!("{}-{preset:?}.part", format.label()));
                let outcome =
                    export_take_to_part(&take, &opts, &part, &mut |_| {}, &AtomicBool::new(false))
                        .map_err(|e| format!("{format:?}/{preset:?}: {e}"))?;
                let bytes = std::fs::read(&part).map_err(|e| format!("read output: {e}"))?;
                let valid = match format {
                    Format::Wav => {
                        bytes.starts_with(b"RIFF") && bytes.len() == outcome.bytes_written as usize
                    }
                    Format::Flac => bytes.starts_with(b"fLaC"),
                    Format::Mp3 => bytes.len() > 500,
                    Format::Opus => {
                        bytes.starts_with(b"OggS") && bytes.windows(8).any(|w| w == b"OpusHead")
                    }
                };
                if !valid {
                    return Err(format!("{format:?}/{preset:?}: output failed marker check"));
                }
                let final_path = out_dir.join(format!(
                    "selftest-{}.{}",
                    format.label(),
                    format.extension()
                ));
                std::fs::rename(&part, &final_path).map_err(|e| format!("rename output: {e}"))?;
                lines.push(format!(
                    "  {:<4} {:<8} {:>8} bytes  {} Hz {} ch  → {}",
                    format.label(),
                    preset.label(),
                    outcome.bytes_written,
                    outcome.sample_rate,
                    outcome.channels,
                    final_path.display()
                ));
            }
        }
        let _ = EffectKind::None;
        let _ = ProcessingSettings::default();
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&root);
    result.map(|()| lines)
}

fn make_icon() -> Arc<egui::IconData> {
    let size = 64usize;
    let mut rgba = vec![0u8; size * size * 4];
    let put = |rgba: &mut Vec<u8>, x: usize, y: usize, c: [u8; 4]| {
        if x < size && y < size {
            let i = (y * size + x) * 4;
            rgba[i..i + 4].copy_from_slice(&c);
        }
    };
    let bg = [18u8, 25, 34, 255];
    let cyan = [86u8, 204, 242, 255];
    let red = [242u8, 85, 92, 255];
    // Rounded square background with an original waveform-and-record-dot mark.
    for y in 0..size {
        for x in 0..size {
            let px = (x as f32 + 0.5 - 32.0).abs();
            let py = (y as f32 + 0.5 - 32.0).abs();
            let half = 27.0_f32;
            let r = 8.0_f32;
            let inside = if px <= half - r || py <= half - r {
                px <= half && py <= half
            } else {
                let dx = px - (half - r);
                let dy = py - (half - r);
                dx * dx + dy * dy <= r * r && px <= half && py <= half
            };
            if inside {
                put(&mut rgba, x, y, bg);
            }
        }
    }
    // Waveform bars of varying height.
    let bars = [
        (10usize, 10i32),
        (16, 18),
        (22, 26),
        (28, 14),
        (34, 22),
        (40, 12),
        (46, 16),
        (52, 8),
    ];
    for (bx, half) in bars {
        for y in (32 - half)..=(32 + half) {
            for x in bx..(bx + 2) {
                put(&mut rgba, x, y as usize, cyan);
            }
        }
    }
    // Record dot in the corner.
    for y in 44..=54 {
        for x in 44..=54 {
            let dx = x as i32 - 49;
            let dy = y as i32 - 49;
            if dx * dx + dy * dy <= 25 {
                put(&mut rgba, x, y, red);
            }
        }
    }
    Arc::new(egui::IconData {
        rgba,
        width: size as u32,
        height: size as u32,
    })
}

fn run_gui() -> ExitCode {
    let _ = load_settings();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(APP_NAME)
            .with_app_id(APP_ID)
            .with_inner_size([1060.0, 940.0])
            .with_min_inner_size([880.0, 700.0])
            .with_icon(make_icon()),
        centered: true,
        ..Default::default()
    };
    match eframe::run_native(
        APP_NAME,
        options,
        Box::new(|cc| Ok(Box::new(ricochet::app::RicochetApp::new(cc)))),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{APP_NAME} could not open its window: {e}\n{COPYRIGHT}");
            ExitCode::FAILURE
        }
    }
}
