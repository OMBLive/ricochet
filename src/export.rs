//! Export a draft take to WAV, FLAC, MP3 or Ogg Opus.
//!
//! Export is streaming: the spool is read in bounded blocks, optionally
//! downmixed and resampled, then passed to an encoder. Output always goes to a
//! caller-supplied `.part` path; on any error or cancellation that part file is
//! removed and the draft is left untouched.

use crate::model::{
    Format, PresetKind, WAV_MAX_DATA_BYTES, normalization_gain, preset_spec, target_channels,
    target_rate, wav_data_bytes,
};
use crate::resample::SincResampler;
use crate::spool::{Take, take_path};
use std::ffi::{CString, c_char, c_int, c_void};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

const READ_BLOCK_FRAMES: usize = 8192;

#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error("Export cancelled.")]
    Cancelled,
    #[error("{0}")]
    Invalid(String),
    #[error("File error: {0}")]
    Io(#[from] io::Error),
    #[error("Encoder error: {0}")]
    Encoder(String),
}

#[derive(Debug, Clone)]
pub struct ExportOptions {
    pub format: Format,
    pub preset: PresetKind,
    pub downmix: bool,
    /// Peak-normalize the take to -1 dBFS (capped at +30 dB of boost).
    pub normalize: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportPlan {
    pub sample_rate: u32,
    pub channels: u8,
    pub bits: Option<u8>,
    pub estimated_frames: u64,
    pub summary: String,
}

#[derive(Debug, Clone)]
pub struct ExportOutcome {
    pub format: Format,
    pub preset: PresetKind,
    pub frames_written: u64,
    pub sample_rate: u32,
    pub channels: u8,
    pub bytes_written: u64,
    pub part_path: std::path::PathBuf,
}

/// Compute the exact output parameters and reject exports that cannot succeed.
pub fn plan_export(take: &Take, opts: &ExportOptions) -> Result<ExportPlan, ExportError> {
    if take.frames == 0 {
        return Err(ExportError::Invalid(
            "Nothing was recorded. There is no audio to save.".into(),
        ));
    }
    if take.sample_rate == 0 || !(1..=2).contains(&take.channels) {
        return Err(ExportError::Invalid(
            "This draft has an unsupported audio format.".into(),
        ));
    }
    if !opts.format.presets().contains(&opts.preset) {
        return Err(ExportError::Invalid(
            "That preset is not available for this format.".into(),
        ));
    }
    let channels = target_channels(take.channels, opts.downmix, opts.format, opts.preset);
    let spec = preset_spec(opts.format, opts.preset, channels);
    let sample_rate = target_rate(take.sample_rate, opts.format, opts.preset);
    let estimated_frames = if sample_rate == take.sample_rate {
        take.frames
    } else {
        ((take.frames as u128 * sample_rate as u128 + take.sample_rate as u128 / 2)
            / take.sample_rate as u128) as u64
    };
    if estimated_frames == 0 {
        return Err(ExportError::Invalid(
            "The take is too short to encode at this preset.".into(),
        ));
    }
    if opts.format == Format::Wav {
        let bits = spec.bits.unwrap_or(16);
        let bytes = wav_data_bytes(take.frames, take.sample_rate, sample_rate, bits, channels);
        if bytes > WAV_MAX_DATA_BYTES {
            return Err(ExportError::Invalid(
                "This take is too large for a standard WAV file (over 4 GiB). Choose FLAC or Opus instead."
                    .into(),
            ));
        }
    }
    Ok(ExportPlan {
        sample_rate,
        channels,
        bits: spec.bits,
        estimated_frames,
        summary: spec.summary.to_string(),
    })
}

fn make_part_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
}

/// Export into `part_path`. On error or cancellation the part file is removed.
/// On success the part file is complete and synced; the caller should rename it
/// into place (and only then mark the draft as saved).
pub fn export_take_to_part(
    take: &Take,
    opts: &ExportOptions,
    part_path: &Path,
    progress: &mut dyn FnMut(f32),
    cancel: &AtomicBool,
) -> Result<ExportOutcome, ExportError> {
    let plan = plan_export(take, opts)?;
    let result = export_inner(take, opts, &plan, part_path, progress, cancel);
    if result.is_err() {
        let _ = fs::remove_file(part_path);
    }
    result
}

fn export_inner(
    take: &Take,
    opts: &ExportOptions,
    plan: &ExportPlan,
    part_path: &Path,
    progress: &mut dyn FnMut(f32),
    cancel: &AtomicBool,
) -> Result<ExportOutcome, ExportError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(ExportError::Cancelled);
    }
    let spec = preset_spec(opts.format, opts.preset, plan.channels);
    let mut encoder = create_encoder(opts.format, opts.preset, plan, &spec, part_path)?;
    let norm_gain = if opts.normalize {
        normalization_gain(take.peak_abs)
    } else {
        1.0
    };

    let src_ch = take.channels as usize;
    let dst_ch = plan.channels as usize;
    let mut reader = BufReader::with_capacity(64 * 1024, File::open(take_path(&take.dir))?);
    let mut in_bytes = vec![0u8; READ_BLOCK_FRAMES * src_ch * 4];
    let mut mapped: Vec<f32> = Vec::with_capacity(READ_BLOCK_FRAMES * dst_ch);
    let mut resampler = if plan.sample_rate != take.sample_rate {
        Some(SincResampler::new(
            plan.channels as u16,
            take.sample_rate,
            plan.sample_rate,
        ))
    } else {
        None
    };

    let mut frames_done: u64 = 0;
    while frames_done < take.frames {
        if cancel.load(Ordering::Relaxed) {
            return Err(ExportError::Cancelled);
        }
        let want_frames = ((take.frames - frames_done) as usize).min(READ_BLOCK_FRAMES);
        let want_bytes = want_frames * src_ch * 4;
        reader.read_exact(&mut in_bytes[..want_bytes])?;

        mapped.clear();
        if src_ch == dst_ch {
            mapped.reserve(want_frames * dst_ch);
            for chunk in in_bytes[..want_bytes].chunks_exact(4) {
                let v = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                let v = if v.is_finite() { v } else { 0.0 };
                mapped.push(v * norm_gain);
            }
        } else {
            // stereo -> mono downmix (the only possible channel reduction)
            for frame in in_bytes[..want_bytes].chunks_exact(8) {
                let l = f32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]);
                let r = f32::from_le_bytes([frame[4], frame[5], frame[6], frame[7]]);
                let l = if l.is_finite() { l } else { 0.0 };
                let r = if r.is_finite() { r } else { 0.0 };
                mapped.push((l + r) * 0.5 * norm_gain);
            }
        }
        frames_done += want_frames as u64;
        let is_last = frames_done >= take.frames;

        if let Some(resampler) = resampler.as_mut() {
            let out = resampler.process(&mapped, is_last);
            encoder.write(&out)?;
            if is_last {
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(ExportError::Cancelled);
                    }
                    let tail = resampler.process(&[], true);
                    let done = resampler.is_done();
                    encoder.write(&tail)?;
                    if done {
                        break;
                    }
                }
            }
        } else {
            encoder.write(&mapped)?;
        }
        progress((frames_done as f32 / take.frames.max(1) as f32).clamp(0.0, 1.0));
    }

    if cancel.load(Ordering::Relaxed) {
        return Err(ExportError::Cancelled);
    }
    encoder.finish()?;
    progress(1.0);
    let bytes_written = fs::metadata(part_path).map(|m| m.len()).unwrap_or(0);
    Ok(ExportOutcome {
        format: opts.format,
        preset: opts.preset,
        frames_written: plan.estimated_frames,
        sample_rate: plan.sample_rate,
        channels: plan.channels,
        bytes_written,
        part_path: part_path.to_path_buf(),
    })
}

// ---------------------------------------------------------------------------
// PCM quantisation shared by WAV and FLAC
// ---------------------------------------------------------------------------

struct TpdfDither {
    state: u64,
}

impl TpdfDither {
    fn new() -> Self {
        Self {
            state: 0x9E37_79B9_7F4A_7C15,
        }
    }

    #[inline]
    fn next_uniform(&mut self) -> f64 {
        // xorshift64*; deterministic so exports are reproducible.
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        let v = x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11;
        (v as f64) / ((1u64 << 53) as f64)
    }

    /// Triangular dither in (-0.5, 0.5) LSB.
    #[inline]
    fn next_lsb(&mut self) -> f64 {
        self.next_uniform() - self.next_uniform()
    }
}

#[inline]
fn quantize(x: f32, bits: u8, dither: &mut TpdfDither) -> i32 {
    let scale = (1u32 << (bits - 1)) as f64;
    let min = -(1i64 << (bits - 1));
    let max = (1i64 << (bits - 1)) - 1;
    let x = if x.is_finite() {
        x.clamp(-1.0, 1.0)
    } else {
        0.0
    } as f64;
    let q = (x * scale + dither.next_lsb()).round() as i64;
    q.clamp(min, max) as i32
}

// ---------------------------------------------------------------------------
// Encoder abstraction
// ---------------------------------------------------------------------------

trait Encoder {
    /// Write interleaved f32 frames at the planned rate/channels.
    fn write(&mut self, interleaved: &[f32]) -> Result<(), ExportError>;
    fn finish(self: Box<Self>) -> Result<(), ExportError>;
}

fn create_encoder(
    format: Format,
    preset: PresetKind,
    plan: &ExportPlan,
    spec: &crate::model::PresetSpec,
    part_path: &Path,
) -> Result<Box<dyn Encoder>, ExportError> {
    match format {
        Format::Wav => Ok(Box::new(WavEncoder::new(
            part_path,
            plan.sample_rate,
            plan.channels,
            spec.bits.unwrap_or(16),
        )?)),
        Format::Flac => Ok(Box::new(FlacEncoder::new(
            part_path,
            plan.sample_rate,
            plan.channels,
            spec.bits.unwrap_or(16),
        )?)),
        Format::Mp3 => Ok(Box::new(Mp3Encoder::new(
            part_path,
            plan.sample_rate,
            plan.channels,
            spec,
        )?)),
        Format::Opus => Ok(Box::new(OpusEncoder::new(
            part_path,
            plan.channels,
            spec,
            preset,
        )?)),
    }
}

// ---------------------------------------------------------------------------
// WAV (RIFF PCM)
// ---------------------------------------------------------------------------

struct WavEncoder {
    writer: BufWriter<File>,
    sample_rate: u32,
    channels: u8,
    bits: u8,
    data_bytes: u64,
    dither: TpdfDither,
}

impl WavEncoder {
    fn new(path: &Path, sample_rate: u32, channels: u8, bits: u8) -> io::Result<Self> {
        if bits != 16 && bits != 24 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unsupported WAV bit depth",
            ));
        }
        let file = make_part_file(path)?;
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        writer.write_all(&[0u8; 44])?; // placeholder for the final RIFF header
        Ok(Self {
            writer,
            sample_rate,
            channels,
            bits,
            data_bytes: 0,
            dither: TpdfDither::new(),
        })
    }

    fn header(&self) -> [u8; 44] {
        let data = self.data_bytes as u32;
        let block_align = self.channels as u16 * ((self.bits as u16 + 7) / 8);
        let byte_rate = self.sample_rate * block_align as u32;
        let mut h = [0u8; 44];
        h[0..4].copy_from_slice(b"RIFF");
        h[4..8].copy_from_slice(&(36u32 + data).to_le_bytes());
        h[8..12].copy_from_slice(b"WAVE");
        h[12..16].copy_from_slice(b"fmt ");
        h[16..20].copy_from_slice(&16u32.to_le_bytes());
        h[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
        h[22..24].copy_from_slice(&(self.channels as u16).to_le_bytes());
        h[24..28].copy_from_slice(&self.sample_rate.to_le_bytes());
        h[28..32].copy_from_slice(&byte_rate.to_le_bytes());
        h[32..34].copy_from_slice(&block_align.to_le_bytes());
        h[34..36].copy_from_slice(&(self.bits as u16).to_le_bytes());
        h[36..40].copy_from_slice(b"data");
        h[40..44].copy_from_slice(&data.to_le_bytes());
        h
    }
}

impl Encoder for WavEncoder {
    fn write(&mut self, interleaved: &[f32]) -> Result<(), ExportError> {
        let ch = self.channels as usize;
        let frames = interleaved.len() / ch;
        let bytes_per_sample = (self.bits as usize + 7) / 8;
        let new_bytes = frames as u64 * ch as u64 * bytes_per_sample as u64;
        if self.data_bytes + new_bytes > WAV_MAX_DATA_BYTES {
            return Err(ExportError::Invalid(
                "Export would exceed the 4 GiB WAV limit. Choose FLAC or Opus instead.".into(),
            ));
        }
        let mut out: Vec<u8> = Vec::with_capacity(new_bytes as usize);
        for &s in &interleaved[..frames * ch] {
            let q = quantize(s, self.bits, &mut self.dither);
            if self.bits == 16 {
                out.extend_from_slice(&(q as i16).to_le_bytes());
            } else {
                let b = q.to_le_bytes();
                out.extend_from_slice(&b[0..3]);
            }
        }
        self.writer.write_all(&out)?;
        self.data_bytes += new_bytes;
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> Result<(), ExportError> {
        self.writer.flush()?;
        let header = self.header();
        let file = self.writer.get_mut();
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&header)?;
        file.sync_all()?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// FLAC (libFLAC stream encoder)
// ---------------------------------------------------------------------------

#[repr(C)]
struct FlacStreamEncoder {
    _private: [u8; 0],
}

type FlacProgressCallback =
    Option<unsafe extern "C" fn(*const FlacStreamEncoder, u64, u64, u32, u32, *mut c_void)>;

#[link(name = "FLAC")]
unsafe extern "C" {
    fn FLAC__stream_encoder_new() -> *mut FlacStreamEncoder;
    fn FLAC__stream_encoder_delete(encoder: *mut FlacStreamEncoder);
    fn FLAC__stream_encoder_set_verify(encoder: *mut FlacStreamEncoder, value: c_int) -> c_int;
    fn FLAC__stream_encoder_set_compression_level(
        encoder: *mut FlacStreamEncoder,
        value: u32,
    ) -> c_int;
    fn FLAC__stream_encoder_set_channels(encoder: *mut FlacStreamEncoder, value: u32) -> c_int;
    fn FLAC__stream_encoder_set_bits_per_sample(
        encoder: *mut FlacStreamEncoder,
        value: u32,
    ) -> c_int;
    fn FLAC__stream_encoder_set_sample_rate(encoder: *mut FlacStreamEncoder, value: u32) -> c_int;
    fn FLAC__stream_encoder_init_file(
        encoder: *mut FlacStreamEncoder,
        filename: *const c_char,
        progress_callback: FlacProgressCallback,
        client_data: *mut c_void,
    ) -> c_int;
    fn FLAC__stream_encoder_process_interleaved(
        encoder: *mut FlacStreamEncoder,
        buffer: *const i32,
        samples: u32,
    ) -> c_int;
    fn FLAC__stream_encoder_finish(encoder: *mut FlacStreamEncoder) -> c_int;
}

struct FlacEncoder {
    encoder: *mut FlacStreamEncoder,
    path: std::path::PathBuf,
    channels: u8,
    bits: u8,
    dither: TpdfDither,
    finished: bool,
}

impl FlacEncoder {
    fn new(path: &Path, sample_rate: u32, channels: u8, bits: u8) -> Result<Self, ExportError> {
        if bits != 16 && bits != 24 {
            return Err(ExportError::Invalid("Unsupported FLAC bit depth.".into()));
        }
        use std::os::unix::ffi::OsStrExt;
        let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
            ExportError::Invalid("Export path contains an unsupported character.".into())
        })?;
        let encoder = unsafe { FLAC__stream_encoder_new() };
        if encoder.is_null() {
            return Err(ExportError::Encoder(
                "Could not create FLAC encoder.".into(),
            ));
        }
        let me = Self {
            encoder,
            path: path.to_path_buf(),
            channels,
            bits,
            dither: TpdfDither::new(),
            finished: false,
        };
        let ok = unsafe {
            FLAC__stream_encoder_set_verify(me.encoder, 0) != 0
                && FLAC__stream_encoder_set_compression_level(me.encoder, 5) != 0
                && FLAC__stream_encoder_set_channels(me.encoder, channels as u32) != 0
                && FLAC__stream_encoder_set_bits_per_sample(me.encoder, bits as u32) != 0
                && FLAC__stream_encoder_set_sample_rate(me.encoder, sample_rate) != 0
        };
        if !ok {
            return Err(ExportError::Encoder(
                "FLAC rejected the output format settings.".into(),
            ));
        }
        let status = unsafe {
            FLAC__stream_encoder_init_file(me.encoder, c_path.as_ptr(), None, std::ptr::null_mut())
        };
        if status != 0 {
            return Err(ExportError::Encoder(format!(
                "FLAC could not create the output file (status {status})."
            )));
        }
        Ok(me)
    }
}

impl Drop for FlacEncoder {
    fn drop(&mut self) {
        if !self.encoder.is_null() {
            if !self.finished {
                unsafe {
                    FLAC__stream_encoder_finish(self.encoder);
                }
            }
            unsafe {
                FLAC__stream_encoder_delete(self.encoder);
            }
            self.encoder = std::ptr::null_mut();
        }
    }
}

impl Encoder for FlacEncoder {
    fn write(&mut self, interleaved: &[f32]) -> Result<(), ExportError> {
        let ch = self.channels as usize;
        let frames = interleaved.len() / ch;
        if frames == 0 {
            return Ok(());
        }
        let mut pcm = Vec::with_capacity(frames * ch);
        for &s in &interleaved[..frames * ch] {
            pcm.push(quantize(s, self.bits, &mut self.dither));
        }
        let ok = unsafe {
            FLAC__stream_encoder_process_interleaved(self.encoder, pcm.as_ptr(), frames as u32)
        };
        if ok == 0 {
            return Err(ExportError::Encoder(
                "FLAC encoding failed (is the disk full?).".into(),
            ));
        }
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> Result<(), ExportError> {
        let ok = unsafe { FLAC__stream_encoder_finish(self.encoder) };
        self.finished = true;
        if ok == 0 {
            return Err(ExportError::Encoder(
                "FLAC could not finalize the file.".into(),
            ));
        }
        if let Ok(file) = OpenOptions::new().write(true).open(&self.path) {
            file.sync_all()?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// MP3 (dynamically linked LAME)
// ---------------------------------------------------------------------------

#[repr(C)]
struct Lame {
    _private: [u8; 0],
}

#[link(name = "mp3lame")]
unsafe extern "C" {
    fn lame_init() -> *mut Lame;
    fn lame_close(gfp: *mut Lame) -> c_int;
    fn lame_set_in_samplerate(gfp: *mut Lame, value: c_int) -> c_int;
    fn lame_set_num_channels(gfp: *mut Lame, value: c_int) -> c_int;
    fn lame_set_mode(gfp: *mut Lame, mode: c_int) -> c_int;
    fn lame_set_brate(gfp: *mut Lame, value: c_int) -> c_int;
    fn lame_set_VBR(gfp: *mut Lame, mode: c_int) -> c_int;
    fn lame_set_VBR_q(gfp: *mut Lame, quality: c_int) -> c_int;
    fn lame_set_quality(gfp: *mut Lame, quality: c_int) -> c_int;
    fn lame_set_write_id3tag_automatic(gfp: *mut Lame, value: c_int);
    fn lame_init_params(gfp: *mut Lame) -> c_int;
    fn lame_encode_buffer_ieee_float(
        gfp: *mut Lame,
        pcm_l: *const f32,
        pcm_r: *const f32,
        nsamples: c_int,
        mp3buf: *mut u8,
        mp3buf_size: c_int,
    ) -> c_int;
    fn lame_encode_flush(gfp: *mut Lame, mp3buf: *mut u8, size: c_int) -> c_int;
}

struct Mp3Encoder {
    gfp: *mut Lame,
    writer: BufWriter<File>,
    channels: u8,
    pending: Vec<f32>,
    left: Vec<f32>,
    right: Vec<f32>,
    out_buf: Vec<u8>,
    finished: bool,
}

const LAME_FRAME: usize = 1152;

impl Mp3Encoder {
    fn new(
        path: &Path,
        sample_rate: u32,
        channels: u8,
        spec: &crate::model::PresetSpec,
    ) -> Result<Self, ExportError> {
        let mono = channels == 1;
        let file = make_part_file(path)?;
        let gfp = unsafe { lame_init() };
        if gfp.is_null() {
            return Err(ExportError::Encoder(
                "Could not initialize the MP3 encoder.".into(),
            ));
        }
        let me = Self {
            gfp,
            writer: BufWriter::with_capacity(64 * 1024, file),
            channels,
            pending: Vec::with_capacity(LAME_FRAME * channels as usize * 2),
            left: Vec::with_capacity(LAME_FRAME),
            right: Vec::with_capacity(LAME_FRAME),
            out_buf: vec![0u8; 16_384],
            finished: false,
        };
        let mut ok = true;
        unsafe {
            ok &= lame_set_in_samplerate(me.gfp, sample_rate as c_int) >= 0;
            ok &= lame_set_num_channels(me.gfp, channels as c_int) >= 0;
            ok &= lame_set_mode(me.gfp, if mono { 3 } else { 1 }) >= 0; // MONO / JOINT_STEREO
            ok &= lame_set_quality(me.gfp, 2) >= 0;
            if let Some(q) = spec.vbr_quality {
                ok &= lame_set_VBR(me.gfp, 4) >= 0; // vbr_mtrh
                ok &= lame_set_VBR_q(me.gfp, q.round() as c_int) >= 0;
            } else {
                ok &= lame_set_VBR(me.gfp, 0) >= 0; // CBR
                ok &= lame_set_brate(me.gfp, spec.bitrate_kbps.unwrap_or(192) as c_int) >= 0;
            }
            lame_set_write_id3tag_automatic(me.gfp, 0);
            if !ok || lame_init_params(me.gfp) < 0 {
                drop(me);
                return Err(ExportError::Encoder(
                    "MP3 encoder rejected the preset settings.".into(),
                ));
            }
        }
        Ok(me)
    }

    fn encode_chunk(&mut self, left: &[f32], right: &[f32]) -> Result<(), ExportError> {
        let n = left.len();
        if n == 0 {
            return Ok(());
        }
        let needed = (1.25 * n as f32) as usize + 7200;
        if self.out_buf.len() < needed {
            self.out_buf.resize(needed, 0);
        }
        let written = unsafe {
            lame_encode_buffer_ieee_float(
                self.gfp,
                left.as_ptr(),
                right.as_ptr(),
                n as c_int,
                self.out_buf.as_mut_ptr(),
                self.out_buf.len() as c_int,
            )
        };
        if written < 0 {
            return Err(ExportError::Encoder(format!(
                "MP3 encoding failed (LAME error {written})."
            )));
        }
        if written > 0 {
            self.writer.write_all(&self.out_buf[..written as usize])?;
        }
        Ok(())
    }

    fn drain_pending(&mut self) -> Result<(), ExportError> {
        let ch = self.channels as usize;
        let frames = self.pending.len() / ch;
        let mut used_frames = 0usize;
        while frames - used_frames >= LAME_FRAME {
            let start = used_frames * ch;
            self.left.clear();
            self.right.clear();
            for i in 0..LAME_FRAME {
                let l = self.pending[start + i * ch].clamp(-1.0, 1.0);
                self.left.push(l);
                if ch == 2 {
                    self.right
                        .push(self.pending[start + i * ch + 1].clamp(-1.0, 1.0));
                }
            }
            let right = if ch == 2 {
                self.right.clone()
            } else {
                self.left.clone()
            };
            let left = self.left.clone();
            self.encode_chunk(&left, &right)?;
            used_frames += LAME_FRAME;
        }
        if used_frames > 0 {
            self.pending.drain(..used_frames * ch);
        }
        Ok(())
    }
}

impl Drop for Mp3Encoder {
    fn drop(&mut self) {
        if !self.gfp.is_null() {
            unsafe {
                lame_close(self.gfp);
            }
            self.gfp = std::ptr::null_mut();
        }
    }
}

impl Encoder for Mp3Encoder {
    fn write(&mut self, interleaved: &[f32]) -> Result<(), ExportError> {
        let ch = self.channels as usize;
        let frames = interleaved.len() / ch;
        self.pending.extend_from_slice(&interleaved[..frames * ch]);
        self.drain_pending()
    }

    fn finish(mut self: Box<Self>) -> Result<(), ExportError> {
        let ch = self.channels as usize;
        let frames = self.pending.len() / ch;
        if frames > 0 {
            self.left.clear();
            self.right.clear();
            for i in 0..frames {
                let l = self.pending[i * ch].clamp(-1.0, 1.0);
                self.left.push(l);
                self.right.push(if ch == 2 {
                    self.pending[i * ch + 1].clamp(-1.0, 1.0)
                } else {
                    l
                });
            }
            let left = self.left.clone();
            let right = self.right.clone();
            self.encode_chunk(&left, &right)?;
            self.pending.clear();
        }
        let written = unsafe {
            lame_encode_flush(
                self.gfp,
                self.out_buf.as_mut_ptr(),
                self.out_buf.len() as c_int,
            )
        };
        if written < 0 {
            return Err(ExportError::Encoder(format!(
                "MP3 finalization failed (LAME error {written})."
            )));
        }
        if written > 0 {
            self.writer.write_all(&self.out_buf[..written as usize])?;
        }
        self.writer.flush()?;
        self.writer.get_ref().sync_all()?;
        let closed = unsafe { lame_close(self.gfp) };
        self.gfp = std::ptr::null_mut();
        self.finished = true;
        if closed != 0 {
            return Err(ExportError::Encoder(
                "MP3 encoder did not close cleanly.".into(),
            ));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Ogg Opus (libopus + pure-Rust Ogg muxing)
// ---------------------------------------------------------------------------

const OPUS_RATE: u32 = 48_000;
const OPUS_FRAME: usize = 960; // 20 ms

struct OpusEncoder {
    encoder: opus::Encoder,
    writer: Option<ogg::PacketWriter<'static, File>>,
    serial: u32,
    channels: u8,
    pre_skip: u16,
    pending: Vec<f32>,
    packet_buf: Vec<u8>,
    last_packet: Option<Vec<u8>>,
    last_absgp: u64,
    total_input_frames: u64,
    encoded_samples: u64,
}

impl OpusEncoder {
    fn new(
        path: &Path,
        channels: u8,
        spec: &crate::model::PresetSpec,
        preset: PresetKind,
    ) -> Result<Self, ExportError> {
        let opus_channels = if channels == 2 {
            opus::Channels::Stereo
        } else {
            opus::Channels::Mono
        };
        let application = if preset == PresetKind::Voice {
            opus::Application::Voip
        } else {
            opus::Application::Audio
        };
        let mut encoder = opus::Encoder::new(OPUS_RATE, opus_channels, application)
            .map_err(|e| ExportError::Encoder(format!("Could not initialize Opus: {e}")))?;
        encoder
            .set_bitrate(opus::Bitrate::Bits(
                spec.bitrate_kbps.unwrap_or(96) as i32 * 1000,
            ))
            .map_err(|e| ExportError::Encoder(format!("Opus bitrate error: {e}")))?;
        encoder
            .set_vbr(true)
            .map_err(|e| ExportError::Encoder(format!("Opus VBR error: {e}")))?;
        let lookahead = encoder
            .get_lookahead()
            .map_err(|e| ExportError::Encoder(format!("Opus lookahead error: {e}")))?;
        let pre_skip = lookahead.clamp(0, u16::MAX as i32) as u16;

        let file = make_part_file(path)?;
        let mut writer = ogg::PacketWriter::new(file);
        let serial = (std::process::id().wrapping_mul(2_654_435_761)
            ^ (crate::spool::now_unix() as u32))
            | 1;

        let mut head = Vec::with_capacity(19);
        head.extend_from_slice(b"OpusHead");
        head.push(1); // version
        head.push(channels);
        head.extend_from_slice(&pre_skip.to_le_bytes());
        head.extend_from_slice(&OPUS_RATE.to_le_bytes());
        head.extend_from_slice(&0i16.to_le_bytes()); // output gain
        head.push(0); // channel mapping family
        writer
            .write_packet(head, serial, ogg::PacketWriteEndInfo::EndPage, 0)
            .map_err(|e| ExportError::Encoder(format!("Could not write Opus header: {e}")))?;

        let mut tags = Vec::new();
        tags.extend_from_slice(b"OpusTags");
        let vendor = b"OMB.live Ricochet";
        tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        tags.extend_from_slice(vendor);
        tags.extend_from_slice(&0u32.to_le_bytes()); // no user comments
        writer
            .write_packet(tags, serial, ogg::PacketWriteEndInfo::EndPage, 0)
            .map_err(|e| ExportError::Encoder(format!("Could not write Opus tags: {e}")))?;

        Ok(Self {
            encoder,
            writer: Some(writer),
            serial,
            channels,
            pre_skip,
            pending: Vec::with_capacity(OPUS_FRAME * channels as usize * 2),
            packet_buf: vec![0u8; 4000],
            last_packet: None,
            last_absgp: 0,
            total_input_frames: 0,
            encoded_samples: 0,
        })
    }

    fn emit_ready(&mut self, end: bool) -> Result<(), ExportError> {
        let ch = self.channels as usize;
        let mut used_frames = 0usize;
        let available = self.pending.len() / ch;
        while available - used_frames >= OPUS_FRAME || (end && used_frames < available) {
            let n = OPUS_FRAME.min(available - used_frames);
            let start = used_frames * ch;
            let mut frame: Vec<f32> = self.pending[start..start + n * ch]
                .iter()
                .map(|v| {
                    if v.is_finite() {
                        v.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    }
                })
                .collect();
            if n < OPUS_FRAME {
                frame.resize(OPUS_FRAME * ch, 0.0);
            }
            self.total_input_frames += n as u64;
            self.encoded_samples += OPUS_FRAME as u64;
            let bytes = self
                .encoder
                .encode_float(&frame, &mut self.packet_buf)
                .map_err(|e| ExportError::Encoder(format!("Opus encoding failed: {e}")))?;
            let packet = self.packet_buf[..bytes].to_vec();
            // Hold back the newest packet so it can be marked EndStream with the
            // exact final granule position once we know the true input length.
            if let Some(prev) = self.last_packet.take() {
                let absgp = self.last_absgp;
                if let Some(writer) = self.writer.as_mut() {
                    writer
                        .write_packet(
                            prev,
                            self.serial,
                            ogg::PacketWriteEndInfo::NormalPacket,
                            absgp,
                        )
                        .map_err(|e| {
                            ExportError::Encoder(format!("Could not write Ogg page: {e}"))
                        })?;
                }
            }
            self.last_absgp = self.pre_skip as u64 + self.encoded_samples;
            self.last_packet = Some(packet);
            used_frames += n;
            if !end && available - used_frames < OPUS_FRAME {
                break;
            }
            if end {
                // In end mode all remaining input (including a partial final
                // frame) has now been consumed.
                if used_frames >= available {
                    break;
                }
            }
        }
        if used_frames > 0 {
            self.pending.drain(..used_frames * ch);
        }
        Ok(())
    }
}

impl Encoder for OpusEncoder {
    fn write(&mut self, interleaved: &[f32]) -> Result<(), ExportError> {
        let ch = self.channels as usize;
        let frames = interleaved.len() / ch;
        self.pending.extend_from_slice(&interleaved[..frames * ch]);
        self.emit_ready(false)
    }

    fn finish(mut self: Box<Self>) -> Result<(), ExportError> {
        self.emit_ready(true)?;
        let final_granule = self.pre_skip as u64 + self.total_input_frames;
        let packet = self
            .last_packet
            .take()
            .ok_or_else(|| ExportError::Encoder("Opus produced no audio packets.".into()))?;
        let mut writer = self
            .writer
            .take()
            .ok_or_else(|| ExportError::Encoder("Opus writer missing.".into()))?;
        writer
            .write_packet(
                packet,
                self.serial,
                ogg::PacketWriteEndInfo::EndStream,
                final_granule,
            )
            .map_err(|e| ExportError::Encoder(format!("Could not finish Ogg stream: {e}")))?;
        let file = writer.into_inner();
        file.sync_all()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spool::{SpoolWriter, delete_draft, scan_drafts};
    use std::sync::atomic::AtomicBool;
    use tempfile::tempdir;

    fn make_take(dir: &Path, rate: u32, channels: u16, secs: f32) -> Take {
        let sessions = dir.join("sessions");
        let frames = (rate as f32 * secs) as usize;
        let mut w = SpoolWriter::create(
            &sessions,
            "export-test",
            rate,
            channels,
            0.0,
            "none",
            0.5,
            true,
        )
        .unwrap();
        let mut buf = Vec::with_capacity(frames * channels as usize);
        for i in 0..frames {
            let v = (2.0 * std::f32::consts::PI * 440.0 * i as f32 / rate as f32).sin() * 0.4;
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
    fn wav_export_has_valid_header_and_samples() {
        let tmp = tempdir().unwrap();
        let take = make_take(tmp.path(), 48_000, 2, 0.2);
        let part = tmp.path().join("out.wav.part");
        let opts = ExportOptions {
            format: Format::Wav,
            preset: PresetKind::Standard,
            downmix: false,
            normalize: false,
        };
        let mut progress = |_| {};
        let outcome =
            export_take_to_part(&take, &opts, &part, &mut progress, &AtomicBool::new(false))
                .unwrap();
        assert_eq!(outcome.channels, 2);
        let bytes = fs::read(&part).unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(
            u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize,
            bytes.len() - 8
        );
        assert_eq!(u16::from_le_bytes(bytes[22..24].try_into().unwrap()), 2);
        assert_eq!(
            u32::from_le_bytes(bytes[24..28].try_into().unwrap()),
            48_000
        );
        assert_eq!(u16::from_le_bytes(bytes[34..36].try_into().unwrap()), 16);
        assert_eq!(bytes.len(), 44 + 9600 * 2 * 2);
        // Downmix produces half the data.
        let part2 = tmp.path().join("mono.wav.part");
        let opts_mono = ExportOptions {
            format: Format::Wav,
            preset: PresetKind::Standard,
            downmix: true,
            normalize: false,
        };
        let o2 = export_take_to_part(
            &take,
            &opts_mono,
            &part2,
            &mut progress,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(o2.channels, 1);
        assert_eq!(fs::metadata(&part2).unwrap().len(), 44 + 9600 * 2);
        delete_draft(&take.dir).unwrap();
    }

    #[test]
    fn wav_24bit_export_is_valid() {
        let tmp = tempdir().unwrap();
        let take = make_take(tmp.path(), 44_100, 1, 0.1);
        let part = tmp.path().join("studio.wav.part");
        let opts = ExportOptions {
            format: Format::Wav,
            preset: PresetKind::Studio,
            downmix: false,
            normalize: false,
        };
        export_take_to_part(&take, &opts, &part, &mut |_| {}, &AtomicBool::new(false)).unwrap();
        let bytes = fs::read(&part).unwrap();
        assert_eq!(u16::from_le_bytes(bytes[34..36].try_into().unwrap()), 24);
        assert_eq!(bytes.len(), 44 + 4410 * 3);
        delete_draft(&take.dir).unwrap();
    }

    #[test]
    fn all_formats_and_presets_produce_nonempty_files() {
        let tmp = tempdir().unwrap();
        let take = make_take(tmp.path(), 48_000, 2, 0.12);
        for format in Format::ALL {
            for &preset in format.presets() {
                let part = tmp
                    .path()
                    .join(format!("{}-{preset:?}.part", format.label()));
                let opts = ExportOptions {
                    format,
                    preset,
                    downmix: false,
                    normalize: false,
                };
                let mut calls = 0;
                let outcome = export_take_to_part(
                    &take,
                    &opts,
                    &part,
                    &mut |_| calls += 1,
                    &AtomicBool::new(false),
                )
                .unwrap_or_else(|e| panic!("{:?}/{:?}: {e}", format, preset));
                assert!(outcome.bytes_written > 100, "{format:?}/{preset:?}");
                assert!(calls > 0);
                let bytes = fs::read(&part).unwrap();
                match format {
                    Format::Wav => assert_eq!(&bytes[0..4], b"RIFF"),
                    Format::Flac => assert_eq!(&bytes[0..4], b"fLaC"),
                    Format::Mp3 => assert!(bytes.len() > 400 && bytes[0] != 0 || bytes[1] != 0),
                    Format::Opus => {
                        assert_eq!(&bytes[0..4], b"OggS");
                        assert!(bytes.windows(8).any(|w| w == b"OpusHead"));
                        assert!(bytes.windows(8).any(|w| w == b"OpusTags"));
                    }
                }
            }
        }
        delete_draft(&take.dir).unwrap();
    }

    #[test]
    fn resampled_exports_use_preset_rate_and_length() {
        let tmp = tempdir().unwrap();
        let take = make_take(tmp.path(), 96_000, 2, 0.25);
        let part = tmp.path().join("out.opus.part");
        let opts = ExportOptions {
            format: Format::Opus,
            preset: PresetKind::Standard,
            downmix: false,
            normalize: false,
        };
        let outcome =
            export_take_to_part(&take, &opts, &part, &mut |_| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(outcome.sample_rate, 48_000);
        assert_eq!(outcome.frames_written, 12_000);
        // MP3 96k -> 44.1k and mono voice.
        let part = tmp.path().join("voice.mp3.part");
        let opts = ExportOptions {
            format: Format::Mp3,
            preset: PresetKind::Voice,
            downmix: false,
            normalize: false,
        };
        let plan = plan_export(&take, &opts).unwrap();
        assert_eq!(plan.sample_rate, 44_100);
        assert_eq!(plan.channels, 1);
        assert_eq!(plan.estimated_frames, 11_025);
        let outcome =
            export_take_to_part(&take, &opts, &part, &mut |_| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(outcome.frames_written, 11_025);
        delete_draft(&take.dir).unwrap();
    }

    #[test]
    fn cancel_removes_part_file_and_keeps_draft() {
        let tmp = tempdir().unwrap();
        let take = make_take(tmp.path(), 48_000, 2, 0.3);
        let part = tmp.path().join("cancel.wav.part");
        let opts = ExportOptions {
            format: Format::Wav,
            preset: PresetKind::Standard,
            downmix: false,
            normalize: false,
        };
        let cancel = AtomicBool::new(false);
        let mut n = 0;
        let res = export_take_to_part(
            &take,
            &opts,
            &part,
            &mut |_| {
                n += 1;
                if n >= 1 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
            &cancel,
        );
        assert!(matches!(res, Err(ExportError::Cancelled)));
        assert!(!part.exists());
        assert!(take_path(&take.dir).exists());
        delete_draft(&take.dir).unwrap();
    }

    #[test]
    fn empty_take_and_invalid_preset_are_rejected() {
        let tmp = tempdir().unwrap();
        let take = make_take(tmp.path(), 48_000, 1, 0.05);
        let mut empty = take.clone();
        empty.frames = 0;
        let opts = ExportOptions {
            format: Format::Wav,
            preset: PresetKind::Standard,
            downmix: false,
            normalize: false,
        };
        assert!(matches!(
            plan_export(&empty, &opts),
            Err(ExportError::Invalid(_))
        ));
        let bad = ExportOptions {
            format: Format::Wav,
            preset: PresetKind::Voice,
            downmix: false,
            normalize: false,
        };
        assert!(matches!(
            plan_export(&take, &bad),
            Err(ExportError::Invalid(_))
        ));
        delete_draft(&take.dir).unwrap();
    }

    #[test]
    fn normalization_export_hits_minus_one_dbfs_and_can_be_disabled() {
        let tmp = tempdir().unwrap();
        let take = make_take(tmp.path(), 48_000, 1, 0.2);
        let target_peak = 10.0_f32.powf(-1.0 / 20.0);
        let part = tmp.path().join("normalized.wav.part");
        let opts = ExportOptions {
            format: Format::Wav,
            preset: PresetKind::Studio,
            downmix: false,
            normalize: true,
        };
        export_take_to_part(&take, &opts, &part, &mut |_| {}, &AtomicBool::new(false)).unwrap();
        let bytes = fs::read(&part).unwrap();
        let mut peak = 0.0_f32;
        for c in bytes[44..].chunks_exact(3) {
            let v =
                i32::from_le_bytes([c[0], c[1], c[2], if c[2] & 0x80 != 0 { 0xff } else { 0x00 }])
                    as f32
                    / 8_388_608.0;
            peak = peak.max(v.abs());
        }
        assert!(
            (peak - target_peak).abs() < 0.002,
            "normalized peak {peak}, target {target_peak}"
        );

        let part = tmp.path().join("raw.wav.part");
        let opts = ExportOptions {
            format: Format::Wav,
            preset: PresetKind::Studio,
            downmix: false,
            normalize: false,
        };
        export_take_to_part(&take, &opts, &part, &mut |_| {}, &AtomicBool::new(false)).unwrap();
        let bytes = fs::read(&part).unwrap();
        let mut raw_peak = 0.0_f32;
        for c in bytes[44..].chunks_exact(3) {
            let v =
                i32::from_le_bytes([c[0], c[1], c[2], if c[2] & 0x80 != 0 { 0xff } else { 0x00 }])
                    as f32
                    / 8_388_608.0;
            raw_peak = raw_peak.max(v.abs());
        }
        assert!((raw_peak - 0.4).abs() < 0.01, "raw peak {raw_peak}");
        delete_draft(&take.dir).unwrap();
    }

    #[test]
    fn wav_size_limit_is_enforced_before_writing() {
        let tmp = tempdir().unwrap();
        let mut take = make_take(tmp.path(), 48_000, 2, 0.05);
        take.frames = 3_000_000_000; // far beyond 4 GiB at 24-bit stereo
        let opts = ExportOptions {
            format: Format::Wav,
            preset: PresetKind::Studio,
            downmix: false,
            normalize: false,
        };
        let err = plan_export(&take, &opts).unwrap_err();
        assert!(err.to_string().contains("FLAC or Opus"));
        delete_draft(&take.dir).unwrap();
    }
}
