//! OverDAW Compressor: a stereo-linked feed-forward compressor with a soft knee.

use clack_plugin::plugin::features::{AUDIO_EFFECT, COMPRESSOR, MIXING, STEREO};

use crate::dsp::{Smoothed, db_to_gain, gain_to_db, smoothing_coefficient};
use crate::framework::{Kernel, ParamSpec, PluginInfo, Unit};

const THRESHOLD: usize = 0;
const RATIO: usize = 1;
const ATTACK: usize = 2;
const RELEASE: usize = 3;
const KNEE: usize = 4;
const MAKEUP: usize = 5;
const MIX: usize = 6;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "Threshold", -60.0, 0.0, -18.0, Unit::Decibels),
    ParamSpec::new(1, "Ratio", 1.0, 20.0, 4.0, Unit::Ratio),
    ParamSpec::new(2, "Attack", 0.1, 100.0, 10.0, Unit::Milliseconds),
    ParamSpec::new(3, "Release", 10.0, 1000.0, 120.0, Unit::Milliseconds),
    ParamSpec::new(4, "Knee", 0.0, 12.0, 6.0, Unit::Decibels),
    ParamSpec::new(5, "Makeup", 0.0, 24.0, 0.0, Unit::Decibels),
    ParamSpec::new(6, "Mix", 0.0, 1.0, 1.0, Unit::Percent),
];

pub struct Compressor {
    sample_rate: f32,
    /// Current gain reduction in dB (positive numbers reduce).
    reduction: f32,
    makeup: Smoothed,
    mix: Smoothed,
    /// Per-sample sidechain peak levels for the current span (empty = none).
    sidechain_peak: Box<[f32]>,
    sidechain_active: bool,
    /// Explicit host connection signal (see `Kernel::set_sidechain_connected`).
    sidechain_connected: bool,
}

/// Static gain curve: how many dB to reduce a signal at `level_db`.
pub fn gain_reduction(level_db: f32, threshold: f32, ratio: f32, knee: f32) -> f32 {
    let over = level_db - threshold;
    let slope = 1.0 - 1.0 / ratio.max(1.0);
    if knee > 0.0 && over.abs() <= knee * 0.5 {
        slope * (over + knee * 0.5).powi(2) / (2.0 * knee)
    } else if over > 0.0 {
        slope * over
    } else {
        0.0
    }
}

impl Compressor {
    /// The gain reduction the compressor is currently applying, in dB.
    pub fn reduction_db(&self) -> f32 {
        self.reduction
    }
}

impl Kernel for Compressor {
    fn publish_meter(&self) -> u32 {
        self.reduction_db().to_bits()
    }

    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.compressor",
        name: "OverDAW Compressor",
        description: "Stereo-linked compressor with soft knee, makeup gain and parallel mix",
        features: &[AUDIO_EFFECT, COMPRESSOR, MIXING, STEREO],
        instrument: false,
        has_sidechain: true,
        params: PARAMS,
    };

    fn new(sample_rate: f32, max_frames: usize) -> Self {
        Self {
            sample_rate,
            reduction: 0.0,
            makeup: Smoothed::new(0.02, sample_rate),
            mix: Smoothed::new(0.02, sample_rate),
            sidechain_peak: vec![0.0; max_frames.max(1)].into_boxed_slice(),
            sidechain_active: false,
            sidechain_connected: false,
        }
    }

    fn reset(&mut self) {
        self.reduction = 0.0;
        self.makeup.reset();
        self.mix.reset();
        self.sidechain_peak.fill(0.0);
        self.sidechain_active = false;
        self.sidechain_connected = false;
    }

    fn set_sidechain_connected(&mut self, connected: bool) {
        self.sidechain_connected = connected;
    }

    fn set_sidechain(&mut self, left: &[f32], right: &[f32]) {
        let n = left.len().min(right.len()).min(self.sidechain_peak.len());
        if n == 0 {
            self.sidechain_active = false;
            return;
        }
        for index in 0..n {
            let peak = left[index].abs().max(right[index].abs());
            self.sidechain_peak[index] = if peak.is_finite() { peak } else { 0.0 };
        }
        self.sidechain_peak[n..].fill(0.0);
        // Connectedness is explicit (host constant-mask), never inferred
        // from level: a silent gap between kicks must release against the
        // sidechain detector, not fall back to self-compression.
        self.sidechain_active = self.sidechain_connected;
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        let attack = smoothing_coefficient(params[ATTACK] * 0.001, self.sample_rate);
        let release = smoothing_coefficient(params[RELEASE] * 0.001, self.sample_rate);
        for (index, (l, r)) in left.iter_mut().zip(right.iter_mut()).enumerate() {
            // Non-finite samples are silenced, never passed through.
            if !l.is_finite() {
                *l = 0.0;
            }
            if !r.is_finite() {
                *r = 0.0;
            }
            // A connected sidechain drives the detector instead
            // of the effect's own input (the input is never passed through).
            let detector = if self.sidechain_active {
                self.sidechain_peak[index.min(self.sidechain_peak.len() - 1)]
            } else {
                l.abs().max(r.abs())
            };
            let level = gain_to_db(detector);
            let target = gain_reduction(level, params[THRESHOLD], params[RATIO], params[KNEE]);
            let coefficient = if target > self.reduction {
                attack
            } else {
                release
            };
            self.reduction += (target - self.reduction) * coefficient;
            let mix = self.mix.next(params[MIX]);
            let gain = db_to_gain(self.makeup.next(params[MAKEUP]) - self.reduction);
            let wet = 1.0 - mix + mix * gain;
            *l *= wet;
            *r *= wet;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connected_silent_sidechain_releases_instead_of_self_compressing() {
        let params: Vec<f32> = PARAMS.iter().map(|s| s.default as f32).collect();
        let run = |connected: bool| {
            let mut comp = Compressor::new(48_000.0, 512);
            comp.set_sidechain_connected(connected);
            comp.set_sidechain(&[0.0; 512], &[0.0; 512]);
            let mut l = vec![0.5_f32; 48_000];
            let mut r = vec![0.5_f32; 48_000];
            comp.render(&params, &mut l, &mut r);
            l[24_000..].iter().map(|s| s * s).sum::<f32>() / 24_000.0
        };
        let released = run(true);
        let self_compressed = run(false);
        assert!(
            released > self_compressed * 1.2,
            "connected silent sidechain should release: {released} vs {self_compressed}"
        );
    }

    #[test]
    fn gain_curve_matches_ratio_above_the_knee() {
        assert_eq!(gain_reduction(-30.0, -18.0, 4.0, 6.0), 0.0);
        assert!((gain_reduction(-6.0, -18.0, 4.0, 6.0) - 9.0).abs() < 1e-4);
        let at_threshold = gain_reduction(-18.0, -18.0, 4.0, 6.0);
        assert!(at_threshold > 0.0 && at_threshold < 1.0);
        assert_eq!(gain_reduction(0.0, -18.0, 1.0, 0.0), 0.0);
    }
}
