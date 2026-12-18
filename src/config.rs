//! User settings, XDG paths and safe filename handling.

use crate::model::{EffectKind, Format, MAX_GAIN_DB, MIN_GAIN_DB, NoiseReduction, PresetKind};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const SETTINGS_VERSION: u32 = 1;

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemePref {
    #[default]
    Dark,
    Light,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PresetMemory {
    pub wav: PresetKind,
    pub flac: PresetKind,
    pub mp3: PresetKind,
    pub opus: PresetKind,
}

impl Default for PresetMemory {
    fn default() -> Self {
        Self {
            wav: PresetKind::Standard,
            flac: PresetKind::Standard,
            mp3: PresetKind::Standard,
            opus: PresetKind::Standard,
        }
    }
}

impl PresetMemory {
    pub fn get(&self, format: Format) -> PresetKind {
        match format {
            Format::Wav => self.wav,
            Format::Flac => self.flac,
            Format::Mp3 => self.mp3,
            Format::Opus => self.opus,
        }
    }

    pub fn set(&mut self, format: Format, preset: PresetKind) {
        match format {
            Format::Wav => self.wav = preset,
            Format::Flac => self.flac = preset,
            Format::Mp3 => self.mp3 = preset,
            Format::Opus => self.opus = preset,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppSettings {
    pub version: u32,
    pub format: Format,
    pub presets: PresetMemory,
    pub downmix: bool,
    pub gain_db: f32,
    pub effect: EffectKind,
    pub effect_amount: f32,
    pub bypass_effect: bool,
    pub noise_reduction: NoiseReduction,
    #[serde(default = "default_true")]
    pub normalize: bool,
    pub limiter: bool,
    pub preview_enabled: bool,
    /// Playback volume as a fraction of full scale, 0..=1.
    pub playback_volume: f32,
    pub last_source_id: Option<String>,
    pub save_folder: Option<String>,
    pub theme: ThemePref,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            format: Format::Flac,
            presets: PresetMemory::default(),
            downmix: false,
            gain_db: 0.0,
            effect: EffectKind::None,
            effect_amount: 0.5,
            bypass_effect: false,
            noise_reduction: NoiseReduction::Off,
            normalize: true,
            limiter: true,
            preview_enabled: true,
            playback_volume: 0.8,
            last_source_id: None,
            save_folder: None,
            theme: ThemePref::Dark,
        }
    }
}

impl AppSettings {
    /// Repair values that are out of range or inconsistent after loading.
    pub fn sanitized(mut self) -> Self {
        self.version = SETTINGS_VERSION;
        if !self.gain_db.is_finite() {
            self.gain_db = 0.0;
        }
        self.gain_db = self.gain_db.clamp(MIN_GAIN_DB, MAX_GAIN_DB);
        if !self.effect_amount.is_finite() {
            self.effect_amount = 0.5;
        }
        self.effect_amount = self.effect_amount.clamp(0.0, 1.0);
        if !self.playback_volume.is_finite() {
            self.playback_volume = 0.8;
        }
        self.playback_volume = self.playback_volume.clamp(0.0, 1.0);
        if !self
            .format
            .presets()
            .contains(&self.presets.get(self.format))
        {
            let fallback = self.format.default_preset();
            self.presets.set(self.format, fallback);
        }
        self
    }

    pub fn preset(&self) -> PresetKind {
        let p = self.presets.get(self.format);
        if self.format.presets().contains(&p) {
            p
        } else {
            self.format.default_preset()
        }
    }

    pub fn set_preset(&mut self, preset: PresetKind) {
        if self.format.presets().contains(&preset) {
            self.presets.set(self.format, preset);
        }
    }

    pub fn set_format(&mut self, format: Format) {
        self.format = format;
        if !format.presets().contains(&self.presets.get(format)) {
            self.presets.set(format, format.default_preset());
        }
    }
}

pub fn default_config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("RICOCHET_CONFIG_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME") {
        if !dir.is_empty() {
            return PathBuf::from(dir).join("ricochet");
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join(".config/ricochet");
        }
    }
    std::env::temp_dir().join("ricochet-config")
}

pub fn settings_path() -> PathBuf {
    default_config_dir().join("settings.json")
}

#[derive(Debug)]
pub struct LoadedSettings {
    pub settings: AppSettings,
    pub warning: Option<String>,
}

/// Load settings. A missing file yields defaults silently; a corrupt file is
/// backed up and defaults are returned with a warning.
pub fn load_settings() -> LoadedSettings {
    load_settings_from(&settings_path())
}

pub fn load_settings_from(path: &Path) -> LoadedSettings {
    match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<AppSettings>(&bytes) {
            Ok(s) => LoadedSettings {
                settings: s.sanitized(),
                warning: None,
            },
            Err(e) => {
                let backup = backup_path(path);
                let backup_note = match fs::rename(path, &backup) {
                    Ok(()) => format!(" Previous settings saved as {}.", backup.display()),
                    Err(_) => String::new(),
                };
                LoadedSettings {
                    settings: AppSettings::default(),
                    warning: Some(format!(
                        "Settings could not be read ({e}). Defaults restored.{backup_note}"
                    )),
                }
            }
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => LoadedSettings {
            settings: AppSettings::default(),
            warning: None,
        },
        Err(e) => LoadedSettings {
            settings: AppSettings::default(),
            warning: Some(format!(
                "Settings could not be opened ({e}). Using defaults."
            )),
        },
    }
}

fn backup_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "settings.json".into());
    path.with_file_name(format!("{name}.bak-{}", crate::spool::now_unix()))
}

/// Atomically persist settings. Creates the config directory if needed.
pub fn save_settings(settings: &AppSettings) -> io::Result<()> {
    save_settings_to(&settings_path(), settings)
}

pub fn save_settings_to(path: &Path, settings: &AppSettings) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let json = serde_json::to_vec_pretty(settings)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    fs::write(&tmp, &json)?;
    match fs::rename(&tmp, &path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Default folder for saved recordings: `$XDG_MUSIC_DIR/Ricochet`.
pub fn default_save_folder() -> PathBuf {
    if let Some(user_dirs) = directories::UserDirs::new() {
        if let Some(music) = user_dirs.audio_dir() {
            return music.join("Ricochet");
        }
        return user_dirs.home_dir().join("Recordings").join("Ricochet");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join("Music").join("Ricochet");
    }
    PathBuf::from("Ricochet")
}

/// Expand a leading `~` and resolve an empty value to the default folder.
pub fn resolve_save_folder(input: &str) -> PathBuf {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return default_save_folder();
    }
    if trimmed == "~" {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home);
        }
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(trimmed)
}

/// Format the current local time for suggested filenames.
pub fn timestamp_for_filename() -> String {
    chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string()
}

pub fn suggested_filename(ext: &str) -> String {
    format!("ricochet-{}.{ext}", timestamp_for_filename())
}

const KNOWN_EXTS: [&str; 6] = ["wav", "wave", "flac", "mp3", "opus", "ogg"];

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Turn arbitrary user input into a safe filename with exactly the chosen
/// extension. Invalid characters are replaced, hidden/dot-only names are
/// avoided, Windows reserved device names are prefixed, and byte length is
/// bounded so the result is portable and never exceeds NAME_MAX.
pub fn sanitize_filename(input: &str, ext: &str) -> String {
    let ext = ext.trim_start_matches('.').to_ascii_lowercase();
    let mut stem = input.trim().to_string();

    // Strip any recognised audio extension the user may have typed.
    if let Some(dot) = stem.rfind('.') {
        let maybe_ext = stem[dot + 1..].to_ascii_lowercase();
        if KNOWN_EXTS.contains(&maybe_ext.as_str()) {
            stem.truncate(dot);
        }
    }

    // Replace path separators, control characters and Windows-invalid characters.
    let mut cleaned = String::with_capacity(stem.len());
    for ch in stem.chars() {
        let invalid =
            ch.is_control() || matches!(ch, '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*');
        cleaned.push(if invalid { '_' } else { ch });
    }
    let cleaned = cleaned.trim().trim_matches('.').trim();
    let mut stem = if cleaned.is_empty() {
        format!("ricochet-{}", timestamp_for_filename())
    } else {
        cleaned.to_string()
    };

    // Windows device names are reserved regardless of extension.
    let upper = stem.to_ascii_uppercase();
    let reserved = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (upper.len() == 4
            && (upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.as_bytes()[3].is_ascii_digit());
    if reserved {
        stem = format!("_{stem}");
    }
    if stem.is_empty() {
        stem = format!("ricochet-{}", timestamp_for_filename());
    }
    let stem = truncate_utf8(&stem, 180).trim_end_matches([' ', '.']);
    let stem = if stem.is_empty() {
        "ricochet-recording"
    } else {
        stem
    };
    format!("{stem}.{ext}")
}

/// If `folder/name` already exists, return `name-2.ext`, `name-3.ext`, ...
pub fn unique_path(folder: &Path, filename: &str) -> PathBuf {
    let candidate = folder.join(filename);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, ext) = split_ext(filename);
    for i in 2..100_000u32 {
        let candidate = folder.join(format!("{stem}-{i}.{ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    folder.join(format!("{stem}-{}.{ext}", crate::spool::now_unix()))
}

fn split_ext(filename: &str) -> (&str, &str) {
    match filename.rfind('.') {
        Some(i) if i > 0 => (&filename[..i], &filename[i + 1..]),
        _ => (filename, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn settings_roundtrip_and_sanitize() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("settings.json");
        let mut s = AppSettings::default();
        s.set_format(Format::Mp3);
        s.set_preset(PresetKind::Voice);
        s.gain_db = 4.5;
        s.effect = EffectKind::CleanVoice;
        s.save_folder = Some("/tmp/ricochet-test".into());
        save_settings_to(&path, &s).unwrap();
        let loaded = load_settings_from(&path);
        assert!(loaded.warning.is_none());
        assert_eq!(loaded.settings, s);
        let mut bad = loaded.settings;
        bad.gain_db = 1000.0;
        bad.playback_volume = -4.0;
        bad.format = Format::Wav;
        bad.presets.wav = PresetKind::High;
        let fixed = bad.sanitized();
        assert_eq!(fixed.gain_db, MAX_GAIN_DB);
        assert_eq!(fixed.playback_volume, 0.0);
        assert_eq!(fixed.preset(), PresetKind::Standard);
    }

    #[test]
    fn corrupt_settings_are_backed_up() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("settings.json");
        fs::write(&path, b"not json at all").unwrap();
        let loaded = load_settings_from(&path);
        assert!(loaded.warning.is_some());
        assert_eq!(loaded.settings, AppSettings::default());
        assert!(!path.exists());
        let backups: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("settings.json.bak-")
            })
            .collect();
        assert_eq!(backups.len(), 1);
    }

    #[test]
    fn first_format_defaults() {
        let mut s = AppSettings::default();
        assert_eq!(s.format, Format::Flac);
        assert_eq!(s.preset(), PresetKind::Standard);
        s.set_format(Format::Mp3);
        assert_eq!(s.preset(), PresetKind::Standard);
        s.set_preset(PresetKind::Voice);
        s.set_format(Format::Flac);
        s.set_format(Format::Mp3);
        assert_eq!(s.preset(), PresetKind::Voice, "per-format preset memory");
    }

    #[test]
    fn filename_sanitising() {
        assert_eq!(sanitize_filename("memo", "flac"), "memo.flac");
        assert_eq!(sanitize_filename("memo.mp3", "flac"), "memo.flac");
        assert_eq!(
            sanitize_filename("  my/evil:name?.wav  ", "opus"),
            "my_evil_name_.opus"
        );
        assert_eq!(sanitize_filename("..", "wav"), sanitize_filename("", "wav"));
        assert_eq!(sanitize_filename("song.ogg", "ogg"), "song.ogg");
        assert_eq!(sanitize_filename("CON", "wav"), "_CON.wav");
        assert_eq!(sanitize_filename("com1.mp3", "mp3"), "_com1.mp3");
        assert!(sanitize_filename(&"é".repeat(400), "wav").len() <= 184 + 4);
        let n = sanitize_filename("line\nbreak", "wav");
        assert!(!n.contains('\n'));
    }

    #[test]
    fn unique_paths_never_collide() {
        let tmp = tempdir().unwrap();
        let p = tmp.path().join("take.flac");
        fs::write(&p, b"x").unwrap();
        assert_eq!(
            unique_path(tmp.path(), "take.flac"),
            tmp.path().join("take-2.flac")
        );
        fs::write(tmp.path().join("take-2.flac"), b"x").unwrap();
        assert_eq!(
            unique_path(tmp.path(), "take.flac"),
            tmp.path().join("take-3.flac")
        );
        assert_eq!(
            unique_path(tmp.path(), "other.flac"),
            tmp.path().join("other.flac")
        );
    }

    #[test]
    fn tilde_and_empty_folder_resolution() {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
        assert_eq!(
            resolve_save_folder("~/Recordings"),
            PathBuf::from(&home).join("Recordings")
        );
        assert!(resolve_save_folder("").ends_with("Ricochet"));
        assert_eq!(
            resolve_save_folder("/var/tmp/x"),
            PathBuf::from("/var/tmp/x")
        );
    }
}
