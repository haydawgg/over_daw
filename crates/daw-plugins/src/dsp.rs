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
        let sample_rate = sample_rate.max(1.0);
        let hi = (sample_rate * 0.49).max(1.0);
        let cutoff = cutoff.clamp(10.0_f32.min(hi), hi);
        let g = (PI * cutoff / sample_rate).tan();
        self.k = 1.0 / q.max(0.05);
        self.a1 = 1.0 / (1.0 + g * (g + self.k));
        self.a2 = g * self.a1;
        self.a3 = g * self.a2;
    }

    /// Frames for a driven filter to settle by 120 dB with no more input.
    /// Bounds include any smoothing interval between the current and target controls.
    pub(crate) fn ringout_frames(
        sample_rate: f32,
        (f0, f1): (f32, f32),
        (q0, q1): (f32, f32),
    ) -> u32 {
        let clamp = |f: f32| f.max(10.).min(sample_rate * 0.49);
        let edge = clamp(f0).min(sample_rate * 0.5 - clamp(f1));
        let x = std::f64::consts::TAU * f64::from(edge) / f64::from(sample_rate);
        // For the bilinear SVF the underdamped pole radius satisfies
        // -ln(r) >= sin(w)/(2Q); for the slower real pole, >= Q*sin(w).
        // sin(w) = sin(x) >= x - x³/6 for the folded frequency x in [0,π/2].
        // Use the slower damping endpoint and reserve 120 dB of decay.
        let q_factor = if q0 < 0.5 {
            (2. * q1).max(1. / q0)
        } else {
            2. * q1
        };
        let sin_lower = x * (1. - x * x / 6.);
        (2. + (6. * std::f64::consts::LN_10 * f64::from(q_factor) / sin_lower).ceil()) as u32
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

    /// Upper bound while this monotonic smoother settles to a fixed target.
    /// Before the first sample (or after reset), the target is the initial value.
    pub(crate) fn upper_bound(&self, target: f32) -> f32 {
        self.value.max(target)
    }

    /// Both endpoints of a monotonic transition (a reset starts at the target).
    pub(crate) fn bounds(&self, target: f32) -> (f32, f32) {
        (self.value.min(target), self.value.max(target))
    }

    /// Whether [`Self::next`] with `target` would return the current value
    /// unchanged (the smoother sits at its fixed point), so a whole block
    /// can use that value without stepping per sample.
    #[inline]
    pub fn is_settled(&self, target: f32) -> bool {
        !self.value.is_nan() && self.value + (target - self.value) * self.coefficient == self.value
    }
}

/// Time constant of the fade that rounds off a cut (see [`Declick`]).
const DECLICK_SECS: f32 = 0.001;
/// By now a rounded-off cut has faded below -100 dB and is dropped.
pub(crate) const DECLICK_TAIL_SECS: f32 = 0.012;

/// Rounds off cuts. Where a voice stops dead (the sample ends, or another
/// note takes the voice) its last level fades out instead of dropping to
/// zero in one frame. The samples themselves play unchanged.
#[derive(Default)]
pub(crate) struct Declick {
    level: [f32; 2],
    frames_left: u32,
}

impl Declick {
    pub(crate) fn cut(&mut self, from: [f32; 2], sample_rate: f32) {
        self.level[0] += from[0];
        self.level[1] += from[1];
        self.frames_left = (DECLICK_TAIL_SECS * sample_rate) as u32;
    }

    /// The per-frame `decay` for [`Self::next`] at this sample rate.
    pub(crate) fn decay(sample_rate: f32) -> f32 {
        (-1.0 / (sample_rate.max(1.0) * DECLICK_SECS)).exp()
    }

    pub(crate) fn next(&mut self, decay: f32) -> [f32; 2] {
        if self.frames_left == 0 {
            return [0.0; 2];
        }
        self.frames_left -= 1;
        if self.frames_left == 0 {
            self.level = [0.0; 2];
        }
        self.level = self.level.map(|level| level * decay);
        self.level
    }
}

/// Stereo Direct-Form-II-transposed biquad with f64 state (low-frequency
/// numerical precision, no limit-cycle noise). One coefficient set serves
/// both channels; each channel keeps its own delay state.
#[derive(Clone, Copy)]
pub struct StereoBiquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1_left: f64,
    z2_left: f64,
    z1_right: f64,
    z2_right: f64,
}

impl Default for StereoBiquad {
    fn default() -> Self {
        Self::new()
    }
}

impl StereoBiquad {
    /// Identity filter (b0 = 1, everything else 0): passes audio unchanged.
    pub fn new() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1_left: 0.0,
            z2_left: 0.0,
            z1_right: 0.0,
            z2_right: 0.0,
        }
    }

    pub fn set_coeffs(&mut self, coeffs: (f64, f64, f64, f64, f64)) {
        (self.b0, self.b1, self.b2, self.a1, self.a2) = coeffs;
    }

    pub fn reset(&mut self) {
        self.z1_left = 0.0;
        self.z2_left = 0.0;
        self.z1_right = 0.0;
        self.z2_right = 0.0;
    }

    #[inline]
    fn process_channel(
        coeffs: (f64, f64, f64, f64, f64),
        input: f32,
        z1: &mut f64,
        z2: &mut f64,
    ) -> f32 {
        let (b0, b1, b2, a1, a2) = coeffs;
        let x = f64::from(input);
        let y = b0 * x + *z1;
        *z1 = b1 * x - a1 * y + *z2;
        *z2 = b2 * x - a2 * y;
        y as f32
    }

    #[inline]
    pub fn process(&mut self, left: f32, right: f32) -> (f32, f32) {
        let coeffs = (self.b0, self.b1, self.b2, self.a1, self.a2);
        let left = Self::process_channel(coeffs, left, &mut self.z1_left, &mut self.z2_left);
        let right = Self::process_channel(coeffs, right, &mut self.z1_right, &mut self.z2_right);
        (left, right)
    }
}

fn normalize(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> (f64, f64, f64, f64, f64) {
    (b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0)
}

fn shelf_alpha(freq: f64, sample_rate: f64, q: f64) -> (f64, f64) {
    let w0 = 2.0 * core::f64::consts::PI * freq / sample_rate;
    (w0, w0.sin() / (2.0 * q))
}

/// RBJ high-pass coefficients `(b0, b1, b2, a1, a2)`, a0-normalized.
pub fn highpass_coeffs(freq: f32, q: f32, sample_rate: f32) -> (f64, f64, f64, f64, f64) {
    let (w0, alpha) = shelf_alpha(f64::from(freq), f64::from(sample_rate), f64::from(q));
    let cos = w0.cos();
    normalize(
        (1.0 + cos) / 2.0,
        -(1.0 + cos),
        (1.0 + cos) / 2.0,
        1.0 + alpha,
        -2.0 * cos,
        1.0 - alpha,
    )
}

/// RBJ low-pass coefficients `(b0, b1, b2, a1, a2)`, a0-normalized.
pub fn lowpass_coeffs(freq: f32, q: f32, sample_rate: f32) -> (f64, f64, f64, f64, f64) {
    let (w0, alpha) = shelf_alpha(f64::from(freq), f64::from(sample_rate), f64::from(q));
    let cos = w0.cos();
    normalize(
        (1.0 - cos) / 2.0,
        1.0 - cos,
        (1.0 - cos) / 2.0,
        1.0 + alpha,
        -2.0 * cos,
        1.0 - alpha,
    )
}

/// RBJ peaking-EQ coefficients `(b0, b1, b2, a1, a2)`, a0-normalized.
pub fn peaking_coeffs(
    freq: f32,
    gain_db: f32,
    q: f32,
    sample_rate: f32,
) -> (f64, f64, f64, f64, f64) {
    let (w0, alpha) = shelf_alpha(f64::from(freq), f64::from(sample_rate), f64::from(q));
    let cos = w0.cos();
    let a = 10.0_f64.powf(f64::from(gain_db) / 40.0);
    normalize(
        1.0 + alpha * a,
        -2.0 * cos,
        1.0 - alpha * a,
        1.0 + alpha / a,
        -2.0 * cos,
        1.0 - alpha / a,
    )
}

/// RBJ low-shelf coefficients `(b0, b1, b2, a1, a2)`, a0-normalized.
pub fn low_shelf_coeffs(
    freq: f32,
    gain_db: f32,
    q: f32,
    sample_rate: f32,
) -> (f64, f64, f64, f64, f64) {
    let (w0, alpha) = shelf_alpha(f64::from(freq), f64::from(sample_rate), f64::from(q));
    let cos = w0.cos();
    let a = 10.0_f64.powf(f64::from(gain_db) / 40.0);
    let two_sqrt_a_alpha = 2.0 * alpha * a.sqrt();
    normalize(
        a * ((a + 1.0) - (a - 1.0) * cos + two_sqrt_a_alpha),
        2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
        a * ((a + 1.0) - (a - 1.0) * cos - two_sqrt_a_alpha),
        (a + 1.0) + (a - 1.0) * cos + two_sqrt_a_alpha,
        -2.0 * ((a - 1.0) + (a + 1.0) * cos),
        (a + 1.0) + (a - 1.0) * cos - two_sqrt_a_alpha,
    )
}

/// RBJ high-shelf coefficients `(b0, b1, b2, a1, a2)`, a0-normalized.
pub fn high_shelf_coeffs(
    freq: f32,
    gain_db: f32,
    q: f32,
    sample_rate: f32,
) -> (f64, f64, f64, f64, f64) {
    let (w0, alpha) = shelf_alpha(f64::from(freq), f64::from(sample_rate), f64::from(q));
    let cos = w0.cos();
    let a = 10.0_f64.powf(f64::from(gain_db) / 40.0);
    let two_sqrt_a_alpha = 2.0 * alpha * a.sqrt();
    normalize(
        a * ((a + 1.0) + (a - 1.0) * cos + two_sqrt_a_alpha),
        -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
        a * ((a + 1.0) + (a - 1.0) * cos - two_sqrt_a_alpha),
        (a + 1.0) - (a - 1.0) * cos + two_sqrt_a_alpha,
        2.0 * ((a - 1.0) - (a + 1.0) * cos),
        (a + 1.0) - (a - 1.0) * cos - two_sqrt_a_alpha,
    )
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

    #[test]
    fn svf_set_survives_degenerate_sample_rates() {
        let mut filter = Svf::new(1000.0, 0.707, 10.0);
        let out = filter.process(0.5);
        assert!(out.low.is_finite() && out.band.is_finite() && out.high.is_finite());
        filter.set(1000.0, 0.707, 0.0);
        assert!(filter.process(0.5).low.is_finite());
    }
}
