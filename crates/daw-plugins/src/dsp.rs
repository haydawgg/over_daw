//! Small DSP building blocks shared by the built-in plugins.

use std::f32::consts::{PI, TAU};

#[inline]
pub fn db_to_gain(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

#[inline]
pub fn gain_to_db(gain: f32) -> f32 {
    20.0 * gain.max(1e-9).log10()
}

#[inline]
pub fn midi_to_hz(key: f32) -> f32 {
    440.0 * 2.0_f32.powf((key - 69.0) / 12.0)
}

/// Per-sample multiplier that makes an exponential envelope fall by 60 dB over `seconds`.
#[inline]
pub fn decay_coefficient(seconds: f32, sample_rate: f32) -> f32 {
    (-6.9078 / (seconds.max(1e-4) * sample_rate)).exp()
}

/// One-pole coefficient that reaches ~63 % of a step after `seconds`.
#[inline]
pub fn smoothing_coefficient(seconds: f32, sample_rate: f32) -> f32 {
    1.0 - (-1.0 / (seconds.max(1e-5) * sample_rate)).exp()
}

#[inline]
pub fn sine(phase: f32) -> f32 {
    (phase * TAU).sin()
}

/// Cheap white noise (xorshift32), deterministic so renders are repeatable.
#[derive(Clone, Copy)]
pub struct Noise(u32);

impl Noise {
    pub const fn new(seed: u32) -> Self {
        Self(if seed == 0 { 0x9E37_79B9 } else { seed })
    }

    #[inline]
    pub fn sample(&mut self) -> f32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        (x as f32 / u32::MAX as f32) * 2.0 - 1.0
    }
}

/// Topology-preserving-transform state-variable filter.
#[derive(Clone, Copy, Default)]
pub struct Svf {
    ic1: f32,
    ic2: f32,
    a1: f32,
    a2: f32,
    a3: f32,
    k: f32,
}

pub struct SvfOut {
    pub low: f32,
    pub band: f32,
    pub high: f32,
}

impl Svf {
    pub fn new(cutoff: f32, q: f32, sample_rate: f32) -> Self {
        let mut filter = Self::default();
        filter.set(cutoff, q, sample_rate);
        filter
    }

    pub fn set(&mut self, cutoff: f32, q: f32, sample_rate: f32) {
        let cutoff = cutoff.clamp(10.0, sample_rate * 0.49);
        let g = (PI * cutoff / sample_rate).tan();
        self.k = 1.0 / q.max(0.05);
        self.a1 = 1.0 / (1.0 + g * (g + self.k));
        self.a2 = g * self.a1;
        self.a3 = g * self.a2;
    }

    #[inline]
    pub fn process(&mut self, input: f32) -> SvfOut {
        let v3 = input - self.ic2;
        let v1 = self.a1 * self.ic1 + self.a2 * v3;
        let v2 = self.ic2 + self.a2 * self.ic1 + self.a3 * v3;
        self.ic1 = 2.0 * v1 - self.ic1;
        self.ic2 = 2.0 * v2 - self.ic2;
        SvfOut {
            low: v2,
            band: v1,
            high: input - self.k * v1 - v2,
        }
    }

    pub fn reset(&mut self) {
        self.ic1 = 0.0;
        self.ic2 = 0.0;
    }
}

/// Parameter smoother so knob moves and automation never click.
#[derive(Clone, Copy)]
pub struct Smoothed {
    value: f32,
    coefficient: f32,
}

impl Smoothed {
    pub fn new(seconds: f32, sample_rate: f32) -> Self {
        Self {
            value: f32::NAN,
            coefficient: smoothing_coefficient(seconds, sample_rate),
        }
    }

    #[inline]
    pub fn next(&mut self, target: f32) -> f32 {
        if self.value.is_nan() {
            self.value = target;
        }
        self.value += (target - self.value) * self.coefficient;
        self.value
    }

    pub fn reset(&mut self) {
        self.value = f32::NAN;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svf_lowpass_passes_dc_and_highpass_blocks_it() {
        let mut filter = Svf::new(1000.0, 0.707, 48_000.0);
        let mut out = SvfOut {
            low: 0.0,
            band: 0.0,
            high: 0.0,
        };
        for _ in 0..4800 {
            out = filter.process(1.0);
        }
        assert!((out.low - 1.0).abs() < 1e-3);
        assert!(out.high.abs() < 1e-3);
    }

    #[test]
    fn decay_coefficient_reaches_minus_sixty_db() {
        let coefficient = decay_coefficient(0.5, 1000.0);
        let level = coefficient.powi(500);
        assert!((gain_to_db(level) + 60.0).abs() < 0.1);
    }
}
