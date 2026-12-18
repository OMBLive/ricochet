//! Audio input via CPAL, preferring native PipeWire with ALSA fallback.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Data, HostId, SampleFormat, StreamConfig};
use crossbeam_channel::Sender;
use crossbeam_queue::ArrayQueue;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Frames in the capture ring. One frame is stereo f32 ([left, right]); mono
/// sources store [sample, sample]. At 192 kHz this is about 2.7 seconds.
pub const QUEUE_FRAMES: usize = 1 << 19;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceInfo {
    pub id: String,
    pub name: String,
    pub backend: String,
    pub is_default: bool,
    pub host_id: Option<HostId>,
}

#[derive(Debug, Clone)]
pub struct SourceList {
    pub sources: Vec<SourceInfo>,
    pub backend: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureNoticeKind {
    /// Stream ended; recording must stop and preserve the draft.
    Error,
    /// Non-fatal information (xrun, rerouted default, realtime denied).
    Notice,
}

#[derive(Debug, Clone)]
pub struct CaptureNotice {
    pub kind: CaptureNoticeKind,
    pub message: String,
}

/// Lock-free capture ring. The audio callback is its only producer; the audio
/// engine thread is its only consumer. Whole frames are pushed so a full queue
/// never splits a stereo frame. `dropped` counts frames lost to overflow.
pub struct CaptureQueue {
    pub queue: ArrayQueue<[f32; 2]>,
    pub dropped: AtomicU64,
    pub sample_rate: u32,
    /// Effective channels written to the queue (always 1 or 2).
    pub channels: u16,
    /// Channels reported by the opened device (may be greater than 2; only
    /// the first two are kept).
    pub source_channels: u16,
    pub sample_format: SampleFormat,
}

impl CaptureQueue {
    pub fn new(
        sample_rate: u32,
        channels: u16,
        source_channels: u16,
        sample_format: SampleFormat,
    ) -> Self {
        let channels = channels.clamp(1, 2);
        Self {
            queue: ArrayQueue::new(QUEUE_FRAMES),
            dropped: AtomicU64::new(0),
            sample_rate,
            channels,
            source_channels,
            sample_format,
        }
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

pub struct CaptureStream {
    pub stream: cpal::Stream,
    pub queue: Arc<CaptureQueue>,
    pub sample_rate: u32,
    pub channels: u16,
    pub source_channels: u16,
    pub backend: String,
}

fn host_for_source(source: &SourceInfo) -> Result<cpal::Host, String> {
    match source.host_id {
        Some(id) => cpal::host_from_id(id).map_err(|e| friendly_cpal_error(&e)),
        None => Ok(cpal::default_host()),
    }
}

#[cfg(target_os = "linux")]
fn candidate_hosts() -> Vec<(cpal::Host, &'static str)> {
    let mut out = Vec::new();
    if let Ok(host) = cpal::host_from_id(HostId::PipeWire) {
        out.push((host, "PipeWire"));
    }
    if let Ok(host) = cpal::host_from_id(HostId::Alsa) {
        out.push((host, "ALSA"));
    }
    out
}

#[cfg(not(target_os = "linux"))]
fn candidate_hosts() -> Vec<(cpal::Host, &'static str)> {
    vec![(cpal::default_host(), "system audio")]
}

/// Enumerate input sources. On Linux the PipeWire host is preferred; the ALSA
/// host is used only when PipeWire exposes no inputs.
pub fn list_sources() -> SourceList {
    let mut last_error: Option<String> = None;
    for (host, label) in candidate_hosts() {
        let default_id = host
            .default_input_device()
            .and_then(|d| d.id().ok().map(|id| id.to_string()));
        let devices = match host.input_devices() {
            Ok(d) => d,
            Err(e) => {
                last_error = Some(format!("{label}: {}", friendly_cpal_error(&e)));
                continue;
            }
        };
        let host_id = match label {
            "PipeWire" => Some(HostId::PipeWire),
            "ALSA" => Some(HostId::Alsa),
            _ => None,
        };
        let mut sources = Vec::new();
        for device in devices {
            let Ok(id) = device.id() else { continue };
            let id = id.to_string();
            if sources.iter().any(|s: &SourceInfo| s.id == id) {
                continue;
            }
            let name = device
                .description()
                .map(|d| d.to_string())
                .unwrap_or_else(|_| device.to_string());
            let mut name = name.trim().to_string();
            if name.is_empty() {
                name = "Unknown input".to_string();
            }
            if label == "PipeWire" {
                // CPAL's PipeWire host enumerates virtual default nodes and
                // sink nodes alongside physical inputs. Hide output/sink nodes
                // so Ricochet lists only capture sources, and give the virtual
                // default input a human-readable name.
                if id.ends_with(":default_sink")
                    || id.contains("alsa_output.")
                    || name == "default_sink"
                {
                    continue;
                }
                if id.ends_with(":default_input") || name == "default_input" {
                    name = "System default input".into();
                }
            }
            let is_default = default_id.as_deref() == Some(id.as_str());
            sources.push(SourceInfo {
                id,
                name,
                backend: label.to_string(),
                is_default,
                host_id,
            });
        }
        if !sources.is_empty() {
            // If the backend did not identify a default, mark the first source
            // so the UI can still make a sensible choice (and say so in its status).
            if !sources.iter().any(|s| s.is_default) {
                sources[0].is_default = true;
            }
            return SourceList {
                sources,
                backend: label.to_string(),
                error: None,
            };
        }
    }
    SourceList {
        sources: Vec::new(),
        backend: "none".into(),
        error: last_error,
    }
}

pub fn friendly_cpal_error(e: &cpal::Error) -> String {
    use cpal::ErrorKind::*;
    match e.kind() {
        DeviceBusy => format!(
            "The input is busy because another application is using it exclusively. Close that application or choose another source. ({e})"
        ),
        PermissionDenied => format!(
            "Microphone access was denied. Check your system privacy settings and try again. ({e})"
        ),
        DeviceNotAvailable => format!("The input device is no longer available. ({e})"),
        HostUnavailable => format!("The audio service is not available. ({e})"),
        UnsupportedConfig => {
            format!("The input device does not support a usable audio format. ({e})")
        }
        _ => format!("{e}"),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Candidate {
    channels: u16,
    rate: u32,
    format: SampleFormat,
}

struct DeviceCapabilities {
    default: Option<Candidate>,
    alternatives: Vec<Candidate>,
}

fn candidate_order(caps: &DeviceCapabilities) -> Vec<Candidate> {
    let mut list: Vec<Candidate> = Vec::new();
    if let Some(c) = &caps.default {
        list.push(c.clone());
    }
    // Prefer standard sample formats, native server rates and mono/stereo when
    // falling back to other supported configurations.
    let mut scored: Vec<(i32, Candidate)> = caps
        .alternatives
        .iter()
        .filter(|c| !c.format.is_dsd() && c.channels >= 1 && c.rate >= 8_000)
        .map(|c| {
            let mut score = 0i32;
            if c.channels <= 2 {
                score += 20;
            }
            if c.channels == 1 {
                score += 2;
            }
            if matches!(c.format, SampleFormat::F32) {
                score += 12;
            } else if matches!(c.format, SampleFormat::I16) {
                score += 10;
            } else if matches!(c.format, SampleFormat::I32 | SampleFormat::I24) {
                score += 6;
            }
            if c.rate == 48_000 {
                score += 8;
            } else if c.rate == 44_100 {
                score += 6;
            } else if c.rate == 96_000 {
                score += 1;
            }
            if c.rate > 192_000 {
                score -= 5;
            }
            (score, c.clone())
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, c) in scored {
        if !list.contains(&c) {
            list.push(c);
        }
    }
    list
}

fn device_capabilities(device: &cpal::Device) -> DeviceCapabilities {
    let mut default = None;
    if let Ok(cfg) = device.default_input_config() {
        if !cfg.sample_format().is_dsd() {
            default = Some(Candidate {
                channels: cfg.channels(),
                rate: cfg.sample_rate(),
                format: cfg.sample_format(),
            });
        }
    }
    let mut alternatives = Vec::new();
    if let Ok(iter) = device.supported_input_configs() {
        for range in iter {
            let format = range.sample_format();
            if format.is_dsd() {
                continue;
            }
            let min = range.min_sample_rate();
            let max = range.max_sample_rate();
            let rate = if (min..=max).contains(&48_000) {
                48_000
            } else if (min..=max).contains(&44_100) {
                44_100
            } else {
                min
            };
            alternatives.push(Candidate {
                channels: range.channels(),
                rate,
                format,
            });
        }
    }
    DeviceCapabilities {
        default,
        alternatives,
    }
}

fn sample_to_f32(format: SampleFormat, bytes: &[u8], index: usize) -> f32 {
    use SampleFormat::*;
    match format {
        I8 => bytes[index] as i8 as f32 / 128.0,
        U8 => (bytes[index] as f32 - 128.0) / 128.0,
        I16 => {
            let b = [bytes[index * 2], bytes[index * 2 + 1]];
            i16::from_ne_bytes(b) as f32 / 32_768.0
        }
        U16 => {
            let b = [bytes[index * 2], bytes[index * 2 + 1]];
            (u16::from_ne_bytes(b) as f32 - 32_768.0) / 32_768.0
        }
        I24 => {
            let i = index * 4;
            let v = i32::from_ne_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
            v.clamp(-(1 << 23), (1 << 23) - 1) as f32 / 8_388_608.0
        }
        U24 => {
            let i = index * 4;
            let v = i32::from_ne_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
            (v.clamp(0, (1 << 24) - 1) as f32 - 8_388_608.0) / 8_388_608.0
        }
        I32 => {
            let i = index * 4;
            let v = i32::from_ne_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
            v as f64 as f32 / 2_147_483_648.0
        }
        U32 => {
            let i = index * 4;
            let v = u32::from_ne_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
            ((v as f64 - 2_147_483_648.0) / 2_147_483_648.0) as f32
        }
        I64 => {
            let i = index * 8;
            let v = i64::from_ne_bytes(bytes[i..i + 8].try_into().unwrap_or([0; 8]));
            (v as f64 / 9_223_372_036_854_775_808.0) as f32
        }
        U64 => {
            let i = index * 8;
            let v = u64::from_ne_bytes(bytes[i..i + 8].try_into().unwrap_or([0; 8]));
            ((v as f64 - 9_223_372_036_854_775_808.0) / 9_223_372_036_854_775_808.0) as f32
        }
        F32 => {
            let i = index * 4;
            f32::from_ne_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]])
        }
        F64 => {
            let i = index * 8;
            f64::from_ne_bytes(bytes[i..i + 8].try_into().unwrap_or([0; 8])) as f32
        }
        _ => 0.0,
    }
}

/// Convert raw device data into stereo frames and push them into the queue.
/// Kept free of allocation and locks; only the lock-free queue is touched.
fn push_frame_data(
    queue: &CaptureQueue,
    format: SampleFormat,
    bytes: &[u8],
    source_channels: u16,
    out_channels: u16,
) {
    let in_ch = source_channels as usize;
    let out_ch = out_channels as usize;
    if in_ch == 0 {
        return;
    }
    let sample_size = format.sample_size();
    if sample_size == 0 {
        return;
    }
    let frames = bytes.len() / (sample_size * in_ch);
    for frame in 0..frames {
        let base = frame * in_ch;
        let first = sample_to_f32(format, bytes, base);
        let second = if out_ch >= 2 && in_ch >= 2 {
            sample_to_f32(format, bytes, base + 1)
        } else {
            first
        };
        if queue.queue.push([first, second]).is_err() {
            queue.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn open_with_candidate(
    device: &cpal::Device,
    candidate: &Candidate,
    notices: Sender<CaptureNotice>,
    backend: &str,
) -> Result<CaptureStream, cpal::Error> {
    let out_channels = candidate.channels.clamp(1, 2);
    let queue = Arc::new(CaptureQueue::new(
        candidate.rate,
        out_channels,
        candidate.channels,
        candidate.format,
    ));
    let queue_cb = queue.clone();
    let source_channels = candidate.channels;
    let format = candidate.format;
    let data_callback = move |data: &Data, _info: &cpal::InputCallbackInfo| {
        push_frame_data(
            &queue_cb,
            format,
            data.bytes(),
            source_channels,
            out_channels,
        );
    };
    let err_tx = notices.clone();
    let error_callback = move |err: cpal::Error| {
        let kind = match err.kind() {
            cpal::ErrorKind::Xrun
            | cpal::ErrorKind::RealtimeDenied
            | cpal::ErrorKind::DeviceChanged => CaptureNoticeKind::Notice,
            _ => CaptureNoticeKind::Error,
        };
        let _ = err_tx.send(CaptureNotice {
            kind,
            message: friendly_cpal_error(&err),
        });
    };
    let config = StreamConfig {
        channels: candidate.channels,
        sample_rate: candidate.rate,
        buffer_size: cpal::BufferSize::Default,
    };
    let stream = device.build_input_stream_raw(
        config,
        candidate.format,
        data_callback,
        error_callback,
        None,
    )?;
    stream.play()?;
    Ok(CaptureStream {
        stream,
        queue,
        sample_rate: candidate.rate,
        channels: out_channels,
        source_channels: candidate.channels,
        backend: backend.to_string(),
    })
}

/// Open a capture stream for the selected source. Tries the device's default
/// input configuration first, then supported alternatives.
pub fn open_capture(
    source: &SourceInfo,
    notices: Sender<CaptureNotice>,
) -> Result<CaptureStream, String> {
    let host = host_for_source(source)?;
    let device_id: cpal::DeviceId = source
        .id
        .parse()
        .map_err(|_| "The selected source has an invalid identifier.".to_string())?;
    let device = host
        .device_by_id(&device_id)
        .ok_or_else(|| "The selected source is no longer available.".to_string())?;
    let caps = device_capabilities(&device);
    let candidates = candidate_order(&caps);
    if candidates.is_empty() {
        return Err("This source does not expose a usable input format.".to_string());
    }
    let mut last_error: Option<cpal::Error> = None;
    for candidate in &candidates {
        match open_with_candidate(&device, candidate, notices.clone(), &source.backend) {
            Ok(stream) => return Ok(stream),
            Err(e) => last_error = Some(e),
        }
    }
    Err(last_error
        .map(|e| friendly_cpal_error(&e))
        .unwrap_or_else(|| "Could not open the selected source.".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_all_pcm_formats() {
        let f32_bytes = 0.25f32.to_ne_bytes();
        assert!((sample_to_f32(SampleFormat::F32, &f32_bytes, 0) - 0.25).abs() < 1e-6);
        let f64_bytes = (-0.5f64).to_ne_bytes();
        assert!((sample_to_f32(SampleFormat::F64, &f64_bytes, 0) + 0.5).abs() < 1e-6);
        let i16_bytes = (-16_384i16).to_ne_bytes();
        assert_eq!(sample_to_f32(SampleFormat::I16, &i16_bytes, 0), -0.5);
        let u16_bytes = 49_152u16.to_ne_bytes();
        assert_eq!(sample_to_f32(SampleFormat::U16, &u16_bytes, 0), 0.5);
        let i8_bytes = [(-64i8) as u8];
        assert_eq!(sample_to_f32(SampleFormat::I8, &i8_bytes, 0), -0.5);
        let u8_bytes = [192u8];
        assert_eq!(sample_to_f32(SampleFormat::U8, &u8_bytes, 0), 0.5);
        let i24_bytes = (-4_194_304i32).to_ne_bytes();
        assert_eq!(sample_to_f32(SampleFormat::I24, &i24_bytes, 0), -0.5);
        let u24_bytes = 12_582_912i32.to_ne_bytes();
        assert_eq!(sample_to_f32(SampleFormat::U24, &u24_bytes, 0), 0.5);
        let i32_bytes = (-1_073_741_824i32).to_ne_bytes();
        assert_eq!(sample_to_f32(SampleFormat::I32, &i32_bytes, 0), -0.5);
        let u32_bytes = 3_221_225_472u32.to_ne_bytes();
        assert_eq!(sample_to_f32(SampleFormat::U32, &u32_bytes, 0), 0.5);
        let i64_bytes = (-4_611_686_018_427_387_904i64).to_ne_bytes();
        assert_eq!(sample_to_f32(SampleFormat::I64, &i64_bytes, 0), -0.5);
        let u64_bytes = 13_835_058_055_282_163_712u64.to_ne_bytes();
        assert_eq!(sample_to_f32(SampleFormat::U64, &u64_bytes, 0), 0.5);
    }

    #[test]
    fn queue_captures_first_two_channels_as_whole_frames() {
        let queue = CaptureQueue::new(48_000, 2, 4, SampleFormat::I16);
        let mut bytes = Vec::new();
        for frame in 0..3 {
            for ch in 0..4 {
                let v: i16 = (frame * 1000 + ch * 100) as i16;
                bytes.extend_from_slice(&v.to_ne_bytes());
            }
        }
        push_frame_data(&queue, SampleFormat::I16, &bytes, 4, 2);
        assert_eq!(queue.queue.len(), 3);
        let first = queue.queue.pop().unwrap();
        assert_eq!(first[0], 0.0);
        assert!((first[1] - 100.0 / 32768.0).abs() < 1e-6);
        let _second = queue.queue.pop().unwrap();
        let third = queue.queue.pop().unwrap();
        assert!((third[0] - 2000.0 / 32768.0).abs() < 1e-6);
        assert!((third[1] - 2100.0 / 32768.0).abs() < 1e-6); // ch2/ch3 of the source are dropped
        // A mono source duplicates its sample into both slots.
        let q = CaptureQueue::new(48_000, 1, 1, SampleFormat::I16);
        let bytes = 16_384i16.to_ne_bytes();
        push_frame_data(&q, SampleFormat::I16, &bytes, 1, 1);
        let f = q.queue.pop().unwrap();
        assert_eq!(f, [0.5, 0.5]);
    }

    #[test]
    fn queue_drops_whole_frames_and_counts_them() {
        let queue = CaptureQueue::new(48_000, 2, 2, SampleFormat::F32);
        let bytes = [0u8; 8];
        // Temporarily fill the queue close to capacity to test drop accounting
        // without a huge loop: directly push frames to the public queue.
        while queue.queue.push([0.0, 0.0]).is_ok() {}
        let before = queue.dropped();
        push_frame_data(&queue, SampleFormat::F32, &bytes, 2, 2);
        assert_eq!(queue.dropped(), before + 1);
    }

    #[test]
    fn enumeration_does_not_panic() {
        let list = list_sources();
        for s in &list.sources {
            assert!(!s.id.is_empty());
            assert!(!s.name.is_empty());
        }
    }
}
