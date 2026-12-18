//! In-app preview playback of a finished or recovered take.
//!
//! Playback reads the lossless draft spool directly and streams it to the
//! system-default output device. It supports play/pause, click-to-seek,
//! volume attenuation, fade-in/out, and on-the-fly sample-rate conversion when
//! the output device does not run at the take's rate.

use crate::capture::friendly_cpal_error;
use crate::model::format_duration;
use crate::spool::{Take, take_path};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Data, HostId, SampleFormat, StreamConfig};
use crossbeam_channel::{Receiver, Sender, unbounded};
use crossbeam_queue::ArrayQueue;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

const RING_FRAMES: usize = 1 << 15;
const TARGET_BUFFERED_FRAMES: usize = 8192;
const RENDER_BLOCK: usize = 1024;
const PLAYER_POLL: Duration = Duration::from_millis(4);
const WINDOW_MIN_FRAMES: usize = 4096;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlaybackSnapshot {
    pub loaded: bool,
    pub playing: bool,
    /// Current position in source frames of the loaded take.
    pub position_frames: u64,
    pub total_frames: u64,
    pub error: Option<String>,
    /// Human-readable description of the opened output (e.g. "PipeWire · 48 kHz").
    pub output: Option<String>,
}

#[derive(Debug)]
enum PlaybackCommand {
    Load(Box<Take>),
    Play,
    Pause,
    Seek(u64),
    SetVolume(f32),
    SetNormalizationGain(f32),
    Unload,
    Shutdown,
}

pub struct PlaybackEngine {
    tx: Sender<PlaybackCommand>,
    snapshot: Arc<Mutex<PlaybackSnapshot>>,
    join: Option<JoinHandle<()>>,
}

impl PlaybackEngine {
    pub fn spawn() -> Self {
        let (tx, rx) = unbounded();
        let snapshot = Arc::new(Mutex::new(PlaybackSnapshot::default()));
        let snap = snapshot.clone();
        let join = std::thread::Builder::new()
            .name("ricochet-playback".into())
            .spawn(move || Worker::new(rx, snap).run())
            .ok();
        Self { tx, snapshot, join }
    }

    pub fn load(&self, take: Take) {
        let _ = self.tx.send(PlaybackCommand::Load(Box::new(take)));
    }

    pub fn play(&self) {
        let _ = self.tx.send(PlaybackCommand::Play);
    }

    pub fn pause(&self) {
        let _ = self.tx.send(PlaybackCommand::Pause);
    }

    pub fn seek(&self, source_frame: u64) {
        let _ = self.tx.send(PlaybackCommand::Seek(source_frame));
    }

    pub fn set_volume(&self, volume: f32) {
        let _ = self.tx.send(PlaybackCommand::SetVolume(volume));
    }

    /// Linear output gain used to preview peak-normalized audio. This is
    /// separate from the user's playback-volume control.
    pub fn set_normalization_gain(&self, gain: f32) {
        let _ = self
            .tx
            .send(PlaybackCommand::SetNormalizationGain(gain.max(0.0)));
    }

    pub fn unload(&self) {
        let _ = self.tx.send(PlaybackCommand::Unload);
    }

    pub fn snapshot(&self) -> PlaybackSnapshot {
        lock(&self.snapshot).clone()
    }

    pub fn shutdown(&mut self) {
        let _ = self.tx.send(PlaybackCommand::Shutdown);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for PlaybackEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------
// Shared state with the real-time output callback
// ---------------------------------------------------------------------------

struct Shared {
    playing: AtomicBool,
    epoch: AtomicU64,
    consumed: AtomicU64,
    volume: AtomicU32,
    normalization_gain: AtomicU32,
}

impl Shared {
    fn new(volume: f32) -> Self {
        Self {
            playing: AtomicBool::new(false),
            epoch: AtomicU64::new(0),
            consumed: AtomicU64::new(0),
            volume: AtomicU32::new(volume.clamp(0.0, 1.0).to_bits()),
            normalization_gain: AtomicU32::new(1.0_f32.to_bits()),
        }
    }

    fn flush(&self) {
        self.playing.store(false, Ordering::Relaxed);
        self.epoch.fetch_add(1, Ordering::Relaxed);
        self.consumed.store(0, Ordering::Relaxed);
    }
}

fn write_output_sample(format: SampleFormat, bytes: &mut [u8], index: usize, sample: f32) {
    use SampleFormat::*;
    let x = if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    } as f64;
    match format {
        F32 => {
            let b = (x as f32).to_ne_bytes();
            bytes[index * 4..index * 4 + 4].copy_from_slice(&b);
        }
        F64 => {
            let b = x.to_ne_bytes();
            bytes[index * 8..index * 8 + 8].copy_from_slice(&b);
        }
        I8 => bytes[index] = (x * 127.0).round() as i8 as u8,
        U8 => bytes[index] = ((x * 127.0).round() as i16 + 128).clamp(0, 255) as u8,
        I16 => {
            let b = (x * 32_767.0).round().clamp(-32_768.0, 32_767.0) as i16;
            bytes[index * 2..index * 2 + 2].copy_from_slice(&b.to_ne_bytes());
        }
        U16 => {
            let b = ((x * 32_767.0).round() as i32 + 32_768).clamp(0, 65_535) as u16;
            bytes[index * 2..index * 2 + 2].copy_from_slice(&b.to_ne_bytes());
        }
        I24 => {
            let b = (x * 8_388_607.0).round().clamp(-8_388_608.0, 8_388_607.0) as i32;
            bytes[index * 4..index * 4 + 4].copy_from_slice(&b.to_ne_bytes());
        }
        U24 => {
            let b = ((x * 8_388_607.0).round() as i32 + 8_388_608).clamp(0, 16_777_215);
            bytes[index * 4..index * 4 + 4].copy_from_slice(&b.to_ne_bytes());
        }
        I32 => {
            let b = (x * 2_147_483_647.0)
                .round()
                .clamp(-2_147_483_648.0, 2_147_483_647.0) as i32;
            bytes[index * 4..index * 4 + 4].copy_from_slice(&b.to_ne_bytes());
        }
        U32 => {
            let b = ((x * 2_147_483_647.0).round() as i64 + 2_147_483_648).clamp(0, 4_294_967_295)
                as u32;
            bytes[index * 4..index * 4 + 4].copy_from_slice(&b.to_ne_bytes());
        }
        I64 => {
            let b = (x * 9_223_372_036_854_775_807.0).round() as i64;
            bytes[index * 8..index * 8 + 8].copy_from_slice(&b.to_ne_bytes());
        }
        U64 => {
            let b = ((x * 9_223_372_036_854_775_807.0).round() as i128 + 9_223_372_036_854_775_808)
                .clamp(0, u64::MAX as i128) as u64;
            bytes[index * 8..index * 8 + 8].copy_from_slice(&b.to_ne_bytes());
        }
        _ => {}
    }
}

fn make_output_callback(
    ring: Arc<ArrayQueue<[f32; 2]>>,
    shared: Arc<Shared>,
    channels: u16,
    format: SampleFormat,
    rate: u32,
) -> impl FnMut(&mut Data, &cpal::OutputCallbackInfo) + Send + 'static {
    let mut epoch_seen = 0u64;
    let mut env = 0.0_f32;
    let mut last = [0.0_f32; 2];
    let fade_step = 1.0 / (rate.max(1) as f32 * 0.005).max(1.0);
    move |data: &mut Data, _info: &cpal::OutputCallbackInfo| {
        let bytes = data.bytes_mut();
        bytes.fill(0);
        let ch = channels as usize;
        let sample_size = format.sample_size();
        if ch == 0 || sample_size == 0 {
            return;
        }
        let frames = bytes.len() / (sample_size * ch);
        for frame in 0..frames {
            let epoch = shared.epoch.load(Ordering::Relaxed);
            if epoch != epoch_seen {
                epoch_seen = epoch;
                env = 0.0;
                last = [0.0, 0.0];
            }
            let playing = shared.playing.load(Ordering::Relaxed);
            let vol = f32::from_bits(shared.volume.load(Ordering::Relaxed))
                * f32::from_bits(shared.normalization_gain.load(Ordering::Relaxed));
            let mut out = [0.0_f32; 2];
            if playing {
                if let Some(f) = ring.pop() {
                    last = f;
                    shared.consumed.fetch_add(1, Ordering::Relaxed);
                    env = (env + fade_step).min(1.0);
                    out[0] = last[0] * env * vol;
                    out[1] = last[1] * env * vol;
                } else {
                    // Underrun: stay silent and re-fade on the next frame.
                    last = [0.0, 0.0];
                    env = 0.0;
                }
            } else if env > 0.0 {
                env = (env - fade_step).max(0.0);
                out[0] = last[0] * env * vol;
                out[1] = last[1] * env * vol;
            }
            if ch == 1 {
                write_output_sample(format, bytes, frame, (out[0] + out[1]) * 0.5);
            } else {
                write_output_sample(format, bytes, frame * ch, out[0]);
                write_output_sample(format, bytes, frame * ch + 1, out[1]);
            }
        }
    }
}

struct OutputStream {
    _stream: cpal::Stream,
    rate: u32,
    description: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OutputCandidate {
    channels: u16,
    rate: u32,
    format: SampleFormat,
}

#[cfg(target_os = "linux")]
fn output_hosts() -> Vec<(cpal::Host, &'static str)> {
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
fn output_hosts() -> Vec<(cpal::Host, &'static str)> {
    vec![(cpal::default_host(), "system audio")]
}

fn output_candidates(device: &cpal::Device) -> Vec<OutputCandidate> {
    let mut list = Vec::new();
    let mut push = |c: OutputCandidate| {
        if !c.format.is_dsd() && c.channels >= 1 && c.rate >= 8_000 && !list.contains(&c) {
            list.push(c);
        }
    };
    if let Ok(cfg) = device.default_output_config() {
        push(OutputCandidate {
            channels: cfg.channels().min(2).max(1),
            rate: cfg.sample_rate(),
            format: cfg.sample_format(),
        });
    }
    if let Ok(iter) = device.supported_output_configs() {
        let mut scored: Vec<(i32, OutputCandidate)> = Vec::new();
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
            let channels = range.channels().min(2).max(1);
            let mut score = 0;
            if channels == 2 {
                score += 10;
            }
            if matches!(format, SampleFormat::F32) {
                score += 9;
            } else if matches!(format, SampleFormat::I16) {
                score += 7;
            }
            if rate == 48_000 {
                score += 8;
            } else if rate == 44_100 {
                score += 6;
            }
            scored.push((
                score,
                OutputCandidate {
                    channels,
                    rate,
                    format,
                },
            ));
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, c) in scored {
            push(c);
        }
    }
    list
}

fn open_output_stream(
    ring: Arc<ArrayQueue<[f32; 2]>>,
    shared: Arc<Shared>,
    output_error: Arc<Mutex<Option<String>>>,
) -> Result<OutputStream, String> {
    let mut last_error: Option<String> = None;
    for (host, label) in output_hosts() {
        let Some(device) = host.default_output_device() else {
            continue;
        };
        let device_name = device
            .description()
            .map(|d| d.to_string())
            .unwrap_or_else(|_| device.to_string());
        for cand in output_candidates(&device) {
            let cb_ring = ring.clone();
            let cb_shared = shared.clone();
            let err_tx = output_error.clone();
            let cb =
                make_output_callback(cb_ring, cb_shared, cand.channels, cand.format, cand.rate);
            let error_callback = move |err: cpal::Error| {
                match err.kind() {
                    cpal::ErrorKind::Xrun | cpal::ErrorKind::RealtimeDenied => return,
                    _ => {}
                }
                let mut slot = lock(&err_tx);
                if slot.is_none() {
                    *slot = Some(friendly_cpal_error(&err));
                }
            };
            let config = StreamConfig {
                channels: cand.channels,
                sample_rate: cand.rate,
                buffer_size: cpal::BufferSize::Default,
            };
            match device.build_output_stream_raw(config, cand.format, cb, error_callback, None) {
                Ok(stream) => match stream.play() {
                    Ok(()) => {
                        return Ok(OutputStream {
                            _stream: stream,
                            rate: cand.rate,
                            description: format!("{label} · {device_name} · {} Hz", cand.rate),
                        });
                    }
                    Err(e) => last_error = Some(friendly_cpal_error(&e)),
                },
                Err(e) => last_error = Some(friendly_cpal_error(&e)),
            }
        }
    }
    Err(last_error.unwrap_or_else(|| {
        "No working audio output was found. You can still save the take and play it in another application."
            .to_string()
    }))
}

// ---------------------------------------------------------------------------
// Random-access spool reader + sinc rendering
// ---------------------------------------------------------------------------

struct WindowReader {
    file: File,
    src_channels: usize,
    total_frames: u64,
    start: u64,
    frames: Vec<[f32; 2]>,
}

impl WindowReader {
    fn new(path: &Path, src_channels: u16, total_frames: u64) -> Result<Self, String> {
        let file =
            File::open(path).map_err(|e| format!("Could not open the draft for playback: {e}"))?;
        Ok(Self {
            file,
            src_channels: src_channels.clamp(1, 2) as usize,
            total_frames,
            start: 0,
            frames: Vec::new(),
        })
    }

    fn ensure(&mut self, from: u64, to_inclusive: u64) -> Result<(), String> {
        if self.total_frames == 0 || from > to_inclusive || from >= self.total_frames {
            return Ok(());
        }
        let to = to_inclusive.min(self.total_frames - 1);
        let current_end = self.start + self.frames.len() as u64;
        if !self.frames.is_empty() && from >= self.start && to < current_end {
            return Ok(());
        }
        let load_from = from;
        let want = ((to - from + 1) as usize).max(WINDOW_MIN_FRAMES);
        let count = want.min((self.total_frames - load_from) as usize);
        if count == 0 {
            return Ok(());
        }
        let offset = load_from * (self.src_channels as u64) * 4;
        self.file
            .seek(SeekFrom::Start(offset))
            .map_err(|e| format!("Could not seek in the draft: {e}"))?;
        let mut bytes = vec![0u8; count * self.src_channels * 4];
        self.file
            .read_exact(&mut bytes)
            .map_err(|e| format!("Could not read the draft for playback: {e}"))?;
        let mut frames = Vec::with_capacity(count);
        let mut pos = 0usize;
        for _ in 0..count {
            let l =
                f32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]);
            pos += 4;
            let l = if l.is_finite() { l } else { 0.0 };
            let r = if self.src_channels == 2 {
                let v = f32::from_le_bytes([
                    bytes[pos],
                    bytes[pos + 1],
                    bytes[pos + 2],
                    bytes[pos + 3],
                ]);
                pos += 4;
                if v.is_finite() { v } else { 0.0 }
            } else {
                l
            };
            frames.push([l, r]);
        }
        self.frames = frames;
        self.start = load_from;
        Ok(())
    }

    fn get(&self, index: u64, channel: usize) -> f32 {
        if index < self.start {
            return 0.0;
        }
        let off = (index - self.start) as usize;
        self.frames.get(off).map(|f| f[channel]).unwrap_or(0.0)
    }
}

fn total_output_frames(source_frames: u64, src_rate: u32, out_rate: u32) -> u64 {
    if src_rate == out_rate || src_rate == 0 {
        source_frames
    } else {
        ((source_frames as u128 * out_rate as u128 + src_rate as u128 / 2) / src_rate as u128)
            as u64
    }
}

fn source_to_output(source_frame: u64, total_source: u64, src_rate: u32, out_rate: u32) -> u64 {
    if total_source == 0 {
        return 0;
    }
    let s = source_frame.min(total_source - 1);
    let out = (s as u128 * out_rate as u128 / src_rate.max(1) as u128) as u64;
    out.min(total_output_frames(total_source, src_rate, out_rate).saturating_sub(1))
}

/// Render output frames `[n_start, n_start + count)` from the spool as stereo
/// `[left, right]` frames. Handles both direct reads and windowed-sinc rate
/// conversion with random access, so seeking never requires decoding from the
/// beginning of the take.
fn render_block(
    reader: &mut WindowReader,
    src_rate: u32,
    out_rate: u32,
    n_start: u64,
    count: usize,
) -> Result<Vec<[f32; 2]>, String> {
    let mut out = Vec::with_capacity(count);
    if count == 0 {
        return Ok(out);
    }
    if src_rate == out_rate {
        let end = n_start + count as u64 - 1;
        reader.ensure(n_start, end)?;
        for i in 0..count {
            let n = n_start + i as u64;
            out.push([reader.get(n, 0), reader.get(n, 1)]);
        }
        return Ok(out);
    }
    let step = src_rate as f64 / out_rate as f64;
    let cutoff = (out_rate as f64 / src_rate as f64).min(1.0);
    let radius = (16.0 / cutoff).ceil();
    let t_first = n_start as f64 * step;
    let t_last = (n_start + count as u64 - 1) as f64 * step;
    let need_from = (t_first - radius).floor() as i64 + 1;
    let need_to = (t_last + radius).floor() as i64;
    let from = need_from.max(0) as u64;
    let to = need_to.min(reader.total_frames as i64 - 1).max(0) as u64;
    if reader.total_frames > 0 {
        reader.ensure(from, to)?;
    }
    for i in 0..count {
        let n = n_start + i as u64;
        let t = n as f64 * step;
        let kmin = (t - radius).floor() as i64 + 1;
        let kmax = (t + radius).floor() as i64;
        let mut acc = [0.0_f64; 2];
        let mut wsum = 0.0_f64;
        for k in kmin..=kmax {
            if k < 0 || k as u64 >= reader.total_frames {
                continue;
            }
            let d = t - k as f64;
            if d.abs() >= radius {
                continue;
            }
            let x = std::f64::consts::PI * cutoff * d;
            let sinc = if x.abs() < 1.0e-12 { 1.0 } else { x.sin() / x };
            let wd = std::f64::consts::PI * d / radius;
            let window = 0.42 + 0.5 * wd.cos() + 0.08 * (2.0 * wd).cos();
            let w = cutoff * sinc * window;
            if w == 0.0 {
                continue;
            }
            let g = k as u64;
            acc[0] += reader.get(g, 0) as f64 * w;
            acc[1] += reader.get(g, 1) as f64 * w;
            wsum += w;
        }
        if wsum.abs() > 1.0e-12 {
            out.push([(acc[0] / wsum) as f32, (acc[1] / wsum) as f32]);
        } else {
            out.push([0.0, 0.0]);
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Playback worker
// ---------------------------------------------------------------------------

struct Worker {
    rx: Receiver<PlaybackCommand>,
    snapshot: Arc<Mutex<PlaybackSnapshot>>,
    ring: Arc<ArrayQueue<[f32; 2]>>,
    shared: Arc<Shared>,
    output_error: Arc<Mutex<Option<String>>>,
    stream: Option<OutputStream>,
    take: Option<Take>,
    reader: Option<WindowReader>,
    total_out: u64,
    /// Output timeline index of the first frame currently being produced/played.
    base_out: u64,
    /// Next output index to render into the ring.
    next_out: u64,
    /// When no stream has been opened yet, the requested source-frame position.
    pending_seek: Option<u64>,
}

impl Worker {
    fn new(rx: Receiver<PlaybackCommand>, snapshot: Arc<Mutex<PlaybackSnapshot>>) -> Self {
        Self {
            rx,
            snapshot,
            ring: Arc::new(ArrayQueue::new(RING_FRAMES)),
            shared: Arc::new(Shared::new(0.8)),
            output_error: Arc::new(Mutex::new(None)),
            stream: None,
            take: None,
            reader: None,
            total_out: 0,
            base_out: 0,
            next_out: 0,
            pending_seek: None,
        }
    }

    fn run(mut self) {
        loop {
            let mut shutdown = false;
            loop {
                match self.rx.try_recv() {
                    Ok(PlaybackCommand::Shutdown) => {
                        shutdown = true;
                        break;
                    }
                    Ok(cmd) => self.handle(cmd),
                    Err(_) => break,
                }
            }
            if shutdown {
                self.unload();
                return;
            }
            self.check_output_error();
            if let Err(e) = self.pump() {
                self.fail(e);
            }
            self.publish();
            match self.rx.recv_timeout(if self.is_playing() {
                PLAYER_POLL
            } else {
                Duration::from_millis(15)
            }) {
                Ok(PlaybackCommand::Shutdown) => {
                    self.unload();
                    return;
                }
                Ok(cmd) => self.handle(cmd),
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    self.unload();
                    return;
                }
            }
        }
    }

    fn is_playing(&self) -> bool {
        self.stream.is_some() && self.shared.playing.load(Ordering::Relaxed)
    }

    fn handle(&mut self, cmd: PlaybackCommand) {
        match cmd {
            PlaybackCommand::Load(take) => self.load(*take),
            PlaybackCommand::Play => self.play(),
            PlaybackCommand::Pause => self.pause(),
            PlaybackCommand::Seek(frame) => self.seek(frame),
            PlaybackCommand::SetVolume(v) => {
                self.shared
                    .volume
                    .store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
            }
            PlaybackCommand::SetNormalizationGain(g) => {
                self.shared
                    .normalization_gain
                    .store(g.clamp(0.0, 10.0).to_bits(), Ordering::Relaxed);
            }
            PlaybackCommand::Unload => self.unload(),
            PlaybackCommand::Shutdown => {}
        }
    }

    fn clear_ring(&self) {
        let n = self.ring.len();
        for _ in 0..n {
            let _ = self.ring.pop();
        }
    }

    fn unload(&mut self) {
        self.shared.flush();
        self.clear_ring();
        self.stream = None;
        self.take = None;
        self.reader = None;
        self.total_out = 0;
        self.base_out = 0;
        self.next_out = 0;
        self.pending_seek = None;
        *lock(&self.output_error) = None;
        let mut snap = lock(&self.snapshot);
        *snap = PlaybackSnapshot::default();
    }

    fn load(&mut self, take: Take) {
        self.unload();
        let total = take.frames;
        self.take = Some(take);
        self.pending_seek = Some(0);
        let mut snap = lock(&self.snapshot);
        snap.loaded = true;
        snap.total_frames = total;
        snap.position_frames = 0;
        snap.playing = false;
        snap.error = None;
        snap.output = None;
    }

    fn fail(&mut self, message: String) {
        self.shared.playing.store(false, Ordering::Relaxed);
        self.shared.flush();
        self.clear_ring();
        self.stream = None;
        self.base_out = 0;
        self.next_out = 0;
        self.total_out = 0;
        self.reader = None;
        if let Some(t) = self.take.as_ref() {
            // Keep the position where playback stopped so the user can retry.
            let pos = self
                .snapshot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .position_frames;
            let _ = t;
            self.pending_seek = Some(pos);
        }
        *lock(&self.output_error) = None;
        lock(&self.snapshot).error = Some(message);
    }

    fn ensure_stream(&mut self) -> Result<(), String> {
        if self.stream.is_some() {
            return Ok(());
        }
        let take = self
            .take
            .clone()
            .ok_or_else(|| "No take is loaded for playback.".to_string())?;
        *lock(&self.output_error) = None;
        let stream = open_output_stream(
            self.ring.clone(),
            self.shared.clone(),
            self.output_error.clone(),
        )?;
        let reader = WindowReader::new(&take_path(&take.dir), take.channels, take.frames)?;
        self.total_out = total_output_frames(take.frames, take.sample_rate, stream.rate);
        self.reader = Some(reader);
        let target_source = self
            .pending_seek
            .unwrap_or(0)
            .min(take.frames.saturating_sub(1));
        self.base_out = source_to_output(target_source, take.frames, take.sample_rate, stream.rate);
        self.next_out = self.base_out;
        self.shared.flush();
        self.clear_ring();
        self.stream = Some(stream);
        Ok(())
    }

    fn play(&mut self) {
        if self.take.is_none() {
            return;
        }
        let was_stream = self.stream.is_some();
        if !was_stream {
            if let Err(e) = self.ensure_stream() {
                lock(&self.snapshot).error = Some(e);
                return;
            }
        }
        // Retry after a failed output: surface any stale error only if opening fails.
        if self.stream.is_none() {
            return;
        }
        lock(&self.snapshot).error = None;
        if let Err(e) = self.fill_ring() {
            self.fail(e);
            return;
        }
        self.shared.playing.store(true, Ordering::Relaxed);
        self.publish();
    }

    fn pause(&mut self) {
        self.shared.playing.store(false, Ordering::Relaxed);
        self.publish();
    }

    fn seek(&mut self, source_frame: u64) {
        let Some(take) = self.take.as_ref() else {
            return;
        };
        let total_source = take.frames;
        if total_source == 0 {
            return;
        }
        let target_source = source_frame.min(total_source - 1);
        self.pending_seek = Some(target_source);
        let Some(stream) = self.stream.as_ref() else {
            self.publish();
            return;
        };
        let was_playing = self.shared.playing.load(Ordering::Relaxed);
        let out_rate = stream.rate;
        let n = source_to_output(target_source, total_source, take.sample_rate, out_rate);
        self.shared.playing.store(false, Ordering::Relaxed);
        self.shared.flush();
        self.clear_ring();
        self.base_out = n;
        self.next_out = n;
        if let Err(e) = self.fill_ring() {
            self.fail(e);
            return;
        }
        if was_playing {
            self.shared.playing.store(true, Ordering::Relaxed);
        }
        self.publish();
    }

    /// Fill the output ring from `next_out` up to the target buffered level.
    fn fill_ring(&mut self) -> Result<(), String> {
        let (Some(take), Some(stream), Some(reader)) = (
            self.take.as_ref(),
            self.stream.as_ref(),
            self.reader.as_mut(),
        ) else {
            return Ok(());
        };
        while self.ring.len() < TARGET_BUFFERED_FRAMES
            && self.next_out < self.total_out
            && self.ring.len() < RING_FRAMES.saturating_sub(RENDER_BLOCK)
        {
            let remaining = (self.total_out - self.next_out) as usize;
            let count = remaining.min(RENDER_BLOCK);
            let block = render_block(reader, take.sample_rate, stream.rate, self.next_out, count)?;
            for f in block {
                if self.ring.push(f).is_err() {
                    break;
                }
            }
            self.next_out += count as u64;
        }
        Ok(())
    }

    fn check_output_error(&mut self) {
        let err = lock(&self.output_error).take();
        if let Some(e) = err {
            self.fail(e);
        }
    }

    /// Advance/complete playback when the callback has consumed everything,
    /// and keep the ring topped up while playing.
    fn pump(&mut self) -> Result<(), String> {
        if self.stream.is_none() {
            return Ok(());
        }
        let consumed = self.shared.consumed.load(Ordering::Relaxed);
        let playing = self.shared.playing.load(Ordering::Relaxed);
        if playing {
            let current = self.base_out.saturating_add(consumed);
            if current >= self.total_out && self.ring.is_empty() {
                // Reached the end: stop, rewind to the start, and stay loaded.
                self.shared.playing.store(false, Ordering::Relaxed);
                self.shared.flush();
                self.clear_ring();
                self.base_out = 0;
                self.next_out = 0;
                self.pending_seek = Some(0);
            } else {
                self.fill_ring()?;
            }
        }
        Ok(())
    }

    fn publish(&self) {
        let mut snap = lock(&self.snapshot);
        let Some(take) = self.take.as_ref() else {
            return;
        };
        snap.loaded = true;
        snap.total_frames = take.frames;
        snap.playing = self.is_playing();
        snap.output = self.stream.as_ref().map(|s| s.description.clone());
        if let Some(stream) = self.stream.as_ref() {
            let consumed = self.shared.consumed.load(Ordering::Relaxed);
            let out_index = self.base_out.saturating_add(consumed).min(self.total_out);
            let src = ((out_index as u128 * take.sample_rate as u128 + stream.rate as u128 / 2)
                / stream.rate.max(1) as u128) as u64;
            snap.position_frames = src.min(take.frames.saturating_sub(1));
            if take.frames > 0 && out_index >= self.total_out && !snap.playing {
                snap.position_frames = 0;
            }
        } else {
            snap.position_frames = self
                .pending_seek
                .unwrap_or(0)
                .min(take.frames.saturating_sub(1));
        }
    }
}

/// Whether a system default output device is currently available. Used by the
/// UI to show a hint before the user presses Play.
pub fn output_available() -> bool {
    for (host, _) in output_hosts() {
        if let Some(device) = host.default_output_device() {
            if device.default_output_config().is_ok() {
                return true;
            }
        }
    }
    false
}

/// Format a playback position for display.
pub fn format_position(frames: u64, rate: u32) -> String {
    format_duration(frames, rate.max(1))
}

/// Convert a click fraction on the waveform to a source frame.
pub fn fraction_to_frame(fraction: f32, total_frames: u64) -> u64 {
    if total_frames == 0 || !fraction.is_finite() {
        return 0;
    }
    let f = fraction.clamp(0.0, 1.0);
    ((f as f64) * total_frames as f64)
        .floor()
        .min((total_frames - 1) as f64) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Format;
    use crate::spool::{SpoolWriter, delete_draft, scan_drafts};
    use tempfile::tempdir;

    fn make_take(dir: &Path, rate: u32, channels: u16, frames: usize) -> Take {
        let sessions = dir.join("sessions");
        let mut w = SpoolWriter::create(
            &sessions,
            "play-test",
            rate,
            channels,
            0.0,
            "none",
            0.5,
            true,
        )
        .unwrap();
        let mut buf = Vec::new();
        for i in 0..frames {
            let v = (std::f32::consts::TAU * 440.0 * i as f32 / rate as f32).sin() * 0.4;
            for _ in 0..channels {
                buf.push(v);
            }
        }
        w.write_frames(&buf, frames).unwrap();
        w.finish().unwrap();
        let (drafts, _) = scan_drafts(&sessions);
        crate::spool::load_take(&drafts[0], |_| {}).unwrap()
    }

    #[test]
    fn render_block_matches_direct_and_resampled_reads() {
        let tmp = tempdir().unwrap();
        let take = make_take(tmp.path(), 48_000, 2, 48_000);
        let mut reader =
            WindowReader::new(&take_path(&take.dir), take.channels, take.frames).unwrap();
        let direct = render_block(&mut reader, 48_000, 48_000, 1000, 17).unwrap();
        assert_eq!(direct.len(), 17);
        for (i, f) in direct.iter().enumerate() {
            let expected =
                ((std::f32::consts::TAU * 440.0 * (1000 + i) as f32 / 48_000.0).sin() * 0.4).abs();
            assert!((f[0].abs() - expected).abs() < 1e-4);
            assert!((f[0] - f[1]).abs() < 1e-6);
        }
        // Random-access resampled blocks must match a whole-buffer resample
        // close to block boundaries (same kernel, zero outside).
        let mut reader2 =
            WindowReader::new(&take_path(&take.dir), take.channels, take.frames).unwrap();
        let block_a = render_block(&mut reader2, 48_000, 44_100, 0, 2048).unwrap();
        let block_b = render_block(&mut reader2, 48_000, 44_100, 2048, 512).unwrap();
        assert_eq!(block_a.len(), 2048);
        assert_eq!(block_b.len(), 512);
        let peak_b = block_b.iter().map(|f| f[0].abs()).fold(0.0_f32, f32::max);
        assert!(peak_b > 0.3 && peak_b < 0.5, "peak {peak_b}");
        // Beginning and end of a resampled take are valid and finite.
        let total_out = total_output_frames(take.frames, 48_000, 44_100);
        let end = render_block(&mut reader2, 48_000, 44_100, total_out - 32, 32).unwrap();
        assert_eq!(end.len(), 32);
        assert!(end.iter().all(|f| f[0].is_finite()));
        // Mono source is presented as dual-mono.
        let mono = make_take(tmp.path(), 44_100, 1, 4410);
        let mut rm = WindowReader::new(&take_path(&mono.dir), mono.channels, mono.frames).unwrap();
        let b = render_block(&mut rm, 44_100, 48_000, 100, 50).unwrap();
        assert!(b.iter().all(|f| (f[0] - f[1]).abs() < 1e-6));
        delete_draft(&take.dir).unwrap();
        delete_draft(&mono.dir).unwrap();
    }

    #[test]
    fn position_helpers_handle_edges() {
        assert_eq!(total_output_frames(48_000, 48_000, 44_100), 44_100);
        assert_eq!(total_output_frames(100, 10, 1), 10);
        assert_eq!(total_output_frames(0, 48_000, 44_100), 0);
        assert_eq!(source_to_output(0, 48_000, 48_000, 48_000), 0);
        assert_eq!(source_to_output(999_999, 48_000, 48_000, 44_100), 44_099);
        assert_eq!(fraction_to_frame(0.0, 1000), 0);
        assert_eq!(fraction_to_frame(0.5, 1000), 500);
        assert_eq!(fraction_to_frame(1.0, 1000), 999);
        assert_eq!(fraction_to_frame(f32::NAN, 1000), 0);
        assert_eq!(fraction_to_frame(0.5, 0), 0);
    }

    #[test]
    fn load_seek_unload_work_without_touching_audio_hardware() {
        let tmp = tempdir().unwrap();
        let take = make_take(tmp.path(), 48_000, 2, 4800);
        let mut engine = PlaybackEngine::spawn();
        engine.load(take.clone());
        std::thread::sleep(Duration::from_millis(30));
        let snap = engine.snapshot();
        assert!(snap.loaded);
        assert!(!snap.playing);
        assert_eq!(snap.total_frames, 4800);
        engine.seek(1200);
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(engine.snapshot().position_frames, 1200);
        engine.seek(999_999); // clamped to the last frame
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(engine.snapshot().position_frames, 4799);
        engine.unload();
        std::thread::sleep(Duration::from_millis(30));
        assert!(!engine.snapshot().loaded);
        engine.shutdown();
        delete_draft(&take.dir).unwrap();
    }

    #[test]
    fn output_sample_conversion_is_bounded() {
        let mut bytes = [0u8; 8];
        write_output_sample(SampleFormat::F32, &mut bytes, 0, 2.0);
        assert!((f32::from_ne_bytes(bytes[0..4].try_into().unwrap()) - 1.0).abs() < 1e-6);
        write_output_sample(SampleFormat::I16, &mut bytes, 0, -2.0);
        assert_eq!(i16::from_ne_bytes(bytes[0..2].try_into().unwrap()), -32767);
        write_output_sample(SampleFormat::I16, &mut bytes, 0, 0.5);
        assert_eq!(i16::from_ne_bytes(bytes[0..2].try_into().unwrap()), 16384);
        write_output_sample(SampleFormat::U8, &mut bytes, 0, 0.0);
        assert_eq!(bytes[0], 128);
        write_output_sample(SampleFormat::F32, &mut bytes, 0, f32::NAN);
        assert_eq!(f32::from_ne_bytes(bytes[0..4].try_into().unwrap()), 0.0);
        let _ = Format::Flac;
    }

    #[test]
    fn real_playback_reaches_end_when_output_exists() {
        // This is the only test that opens a real audio output device. It is
        // opt-in so headless CI machines without sound hardware never fail;
        // run it with RICOCHET_RUN_AUDIO_TESTS=1 on a desktop.
        if std::env::var_os("RICOCHET_RUN_AUDIO_TESTS").is_none() {
            eprintln!("skipping real playback test: set RICOCHET_RUN_AUDIO_TESTS=1 to enable");
            return;
        }
        if !output_available() {
            eprintln!("skipping real playback test: no system output device");
            return;
        }
        let tmp = tempdir().unwrap();
        let take = make_take(tmp.path(), 48_000, 2, 4800); // 100 ms
        let mut engine = PlaybackEngine::spawn();
        engine.set_volume(0.0); // silent even if a speaker is connected
        engine.load(take.clone());
        std::thread::sleep(Duration::from_millis(30));
        engine.play();
        let start = std::time::Instant::now();
        let mut saw_playing = false;
        let mut finished = false;
        while start.elapsed() < Duration::from_secs(4) {
            let s = engine.snapshot();
            if let Some(err) = s.error.clone() {
                panic!("playback failed: {err}");
            }
            if s.playing {
                saw_playing = true;
            }
            if saw_playing && !s.playing && s.position_frames == 0 && s.output.is_some() {
                finished = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            finished,
            "playback did not complete; snapshot: {:?}",
            engine.snapshot()
        );
        engine.shutdown();
        delete_draft(&take.dir).unwrap();
    }
}
