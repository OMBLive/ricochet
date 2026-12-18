//! Ricochet — a free, lightweight sound recorder from OMB.live.
//!
//! The crate is split into a UI-independent core (audio capture, DSP, draft
//! storage, export and playback) and a thin native desktop application.

pub mod app;
pub mod capture;
pub mod config;
pub mod dsp;
pub mod engine;
pub mod export;
pub mod model;
pub mod playback;
pub mod resample;
pub mod spool;

use std::fs::OpenOptions;
use std::io::Write;
use std::sync::{Mutex, OnceLock};

/// Append a line to the local diagnostic log. Logs never contain audio.
/// If the log cannot be opened (for example on a read-only home directory),
/// the message is written to stderr instead; logging never panics.
pub fn log_line(message: &str) {
    static LOG: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();
    let file = LOG.get_or_init(|| {
        let dir = spool::default_state_dir().join("logs");
        std::fs::create_dir_all(&dir).ok()?;
        let path = dir.join("ricochet.log");
        if std::fs::metadata(&path)
            .map(|m| m.len() > 1_000_000)
            .unwrap_or(false)
        {
            let old = dir.join("ricochet.log.1");
            let _ = std::fs::remove_file(&old);
            let _ = std::fs::rename(&path, &old);
        }
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok()
            .map(Mutex::new)
    });
    let line = format!("[{}] {message}\n", spool::now_unix());
    match file {
        Some(m) => {
            if let Ok(mut f) = m.lock() {
                let _ = f.write_all(line.as_bytes());
            }
        }
        None => eprint!("{line}"),
    }
}
