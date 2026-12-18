//! Streaming band-limited resampler used by export and playback.
//!
//! Uses a Blackman-windowed sinc kernel. Upsampling uses a 16-sample radius;
//! downsampling widens the kernel and lowers the cutoff so content above the
//! output Nyquist frequency is filtered rather than aliased. Output is
//! normalized to preserve DC gain. It is deterministic, allocation-light per
//! chunk, and supports arbitrary input/output rates and one or two channels.

use std::f64::consts::PI;

const ZERO_CROSSINGS: f64 = 16.0;

#[derive(Debug, Clone)]
pub struct SincResampler {
    channels: usize,
    in_rate: u32,
    out_rate: u32,
    step: f64,
    cutoff: f64,
    radius: f64,
    pending: Vec<f32>,
    pending_start: i64,
    total_in: u64,
    next_out: u64,
    total_out: Option<u64>,
}

impl SincResampler {
    pub fn new(channels: u16, in_rate: u32, out_rate: u32) -> Self {
        let channels = channels.clamp(1, 2) as usize;
        let in_rate = in_rate.max(1);
        let out_rate = out_rate.max(1);
        let step = in_rate as f64 / out_rate as f64;
        let cutoff = (out_rate as f64 / in_rate as f64).min(1.0);
        let radius = (ZERO_CROSSINGS / cutoff).ceil();
        Self {
            channels,
            in_rate,
            out_rate,
            step,
            cutoff,
            radius,
            pending: Vec::new(),
            pending_start: 0,
            total_in: 0,
            next_out: 0,
            total_out: None,
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn needs_resampling(&self) -> bool {
        self.in_rate != self.out_rate
    }

    /// Number of output frames for `input_frames` at EOF.
    pub fn output_frames_for(input_frames: u64) -> u64 {
        // Only valid for equal rates; use the instance method for conversions.
        input_frames
    }

    /// Feed interleaved input frames. Call with `eof = true` on the last chunk
    /// (or with an empty slice after the last chunk) to flush the tail.
    pub fn process(&mut self, input: &[f32], eof: bool) -> Vec<f32> {
        let ch = self.channels;
        let frames_in = input.len() / ch;
        if frames_in > 0 {
            self.pending.extend_from_slice(&input[..frames_in * ch]);
            self.total_in += frames_in as u64;
        }
        if eof && self.total_out.is_none() {
            let total = (self.total_in as u128 * self.out_rate as u128
                + (self.in_rate as u128) / 2)
                / self.in_rate as u128;
            self.total_out = Some(total as u64);
        }

        let mut out: Vec<f32> = Vec::new();
        loop {
            if let Some(total) = self.total_out {
                if self.next_out >= total {
                    break;
                }
            }
            let t = self.next_out as f64 * self.step;
            let radius = self.radius;
            let kmin = (t - radius).floor() as i64 + 1;
            let kmax = (t + radius).floor() as i64;
            let pending_frames = (self.pending.len() / ch) as i64;
            let last_avail = self.pending_start + pending_frames - 1;
            let eof_now = self.total_out.is_some();
            if !eof_now && kmax > last_avail {
                break;
            }

            let mut acc = [0.0_f64; 2];
            let mut weight_sum = 0.0_f64;
            for k in kmin..=kmax {
                let d = t - k as f64;
                if d.abs() >= radius {
                    continue;
                }
                let x = PI * self.cutoff * d;
                let sinc = if x.abs() < 1.0e-12 { 1.0 } else { x.sin() / x };
                let wd = PI * d / radius;
                let window = 0.42 + 0.5 * wd.cos() + 0.08 * (2.0 * wd).cos();
                let w = self.cutoff * sinc * window;
                if w == 0.0 {
                    continue;
                }
                let idx = k - self.pending_start;
                if idx >= 0 && idx < pending_frames {
                    let base = idx as usize * ch;
                    for (c, a) in acc.iter_mut().enumerate().take(ch) {
                        let v = self.pending[base + c];
                        *a += (if v.is_finite() { v as f64 } else { 0.0 }) * w;
                    }
                }
                weight_sum += w;
            }

            if weight_sum.abs() > 1.0e-12 {
                for a in acc.iter().take(ch) {
                    out.push((a / weight_sum) as f32);
                }
            } else {
                out.extend(std::iter::repeat_n(0.0_f32, ch));
            }
            self.next_out += 1;
        }

        // Discard source frames that no future output can reference.
        let next_t = self.next_out as f64 * self.step;
        let keep_from = ((next_t - self.radius).floor() as i64 + 1).max(0);
        let drop_frames = (keep_from - self.pending_start).max(0) as usize;
        if drop_frames > 0 {
            let possible = self.pending.len() / ch;
            let drop = drop_frames.min(possible);
            if drop > 0 {
                self.pending.drain(..drop * ch);
                self.pending_start += drop as i64;
            }
        }
        out
    }

    /// Total output frames once EOF has been signalled.
    pub fn total_output_frames(&self) -> Option<u64> {
        self.total_out
    }

    /// True when all output frames have been emitted.
    pub fn is_done(&self) -> bool {
        self.total_out.is_some_and(|t| self.next_out >= t)
    }
}

/// Convenience helper for tests and short buffers.
pub fn resample_all(input: &[f32], channels: u16, in_rate: u32, out_rate: u32) -> Vec<f32> {
    if in_rate == out_rate {
        return input.to_vec();
    }
    let mut r = SincResampler::new(channels, in_rate, out_rate);
    let mut out = r.process(input, true);
    out.extend(r.process(&[], true));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(freq: f32, rate: u32, frames: usize, channels: usize) -> Vec<f32> {
        let mut v = Vec::with_capacity(frames * channels);
        for i in 0..frames {
            let s = (2.0 * std::f32::consts::PI * freq * i as f32 / rate as f32).sin() * 0.5;
            for _ in 0..channels {
                v.push(s);
            }
        }
        v
    }

    fn rms_skip_both_ends(x: &[f32], channels: usize) -> f32 {
        let frames = x.len() / channels;
        let skip = 64usize.min(frames / 4);
        let slice = &x[skip * channels..(frames - skip) * channels];
        (slice.iter().map(|v| v * v).sum::<f32>() / slice.len().max(1) as f32).sqrt()
    }

    #[test]
    fn output_length_matches_rounding() {
        for (in_rate, out_rate, frames) in [
            (44_100, 48_000, 44_100usize),
            (48_000, 44_100, 48_000),
            (96_000, 48_000, 96_000),
            (32_000, 48_000, 32_000),
            (48_000, 48_000, 48_000),
        ] {
            let input = vec![0.0f32; frames * 2];
            let out = resample_all(&input, 2, in_rate, out_rate);
            let expected =
                (frames as u128 * out_rate as u128 + in_rate as u128 / 2) / in_rate as u128;
            assert_eq!(out.len() / 2, expected as usize, "{in_rate}->{out_rate}");
        }
    }

    #[test]
    fn upsampling_preserves_tone_and_stereo() {
        let input = {
            let l = tone(1000.0, 44_100, 44_100, 1);
            let r = tone(3000.0, 44_100, 44_100, 1);
            l.iter()
                .zip(r)
                .flat_map(|(a, b)| [*a, b])
                .collect::<Vec<_>>()
        };
        let out = resample_all(&input, 2, 44_100, 48_000);
        let left: Vec<f32> = out.chunks_exact(2).map(|c| c[0]).collect();
        let right: Vec<f32> = out.chunks_exact(2).map(|c| c[1]).collect();
        let expected_rms = 0.5 / 2.0_f32.sqrt();
        let lr = rms_skip_both_ends(&left, 1);
        let rr = rms_skip_both_ends(&right, 1);
        assert!(
            (lr - expected_rms).abs() / expected_rms < 0.02,
            "left rms {lr}"
        );
        assert!(
            (rr - expected_rms).abs() / expected_rms < 0.02,
            "right rms {rr}"
        );
    }

    #[test]
    fn downsampling_removes_content_above_output_nyquist() {
        // 30 kHz at 96 kHz cannot be represented at 48 kHz.
        let hi = tone(30_000.0, 96_000, 96_000, 1);
        let lo = tone(1_000.0, 96_000, 96_000, 1);
        let hi_out = resample_all(&hi, 1, 96_000, 48_000);
        let lo_out = resample_all(&lo, 1, 96_000, 48_000);
        let hi_rms = rms_skip_both_ends(&hi_out, 1);
        let lo_rms = rms_skip_both_ends(&lo_out, 1);
        let expected = 0.5 / 2.0_f32.sqrt();
        assert!(hi_rms < 0.005, "alias leaked: rms {hi_rms}");
        assert!(
            (lo_rms - expected).abs() / expected < 0.03,
            "tone rms {lo_rms}"
        );
    }

    #[test]
    fn streaming_chunks_match_single_call() {
        let input = tone(440.0, 48_000, 48_000, 2);
        let whole = resample_all(&input, 2, 48_000, 44_100);
        let mut r = SincResampler::new(2, 48_000, 44_100);
        let mut streamed = Vec::new();
        for (i, chunk) in input.chunks(2 * 997).enumerate() {
            let last = (i + 1) * 997 >= 48_000;
            streamed.extend(r.process(chunk, last));
        }
        if !r.is_done() {
            streamed.extend(r.process(&[], true));
        }
        assert_eq!(streamed.len(), whole.len());
        for (a, b) in streamed.iter().zip(&whole) {
            assert!((a - b).abs() < 1.0e-6);
        }
    }

    #[test]
    fn tiny_and_empty_inputs_are_safe() {
        let mut r = SincResampler::new(1, 48_000, 44_100);
        let out = r.process(&[], true);
        assert!(out.is_empty() && r.is_done());
        let out = resample_all(&[0.25, -0.25], 1, 48_000, 96_000);
        assert_eq!(out.len(), 4);
        assert!(out.iter().all(|v| v.is_finite()));
        assert!(out.iter().any(|v| v.abs() > 0.1));
    }
}
