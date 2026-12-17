//! OverDAW EQ: a 5-band parametric equalizer (high-pass, two shelves, two
//! peaks) plus a low-pass, all bypassed when flat so unity settings are
//! bit-transparent.

use clack_plugin::plugin::features::{AUDIO_EFFECT, EQUALIZER, MIXING, STEREO};

use crate::dsp::{
    Smoothed, StereoBiquad, db_to_gain, high_shelf_coeffs, highpass_coeffs, low_shelf_coeffs,
    lowpass_coeffs, peaking_coeffs,
};
use crate::framework::{Kernel, ParamSpec, PluginInfo, Unit};

const HP_ON: usize = 0;
const HP_FREQ: usize = 1;
const LOW_FREQ: usize = 2;
const LOW_GAIN: usize = 3;
const LOW_MID_FREQ: usize = 4;
const LOW_MID_GAIN: usize = 5;
const LOW_MID_Q: usize = 6;
const HIGH_MID_FREQ: usize = 7;
const HIGH_MID_GAIN: usize = 8;
const HIGH_MID_Q: usize = 9;
const HIGH_FREQ: usize = 10;
const HIGH_GAIN: usize = 11;
const LP_ON: usize = 12;
const LP_FREQ: usize = 13;
const OUTPUT: usize = 14;

const SHELF_Q: f32 = core::f32::consts::FRAC_1_SQRT_2;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "HPF On", 0.0, 1.0, 0.0, Unit::Plain).stepped(),
    ParamSpec::new(1, "HPF Freq", 20.0, 500.0, 80.0, Unit::Hertz),
    ParamSpec::new(2, "Low Freq", 30.0, 500.0, 100.0, Unit::Hertz),
    ParamSpec::new(3, "Low Gain", -18.0, 18.0, 0.0, Unit::Decibels),
    ParamSpec::new(4, "Low-Mid Freq", 100.0, 3000.0, 400.0, Unit::Hertz),
    ParamSpec::new(5, "Low-Mid Gain", -18.0, 18.0, 0.0, Unit::Decibels),
    ParamSpec::new(6, "Low-Mid Q", 0.3, 8.0, 1.0, Unit::Plain),
    ParamSpec::new(7, "High-Mid Freq", 500.0, 10_000.0, 2500.0, Unit::Hertz),
    ParamSpec::new(8, "High-Mid Gain", -18.0, 18.0, 0.0, Unit::Decibels),
    ParamSpec::new(9, "High-Mid Q", 0.3, 8.0, 1.0, Unit::Plain),
    ParamSpec::new(10, "High Freq", 2000.0, 18_000.0, 8000.0, Unit::Hertz),
    ParamSpec::new(11, "High Gain", -18.0, 18.0, 0.0, Unit::Decibels),
    ParamSpec::new(12, "LPF On", 0.0, 1.0, 0.0, Unit::Plain).stepped(),
    ParamSpec::new(13, "LPF Freq", 1000.0, 20_000.0, 16_000.0, Unit::Hertz),
    ParamSpec::new(14, "Output", -18.0, 18.0, 0.0, Unit::Decibels),
];

/// Coefficient inputs a band was last computed from, to skip redundant work.
#[derive(Clone, Copy)]
struct BandCoeffs {
    freq: f32,
    gain_db: f32,
    q: f32,
}

impl BandCoeffs {
    const EMPTY: Self = Self {
        freq: f32::NAN,
        gain_db: f32::NAN,
        q: f32::NAN,
    };

    fn needs_update(self, freq: f32, gain_db: f32, q: f32) -> bool {
        !self.freq.is_finite()
            || (freq - self.freq).abs() > self.freq.abs() * 1e-4 + 0.01
            || (gain_db - self.gain_db).abs() > 1e-3
            || (q - self.q).abs() > 1e-4
    }
}

/// One sample's band gains (dB) and linear output gain.
#[derive(Clone, Copy)]
struct BandGains {
    low: f32,
    low_mid: f32,
    high_mid: f32,
    high: f32,
    output: f32,
}

pub struct Eq {
    sample_rate: f32,
    high_pass: StereoBiquad,
    low_shelf: StereoBiquad,
    low_mid: StereoBiquad,
    high_mid: StereoBiquad,
    high_shelf: StereoBiquad,
    low_pass: StereoBiquad,
    high_pass_coeffs: BandCoeffs,
    low_coeffs: BandCoeffs,
    low_mid_coeffs: BandCoeffs,
    high_mid_coeffs: BandCoeffs,
    high_coeffs: BandCoeffs,
    low_pass_coeffs: BandCoeffs,
    hp_freq: Smoothed,
    low_freq: Smoothed,
    low_gain: Smoothed,
    low_mid_freq: Smoothed,
    low_mid_gain: Smoothed,
    low_mid_q: Smoothed,
    high_mid_freq: Smoothed,
    high_mid_gain: Smoothed,
    high_mid_q: Smoothed,
    high_freq: Smoothed,
    high_gain: Smoothed,
    lp_freq: Smoothed,
    output: Smoothed,
}

impl Eq {
    fn clamped_freq(freq: f32, sample_rate: f32) -> f32 {
        freq.clamp(10.0, sample_rate * 0.49)
    }

    /// Advances every parameter smoother one sample and refreshes any band
    /// whose coefficients moved. Returns the band gains (dB) and the linear
    /// output gain for this sample.
    fn step_bands(&mut self, params: &[f32]) -> BandGains {
        let sr = self.sample_rate;
        let hp_freq = Self::clamped_freq(self.hp_freq.next(params[HP_FREQ]), sr);
        if self
            .high_pass_coeffs
            .needs_update(hp_freq, 0.0, core::f32::consts::FRAC_1_SQRT_2)
        {
            self.high_pass.set_coeffs(highpass_coeffs(
                hp_freq,
                core::f32::consts::FRAC_1_SQRT_2,
                sr,
            ));
            self.high_pass_coeffs = BandCoeffs {
                freq: hp_freq,
                gain_db: 0.0,
                q: core::f32::consts::FRAC_1_SQRT_2,
            };
        }
        let low_freq = Self::clamped_freq(self.low_freq.next(params[LOW_FREQ]), sr);
        let low_gain = self.low_gain.next(params[LOW_GAIN]);
        if self.low_coeffs.needs_update(low_freq, low_gain, SHELF_Q) {
            self.low_shelf
                .set_coeffs(low_shelf_coeffs(low_freq, low_gain, SHELF_Q, sr));
            self.low_coeffs = BandCoeffs {
                freq: low_freq,
                gain_db: low_gain,
                q: SHELF_Q,
            };
        }
        let low_mid_freq = Self::clamped_freq(self.low_mid_freq.next(params[LOW_MID_FREQ]), sr);
        let low_mid_gain = self.low_mid_gain.next(params[LOW_MID_GAIN]);
        let low_mid_q = self.low_mid_q.next(params[LOW_MID_Q]);
        if self
            .low_mid_coeffs
            .needs_update(low_mid_freq, low_mid_gain, low_mid_q)
        {
            self.low_mid
                .set_coeffs(peaking_coeffs(low_mid_freq, low_mid_gain, low_mid_q, sr));
            self.low_mid_coeffs = BandCoeffs {
                freq: low_mid_freq,
                gain_db: low_mid_gain,
                q: low_mid_q,
            };
        }
        let high_mid_freq = Self::clamped_freq(self.high_mid_freq.next(params[HIGH_MID_FREQ]), sr);
        let high_mid_gain = self.high_mid_gain.next(params[HIGH_MID_GAIN]);
        let high_mid_q = self.high_mid_q.next(params[HIGH_MID_Q]);
        if self
            .high_mid_coeffs
            .needs_update(high_mid_freq, high_mid_gain, high_mid_q)
        {
            self.high_mid
                .set_coeffs(peaking_coeffs(high_mid_freq, high_mid_gain, high_mid_q, sr));
            self.high_mid_coeffs = BandCoeffs {
                freq: high_mid_freq,
                gain_db: high_mid_gain,
                q: high_mid_q,
            };
        }
        let high_freq = Self::clamped_freq(self.high_freq.next(params[HIGH_FREQ]), sr);
        let high_gain = self.high_gain.next(params[HIGH_GAIN]);
        if self.high_coeffs.needs_update(high_freq, high_gain, SHELF_Q) {
            self.high_shelf
                .set_coeffs(high_shelf_coeffs(high_freq, high_gain, SHELF_Q, sr));
            self.high_coeffs = BandCoeffs {
                freq: high_freq,
                gain_db: high_gain,
                q: SHELF_Q,
            };
        }
        let lp_freq = Self::clamped_freq(self.lp_freq.next(params[LP_FREQ]), sr);
        if self
            .low_pass_coeffs
            .needs_update(lp_freq, 0.0, core::f32::consts::FRAC_1_SQRT_2)
        {
            self.low_pass.set_coeffs(lowpass_coeffs(
                lp_freq,
                core::f32::consts::FRAC_1_SQRT_2,
                sr,
            ));
            self.low_pass_coeffs = BandCoeffs {
                freq: lp_freq,
                gain_db: 0.0,
                q: core::f32::consts::FRAC_1_SQRT_2,
            };
        }
        BandGains {
            low: low_gain,
            low_mid: low_mid_gain,
            high_mid: high_mid_gain,
            high: high_gain,
            output: db_to_gain(self.output.next(params[OUTPUT])),
        }
    }

    /// Filters one stereo frame through the enabled bands.
    #[inline]
    fn process_frame(
        &mut self,
        gains: BandGains,
        hp_on: bool,
        lp_on: bool,
        l: &mut f32,
        r: &mut f32,
    ) {
        // One non-finite sample would poison every band's DF2T state
        // until reset; sanitize at the input.
        let mut sample = (
            if l.is_finite() { *l } else { 0.0 },
            if r.is_finite() { *r } else { 0.0 },
        );
        if hp_on {
            sample = self.high_pass.process(sample.0, sample.1);
        }
        if gains.low.abs() >= 0.01 {
            sample = self.low_shelf.process(sample.0, sample.1);
        } else {
            // A bypassed band must not resume from stale filter state.
            self.low_shelf.reset();
        }
        if gains.low_mid.abs() >= 0.01 {
            sample = self.low_mid.process(sample.0, sample.1);
        } else {
            // A bypassed band must not resume from stale filter state.
            self.low_mid.reset();
        }
        if gains.high_mid.abs() >= 0.01 {
            sample = self.high_mid.process(sample.0, sample.1);
        } else {
            // A bypassed band must not resume from stale filter state.
            self.high_mid.reset();
        }
        if gains.high.abs() >= 0.01 {
            sample = self.high_shelf.process(sample.0, sample.1);
        } else {
            // A bypassed band must not resume from stale filter state.
            self.high_shelf.reset();
        }
        if lp_on {
            sample = self.low_pass.process(sample.0, sample.1);
        }
        let output_gain = gains.output;
        *l = sample.0 * output_gain;
        *r = sample.1 * output_gain;
    }
}

impl Kernel for Eq {
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.eq",
        name: "OverDAW EQ",
        description: "5-band parametric equalizer with high/low-pass filters",
        features: &[AUDIO_EFFECT, EQUALIZER, MIXING, STEREO],
        instrument: false,
        has_sidechain: false,
        params: PARAMS,
    };

    fn new(sample_rate: f32, _max_frames: usize) -> Self {
        let smoothed = || Smoothed::new(0.02, sample_rate);
        Self {
            sample_rate,
            high_pass: StereoBiquad::new(),
            low_shelf: StereoBiquad::new(),
            low_mid: StereoBiquad::new(),
            high_mid: StereoBiquad::new(),
            high_shelf: StereoBiquad::new(),
            low_pass: StereoBiquad::new(),
            high_pass_coeffs: BandCoeffs::EMPTY,
            low_coeffs: BandCoeffs::EMPTY,
            low_mid_coeffs: BandCoeffs::EMPTY,
            high_mid_coeffs: BandCoeffs::EMPTY,
            high_coeffs: BandCoeffs::EMPTY,
            low_pass_coeffs: BandCoeffs::EMPTY,
            hp_freq: smoothed(),
            low_freq: smoothed(),
            low_gain: smoothed(),
            low_mid_freq: smoothed(),
            low_mid_gain: smoothed(),
            low_mid_q: smoothed(),
            high_mid_freq: smoothed(),
            high_mid_gain: smoothed(),
            high_mid_q: smoothed(),
            high_freq: smoothed(),
            high_gain: smoothed(),
            lp_freq: smoothed(),
            output: smoothed(),
        }
    }

    fn reset(&mut self) {
        for band in [
            &mut self.high_pass,
            &mut self.low_shelf,
            &mut self.low_mid,
            &mut self.high_mid,
            &mut self.high_shelf,
            &mut self.low_pass,
        ] {
            band.reset();
        }
        for smoother in [
            &mut self.hp_freq,
            &mut self.low_freq,
            &mut self.low_gain,
            &mut self.low_mid_freq,
            &mut self.low_mid_gain,
            &mut self.low_mid_q,
            &mut self.high_mid_freq,
            &mut self.high_mid_gain,
            &mut self.high_mid_q,
            &mut self.high_freq,
            &mut self.high_gain,
            &mut self.lp_freq,
            &mut self.output,
        ] {
            smoother.reset();
        }
        self.high_pass_coeffs = BandCoeffs::EMPTY;
        self.low_coeffs = BandCoeffs::EMPTY;
        self.low_mid_coeffs = BandCoeffs::EMPTY;
        self.high_mid_coeffs = BandCoeffs::EMPTY;
        self.high_coeffs = BandCoeffs::EMPTY;
        self.low_pass_coeffs = BandCoeffs::EMPTY;
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        let hp_on = params[HP_ON] >= 0.5;
        let lp_on = params[LP_ON] >= 0.5;
        // A bypassed band must not keep its delay registers: re-enabling it
        // would otherwise ring out whatever was in the filter when it was
        // switched off (audible as a stale tail / DC thump).
        if !hp_on {
            self.high_pass.reset();
            self.high_pass_coeffs = BandCoeffs::EMPTY;
        }
        if !lp_on {
            self.low_pass.reset();
            self.low_pass_coeffs = BandCoeffs::EMPTY;
        }
        // With every smoother at its fixed point, each sample would compute
        // the same parameters and coefficients: do that once per block.
        let settled = self.hp_freq.is_settled(params[HP_FREQ])
            && self.low_freq.is_settled(params[LOW_FREQ])
            && self.low_gain.is_settled(params[LOW_GAIN])
            && self.low_mid_freq.is_settled(params[LOW_MID_FREQ])
            && self.low_mid_gain.is_settled(params[LOW_MID_GAIN])
            && self.low_mid_q.is_settled(params[LOW_MID_Q])
            && self.high_mid_freq.is_settled(params[HIGH_MID_FREQ])
            && self.high_mid_gain.is_settled(params[HIGH_MID_GAIN])
            && self.high_mid_q.is_settled(params[HIGH_MID_Q])
            && self.high_freq.is_settled(params[HIGH_FREQ])
            && self.high_gain.is_settled(params[HIGH_GAIN])
            && self.lp_freq.is_settled(params[LP_FREQ])
            && self.output.is_settled(params[OUTPUT]);
        if settled && !left.is_empty() {
            let gains = self.step_bands(params);
            for (l, r) in left.iter_mut().zip(right.iter_mut()) {
                self.process_frame(gains, hp_on, lp_on, l, r);
            }
            return;
        }
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let gains = self.step_bands(params);
            self.process_frame(gains, hp_on, lp_on, l, r);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults() -> Vec<f32> {
        Eq::INFO
            .params
            .iter()
            .map(|spec| spec.default as f32)
            .collect()
    }

    #[test]
    fn toggling_hpf_resets_its_delay_state() {
        // Audit #28: a bypassed biquad must not keep ringing when re-enabled.
        let mut eq = Eq::new(48_000.0, 512);
        let mut params = defaults();
        params[HP_ON] = 1.0;
        let mut left = vec![1.0_f32; 512];
        let mut right = vec![1.0_f32; 512];
        eq.render(&params, &mut left, &mut right);

        params[HP_ON] = 0.0;
        left.fill(0.0);
        right.fill(0.0);
        eq.render(&params, &mut left, &mut right);

        params[HP_ON] = 1.0;
        left.fill(0.0);
        right.fill(0.0);
        eq.render(&params, &mut left, &mut right);
        assert!(
            left.iter().chain(&right).all(|sample| *sample == 0.0),
            "HPF re-enabled with stale state: {:?}",
            &left[..8]
        );
    }

    #[test]
    fn toggling_lpf_resets_its_delay_state() {
        let mut eq = Eq::new(48_000.0, 512);
        let mut params = defaults();
        params[LP_ON] = 1.0;
        let mut left = vec![1.0_f32; 512];
        let mut right = vec![1.0_f32; 512];
        eq.render(&params, &mut left, &mut right);

        params[LP_ON] = 0.0;
        left.fill(0.0);
        right.fill(0.0);
        eq.render(&params, &mut left, &mut right);

        params[LP_ON] = 1.0;
        left.fill(0.0);
        right.fill(0.0);
        eq.render(&params, &mut left, &mut right);
        assert!(left.iter().chain(&right).all(|sample| *sample == 0.0));
    }
}
