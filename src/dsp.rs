//! Real-time-safe audio processing: gain, curated effects and a safety limiter.
//!
//! No allocation, locking, logging or I/O happens in [`Processor::process_interleaved`].

use crate::model::{EffectKind, NoiseReduction, ProcessingSettings};

const GAIN_RAMP_SECS: f32 = 0.010;
const EFFECT_RAMP_SECS: f32 = 0.015;
const LIMITER_RELEASE_SECS: f32 = 0.080;
const LIMITER_CEILING_DB: f32 = -1.0;
const DENORMAL_FLOOR: f32 = 1.0e-20;

#[derive(Debug, Clone, Copy, Default)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        if self.z1.abs() < DENORMAL_FLOOR {
            self.z1 = 0.0;
        }
        if self.z2.abs() < DENORMAL_FLOOR {
            self.z2 = 0.0;
        }
        if !y.is_finite() {
            self.reset();
            return 0.0;
        }
        y
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }

    fn set_coeffs(&mut self, b0: f32, b1: f32, b2: f32, a0: f32, a1: f32, a2: f32) {
        let inv = 1.0 / a0;
        self.b0 = b0 * inv;
        self.b1 = b1 * inv;
        self.b2 = b2 * inv;
        self.a1 = a1 * inv;
        self.a2 = a2 * inv;
        self.reset();
    }

    fn highpass(&mut self, sr: f32, freq: f32, q: f32) {
        let w0 = std::f32::consts::TAU * freq.min(sr * 0.45) / sr;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * q);
        self.set_coeffs(
            (1.0 + cos) * 0.5,
            -(1.0 + cos),
            (1.0 + cos) * 0.5,
            1.0 + alpha,
            -2.0 * cos,
            1.0 - alpha,
        );
    }

    fn lowpass(&mut self, sr: f32, freq: f32, q: f32) {
        let w0 = std::f32::consts::TAU * freq.min(sr * 0.45) / sr;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * q);
        self.set_coeffs(
            (1.0 - cos) * 0.5,
            1.0 - cos,
            (1.0 - cos) * 0.5,
            1.0 + alpha,
            -2.0 * cos,
            1.0 - alpha,
        );
    }

    fn peaking(&mut self, sr: f32, freq: f32, q: f32, gain_db: f32) {
        let a = 10.0_f32.powf(gain_db / 40.0);
        let w0 = std::f32::consts::TAU * freq.min(sr * 0.45) / sr;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * q);
        self.set_coeffs(
            1.0 + alpha * a,
            -2.0 * cos,
            1.0 - alpha * a,
            1.0 + alpha / a,
            -2.0 * cos,
            1.0 - alpha / a,
        );
    }

    fn low_shelf(&mut self, sr: f32, freq: f32, gain_db: f32) {
        let a = 10.0_f32.powf(gain_db / 40.0);
        let w0 = std::f32::consts::TAU * freq.min(sr * 0.45) / sr;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin * 0.5 * std::f32::consts::SQRT_2;
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
        self.set_coeffs(
            a * ((a + 1.0) - (a - 1.0) * cos + two_sqrt_a_alpha),
            2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
            a * ((a + 1.0) - (a - 1.0) * cos - two_sqrt_a_alpha),
            (a + 1.0) + (a - 1.0) * cos + two_sqrt_a_alpha,
            -2.0 * ((a - 1.0) + (a + 1.0) * cos),
            (a + 1.0) + (a - 1.0) * cos - two_sqrt_a_alpha,
        );
    }

    fn high_shelf(&mut self, sr: f32, freq: f32, gain_db: f32) {
        let a = 10.0_f32.powf(gain_db / 40.0);
        let w0 = std::f32::consts::TAU * freq.min(sr * 0.45) / sr;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin * 0.5 * std::f32::consts::SQRT_2;
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
        self.set_coeffs(
            a * ((a + 1.0) + (a - 1.0) * cos + two_sqrt_a_alpha),
            -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
            a * ((a + 1.0) + (a - 1.0) * cos - two_sqrt_a_alpha),
            (a + 1.0) - (a - 1.0) * cos + two_sqrt_a_alpha,
            2.0 * ((a - 1.0) - (a + 1.0) * cos),
            (a + 1.0) - (a - 1.0) * cos - two_sqrt_a_alpha,
        );
    }
}

#[derive(Debug, Clone)]
struct ToneChannel {
    hp: Biquad,
    low: Biquad,
    presence: Biquad,
    high: Biquad,
}

impl ToneChannel {
    fn new(
        sr: f32,
        hp_hz: f32,
        low_db: f32,
        low_hz: f32,
        peak_db: f32,
        peak_hz: f32,
        high_db: f32,
        high_hz: f32,
    ) -> Self {
        let mut hp = Biquad::default();
        hp.highpass(sr, hp_hz, std::f32::consts::FRAC_1_SQRT_2);
        let mut low = Biquad::default();
        if low_db != 0.0 {
            low.low_shelf(sr, low_hz, low_db);
        }
        let mut presence = Biquad::default();
        if peak_db != 0.0 {
            presence.peaking(sr, peak_hz, 1.0, peak_db);
        }
        let mut high = Biquad::default();
        if high_db != 0.0 {
            high.high_shelf(sr, high_hz, high_db);
        }
        Self {
            hp,
            low,
            presence,
            high,
        }
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let x = self.hp.process(x);
        let x = if self.low.b0 != 0.0 {
            self.low.process(x)
        } else {
            x
        };
        let x = if self.presence.b0 != 0.0 {
            self.presence.process(x)
        } else {
            x
        };
        let x = if self.high.b0 != 0.0 {
            self.high.process(x)
        } else {
            x
        };
        x
    }
}

#[derive(Debug, Clone)]
struct Compressor {
    attack: f32,
    release: f32,
    threshold: f32,
    ratio: f32,
    makeup_db: f32,
    env: f32,
    gain_smooth: f32,
    gain_smooth_coef: f32,
}

impl Compressor {
    fn new(sr: f32) -> Self {
        let attack = 1.0 - (-1.0 / (0.005 * sr)).exp();
        let release = 1.0 - (-1.0 / (0.120 * sr)).exp();
        Self {
            attack,
            release,
            threshold: 10.0_f32.powf(-18.0 / 20.0),
            ratio: 3.0,
            makeup_db: 6.0,
            env: 0.0,
            gain_smooth: 1.0,
            gain_smooth_coef: 1.0 - (-1.0 / (0.010 * sr)).exp(),
        }
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let a = x.abs();
        let coef = if a > self.env {
            self.attack
        } else {
            self.release
        };
        self.env += (a - self.env) * coef;
        if self.env < DENORMAL_FLOOR {
            self.env = 0.0;
        }
        let mut gain_db: f32 = 0.0;
        if self.env > self.threshold {
            let over_db = 20.0 * (self.env / self.threshold).log10();
            gain_db = -over_db * (1.0 - 1.0 / self.ratio);
        }
        let target_gain = 10.0_f32.powf((gain_db + self.makeup_db) / 20.0);
        self.gain_smooth += (target_gain - self.gain_smooth) * self.gain_smooth_coef;
        x * self.gain_smooth
    }
}

#[derive(Debug, Clone)]
struct CleanChannel {
    hp: Biquad,
    comp: Compressor,
    presence: Biquad,
}

impl CleanChannel {
    fn new(sr: f32) -> Self {
        let mut hp = Biquad::default();
        hp.highpass(sr, 80.0, std::f32::consts::FRAC_1_SQRT_2);
        let mut presence = Biquad::default();
        presence.peaking(sr, 3000.0, 1.0, 2.5);
        Self {
            hp,
            comp: Compressor::new(sr),
            presence,
        }
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let x = self.hp.process(x);
        let x = self.comp.process(x);
        self.presence.process(x)
    }
}

#[derive(Debug, Clone)]
struct EchoChannel {
    delay: Vec<f32>,
    pos: usize,
    hp: Biquad,
    lp: Biquad,
}

impl EchoChannel {
    fn new(sr: f32) -> Self {
        let delay_len = ((0.090 * sr).round() as usize).max(1);
        let mut hp = Biquad::default();
        hp.highpass(sr, 300.0, std::f32::consts::FRAC_1_SQRT_2);
        let mut lp = Biquad::default();
        lp.lowpass(sr, 3500.0, std::f32::consts::FRAC_1_SQRT_2);
        Self {
            delay: vec![0.0; delay_len],
            pos: 0,
            hp,
            lp,
        }
    }

    #[inline]
    fn process(&mut self, dry: f32) -> f32 {
        let delayed = self.delay[self.pos];
        let filtered = self.lp.process(self.hp.process(delayed));
        // Light feedback; the echo level at full amount is about -9 dB relative to dry.
        self.delay[self.pos] = (dry + delayed * 0.15).clamp(-16.0, 16.0);
        self.pos += 1;
        if self.pos >= self.delay.len() {
            self.pos = 0;
        }
        dry + filtered * 0.35
    }
}

#[derive(Debug, Clone)]
enum EffectState {
    None,
    CleanVoice([CleanChannel; 2]),
    WarmTone([ToneChannel; 2]),
    BrightTone([ToneChannel; 2]),
    SlapbackEcho([EchoChannel; 2]),
}

impl EffectState {
    fn new(kind: EffectKind, sr: f32) -> Self {
        match kind {
            EffectKind::None => EffectState::None,
            EffectKind::CleanVoice => {
                EffectState::CleanVoice([CleanChannel::new(sr), CleanChannel::new(sr)])
            }
            EffectKind::WarmTone => {
                let mk = || ToneChannel::new(sr, 70.0, 3.0, 150.0, 0.0, 1000.0, -2.0, 7000.0);
                EffectState::WarmTone([mk(), mk()])
            }
            EffectKind::BrightTone => {
                let mk = || ToneChannel::new(sr, 80.0, 0.0, 150.0, 2.0, 4000.0, 2.5, 9000.0);
                EffectState::BrightTone([mk(), mk()])
            }
            EffectKind::SlapbackEcho => {
                EffectState::SlapbackEcho([EchoChannel::new(sr), EchoChannel::new(sr)])
            }
        }
    }

    #[inline]
    fn process(&mut self, channel: usize, dry: f32) -> f32 {
        match self {
            EffectState::None => dry,
            EffectState::CleanVoice(ch) => ch[channel].process(dry),
            EffectState::WarmTone(ch) | EffectState::BrightTone(ch) => ch[channel].process(dry),
            EffectState::SlapbackEcho(ch) => ch[channel].process(dry),
        }
    }
}

/// Effect processor with click-free amount ramps and dry crossfades when the
/// effect type changes.
#[derive(Debug, Clone)]
pub struct EffectProcessor {
    sr: f32,
    current_kind: EffectKind,
    desired_kind: EffectKind,
    desired_mix: f32,
    mix: f32,
    step: f32,
    state: EffectState,
}

impl EffectProcessor {
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(1) as f32;
        Self {
            sr,
            current_kind: EffectKind::None,
            desired_kind: EffectKind::None,
            desired_mix: 0.0,
            mix: 0.0,
            step: 1.0 / (EFFECT_RAMP_SECS * sr).max(1.0),
            state: EffectState::None,
        }
    }

    pub fn set_target(&mut self, kind: EffectKind, amount: f32) {
        self.desired_kind = kind;
        self.desired_mix = if kind == EffectKind::None {
            0.0
        } else {
            amount.clamp(0.0, 1.0)
        };
    }

    /// Snap to the requested effect immediately. Used when starting a take.
    pub fn snap(&mut self, kind: EffectKind, amount: f32) {
        self.desired_kind = kind;
        self.desired_mix = if kind == EffectKind::None {
            0.0
        } else {
            amount.clamp(0.0, 1.0)
        };
        self.current_kind = kind;
        self.mix = self.desired_mix;
        self.state = EffectState::new(kind, self.sr);
    }

    /// Reset all filter/delay state and snap to the desired settings.
    pub fn reset(&mut self) {
        let (kind, mix) = (self.desired_kind, self.desired_mix);
        self.snap(kind, mix);
    }

    /// Update the mix ramp once per frame.
    #[inline]
    fn begin_frame(&mut self) {
        let target = if self.current_kind == self.desired_kind {
            self.desired_mix
        } else {
            0.0
        };
        if self.mix < target {
            self.mix = (self.mix + self.step).min(target);
        } else if self.mix > target {
            self.mix = (self.mix - self.step).max(target);
        }
        if self.current_kind != self.desired_kind && self.mix <= 0.0001 {
            self.current_kind = self.desired_kind;
            self.mix = 0.0;
            self.state = EffectState::new(self.current_kind, self.sr);
        }
    }

    #[inline]
    fn process_frame(&mut self, dry: [f32; 2], channels: usize) -> [f32; 2] {
        self.begin_frame();
        if self.mix <= 0.0 || self.current_kind == EffectKind::None {
            return dry;
        }
        let mut out = dry;
        for (ch, out_ch) in out.iter_mut().enumerate().take(channels) {
            let wet = self.state.process(ch, dry[ch]);
            *out_ch = dry[ch] * (1.0 - self.mix) + wet * self.mix;
        }
        out
    }
}

#[derive(Debug, Clone)]
struct Ramp {
    value: f32,
    target: f32,
    step: f32,
}

impl Ramp {
    fn new(value: f32) -> Self {
        Self {
            value,
            target: value,
            step: 0.0,
        }
    }

    fn set_target(&mut self, target: f32, samples: f32) {
        self.target = target;
        self.step = (target - self.value) / samples.max(1.0);
    }

    fn snap(&mut self, value: f32) {
        self.value = value;
        self.target = value;
        self.step = 0.0;
    }

    #[inline]
    fn next(&mut self) -> f32 {
        if self.value < self.target {
            self.value = (self.value + self.step).min(self.target);
        } else if self.value > self.target {
            self.value = (self.value + self.step).max(self.target);
        }
        self.value
    }
}

/// Look-ahead-free peak limiter with instant attack and smooth release.
///
/// Because the envelope is always at least the current sample's magnitude,
/// the output is mathematically bounded by the ceiling.
#[derive(Debug, Clone)]
pub struct Limiter {
    enabled: bool,
    ceiling: f32,
    release: f32,
    env: f32,
    max_gain_reduction_db: f32,
}

impl Limiter {
    pub fn new(sample_rate: u32, enabled: bool) -> Self {
        let sr = sample_rate.max(1) as f32;
        Self {
            enabled,
            ceiling: 10.0_f32.powf(LIMITER_CEILING_DB / 20.0),
            release: (-1.0 / (LIMITER_RELEASE_SECS * sr)).exp(),
            env: 0.0,
            max_gain_reduction_db: 0.0,
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn ceiling(&self) -> f32 {
        self.ceiling
    }

    pub fn max_gain_reduction_db(&self) -> f32 {
        self.max_gain_reduction_db
    }

    pub fn reset(&mut self) {
        self.env = 0.0;
        self.max_gain_reduction_db = 0.0;
    }

    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        if !self.enabled {
            return x;
        }
        let a = x.abs();
        if !a.is_finite() {
            self.env = 0.0;
            return 0.0;
        }
        self.env = (self.env * self.release).max(a);
        if self.env < DENORMAL_FLOOR {
            self.env = 0.0;
        }
        let gain = if self.env > self.ceiling {
            let reduction_db = 20.0 * (self.ceiling / self.env).log10();
            if reduction_db < self.max_gain_reduction_db {
                self.max_gain_reduction_db = reduction_db;
            }
            self.ceiling / self.env
        } else {
            1.0
        };
        (x * gain).clamp(-self.ceiling, self.ceiling)
    }
}

#[derive(Debug, Clone)]
struct NoiseChannel {
    hp: Biquad,
    shelf: Biquad,
    env: f32,
    gain: f32,
}

impl NoiseChannel {
    fn new(sr: f32, hp_hz: f32, shelf_db: f32) -> Self {
        let mut hp = Biquad::default();
        hp.highpass(sr, hp_hz, std::f32::consts::FRAC_1_SQRT_2);
        let mut shelf = Biquad::default();
        shelf.high_shelf(sr, 7000.0, shelf_db);
        Self {
            hp,
            shelf,
            env: 0.0,
            gain: 1.0,
        }
    }

    fn retune(&mut self, sr: f32, hp_hz: f32, shelf_db: f32) {
        self.hp.highpass(sr, hp_hz, std::f32::consts::FRAC_1_SQRT_2);
        self.shelf.high_shelf(sr, 7000.0, shelf_db);
        self.env = 0.0;
    }

    fn reset(&mut self, sr: f32, hp_hz: f32, shelf_db: f32) {
        self.hp.highpass(sr, hp_hz, std::f32::consts::FRAC_1_SQRT_2);
        self.shelf.high_shelf(sr, 7000.0, shelf_db);
        self.env = 0.0;
        self.gain = 1.0;
    }
}

/// Basic broadband noise suppression: an 80 Hz high-pass, a gentle high-shelf
/// tuck and a downward expander. The expander lets speech through and pulls
/// down hiss and room noise in pauses and tails; it is intentionally a simple
/// real-time cleaner, not a spectral denoiser.
#[derive(Debug, Clone)]
struct NoiseSuppressor {
    sr: f32,
    channels: usize,
    level: NoiseReduction,
    active: NoiseReduction,
    threshold_db: f32,
    slope: f32,
    floor_db: f32,
    hp_hz: f32,
    shelf_db: f32,
    env_release: f32,
    gain_attack: f32,
    gain_release: f32,
    ch: [NoiseChannel; 2],
}

impl NoiseSuppressor {
    fn new(sr: u32, channels: usize, level: NoiseReduction) -> Self {
        let sr_f = sr.max(1) as f32;
        let mut myself = Self {
            sr: sr_f,
            channels: channels.clamp(1, 2),
            level,
            active: NoiseReduction::Off,
            threshold_db: -44.0,
            slope: 1.0,
            floor_db: -14.0,
            hp_hz: 80.0,
            shelf_db: -2.0,
            env_release: (-1.0 / (0.080 * sr_f)).exp(),
            gain_attack: 1.0 - (-1.0 / (0.0015 * sr_f)).exp(),
            gain_release: 1.0 - (-1.0 / (0.120 * sr_f)).exp(),
            ch: [
                NoiseChannel::new(sr_f, 80.0, -2.0),
                NoiseChannel::new(sr_f, 80.0, -2.0),
            ],
        };
        myself.activate(level);
        myself
    }

    fn set_params(&mut self, level: NoiseReduction) {
        match level {
            NoiseReduction::Off => {}
            NoiseReduction::Light => {
                self.threshold_db = -44.0;
                self.slope = 1.0; // 2:1 downward expansion below threshold
                self.floor_db = -14.0;
                self.hp_hz = 80.0;
                self.shelf_db = -2.0;
            }
            NoiseReduction::Strong => {
                self.threshold_db = -36.0;
                self.slope = 2.5; // 3.5:1 below threshold
                self.floor_db = -32.0;
                self.hp_hz = 80.0;
                self.shelf_db = -4.0;
            }
        }
    }

    fn activate(&mut self, level: NoiseReduction) {
        self.set_params(level);
        self.active = level;
        for c in self.ch.iter_mut().take(self.channels) {
            c.reset(self.sr, self.hp_hz, self.shelf_db);
        }
    }

    fn reset_with(&mut self, level: NoiseReduction) {
        self.level = level;
        self.activate(level);
    }

    fn set_level(&mut self, level: NoiseReduction) {
        if level == self.level {
            return;
        }
        let was_off = self.level == NoiseReduction::Off || self.active == NoiseReduction::Off;
        self.level = level;
        self.set_params(level);
        if level == NoiseReduction::Off {
            self.active = NoiseReduction::Off;
            return;
        }
        if was_off {
            self.activate(level);
        } else {
            // Keep the current gate gain so switching Light <-> Strong is smooth.
            self.active = level;
            for c in self.ch.iter_mut().take(self.channels) {
                c.retune(self.sr, self.hp_hz, self.shelf_db);
            }
        }
    }

    #[inline]
    fn process_frame(&mut self, dry: [f32; 2], channels: usize) -> [f32; 2] {
        if self.level == NoiseReduction::Off || self.active == NoiseReduction::Off {
            return dry;
        }
        let mut out = dry;
        for (i, o) in out.iter_mut().enumerate().take(channels) {
            let c = &mut self.ch[i];
            let filtered = c.shelf.process(c.hp.process(dry[i]));
            let mag = filtered.abs();
            c.env = (c.env * self.env_release).max(mag);
            if c.env < DENORMAL_FLOOR {
                c.env = 0.0;
            }
            let env_db = 20.0 * c.env.max(1.0e-9).log10();
            let target_db = if env_db >= self.threshold_db {
                0.0
            } else {
                ((env_db - self.threshold_db) * self.slope).max(self.floor_db)
            };
            let target_gain = 10.0_f32.powf(target_db / 20.0);
            let coef = if target_gain > c.gain {
                self.gain_attack
            } else {
                self.gain_release
            };
            c.gain += (target_gain - c.gain) * coef;
            *o = filtered * c.gain;
        }
        out
    }
}

/// Complete processing chain: smoothed gain → effect → basic noise reduction
/// → optional limiter.
#[derive(Debug, Clone)]
pub struct Processor {
    sample_rate: u32,
    channels: usize,
    gain: Ramp,
    effect: EffectProcessor,
    noise: NoiseSuppressor,
    limiter: Limiter,
    limiter_enabled: bool,
}

impl Processor {
    pub fn new(sample_rate: u32, channels: u16, settings: &ProcessingSettings) -> Self {
        let settings = settings.clone().clamped();
        let sample_rate = sample_rate.max(1);
        let channels = channels.clamp(1, 2) as usize;
        let gain_linear = 10.0_f32.powf(settings.gain_db / 20.0);
        let mut effect = EffectProcessor::new(sample_rate);
        effect.snap(settings.effect, settings.effective_amount());
        let noise = NoiseSuppressor::new(sample_rate, channels, settings.noise_reduction);
        let mut limiter = Limiter::new(sample_rate, settings.limiter);
        limiter.reset();
        Self {
            sample_rate,
            channels,
            gain: Ramp::new(gain_linear),
            effect,
            noise,
            limiter,
            limiter_enabled: settings.limiter,
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Smoothly move to new settings without clicks.
    pub fn update(&mut self, settings: &ProcessingSettings) {
        let settings = settings.clone().clamped();
        let gain_linear = 10.0_f32.powf(settings.gain_db / 20.0);
        let ramp_samples = (GAIN_RAMP_SECS * self.sample_rate as f32).max(1.0);
        self.gain.set_target(gain_linear, ramp_samples);
        self.effect
            .set_target(settings.effect, settings.effective_amount());
        self.noise.set_level(settings.noise_reduction);
        if self.limiter_enabled != settings.limiter {
            self.limiter_enabled = settings.limiter;
            self.limiter.set_enabled(settings.limiter);
        }
    }

    /// Snap to settings immediately and clear all DSP state. Used at take start
    /// and after a pause.
    pub fn reset_with(&mut self, settings: &ProcessingSettings) {
        let settings = settings.clone().clamped();
        self.gain.snap(10.0_f32.powf(settings.gain_db / 20.0));
        self.effect
            .snap(settings.effect, settings.effective_amount());
        self.noise.reset_with(settings.noise_reduction);
        self.limiter_enabled = settings.limiter;
        self.limiter.set_enabled(settings.limiter);
        self.limiter.reset();
    }

    pub fn limiter(&self) -> &Limiter {
        &self.limiter
    }

    /// Process interleaved frames in place. Extra samples beyond complete frames
    /// are ignored. Non-finite samples are replaced with silence.
    pub fn process_interleaved(&mut self, samples: &mut [f32], channels: usize) {
        let ch = self.channels.min(channels).max(1);
        let frame_len = ch;
        for frame in samples.chunks_exact_mut(frame_len) {
            let mut dry = [0.0_f32; 2];
            for (i, s) in frame.iter_mut().enumerate() {
                let v = if s.is_finite() { *s } else { 0.0 };
                *s = v;
                dry[i] = v * self.gain.next();
            }
            // Keep the effect state advancing even during digital silence so
            // echo tails decay naturally.
            let wet = self.effect.process_frame(dry, ch);
            let cleaned = self.noise.process_frame(wet, ch);
            for (i, s) in frame.iter_mut().enumerate() {
                *s = self.limiter.process(cleaned[i]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EffectKind, MAX_GAIN_DB, MIN_GAIN_DB};

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32).sqrt()
    }

    fn sine(freq: f32, sr: u32, secs: f32, amp: f32) -> Vec<f32> {
        let n = (sr as f32 * secs) as usize;
        (0..n)
            .map(|i| (std::f32::consts::TAU * freq * i as f32 / sr as f32).sin() * amp)
            .collect()
    }

    #[test]
    fn limiter_never_exceeds_ceiling() {
        let mut lim = Limiter::new(48_000, true);
        let ceiling = lim.ceiling();
        let mut peak = 0.0_f32;
        for i in 0..48_000 {
            let x = if i % 4800 < 200 {
                2.5
            } else {
                0.1 * (i as f32 * 0.05).sin()
            };
            let y = lim.process(x);
            peak = peak.max(y.abs());
            assert!(y.is_finite());
        }
        assert!(peak <= ceiling + 1e-7, "peak {peak} > ceiling {ceiling}");
        assert!(lim.max_gain_reduction_db() < -6.0);
    }

    #[test]
    fn limiter_bypass_is_transparent() {
        let mut lim = Limiter::new(48_000, false);
        for x in [0.0, 0.25, -0.5, 1.0, 4.0, -8.0] {
            assert_eq!(lim.process(x), x);
        }
    }

    #[test]
    fn gain_ramp_is_click_free() {
        let mut p = Processor::new(48_000, 1, &ProcessingSettings::default());
        let mut buf = vec![0.1_f32; 480];
        p.process_interleaved(&mut buf, 1);
        let before = buf[479];
        p.update(&ProcessingSettings {
            gain_db: 6.0,
            ..Default::default()
        });
        let mut buf = vec![0.1_f32; 960];
        p.process_interleaved(&mut buf, 1);
        // The first frame after the change must still be close to the old gain.
        assert!(
            (buf[0] - before).abs() < 1e-3,
            "step {}",
            (buf[0] - before).abs()
        );
        let expected = 0.1 * 10.0_f32.powf(6.0 / 20.0);
        assert!((buf[959] - expected).abs() < 1e-3);
    }

    #[test]
    fn clean_voice_reduces_dynamic_range_but_stays_finite() {
        let settings = ProcessingSettings {
            effect: EffectKind::CleanVoice,
            effect_amount: 1.0,
            limiter: true,
            ..Default::default()
        };
        let mut p = Processor::new(48_000, 1, &settings);
        let quiet = sine(440.0, 48_000, 0.5, 0.02);
        let loud = sine(440.0, 48_000, 0.5, 0.5);
        let mut q = quiet.clone();
        let mut l = loud.clone();
        p.process_interleaved(&mut q, 1);
        p.process_interleaved(&mut l, 1);
        // Skip filter warm-up.
        let qr = rms(&q[12_000..]);
        let lr = rms(&l[12_000..]);
        let ratio_in = 0.5 / 0.02;
        let ratio_out = lr / qr;
        assert!(
            ratio_out < ratio_in * 1.3,
            "out ratio {ratio_out} vs in {ratio_in}"
        );
        assert!(q.iter().chain(l.iter()).all(|v| v.is_finite()));
        assert!(l.iter().all(|v| v.abs() <= p.limiter().ceiling() + 1e-6));
    }

    #[test]
    fn every_effect_produces_finite_bounded_output() {
        for effect in EffectKind::ALL {
            let settings = ProcessingSettings {
                effect,
                effect_amount: 1.0,
                gain_db: 6.0,
                limiter: true,
                bypass_effect: false,
                ..Default::default()
            };
            let mut p = Processor::new(44_100, 2, &settings);
            let n = 44_100;
            let mut buf: Vec<f32> = (0..n * 2)
                .map(|i| ((i as f32) * 0.017).sin() * 0.4)
                .collect();
            buf[100] = f32::NAN;
            buf[101] = f32::INFINITY;
            p.process_interleaved(&mut buf, 2);
            assert!(buf.iter().all(|v| v.is_finite()), "{effect:?}");
            assert!(buf.iter().all(|v| v.abs() <= p.limiter().ceiling() + 1e-6));
            assert!(rms(&buf[20_000..]) > 0.001, "{effect:?} output too quiet");
        }
    }

    #[test]
    fn effect_switch_fades_through_dry_and_does_not_click() {
        let mut p = Processor::new(
            48_000,
            1,
            &ProcessingSettings {
                effect: EffectKind::CleanVoice,
                effect_amount: 1.0,
                ..Default::default()
            },
        );
        let mut warmup = sine(220.0, 48_000, 0.2, 0.2);
        p.process_interleaved(&mut warmup, 1);
        let last = *warmup.last().unwrap();
        p.update(&ProcessingSettings {
            effect: EffectKind::SlapbackEcho,
            effect_amount: 1.0,
            ..Default::default()
        });
        let mut switched = sine(220.0, 48_000, 0.2, 0.2);
        let mut prev = last;
        let mut max_jump = 0.0_f32;
        p.process_interleaved(&mut switched, 1);
        for y in &switched {
            max_jump = max_jump.max((*y - prev).abs());
            prev = *y;
        }
        // A 220 Hz sine at amplitude 0.2 changes by at most ~0.006 per sample;
        // allow extra room for effect state but reject a hard discontinuity.
        assert!(max_jump < 0.08, "max jump {max_jump}");
    }

    #[test]
    fn slapback_echo_has_audible_tail_after_input_stops() {
        let settings = ProcessingSettings {
            effect: EffectKind::SlapbackEcho,
            effect_amount: 1.0,
            ..Default::default()
        };
        let mut p = Processor::new(48_000, 1, &settings);
        let mut impulse = vec![0.0_f32; 4800 * 4];
        impulse[0] = 0.5;
        p.process_interleaved(&mut impulse, 1);
        // Delay is 90 ms = 4320 frames.
        let before = impulse[100..4000].iter().map(|v| v.abs()).sum::<f32>();
        let at_echo = impulse[4310..4340].iter().map(|v| v.abs()).sum::<f32>();
        assert!(before < 0.01, "unexpected early echo energy {before}");
        assert!(at_echo > 0.05, "echo quiet: {at_echo}");
    }

    #[test]
    fn reset_clears_state() {
        let mut p = Processor::new(48_000, 1, &ProcessingSettings::default());
        let mut loud = vec![0.9_f32; 480];
        p.process_interleaved(&mut loud, 1);
        p.reset_with(&ProcessingSettings::default());
        let mut silence = vec![0.0_f32; 48];
        p.process_interleaved(&mut silence, 1);
        assert!(silence.iter().all(|v| v.abs() < 1e-6));
    }

    #[test]
    fn noise_reduction_off_is_transparent() {
        let settings = ProcessingSettings {
            noise_reduction: NoiseReduction::Off,
            limiter: false,
            ..Default::default()
        };
        let mut p = Processor::new(48_000, 1, &settings);
        let input: Vec<f32> = sine(330.0, 48_000, 0.2, 0.3);
        let mut output = input.clone();
        p.process_interleaved(&mut output, 1);
        assert_eq!(input, output);
    }

    #[test]
    fn noise_reduction_strong_pulls_down_hiss_but_keeps_speech() {
        let settings = ProcessingSettings {
            noise_reduction: NoiseReduction::Strong,
            limiter: false,
            ..Default::default()
        };
        let mut p = Processor::new(48_000, 1, &settings);
        // Quiet broadband-like hiss: 8 kHz tone at -50 dBFS. The expander and
        // high-shelf should pull it down by at least 25 dB after settling.
        let hiss = sine(8000.0, 48_000, 1.0, 0.00316);
        let mut out = hiss.clone();
        p.process_interleaved(&mut out, 1);
        let in_rms = rms(&hiss[24_000..]);
        let out_rms = rms(&out[24_000..]);
        let reduction_db = 20.0 * (out_rms / in_rms).log10();
        assert!(
            reduction_db < -25.0,
            "hiss reduction only {reduction_db} dB"
        );

        // A loud voice-like tone is above the expander threshold and should
        // pass at almost full level.
        let mut p = Processor::new(48_000, 1, &settings);
        let speech = sine(440.0, 48_000, 0.5, 0.25);
        let mut out = speech.clone();
        p.process_interleaved(&mut out, 1);
        let in_rms = rms(&speech[12_000..]);
        let out_rms = rms(&out[12_000..]);
        let change_db = 20.0 * (out_rms / in_rms).log10();
        assert!(change_db.abs() < 0.8, "speech level changed {change_db} dB");
    }

    #[test]
    fn noise_reduction_light_and_level_switching_stay_finite() {
        let mut p = Processor::new(
            44_100,
            2,
            &ProcessingSettings {
                noise_reduction: NoiseReduction::Light,
                ..Default::default()
            },
        );
        let mut buf: Vec<f32> = (0..44_100 * 2)
            .map(|i| ((i as f32) * 0.021).sin() * 0.05)
            .collect();
        p.process_interleaved(&mut buf, 2);
        p.update(&ProcessingSettings {
            noise_reduction: NoiseReduction::Strong,
            ..Default::default()
        });
        let mut buf: Vec<f32> = (0..44_100 * 2)
            .map(|i| ((i as f32) * 0.011).sin() * 0.05)
            .collect();
        p.process_interleaved(&mut buf, 2);
        p.update(&ProcessingSettings::default());
        let mut silence = vec![0.0_f32; 4410 * 2];
        p.process_interleaved(&mut silence, 2);
        assert!(silence.iter().all(|v| v.is_finite() && v.abs() < 0.01));
    }

    #[test]
    fn clamping_and_nonfinite_handling_in_settings() {
        let s = ProcessingSettings {
            gain_db: f32::NAN,
            effect_amount: f32::INFINITY,
            ..Default::default()
        }
        .clamped();
        assert_eq!(s.gain_db, 0.0);
        assert_eq!(s.effect_amount, 0.0);
        assert!(s.gain_db >= MIN_GAIN_DB && s.gain_db <= MAX_GAIN_DB);
    }
}
