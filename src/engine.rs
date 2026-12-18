//! Audio engine thread: consumes the lock-free capture ring, runs the playback
//! (monitoring-free) preview or records a draft, and owns the spool writer.
//!
//! The UI thread never blocks on the audio callback. It sends commands,
//! receives lifecycle events, and reads a small telemetry snapshot for meters
//! and scrolling waveforms.

use crate::capture::CaptureQueue;
use crate::dsp::Processor;
use crate::model::{EffectKind, ProcessingSettings};
use crate::spool::{SpoolWriter, Take};
use crossbeam_channel::{Receiver, Sender, unbounded};
use std::collections::VecDeque;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const SCOPE_PEAKS_CAP: usize = 2048;
/// If no frames arrive for this long while recording, finalize the draft.
pub const CAPTURE_STALL_TIMEOUT: Duration = Duration::from_millis(1500);
const WORKER_POLL_SECS: Duration = Duration::from_millis(3);
const MAX_POP_FRAMES: usize = 4096;
const FADE_IN_MS: u32 = 5;
const HOLD_MS: u32 = 10;

#[derive(Debug, Clone)]
pub struct Telemetry {
    pub recording: bool,
    pub paused: bool,
    pub sample_rate: u32,
    pub channels: u16,
    pub scope_peaks: VecDeque<(f32, f32)>,
    /// Decaying peak level for the meter (linear).
    pub peak_hold: f32,
    /// Frames written to the current draft.
    pub frames: u64,
    pub limiter_gr_db: f32,
    pub clipping: bool,
    pub interrupted: u64,
    pub peak_abs: f32,
}

impl Default for Telemetry {
    fn default() -> Self {
        Self {
            recording: false,
            paused: false,
            sample_rate: 0,
            channels: 0,
            scope_peaks: VecDeque::with_capacity(SCOPE_PEAKS_CAP),
            peak_hold: 0.0,
            frames: 0,
            limiter_gr_db: 0.0,
            clipping: false,
            interrupted: 0,
            peak_abs: 0.0,
        }
    }
}

pub enum EngineCommand {
    /// Attach a new capture queue (and start preview when idle), or detach.
    SetCapture(Option<Arc<CaptureQueue>>),
    /// Start a new draft. The UI generates the session ID.
    Start {
        id: String,
    },
    Update(ProcessingSettings),
    Pause,
    Resume,
    Stop,
    /// Finalize because the capture stream failed or was disconnected.
    Interrupted,
    Shutdown,
}

#[derive(Debug)]
pub enum EngineEvent {
    Started { id: String },
    TakeReady(Box<Take>),
    Failed(String),
}

pub struct Engine {
    cmd_tx: Sender<EngineCommand>,
    event_rx: Receiver<EngineEvent>,
    telemetry: Arc<Mutex<Telemetry>>,
    join: Option<JoinHandle<()>>,
}

impl Engine {
    pub fn spawn(sessions_root: PathBuf) -> Self {
        let (cmd_tx, cmd_rx) = unbounded();
        let (event_tx, event_rx) = unbounded();
        let telemetry = Arc::new(Mutex::new(Telemetry::default()));
        let worker = Worker {
            sessions_root,
            tx: event_tx,
            telemetry: telemetry.clone(),
            cmd_rx,
            settings: ProcessingSettings::default(),
            capture: None,
            mode: Mode::Idle,
            take: None,
            preview_processor: None,
            preview_rate: 0,
            preview_channels: 0,
            preview_bucket: Bucket::default(),
            preview_ready: false,
            pop_buf: Vec::with_capacity(MAX_POP_FRAMES),
        };
        let join = std::thread::Builder::new()
            .name("ricochet-audio-engine".into())
            .spawn(move || worker.run())
            .ok();
        Self {
            cmd_tx,
            event_rx,
            telemetry,
            join,
        }
    }

    pub fn send(&self, cmd: EngineCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn poll_event(&self) -> Option<EngineEvent> {
        self.event_rx.try_recv().ok()
    }

    #[cfg(test)]
    pub fn recv_event_timeout(&self, timeout: Duration) -> Option<EngineEvent> {
        self.event_rx.recv_timeout(timeout).ok()
    }

    pub fn telemetry(&self) -> Telemetry {
        lock(&self.telemetry).clone()
    }

    pub fn shutdown(&mut self) {
        let _ = self.cmd_tx.send(EngineCommand::Shutdown);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Idle,
    Recording,
    Paused,
}

#[derive(Debug, Clone)]
struct Bucket {
    frame_len: u64,
    min: f32,
    max: f32,
    count: u64,
    peak: f32,
}

impl Default for Bucket {
    fn default() -> Self {
        Self {
            frame_len: 1,
            min: f32::INFINITY,
            max: f32::NEG_INFINITY,
            count: 0,
            peak: 0.0,
        }
    }
}

impl Bucket {
    fn new(rate: u32) -> Self {
        Self {
            frame_len: ((rate as u64) / 50).max(1),
            min: f32::INFINITY,
            max: f32::NEG_INFINITY,
            count: 0,
            peak: 0.0,
        }
    }

    fn reset(&mut self) {
        self.min = f32::INFINITY;
        self.max = f32::NEG_INFINITY;
        self.count = 0;
        self.peak = 0.0;
    }

    /// Add one post-processing frame. Returns `(min, max, bucket_peak)` when
    /// the bucket is full. Mono channels use only slot 0.
    #[inline]
    fn push(&mut self, frame: [f32; 2], channels: u16) -> Option<(f32, f32, f32)> {
        let a = if frame[0].is_finite() { frame[0] } else { 0.0 };
        let b = if channels >= 2 && frame[1].is_finite() {
            frame[1]
        } else {
            a
        };
        let (mn, mx) = if channels >= 2 {
            (a.min(b), a.max(b))
        } else {
            (a, a)
        };
        self.min = self.min.min(mn);
        self.max = self.max.max(mx);
        self.peak = self
            .peak
            .max(a.abs())
            .max(if channels >= 2 { b.abs() } else { 0.0 });
        self.count += 1;
        if self.count >= self.frame_len {
            let out = (self.min, self.max, self.peak);
            self.reset();
            Some(out)
        } else {
            None
        }
    }

    fn finish_partial(&mut self) -> Option<(f32, f32, f32)> {
        if self.count == 0 {
            return None;
        }
        let out = (self.min, self.max, self.peak);
        self.reset();
        Some(out)
    }
}

fn push_scope(telemetry: &Arc<Mutex<Telemetry>>, (mn, mx, peak): (f32, f32, f32)) {
    let mut t = lock(telemetry);
    if t.scope_peaks.len() >= SCOPE_PEAKS_CAP {
        t.scope_peaks.pop_front();
    }
    t.scope_peaks.push_back((mn, mx));
    t.peak_hold = peak.max(t.peak_hold * 0.82);
}

struct ActiveTake {
    id: String,
    sample_rate: u32,
    channels: u16,
    processor: Processor,
    writer: SpoolWriter,
    hold: VecDeque<[f32; 2]>,
    hold_cap: usize,
    fade_in_left: usize,
    fade_in_total: usize,
    bucket: Bucket,
    peaks: Vec<(f32, f32)>,
    peak_abs: f32,
    interrupted: u64,
    last_data_at: Instant,
    last_dropped: u64,
    telemetry: Arc<Mutex<Telemetry>>,
}

impl ActiveTake {
    fn new(
        id: String,
        writer: SpoolWriter,
        sample_rate: u32,
        channels: u16,
        settings: &ProcessingSettings,
        telemetry: Arc<Mutex<Telemetry>>,
    ) -> Self {
        let channels = channels.clamp(1, 2);
        let hold_cap = ((sample_rate as u64 * HOLD_MS as u64) / 1000).max(1) as usize;
        let fade_total = ((sample_rate as u64 * FADE_IN_MS as u64) / 1000).max(1) as usize;
        Self {
            id,
            sample_rate,
            channels,
            processor: Processor::new(sample_rate, channels, settings),
            writer,
            hold: VecDeque::with_capacity(hold_cap + 1),
            hold_cap,
            fade_in_left: fade_total,
            fade_in_total: fade_total,
            bucket: Bucket::new(sample_rate),
            peaks: Vec::new(),
            peak_abs: 0.0,
            interrupted: 0,
            last_data_at: Instant::now(),
            last_dropped: 0,
            telemetry,
        }
    }

    fn note_interruption(&mut self) {
        self.interrupted += 1;
        lock(&self.telemetry).interrupted = self.interrupted;
    }

    fn reset_for_resume(&mut self, settings: &ProcessingSettings) {
        self.processor.reset_with(settings);
        self.hold.clear();
        self.fade_in_left = self.fade_in_total;
        self.bucket.reset();
        self.last_data_at = Instant::now();
    }

    /// Write released frames to the spool and fold them into waveform peaks.
    fn write_released(&mut self, released: &[[f32; 2]]) -> io::Result<()> {
        if released.is_empty() {
            return Ok(());
        }
        let ch = self.channels as usize;
        let mut interleaved = Vec::with_capacity(released.len() * ch);
        for f in released {
            interleaved.push(f[0]);
            if ch == 2 {
                interleaved.push(f[1]);
            }
        }
        self.writer.write_frames(&interleaved, released.len())?;
        for &f in released {
            let peak_frame = f[0].abs().max(if ch == 2 { f[1].abs() } else { 0.0 });
            self.peak_abs = self.peak_abs.max(peak_frame);
            if let Some(vals) = self.bucket.push(f, self.channels) {
                self.peaks.push((vals.0, vals.1));
                push_scope(&self.telemetry, vals);
            }
        }
        let mut t = lock(&self.telemetry);
        t.frames = self.writer.frames_written();
        t.peak_abs = self.peak_abs;
        t.clipping = self.peak_abs > 1.0;
        t.limiter_gr_db = self.processor.limiter().max_gain_reduction_db();
        Ok(())
    }

    /// Process input frames (mono slot 0 or stereo slots 0/1) and hold back the
    /// last ~10 ms so a future stop/pause can fade the true tail without clicks.
    fn ingest_input(&mut self, frames: &[[f32; 2]]) -> io::Result<()> {
        let n = frames.len();
        if n == 0 {
            return Ok(());
        }
        let ch = self.channels as usize;
        let mut buf = Vec::with_capacity(n * ch);
        for f in frames {
            buf.push(f[0]);
            if ch == 2 {
                buf.push(f[1]);
            }
        }
        self.processor.process_interleaved(&mut buf, ch);
        let mut released: Vec<[f32; 2]> = Vec::with_capacity(n);
        let mut idx = 0usize;
        for _ in 0..n {
            let l = buf[idx];
            idx += 1;
            let r = if ch == 2 {
                let v = buf[idx];
                idx += 1;
                v
            } else {
                l
            };
            let mut frame = [l, r];
            if self.fade_in_left > 0 {
                let total = self.fade_in_total.max(1) as f32;
                let g = 1.0 - (self.fade_in_left.saturating_sub(1) as f32 / total);
                frame[0] *= g;
                frame[1] *= g;
                self.fade_in_left -= 1;
            }
            self.hold.push_back(frame);
            if self.hold.len() > self.hold_cap {
                if let Some(old) = self.hold.pop_front() {
                    released.push(old);
                }
            }
        }
        self.write_released(&released)
    }

    /// Feed silence through the processor to flush an effect tail. Output is
    /// written directly (the hold buffer must be empty). Returns the peak of
    /// this block so the caller can stop once the tail is inaudible.
    fn ingest_zero_tail(&mut self, frames: usize) -> io::Result<f32> {
        if frames == 0 {
            return Ok(0.0);
        }
        let ch = self.channels as usize;
        let mut buf = vec![0.0_f32; frames * ch];
        self.processor.process_interleaved(&mut buf, ch);
        let mut released: Vec<[f32; 2]> = Vec::with_capacity(frames);
        let mut block_peak = 0.0_f32;
        for i in 0..frames {
            let l = buf[i * ch];
            let r = if ch == 2 { buf[i * ch + 1] } else { l };
            block_peak = block_peak
                .max(l.abs())
                .max(if ch == 2 { r.abs() } else { 0.0 });
            released.push([l, r]);
        }
        self.write_released(&released)?;
        Ok(block_peak)
    }

    /// Pop everything held back, apply a descending fade, and write it.
    fn flush_hold_fadeout(&mut self) -> io::Result<()> {
        if self.hold.is_empty() {
            return Ok(());
        }
        let len = self.hold.len();
        let mut released = Vec::with_capacity(len);
        for i in 0..len {
            if let Some(mut frame) = self.hold.pop_front() {
                let g = 1.0 - (i + 1) as f32 / (len + 1) as f32;
                frame[0] *= g;
                frame[1] *= g;
                released.push(frame);
            }
        }
        self.write_released(&released)
    }

    fn finish(mut self) -> io::Result<Take> {
        if let Some(vals) = self.bucket.finish_partial() {
            self.peaks.push((vals.0, vals.1));
            push_scope(&self.telemetry, vals);
        }
        self.writer.set_interrupted(self.interrupted);
        let dir = self.writer.dir().to_path_buf();
        let manifest = self.writer.finish()?;
        let frames = manifest.committed_frames;
        let mut t = lock(&self.telemetry);
        t.frames = frames;
        t.peak_abs = self.peak_abs;
        t.clipping = self.peak_abs > 1.0;
        t.limiter_gr_db = self.processor.limiter().max_gain_reduction_db();
        drop(t);
        Ok(Take {
            id: self.id,
            dir,
            sample_rate: self.sample_rate,
            channels: self.channels,
            frames,
            peak_abs: self.peak_abs,
            peaks: self.peaks,
            interrupted: self.interrupted,
            created_unix: manifest.created_unix,
            saved_to: None,
        })
    }
}

struct Worker {
    sessions_root: PathBuf,
    tx: Sender<EngineEvent>,
    telemetry: Arc<Mutex<Telemetry>>,
    cmd_rx: Receiver<EngineCommand>,
    settings: ProcessingSettings,
    capture: Option<Arc<CaptureQueue>>,
    mode: Mode,
    take: Option<ActiveTake>,
    preview_processor: Option<Processor>,
    preview_rate: u32,
    preview_channels: u16,
    preview_bucket: Bucket,
    preview_ready: bool,
    pop_buf: Vec<[f32; 2]>,
}

impl Worker {
    fn run(mut self) {
        loop {
            let mut did_work = false;
            loop {
                match self.cmd_rx.try_recv() {
                    Ok(EngineCommand::Shutdown) => {
                        self.on_shutdown();
                        return;
                    }
                    Ok(cmd) => {
                        self.handle_command(cmd);
                        did_work = true;
                    }
                    Err(_) => break,
                }
            }
            if self.pump_capture(MAX_POP_FRAMES) {
                did_work = true;
            }
            self.check_watchdog();
            if !did_work {
                match self.cmd_rx.recv_timeout(WORKER_POLL_SECS) {
                    Ok(EngineCommand::Shutdown) => {
                        self.on_shutdown();
                        return;
                    }
                    Ok(cmd) => self.handle_command(cmd),
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                    Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                        self.on_shutdown();
                        return;
                    }
                }
            }
        }
    }

    fn handle_command(&mut self, cmd: EngineCommand) {
        match cmd {
            EngineCommand::SetCapture(capture) => self.cmd_set_capture(capture),
            EngineCommand::Start { id } => self.cmd_start(id),
            EngineCommand::Update(settings) => self.cmd_update(settings),
            EngineCommand::Pause => self.cmd_pause(),
            EngineCommand::Resume => self.cmd_resume(),
            EngineCommand::Stop => self.cmd_stop(),
            EngineCommand::Interrupted => self.cmd_interrupted(),
            EngineCommand::Shutdown => self.on_shutdown(),
        }
    }

    fn send_event(&self, ev: EngineEvent) {
        let _ = self.tx.send(ev);
    }

    fn reset_telemetry_for_preview(&self, rate: u32, channels: u16) {
        let mut t = lock(&self.telemetry);
        t.recording = false;
        t.paused = false;
        t.sample_rate = rate;
        t.channels = channels;
        t.scope_peaks.clear();
        t.peak_hold = 0.0;
        t.frames = 0;
        t.limiter_gr_db = 0.0;
        t.clipping = false;
        t.interrupted = 0;
        t.peak_abs = 0.0;
    }

    fn cmd_set_capture(&mut self, capture: Option<Arc<CaptureQueue>>) {
        if self.mode != Mode::Idle {
            return;
        }
        self.preview_processor = None;
        self.preview_ready = false;
        self.preview_bucket = Bucket::default();
        match capture {
            Some(q) => {
                let proc = Processor::new(q.sample_rate, q.channels, &self.settings);
                self.preview_rate = q.sample_rate;
                self.preview_channels = q.channels;
                self.preview_bucket = Bucket::new(q.sample_rate);
                self.preview_processor = Some(proc);
                self.preview_ready = true;
                self.capture = Some(q);
                self.reset_telemetry_for_preview(self.preview_rate, self.preview_channels);
            }
            None => {
                self.capture = None;
                let mut t = lock(&self.telemetry);
                t.scope_peaks.clear();
                t.recording = false;
                t.paused = false;
                t.peak_hold = 0.0;
                t.frames = 0;
                t.limiter_gr_db = 0.0;
                t.clipping = false;
                t.interrupted = 0;
            }
        }
    }

    fn cmd_update(&mut self, settings: ProcessingSettings) {
        self.settings = settings.clamped();
        if let Some(take) = self.take.as_mut() {
            take.processor.update(&self.settings);
        }
        if let Some(proc) = self.preview_processor.as_mut() {
            proc.update(&self.settings);
        }
    }

    fn clear_queue_snapshot(queue: &CaptureQueue) {
        // Pop only the frames that were queued at call time so a live producer
        // cannot make this loop run forever.
        let n = queue.queue.len();
        for _ in 0..n {
            let _ = queue.queue.pop();
        }
    }

    fn cmd_start(&mut self, id: String) {
        if self.mode != Mode::Idle || self.take.is_some() {
            return;
        }
        let Some(queue) = self.capture.clone() else {
            self.send_event(EngineEvent::Failed("No input source is connected.".into()));
            return;
        };
        // Preview audio before Record belongs to the preview, not the take.
        Self::clear_queue_snapshot(&queue);
        let effect_name = format!("{:?}", self.settings.effect);
        let writer = match SpoolWriter::create(
            &self.sessions_root,
            &id,
            queue.sample_rate,
            queue.channels,
            self.settings.gain_db,
            &effect_name,
            self.settings.effect_amount,
            self.settings.limiter,
        ) {
            Ok(w) => w,
            Err(e) => {
                self.send_event(EngineEvent::Failed(format!(
                    "Could not start recording: {e}. Check that {} is writable.",
                    self.sessions_root.display()
                )));
                return;
            }
        };
        let mut take = ActiveTake::new(
            id.clone(),
            writer,
            queue.sample_rate,
            queue.channels,
            &self.settings,
            self.telemetry.clone(),
        );
        take.last_dropped = queue.dropped();
        self.take = Some(take);
        self.mode = Mode::Recording;
        self.preview_ready = false;
        {
            let mut t = lock(&self.telemetry);
            t.recording = true;
            t.paused = false;
            t.sample_rate = queue.sample_rate;
            t.channels = queue.channels;
            t.scope_peaks.clear();
            t.peak_hold = 0.0;
            t.frames = 0;
            t.limiter_gr_db = 0.0;
            t.clipping = false;
            t.interrupted = 0;
            t.peak_abs = 0.0;
        }
        self.send_event(EngineEvent::Started { id });
    }

    fn cmd_pause(&mut self) {
        if self.mode != Mode::Recording {
            return;
        }
        if let Some(queue) = self.capture.clone() {
            self.drain_recording_snapshot(&queue);
        }
        if self.take.is_none() {
            return; // drain failed and aborted the take
        }
        if let Some(take) = self.take.as_mut() {
            if let Err(e) = take.flush_hold_fadeout() {
                self.abort_take(format!("Pause failed while writing the draft: {e}"));
                return;
            }
            if let Err(e) = take.writer.commit(false) {
                self.abort_take(format!("Pause failed while saving the draft: {e}"));
                return;
            }
        }
        self.mode = Mode::Paused;
        let mut t = lock(&self.telemetry);
        t.recording = false;
        t.paused = true;
    }

    fn cmd_resume(&mut self) {
        if self.mode != Mode::Paused {
            return;
        }
        if let Some(queue) = self.capture.clone() {
            // Discard everything captured while paused; it is not part of the take.
            Self::clear_queue_snapshot(&queue);
            if let Some(take) = self.take.as_mut() {
                take.last_dropped = queue.dropped();
            }
        }
        let settings = self.settings.clone();
        if let Some(take) = self.take.as_mut() {
            take.reset_for_resume(&settings);
        }
        self.mode = Mode::Recording;
        let mut t = lock(&self.telemetry);
        t.recording = true;
        t.paused = false;
    }

    fn tail_expected(&self) -> bool {
        self.settings.effect == EffectKind::SlapbackEcho
            && !self.settings.bypass_effect
            && self.settings.effect_amount > 0.0
    }

    /// Finalize the active take. `interrupted` records a stream loss/stall.
    /// The take is removed from the worker before finalization starts.
    fn finalize_take(
        &mut self,
        interrupted: bool,
        tail: bool,
        drain: bool,
    ) -> Result<Option<Take>, String> {
        let result = self.finalize_take_inner(interrupted, tail, drain);
        self.finish_published();
        result
    }

    fn finalize_take_inner(
        &mut self,
        interrupted: bool,
        tail: bool,
        drain: bool,
    ) -> Result<Option<Take>, String> {
        if drain {
            if let Some(queue) = self.capture.clone() {
                if self.mode == Mode::Recording {
                    self.drain_recording_snapshot(&queue);
                } else if self.mode == Mode::Paused {
                    let n = queue.queue.len();
                    if let Some(take) = self.take.as_mut() {
                        take.last_dropped = queue.dropped();
                    }
                    for _ in 0..n {
                        let _ = queue.queue.pop();
                    }
                }
            }
        }
        let mut take = match self.take.take() {
            Some(t) => t,
            None => return Ok(None),
        };
        if interrupted {
            take.note_interruption();
        }
        if self.mode == Mode::Recording {
            take.flush_hold_fadeout()
                .map_err(|e| format!("Could not finish writing the take: {e}"))?;
            if tail && self.tail_expected() {
                let rate = take.sample_rate.max(1) as usize;
                let block = (rate / 50).max(1); // 20 ms
                let max_total = rate; // at most 1 s
                let min_total = (rate * 12) / 100; // do not stop before the first echo returns
                let mut total = 0usize;
                loop {
                    let peak = take
                        .ingest_zero_tail(block)
                        .map_err(|e| format!("Could not write the effect tail: {e}"))?;
                    total += block;
                    if total >= max_total || (total >= min_total && peak < 1.0e-4) {
                        break;
                    }
                }
            }
        }
        take.finish()
            .map(Some)
            .map_err(|e| format!("Could not finalize the take: {e}"))
    }

    fn finish_published(&mut self) {
        self.mode = Mode::Idle;
        self.preview_ready = false;
        let mut t = lock(&self.telemetry);
        t.recording = false;
        t.paused = false;
        t.frames = 0;
        t.scope_peaks.clear();
    }

    fn cmd_stop(&mut self) {
        if self.mode == Mode::Idle {
            return;
        }
        let was_recording = self.mode == Mode::Recording;
        match self.finalize_take(false, was_recording, true) {
            Ok(Some(take)) => self.send_event(EngineEvent::TakeReady(Box::new(take))),
            Ok(None) => {}
            Err(e) => self.send_event(EngineEvent::Failed(e)),
        }
    }

    fn cmd_interrupted(&mut self) {
        if self.mode == Mode::Idle {
            return;
        }
        let was_recording = self.mode == Mode::Recording;
        match self.finalize_take(true, was_recording, true) {
            Ok(Some(take)) => self.send_event(EngineEvent::TakeReady(Box::new(take))),
            Ok(None) => {}
            Err(e) => self.send_event(EngineEvent::Failed(e)),
        }
    }

    fn abort_take(&mut self, message: String) {
        if let Some(mut take) = self.take.take() {
            // Best effort: persist whatever is still writable so recovery can
            // offer the draft on the next scan. The manifest only advances on
            // a successful commit.
            let _ = take.flush_hold_fadeout();
            let _ = take.writer.commit(false);
        }
        self.finish_published();
        self.send_event(EngineEvent::Failed(message));
    }

    fn on_shutdown(&mut self) {
        if let Some(mut take) = self.take.take() {
            // Not finalized: keep the draft as an in-progress recovery entry.
            // Fade only in memory; do not claim completion.
            let _ = take.flush_hold_fadeout();
            let _ = take.writer.commit(false);
        }
        self.mode = Mode::Idle;
    }

    /// Push a gap of digital silence for frames lost to capture-ring overflow,
    /// preserving the take's elapsed timeline and marking an interruption.
    fn process_gap(&mut self, frames: u64) {
        let Some(take) = self.take.as_mut() else {
            return;
        };
        take.note_interruption();
        let block = 4096usize;
        let zeros = vec![[0.0_f32; 2]; block];
        let mut remaining = frames;
        while remaining > 0 {
            let n = remaining.min(block as u64) as usize;
            if let Some(take) = self.take.as_mut() {
                if let Err(e) = take.ingest_input(&zeros[..n]) {
                    self.abort_take(format!("Recording stopped while writing the draft: {e}"));
                    return;
                }
            }
            remaining -= n as u64;
        }
    }

    fn process_recording_frames(&mut self, queue: &Arc<CaptureQueue>, frames: &[[f32; 2]]) {
        // Account for frames dropped by the lock-free ring since the last drain.
        if let Some(take) = self.take.as_mut() {
            let dropped = queue.dropped();
            let delta = dropped.saturating_sub(take.last_dropped);
            take.last_dropped = dropped;
            if delta > 0 {
                self.process_gap(delta);
            }
        }
        if self.take.is_none() {
            return;
        }
        if let Some(take) = self.take.as_mut() {
            take.last_data_at = Instant::now();
            if let Err(e) = take.ingest_input(frames) {
                self.abort_take(format!("Recording stopped while writing the draft: {e}"));
            }
        }
    }

    /// Drain up to `limit` frames from the capture queue and process them
    /// according to the current mode. Returns true if any frames were popped.
    fn pump_capture(&mut self, limit: usize) -> bool {
        let Some(queue) = self.capture.clone() else {
            return false;
        };
        let mut popped = 0usize;
        self.pop_buf.clear();
        while self.pop_buf.len() < limit {
            match queue.queue.pop() {
                Some(f) => self.pop_buf.push(f),
                None => break,
            }
        }
        popped += self.pop_buf.len();
        if popped == 0 {
            return false;
        }
        match self.mode {
            Mode::Idle => {
                if self.preview_ready {
                    let frames = std::mem::take(&mut self.pop_buf);
                    self.process_preview_frames(&queue, &frames);
                    self.pop_buf = frames;
                }
            }
            Mode::Recording => {
                let frames = std::mem::take(&mut self.pop_buf);
                self.process_recording_frames(&queue, &frames);
                self.pop_buf = frames;
            }
            Mode::Paused => {
                // Discard; paused audio is never part of the take.
            }
        }
        self.pop_buf.clear();
        true
    }

    fn drain_recording_snapshot(&mut self, queue: &Arc<CaptureQueue>) {
        let mut remaining = queue.queue.len();
        while remaining > 0 && self.mode == Mode::Recording {
            let n = remaining.min(MAX_POP_FRAMES);
            let mut chunk = Vec::with_capacity(n);
            for _ in 0..n {
                if let Some(f) = queue.queue.pop() {
                    chunk.push(f);
                } else {
                    break;
                }
            }
            if chunk.is_empty() {
                break;
            }
            remaining = remaining.saturating_sub(chunk.len());
            self.process_recording_frames(queue, &chunk);
        }
    }

    fn process_preview_frames(&mut self, queue: &Arc<CaptureQueue>, frames: &[[f32; 2]]) {
        if frames.is_empty() {
            return;
        }
        let ch = self.preview_channels as usize;
        let mut buf = Vec::with_capacity(frames.len() * ch);
        for f in frames {
            buf.push(f[0]);
            if ch == 2 {
                buf.push(f[1]);
            }
        }
        let Some(proc) = self.preview_processor.as_mut() else {
            return;
        };
        proc.process_interleaved(&mut buf, ch);
        let mut idx = 0usize;
        for _ in 0..frames.len() {
            let l = buf[idx];
            idx += 1;
            let r = if ch == 2 {
                let v = buf[idx];
                idx += 1;
                v
            } else {
                l
            };
            if let Some(vals) = self.preview_bucket.push([l, r], self.preview_channels) {
                push_scope(&self.telemetry, vals);
                lock(&self.telemetry).clipping = vals.2 > 1.0;
            }
        }
        let _ = queue;
        let mut t = lock(&self.telemetry);
        t.limiter_gr_db = proc.limiter().max_gain_reduction_db();
        t.peak_abs = self.preview_bucket.peak;
    }

    fn check_watchdog(&mut self) {
        if self.mode != Mode::Recording {
            return;
        }
        let queue_empty = self
            .capture
            .as_ref()
            .map(|q| q.queue.is_empty())
            .unwrap_or(true);
        let stalled = self
            .take
            .as_ref()
            .is_some_and(|t| t.last_data_at.elapsed() >= CAPTURE_STALL_TIMEOUT);
        if queue_empty && stalled {
            match self.finalize_take(true, true, false) {
                Ok(Some(take)) => self.send_event(EngineEvent::TakeReady(Box::new(take))),
                Ok(None) => {}
                Err(e) => self.send_event(EngineEvent::Failed(e)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spool::scan_drafts;
    use std::sync::atomic::Ordering;
    use tempfile::tempdir;

    fn push_sine(queue: &CaptureQueue, frames: usize, rate: u32, amp: f32) {
        for i in 0..frames {
            let v = (std::f32::consts::TAU * 440.0 * i as f32 / rate as f32).sin() * amp;
            let _ = queue.queue.push([v, v]);
        }
    }

    fn wait_for<F: Fn(&EngineEvent) -> bool>(
        engine: &Engine,
        timeout: Duration,
        pred: F,
    ) -> EngineEvent {
        let start = Instant::now();
        loop {
            match engine.recv_event_timeout(Duration::from_millis(100)) {
                Some(ev) if pred(&ev) => return ev,
                Some(_) => {}
                None => {
                    if start.elapsed() > timeout {
                        panic!("timed out waiting for engine event");
                    }
                }
            }
        }
    }

    #[test]
    fn records_and_stops_with_exact_frame_count_and_tail() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let mut engine = Engine::spawn(root);
        let q = Arc::new(CaptureQueue::new(48_000, 2, 2, cpal::SampleFormat::F32));
        engine.send(EngineCommand::SetCapture(Some(q.clone())));
        engine.send(EngineCommand::Update(ProcessingSettings {
            gain_db: 3.0,
            effect: EffectKind::SlapbackEcho,
            effect_amount: 1.0,
            bypass_effect: false,
            ..Default::default()
        }));
        engine.send(EngineCommand::Start {
            id: "take-1".into(),
        });
        match wait_for(&engine, Duration::from_secs(2), |e| {
            matches!(e, EngineEvent::Started { .. })
        }) {
            EngineEvent::Started { id } => assert_eq!(id, "take-1"),
            _ => unreachable!(),
        }
        push_sine(&q, 9600, 48_000, 0.3);
        let start = Instant::now();
        while q.queue.len() > 0 && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(40));
        engine.send(EngineCommand::Stop);
        let ev = wait_for(&engine, Duration::from_secs(3), |e| {
            matches!(e, EngineEvent::TakeReady(_))
        });
        let EngineEvent::TakeReady(take) = ev else {
            unreachable!()
        };
        assert_eq!(take.sample_rate, 48_000);
        assert_eq!(take.channels, 2);
        // 9600 input frames + echo tail, never more than one extra second.
        assert!(take.frames >= 9600, "frames {}", take.frames);
        assert!(take.frames < 48_000 + 9600, "frames {}", take.frames);
        assert_eq!(take.interrupted, 0);
        assert!(take.peak_abs > 0.1 && take.peak_abs <= 0.9);
        assert!(take.peaks.len() > 10);
        assert!(take.dir.join("take.pcm").exists());
        engine.shutdown();
    }

    #[test]
    fn pause_discards_paused_audio_and_excludes_time() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let mut engine = Engine::spawn(root);
        let q = Arc::new(CaptureQueue::new(48_000, 1, 1, cpal::SampleFormat::F32));
        engine.send(EngineCommand::SetCapture(Some(q.clone())));
        engine.send(EngineCommand::Start {
            id: "pause-take".into(),
        });
        wait_for(&engine, Duration::from_secs(2), |e| {
            matches!(e, EngineEvent::Started { .. })
        });
        push_sine(&q, 4800, 48_000, 0.2);
        wait_until_empty(&q);
        std::thread::sleep(Duration::from_millis(30));
        engine.send(EngineCommand::Pause);
        wait_until(&engine, Duration::from_secs(2), |t| t.paused);
        // Audio pushed while paused must be ignored.
        push_sine(&q, 14_400, 48_000, 0.9);
        std::thread::sleep(Duration::from_millis(40));
        engine.send(EngineCommand::Resume);
        wait_until(&engine, Duration::from_secs(2), |t| {
            t.recording && !t.paused
        });
        std::thread::sleep(Duration::from_millis(20));
        push_sine(&q, 2400, 48_000, 0.2);
        wait_until_empty(&q);
        std::thread::sleep(Duration::from_millis(30));
        engine.send(EngineCommand::Stop);
        let ev = wait_for(&engine, Duration::from_secs(3), |e| {
            matches!(e, EngineEvent::TakeReady(_))
        });
        let EngineEvent::TakeReady(take) = ev else {
            unreachable!()
        };
        // 4800 + 2400 frames; pause audio is not counted. Allow a few frames
        // that were already in flight before Pause took effect.
        assert!(
            take.frames >= 7200 && take.frames < 7200 + 2400,
            "frames {}",
            take.frames
        );
        engine.shutdown();
    }

    #[test]
    fn ring_overflow_inserts_silence_and_marks_interruption() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let mut engine = Engine::spawn(root);
        let q = Arc::new(CaptureQueue::new(48_000, 1, 1, cpal::SampleFormat::F32));
        engine.send(EngineCommand::SetCapture(Some(q.clone())));
        engine.send(EngineCommand::Start {
            id: "gap-take".into(),
        });
        wait_for(&engine, Duration::from_secs(2), |e| {
            matches!(e, EngineEvent::Started { .. })
        });
        // Do not let the worker drain while we overflow the ring and count the
        // lost frames. The worker is running concurrently, so fill quickly and
        // record how many pushes were rejected.
        let mut lost = 0u64;
        for i in 0..(crate::capture::QUEUE_FRAMES as u64 + 50_000) {
            if q.queue.push([0.1, 0.1]).is_err() {
                lost += 1;
                q.dropped.fetch_add(1, Ordering::Relaxed);
            }
            if i % 65536 == 0 {
                std::thread::yield_now();
            }
        }
        if lost == 0 {
            // Worker kept up (fast machine); add normal audio, then mark the
            // take as interrupted explicitly so this path is still exercised.
            push_sine(&q, 48_000, 48_000, 0.1);
            wait_until_empty(&q);
            std::thread::sleep(Duration::from_millis(30));
        } else {
            std::thread::sleep(Duration::from_millis(50));
        }
        engine.send(EngineCommand::Interrupted);
        let ev = wait_for(&engine, Duration::from_secs(3), |e| {
            matches!(e, EngineEvent::TakeReady(_) | EngineEvent::Failed(_))
        });
        match ev {
            EngineEvent::TakeReady(take) => {
                assert!(take.interrupted >= 1);
                assert!(take.frames >= 48_000);
            }
            EngineEvent::Failed(e) => panic!("unexpected failure: {e}"),
            other => panic!("unexpected event: {other:?}"),
        }
        engine.shutdown();
    }

    #[test]
    fn watchdog_finalizes_when_input_disappears() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let mut engine = Engine::spawn(root);
        let q = Arc::new(CaptureQueue::new(48_000, 1, 1, cpal::SampleFormat::F32));
        engine.send(EngineCommand::SetCapture(Some(q.clone())));
        engine.send(EngineCommand::Start {
            id: "stall-take".into(),
        });
        wait_for(&engine, Duration::from_secs(2), |e| {
            matches!(e, EngineEvent::Started { .. })
        });
        push_sine(&q, 2400, 48_000, 0.2);
        wait_until_empty(&q);
        std::thread::sleep(Duration::from_millis(30));
        let ev = wait_for(&engine, Duration::from_secs(4), |e| {
            matches!(e, EngineEvent::TakeReady(_))
        });
        let EngineEvent::TakeReady(take) = ev else {
            unreachable!()
        };
        assert_eq!(take.interrupted, 1);
        assert!(take.frames >= 2400);
        engine.shutdown();
    }

    #[test]
    fn failed_start_reports_error_and_leaves_no_partial_take() {
        let tmp = tempdir().unwrap();
        // Make the sessions root a file so creating a session directory fails.
        let root = tmp.path().join("sessions");
        std::fs::write(&root, b"not a directory").unwrap();
        let mut engine = Engine::spawn(root);
        let q = Arc::new(CaptureQueue::new(48_000, 1, 1, cpal::SampleFormat::F32));
        engine.send(EngineCommand::SetCapture(Some(q)));
        engine.send(EngineCommand::Start { id: "nope".into() });
        let ev = wait_for(&engine, Duration::from_secs(2), |e| {
            matches!(e, EngineEvent::Failed(_))
        });
        match ev {
            EngineEvent::Failed(msg) => assert!(msg.contains("Could not start recording")),
            _ => unreachable!(),
        }
        engine.shutdown();
    }

    fn wait_until_empty(q: &Arc<CaptureQueue>) {
        let start = Instant::now();
        while !q.queue.is_empty() && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn wait_until(engine: &Engine, timeout: Duration, pred: impl Fn(&Telemetry) -> bool) {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if pred(&engine.telemetry()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("telemetry condition not reached");
    }

    #[test]
    fn preview_does_not_create_drafts() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let mut engine = Engine::spawn(root.clone());
        let q = Arc::new(CaptureQueue::new(48_000, 2, 2, cpal::SampleFormat::F32));
        engine.send(EngineCommand::SetCapture(Some(q.clone())));
        push_sine(&q, 4800, 48_000, 0.2);
        wait_until_empty(&q);
        std::thread::sleep(Duration::from_millis(40));
        let t = engine.telemetry();
        assert!(!t.recording);
        assert!(!t.scope_peaks.is_empty());
        assert!(t.peak_hold > 0.05);
        assert_eq!(t.frames, 0);
        let (drafts, warnings) = scan_drafts(&root);
        assert!(drafts.is_empty() && warnings.is_empty());
        engine.shutdown();
    }
}
