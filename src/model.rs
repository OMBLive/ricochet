//! Shared data types for Ricochet.
//!
//! This module is UI-independent so the audio engine, exporters and tests can
//! all use the same definitions.

use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const APP_NAME: &str = "Ricochet";
pub const APP_ID: &str = "live.omb.Ricochet";
pub const COPYRIGHT: &str = "Copyright (c) 2026 OMB.live";
pub const WEBSITE: &str = "https://omb.live";
pub const REPOSITORY: &str = "https://github.com/OMBLive/ricochet";

pub const MIN_GAIN_DB: f32 = -24.0;
pub const MAX_GAIN_DB: f32 = 24.0;
pub const DEFAULT_GAIN_DB: f32 = 0.0;

/// Output container/codec choices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Wav,
    Flac,
    Mp3,
    Opus,
}

impl Format {
    pub const ALL: [Format; 4] = [Format::Wav, Format::Flac, Format::Mp3, Format::Opus];

    pub const fn label(self) -> &'static str {
        match self {
            Format::Wav => "WAV",
            Format::Flac => "FLAC",
            Format::Mp3 => "MP3",
            Format::Opus => "Opus",
        }
    }

    pub const fn extension(self) -> &'static str {
        match self {
            Format::Wav => "wav",
            Format::Flac => "flac",
            Format::Mp3 => "mp3",
            Format::Opus => "opus",
        }
    }

    pub const fn presets(self) -> &'static [PresetKind] {
        match self {
            Format::Wav | Format::Flac => &[PresetKind::Standard, PresetKind::Studio],
            Format::Mp3 | Format::Opus => {
                &[PresetKind::Voice, PresetKind::Standard, PresetKind::High]
            }
        }
    }

    pub const fn default_preset(self) -> PresetKind {
        match self {
            Format::Mp3 | Format::Opus => PresetKind::Standard,
            Format::Wav | Format::Flac => PresetKind::Standard,
        }
    }

    pub fn from_extension(ext: &str) -> Option<Format> {
        match ext.to_ascii_lowercase().as_str() {
            "wav" | "wave" => Some(Format::Wav),
            "flac" => Some(Format::Flac),
            "mp3" => Some(Format::Mp3),
            "opus" | "ogg" => Some(Format::Opus),
            _ => None,
        }
    }
}

/// Preset names. Their exact meaning depends on the format; see [`preset_spec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PresetKind {
    Standard,
    Studio,
    Voice,
    High,
}

impl PresetKind {
    pub const fn label(self) -> &'static str {
        match self {
            PresetKind::Standard => "Standard",
            PresetKind::Studio => "Studio",
            PresetKind::Voice => "Voice",
            PresetKind::High => "High",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RatePolicy {
    Source,
    Fixed(u32),
}

/// Fully resolved encoder settings for one format + preset + source layout.
#[derive(Debug, Clone, PartialEq)]
pub struct PresetSpec {
    pub name: &'static str,
    pub rate: RatePolicy,
    /// PCM bit depth for WAV and FLAC.
    pub bits: Option<u8>,
    /// Target bitrate in kbps for CBR MP3 / Opus; ignored for MP3 VBR quality.
    pub bitrate_kbps: Option<u32>,
    /// LAME VBR quality (0 = best, 9 = smallest), if VBR is used.
    pub vbr_quality: Option<f32>,
    /// Whether this preset always encodes mono, regardless of source layout.
    pub force_mono: bool,
    pub summary: &'static str,
}

/// Resolve the meaning of a preset for the given source channel count.
///
/// `target_channels` should already account for the user's "downmix to mono"
/// choice (see [`target_channels`]).
pub fn preset_spec(format: Format, preset: PresetKind, target_channels: u8) -> PresetSpec {
    let mono = target_channels == 1;
    match (format, preset) {
        (Format::Wav, PresetKind::Standard) => PresetSpec {
            name: "Standard",
            rate: RatePolicy::Source,
            bits: Some(16),
            bitrate_kbps: None,
            vbr_quality: None,
            force_mono: false,
            summary: "16-bit PCM, TPDF dither, source sample rate",
        },
        (Format::Wav, PresetKind::Studio) => PresetSpec {
            name: "Studio",
            rate: RatePolicy::Source,
            bits: Some(24),
            bitrate_kbps: None,
            vbr_quality: None,
            force_mono: false,
            summary: "24-bit PCM, TPDF dither, source sample rate",
        },
        (Format::Flac, PresetKind::Standard) => PresetSpec {
            name: "Standard",
            rate: RatePolicy::Source,
            bits: Some(16),
            bitrate_kbps: None,
            vbr_quality: None,
            force_mono: false,
            summary: "Lossless, 16-bit, source sample rate, compression level 5",
        },
        (Format::Flac, PresetKind::Studio) => PresetSpec {
            name: "Studio",
            rate: RatePolicy::Source,
            bits: Some(24),
            bitrate_kbps: None,
            vbr_quality: None,
            force_mono: false,
            summary: "Lossless, 24-bit, source sample rate, compression level 5",
        },
        (Format::Mp3, PresetKind::Voice) => PresetSpec {
            name: "Voice",
            rate: RatePolicy::Fixed(44_100),
            bits: None,
            bitrate_kbps: Some(64),
            vbr_quality: None,
            force_mono: true,
            summary: "Mono, 44.1 kHz, 64 kbps CBR",
        },
        (Format::Mp3, PresetKind::Standard) => PresetSpec {
            name: "Standard",
            rate: RatePolicy::Fixed(44_100),
            bits: None,
            bitrate_kbps: None,
            vbr_quality: Some(2.0),
            force_mono: false,
            summary: "44.1 kHz, VBR V2 (~190 kbps stereo)",
        },
        (Format::Mp3, PresetKind::High) => PresetSpec {
            name: "High",
            rate: RatePolicy::Fixed(44_100),
            bits: None,
            bitrate_kbps: Some(if mono { 192 } else { 320 }),
            vbr_quality: None,
            force_mono: false,
            summary: if mono {
                "Mono, 44.1 kHz, 192 kbps CBR"
            } else {
                "Stereo, 44.1 kHz, 320 kbps CBR"
            },
        },
        (Format::Opus, PresetKind::Voice) => PresetSpec {
            name: "Voice",
            rate: RatePolicy::Fixed(48_000),
            bits: None,
            bitrate_kbps: Some(32),
            vbr_quality: None,
            force_mono: true,
            summary: "Mono, 48 kHz, 32 kbps VBR",
        },
        (Format::Opus, PresetKind::Standard) => PresetSpec {
            name: "Standard",
            rate: RatePolicy::Fixed(48_000),
            bits: None,
            bitrate_kbps: Some(if mono { 48 } else { 96 }),
            vbr_quality: None,
            force_mono: false,
            summary: if mono {
                "Mono, 48 kHz, 48 kbps VBR"
            } else {
                "Stereo, 48 kHz, 96 kbps VBR"
            },
        },
        (Format::Opus, PresetKind::High) => PresetSpec {
            name: "High",
            rate: RatePolicy::Fixed(48_000),
            bits: None,
            bitrate_kbps: Some(if mono { 64 } else { 160 }),
            vbr_quality: None,
            force_mono: false,
            summary: if mono {
                "Mono, 48 kHz, 64 kbps VBR"
            } else {
                "Stereo, 48 kHz, 160 kbps VBR"
            },
        },
        // Defensive fallback for a persisted preset that does not belong to the format.
        _ => preset_spec(format, format.default_preset(), target_channels),
    }
}

/// Resolve the number of output channels for an export.
pub fn target_channels(
    source_channels: u16,
    downmix: bool,
    format: Format,
    preset: PresetKind,
) -> u8 {
    let spec = preset_spec(format, preset, 1);
    if downmix || spec.force_mono || source_channels <= 1 {
        1
    } else {
        2
    }
}

/// Resolve the output sample rate for an export.
pub fn target_rate(source_rate: u32, format: Format, preset: PresetKind) -> u32 {
    match preset_spec(format, preset, 2).rate {
        RatePolicy::Source => source_rate,
        RatePolicy::Fixed(rate) => rate,
    }
}

/// Maximum WAV payload we allow, leaving room for the 44-byte RIFF header.
pub const WAV_MAX_DATA_BYTES: u64 = u32::MAX as u64 - 44;

/// Estimated WAV data size in bytes for a given take and preset.
pub fn wav_data_bytes(
    source_frames: u64,
    source_rate: u32,
    target_rate: u32,
    bits: u8,
    channels: u8,
) -> u64 {
    let out_frames = if source_rate == target_rate || source_rate == 0 {
        source_frames
    } else {
        ((source_frames as u128 * target_rate as u128 + source_rate as u128 / 2)
            / source_rate as u128) as u64
    };
    out_frames
        .saturating_mul(channels as u64)
        .saturating_mul((bits as u64 + 7) / 8)
}

/// DSP effect choices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectKind {
    None,
    CleanVoice,
    WarmTone,
    BrightTone,
    SlapbackEcho,
}

impl EffectKind {
    pub const ALL: [EffectKind; 5] = [
        EffectKind::None,
        EffectKind::CleanVoice,
        EffectKind::WarmTone,
        EffectKind::BrightTone,
        EffectKind::SlapbackEcho,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            EffectKind::None => "None",
            EffectKind::CleanVoice => "Clean Voice",
            EffectKind::WarmTone => "Warm Tone",
            EffectKind::BrightTone => "Bright Tone",
            EffectKind::SlapbackEcho => "Slapback Echo",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            EffectKind::None => "No effect. Gain and limiter only.",
            EffectKind::CleanVoice => {
                "High-pass, gentle compression, auto makeup and presence lift for speech."
            }
            EffectKind::WarmTone => "Low-cut, low-shelf warmth and a softer top end.",
            EffectKind::BrightTone => "Low-cut with added presence and air.",
            EffectKind::SlapbackEcho => "A short filtered echo with light feedback.",
        }
    }
}

/// Basic noise-reduction strength. Implemented as a high-pass/tone clean-up plus
/// a downward expander that pulls down hiss and room noise between speech.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum NoiseReduction {
    #[default]
    Off,
    Light,
    Strong,
}

impl NoiseReduction {
    pub const ALL: [NoiseReduction; 3] = [
        NoiseReduction::Off,
        NoiseReduction::Light,
        NoiseReduction::Strong,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            NoiseReduction::Off => "Off",
            NoiseReduction::Light => "Light",
            NoiseReduction::Strong => "Strong",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            NoiseReduction::Off => "No noise reduction.",
            NoiseReduction::Light => "Gentle hiss tuck and downward expander for quiet rooms.",
            NoiseReduction::Strong => {
                "Firmer hiss tuck and expander for noisy rooms; may soften very quiet speech."
            }
        }
    }
}

/// Complete snapshot of the user-tunable processing settings.
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessingSettings {
    pub gain_db: f32,
    pub effect: EffectKind,
    pub effect_amount: f32, // 0..=1
    pub bypass_effect: bool,
    pub noise_reduction: NoiseReduction,
    pub limiter: bool,
}

impl Default for ProcessingSettings {
    fn default() -> Self {
        Self {
            gain_db: DEFAULT_GAIN_DB,
            effect: EffectKind::None,
            effect_amount: 0.5,
            bypass_effect: false,
            noise_reduction: NoiseReduction::Off,
            limiter: true,
        }
    }
}

impl ProcessingSettings {
    pub fn clamped(mut self) -> Self {
        self.gain_db = if self.gain_db.is_finite() {
            self.gain_db.clamp(MIN_GAIN_DB, MAX_GAIN_DB)
        } else {
            DEFAULT_GAIN_DB
        };
        self.effect_amount = if self.effect_amount.is_finite() {
            self.effect_amount.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self
    }

    /// Effective effect amount accounting for bypass.
    pub fn effective_amount(&self) -> f32 {
        if self.bypass_effect {
            0.0
        } else {
            self.effect_amount
        }
    }
}

/// Peak normalization target for v0.2 exports, in dBFS.
pub const NORMALIZE_TARGET_DB: f32 = -1.0;
/// Never boost by more than this, so silent or near-silent takes are not turned
/// into amplified noise.
pub const NORMALIZE_MAX_BOOST_DB: f32 = 30.0;

/// Linear gain that brings `peak_abs` to the normalization target. Returns 1.0
/// for digital silence and never boosts more than +30 dB. Gain can be below 1.0
/// when a take is hotter than the target (for example with the limiter off).
pub fn normalization_gain(peak_abs: f32) -> f32 {
    if !peak_abs.is_finite() || peak_abs <= 1.0e-7 {
        return 1.0;
    }
    let target = 10.0_f32.powf(NORMALIZE_TARGET_DB / 20.0);
    let max_boost = 10.0_f32.powf(NORMALIZE_MAX_BOOST_DB / 20.0);
    (target / peak_abs).clamp(1.0e-3, max_boost)
}

/// Format a frame count as `HH:MM:SS.d`.
pub fn format_duration(frames: u64, sample_rate: u32) -> String {
    if sample_rate == 0 {
        return "00:00:00.0".to_string();
    }
    let deci = (frames as u128 * 10 / sample_rate as u128) as u64;
    let tenths = deci % 10;
    let total_secs = deci / 10;
    let secs = total_secs % 60;
    let mins = (total_secs / 60) % 60;
    let hours = total_secs / 3600;
    format!("{hours:02}:{mins:02}:{secs:02}.{tenths}")
}

/// Frame count for a duration in seconds.
pub fn frames_for_duration(seconds: f32, sample_rate: u32) -> u64 {
    if seconds <= 0.0 || sample_rate == 0 {
        0
    } else {
        (seconds as f64 * sample_rate as f64).round() as u64
    }
}

/// Format a peak amplitude (linear) as dBFS for display.
pub fn format_peak_db(peak: f32) -> String {
    if !peak.is_finite() || peak <= 1.0e-6 {
        "-∞ dB".to_string()
    } else {
        format!("{:.1} dB", 20.0 * peak.log10())
    }
}

pub fn frame_bytes(channels: u16) -> usize {
    channels as usize * std::mem::size_of::<f32>()
}

/// Estimated seconds of draft storage remaining at a given byte budget.
pub fn spool_seconds(bytes: u64, sample_rate: u32, channels: u16) -> f32 {
    let per_frame = sample_rate as u64 * frame_bytes(channels).max(1) as u64;
    if per_frame == 0 {
        0.0
    } else {
        bytes as f32 / per_frame as f32
    }
}

pub fn sleep_until_next_poll() -> Duration {
    Duration::from_millis(5)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_round_trips_extensions() {
        for format in Format::ALL {
            assert_eq!(Format::from_extension(format.extension()), Some(format));
        }
        assert_eq!(Format::from_extension("OGG"), Some(Format::Opus));
        assert_eq!(Format::from_extension("aiff"), None);
    }

    #[test]
    fn every_preset_list_resolves_to_itself() {
        for format in Format::ALL {
            assert!(format.presets().contains(&format.default_preset()));
            for preset in format.presets() {
                for channels in [1, 2] {
                    let spec = preset_spec(format, *preset, channels);
                    assert_eq!(spec.name, preset.label());
                    if let RatePolicy::Fixed(rate) = spec.rate {
                        assert!(rate == 44_100 || rate == 48_000);
                    }
                }
            }
        }
    }

    #[test]
    fn voice_presets_force_mono() {
        for format in [Format::Mp3, Format::Opus] {
            assert_eq!(target_channels(2, false, format, PresetKind::Voice), 1);
            assert_eq!(preset_spec(format, PresetKind::Voice, 1).force_mono, true);
        }
        assert_eq!(
            target_channels(2, false, Format::Flac, PresetKind::Studio),
            2
        );
        assert_eq!(
            target_channels(2, true, Format::Flac, PresetKind::Studio),
            1
        );
        assert_eq!(
            target_channels(1, false, Format::Flac, PresetKind::Studio),
            1
        );
    }

    #[test]
    fn duration_formatting_is_stable() {
        assert_eq!(format_duration(0, 48_000), "00:00:00.0");
        assert_eq!(format_duration(48_000, 48_000), "00:00:01.0");
        assert_eq!(
            format_duration(48_000 * 3661 + 24_000, 48_000),
            "01:01:01.5"
        );
    }

    #[test]
    fn wav_size_estimate_tracks_resampling() {
        let bytes = wav_data_bytes(48_000, 48_000, 44_100, 16, 2);
        assert_eq!(bytes, 44_100 * 2 * 2);
        let exact = wav_data_bytes(48_000, 48_000, 48_000, 24, 1);
        assert_eq!(exact, 48_000 * 3);
    }

    #[test]
    fn normalization_reaches_target_without_overboosting() {
        let target = 10.0_f32.powf(NORMALIZE_TARGET_DB / 20.0);
        let g = normalization_gain(0.1);
        assert!((0.1 * g - target).abs() < 1e-5);
        assert!((normalization_gain(2.0) * 2.0 - target).abs() < 1e-5);
        assert_eq!(normalization_gain(0.0), 1.0);
        assert_eq!(normalization_gain(1.0e-9), 1.0);
        assert!(normalization_gain(1.0e-6) <= 10.0_f32.powf(NORMALIZE_MAX_BOOST_DB / 20.0) + 1e-4);
        assert!(normalization_gain(f32::NAN) == 1.0);
        assert_eq!(NoiseReduction::default(), NoiseReduction::Off);
    }

    #[test]
    fn processing_settings_are_clamped() {
        let s = ProcessingSettings {
            gain_db: 100.0,
            effect_amount: -2.0,
            ..Default::default()
        }
        .clamped();
        assert_eq!(s.gain_db, MAX_GAIN_DB);
        assert_eq!(s.effect_amount, 0.0);
    }
}
