//! OverDAW Saturator: a stereo-linked tanh soft-clipping saturator
//! (tape-style) with drive, a darkening tone low-pass, output gain and
//! a dry/wet mix.

use clack_plugin::plugin::features::{AUDIO_EFFECT, DISTORTION, STEREO};

use crate::dsp::{Smoothed, db_to_gain};
use crate::framework::{Kernel, ParamSpec, PluginInfo, Unit};

const DRIVE: usize = 0;
const MIX: usize = 1;
const TONE: usize = 2;
const OUTPUT: usize = 3;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "Drive", 0.0, 30.0, 6.0, Unit::Decibels),
    ParamSpec::new(1, "Mix", 0.0, 1.0, 1.0, Unit::Percent),
    ParamSpec::new(2, "Tone", 0.0, 1.0, 1.0, Unit::Percent),
    ParamSpec::new(3, "Output", -24.0, 24.0, 0.0, Unit::Decibels),
];

/// Tone knob endpoints: the knob maps exponentially between these cutoffs.
const TONE_MIN_HZ: f32 = 300.0;
const TONE_MAX_HZ: f32 = 18_000.0;

/// Tone filter states below this magnitude are flushed to zero (denormals).
const DENORMAL_FLUSH: f32 = 1e-18;

pub struct Saturator {
    sample_rate: f32,
    /// One-pole tone low-pass state, one per channel.
    tone_left: f32,
    tone_right: f32,
    drive: Smoothed,
    mix: Smoothed,
    tone: Smoothed,
    output: Smoothed,
}

/// Tone knob (0..1) to low-pass cutoff in Hz, exponentially mapped so the
/// knob travels evenly in octaves.
fn tone_cutoff(tone: f32) -> f32 {
    TONE_MIN_HZ * (TONE_MAX_HZ / TONE_MIN_HZ).powf(tone.clamp(0.0, 1.0))
}

/// One-pole low-pass coefficient for `cutoff_hz` at `sample_rate`.
fn tone_coefficient(cutoff_hz: f32, sample_rate: f32) -> f32 {
    let coeff = 1.0 - (-2.0 * core::f32::consts::PI * cutoff_hz / sample_rate.max(1.0)).exp();
    coeff.clamp(0.0, 1.0)
}

/// Parameter value clamped to its spec range; non-finite values fall back
/// to the default (the framework clamps host values too, but kernels are
/// also driven directly in tests).
fn clamped_param(params: &[f32], index: usize) -> f32 {
    let spec = &PARAMS[index];
    let value = params.get(index).copied().unwrap_or(spec.default as f32);
    if value.is_finite() {
        value.clamp(spec.min as f32, spec.max as f32)
    } else {
        spec.default as f32
    }
}

impl Saturator {
    /// One tone-filter step, flushing denormal state to silence.
    fn tone_step(state: &mut f32, input: f32, coeff: f32) -> f32 {
        *state += coeff * (input - *state);
        if !state.is_finite() || state.abs() < DENORMAL_FLUSH {
            *state = 0.0;
        }
        *state
    }
}

impl Kernel for Saturator {
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.saturator",
        name: "Saturator",
        description: "Tanh soft-clip saturation with drive, tone and output gain",
        features: &[AUDIO_EFFECT, DISTORTION, STEREO],
        instrument: false,
        has_sidechain: false,
        params: PARAMS,
    };

    fn new(sample_rate: f32, _max_frames: usize) -> Self {
        Self {
            sample_rate,
            tone_left: 0.0,
            tone_right: 0.0,
            drive: Smoothed::new(0.02, sample_rate),
            mix: Smoothed::new(0.02, sample_rate),
            tone: Smoothed::new(0.02, sample_rate),
            output: Smoothed::new(0.02, sample_rate),
        }
    }

    fn reset(&mut self) {
        self.tone_left = 0.0;
        self.tone_right = 0.0;
        self.drive.reset();
        self.mix.reset();
        self.tone.reset();
        self.output.reset();
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        let drive_db = clamped_param(params, DRIVE);
        let mix_target = clamped_param(params, MIX);
        let tone_target = clamped_param(params, TONE);
        let output_db = clamped_param(params, OUTPUT);
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            // Stereo-linked: every smoothed value (and so every gain and
            // filter coefficient) advances once per sample and serves
            // both channels identically; only the tone state is per-channel.
            let drive_gain = db_to_gain(self.drive.next(drive_db));
            let mix = self.mix.next(mix_target).clamp(0.0, 1.0);
            let tone = self.tone.next(tone_target).clamp(0.0, 1.0);
            let coeff = tone_coefficient(tone_cutoff(tone), self.sample_rate);
            let output_gain = db_to_gain(self.output.next(output_db));

            // Non-finite input is silence, never passed through or into
            // the tone filter state.
            let dry_l = if l.is_finite() { *l } else { 0.0 };
            let dry_r = if r.is_finite() { *r } else { 0.0 };

            let wet_l = Self::tone_step(&mut self.tone_left, (dry_l * drive_gain).tanh(), coeff);
            let wet_r = Self::tone_step(&mut self.tone_right, (dry_r * drive_gain).tanh(), coeff);

            let wet_l = wet_l * output_gain;
            let wet_r = wet_r * output_gain;
            *l = dry_l * (1.0 - mix) + wet_l * mix;
            *r = dry_r * (1.0 - mix) + wet_r * mix;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_no_alloc::assert_no_alloc;

    const SR: f32 = 48_000.0;

    fn defaults() -> Vec<f32> {
        PARAMS.iter().map(|spec| spec.default as f32).collect()
    }

    fn sine(freq: f32, seconds: f32, amplitude: f32) -> Vec<f32> {
        let frames = (SR * seconds) as usize;
        (0..frames)
            .map(|i| (2.0 * core::f32::consts::PI * freq * i as f32 / SR).sin() * amplitude)
            .collect()
    }

    fn render(input: &[f32], params: &[f32]) -> Vec<f32> {
        let mut saturator = Saturator::new(SR, 512);
        let (mut left, mut right) = (input.to_vec(), input.to_vec());
        saturator.render(params, &mut left, &mut right);
        assert_eq!(left, right, "linked channels must stay linked");
        left
    }

    fn rms_tail(samples: &[f32]) -> f32 {
        let tail = &samples[samples.len() / 2..];
        (tail.iter().map(|s| s * s).sum::<f32>() / tail.len() as f32).sqrt()
    }

    /// Magnitude of the `freq` component over a whole number of cycles.
    fn component_magnitude(samples: &[f32], freq: f32) -> f64 {
        let (mut re, mut im) = (0.0_f64, 0.0_f64);
        for (i, sample) in samples.iter().enumerate() {
            let phase = 2.0 * core::f64::consts::PI * f64::from(freq) * i as f64 / f64::from(SR);
            re += f64::from(*sample) * phase.cos();
            im -= f64::from(*sample) * phase.sin();
        }
        (re * re + im * im).sqrt() * 2.0 / samples.len() as f64
    }

    #[test]
    fn silence_in_is_silence_out() {
        let mut params = defaults();
        params[DRIVE] = 30.0;
        let output = render(&vec![0.0; 4096], &params);
        assert!(output.iter().all(|s| *s == 0.0));
    }

    #[test]
    fn mix_zero_is_exact_dry_passthrough() {
        let mut params = defaults();
        params[DRIVE] = 30.0;
        params[MIX] = 0.0;
        params[TONE] = 0.0;
        params[OUTPUT] = 24.0;
        let input = sine(440.0, 0.25, 0.8);
        let output = render(&input, &params);
        assert_eq!(output, input, "Mix=0 must pass the dry signal exactly");
    }

    #[test]
    fn hot_input_stays_bounded_and_finite() {
        let mut params = defaults();
        params[DRIVE] = 30.0;
        // Hot sustained signal, including non-finite samples that must be
        // silenced rather than poison the tone state.
        let mut input = sine(440.0, 0.5, 4.0);
        input[100] = f32::NAN;
        input[101] = f32::INFINITY;
        input[102] = f32::NEG_INFINITY;
        for tone in [0.0, 1.0] {
            params[TONE] = tone;
            let output = render(&input, &params);
            assert!(
                output.iter().all(|s| s.is_finite()),
                "tone {tone}: non-finite output"
            );
            // tanh bounds the wet path to +/-1 and the tone filter is a
            // convex blend of wet samples, so |out| <= 1 at 0 dB output
            // (the default) even for +/-4 hot input at max drive.
            let peak = output.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
            assert!(
                peak <= 1.0 + 1e-6,
                "tone {tone}: peak {peak} exceeds tanh bound"
            );
        }
    }

    #[test]
    fn increasing_drive_increases_saturation() {
        let input = sine(440.0, 1.0, 0.5);
        let third_harmonic_ratio = |drive_db: f32| {
            let mut params = defaults();
            params[DRIVE] = drive_db;
            let output = render(&input, &params);
            let tail = &output[output.len() / 2..];
            component_magnitude(tail, 1320.0) / component_magnitude(tail, 440.0)
        };
        let gentle = third_harmonic_ratio(0.0);
        let heavy = third_harmonic_ratio(30.0);
        assert!(
            heavy > gentle * 5.0 && heavy > 0.15,
            "3rd harmonic should grow with drive: {gentle} vs {heavy}"
        );
    }

    #[test]
    fn tone_darkens_high_frequency_energy() {
        // 8 kHz is far above the fully-closed 300 Hz tone cutoff and well
        // inside the fully-open 18 kHz cutoff.
        let input = sine(8000.0, 1.0, 0.5);
        let mut params = defaults();
        params[DRIVE] = 12.0;
        params[TONE] = 1.0;
        let open = rms_tail(&render(&input, &params));
        params[TONE] = 0.0;
        let dark = rms_tail(&render(&input, &params));
        assert!(
            dark < open * 0.25,
            "closed tone should remove HF energy: open {open} vs dark {dark}"
        );
    }

    #[test]
    fn output_gain_scales_level_as_expected() {
        let input = sine(440.0, 1.0, 0.5);
        let mut params = defaults();
        params[OUTPUT] = 0.0;
        let unity = rms_tail(&render(&input, &params));
        params[OUTPUT] = 12.0;
        let boosted = rms_tail(&render(&input, &params));
        let expected = db_to_gain(12.0);
        let ratio = boosted / unity;
        assert!(
            (ratio / expected - 1.0).abs() < 0.01,
            "+12 dB output should scale by {expected}, got {ratio}"
        );
    }

    #[test]
    fn render_is_allocation_free() {
        let mut saturator = Saturator::new(SR, 512);
        let mut params = defaults();
        let input = sine(440.0, 0.25, 0.8);
        let (mut left, mut right) = (input.clone(), input);
        assert_no_alloc(|| {
            saturator.render(&params, &mut left, &mut right);
            params[DRIVE] = 18.0;
            params[TONE] = 0.25;
            saturator.render(&params, &mut left, &mut right);
        });
        assert!(left.iter().chain(&right).all(|s| s.is_finite()));
    }

    #[test]
    fn extreme_param_values_are_clamped_and_safe() {
        let input = sine(440.0, 0.25, 4.0);
        // Out-of-range values clamp to the spec range (drive 30, tone 0,
        // output 24); non-finite values fall back to the defaults
        // (drive 6, mix 1, tone 1, output 0). Either way the output must
        // stay finite and within the tanh-times-output-gain bound.
        for params in [
            vec![1e9, -3.0, -50.0, 1e9],
            vec![f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::NAN],
            vec![-1e9, 99.0, 99.0, -1e9],
        ] {
            let mut saturator = Saturator::new(SR, 512);
            let (mut left, mut right) = (input.clone(), input.clone());
            saturator.render(&params, &mut left, &mut right);
            let bound = db_to_gain(params[OUTPUT].clamp(-24.0, 24.0)) + 1.0;
            assert!(
                left.iter()
                    .chain(&right)
                    .all(|s| s.is_finite() && s.abs() <= bound.max(1.0 + 1e-6)),
                "params {params:?} produced unbounded output"
            );
        }
    }
}
