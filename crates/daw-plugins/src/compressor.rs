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
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.compressor",
        name: "OverDAW Compressor",
        description: "Stereo-linked compressor with soft knee, makeup gain and parallel mix",
        features: &[AUDIO_EFFECT, COMPRESSOR, MIXING, STEREO],
        instrument: false,
        params: PARAMS,
    };

    fn new(sample_rate: f32, _max_frames: usize) -> Self {
        Self {
            sample_rate,
            reduction: 0.0,
            makeup: Smoothed::new(0.02, sample_rate),
            mix: Smoothed::new(0.02, sample_rate),
        }
    }

    fn reset(&mut self) {
        self.reduction = 0.0;
        self.makeup.reset();
        self.mix.reset();
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        let attack = smoothing_coefficient(params[ATTACK] * 0.001, self.sample_rate);
        let release = smoothing_coefficient(params[RELEASE] * 0.001, self.sample_rate);
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let level = gain_to_db(l.abs().max(r.abs()));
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
    fn gain_curve_matches_ratio_above_the_knee() {
        assert_eq!(gain_reduction(-30.0, -18.0, 4.0, 6.0), 0.0);
        assert!((gain_reduction(-6.0, -18.0, 4.0, 6.0) - 9.0).abs() < 1e-4);
        let at_threshold = gain_reduction(-18.0, -18.0, 4.0, 6.0);
        assert!(at_threshold > 0.0 && at_threshold < 1.0);
        assert_eq!(gain_reduction(0.0, -18.0, 1.0, 0.0), 0.0);
    }
}
