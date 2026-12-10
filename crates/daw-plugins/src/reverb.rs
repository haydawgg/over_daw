//! OverDAW Reverb: a stereo Freeverb-style room with pre-delay and width.

use clack_plugin::plugin::features::{AUDIO_EFFECT, REVERB, STEREO};

use crate::delay::{MAX_TAIL_SECONDS, tail_from_feedback};
use crate::dsp::Smoothed;
use crate::framework::{Kernel, ParamSpec, PluginInfo, Unit};

const SIZE: usize = 0;
const DAMPING: usize = 1;
const PREDELAY: usize = 2;
const WIDTH: usize = 3;
const MIX: usize = 4;

pub(crate) const MIX_ID: u32 = 4;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "Size", 0.0, 1.0, 0.7, Unit::Percent),
    ParamSpec::new(1, "Damping", 0.0, 1.0, 0.4, Unit::Percent),
    ParamSpec::new(2, "Pre-delay", 0.0, 100.0, 12.0, Unit::Milliseconds),
    ParamSpec::new(3, "Width", 0.0, 1.0, 1.0, Unit::Percent),
    ParamSpec::new(MIX_ID, "Mix", 0.0, 1.0, 0.3, Unit::Percent),
];

/// Freeverb comb and all-pass lengths at 44.1 kHz; the right channel adds `STEREO_SPREAD`.
const COMB_TUNING: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const ALLPASS_TUNING: [usize; 4] = [556, 441, 341, 225];
const STEREO_SPREAD: usize = 23;
const INPUT_GAIN: f32 = 0.015;
const WET_SCALE: f32 = 3.0;

struct Comb {
    buf: Box<[f32]>,
    idx: usize,
    store: f32,
}

impl Comb {
    #[inline]
    fn process(&mut self, input: f32, feedback: f32, damp: f32) -> f32 {
        let out = self.buf[self.idx];
        self.store = out * (1.0 - damp) + self.store * damp;
        if self.store.abs() < 1e-20 {
            self.store = 0.0;
        }
        self.buf[self.idx] = input + self.store * feedback;
        self.idx = (self.idx + 1) % self.buf.len();
        out
    }
}

struct AllPass {
    buf: Box<[f32]>,
    idx: usize,
}

impl AllPass {
    #[inline]
    fn process(&mut self, input: f32) -> f32 {
        let delayed = self.buf[self.idx];
        let delayed = if delayed.abs() < 1e-20 { 0.0 } else { delayed };
        self.buf[self.idx] = input + delayed * 0.5;
        self.idx = (self.idx + 1) % self.buf.len();
        delayed - input
    }
}

pub struct Reverb {
    sample_rate: f32,
    combs: [Vec<Comb>; 2],
    allpasses: [Vec<AllPass>; 2],
    predelay: Box<[f32]>,
    predelay_write: usize,
    mix: Smoothed,
    width: Smoothed,
    /// 1-pole DC blocker state per wet channel (`x1`, `y1`).
    dc_x1: [f32; 2],
    dc_y1: [f32; 2],
}

impl Kernel for Reverb {
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.reverb",
        name: "OverDAW Reverb",
        description: "Stereo room reverb with pre-delay and width; set Mix to 100 % on a return track",
        features: &[AUDIO_EFFECT, REVERB, STEREO],
        instrument: false,
        has_sidechain: false,
        params: PARAMS,
    };

    fn new(sample_rate: f32, _max_frames: usize) -> Self {
        let scale = |len: usize| ((len as f32 * sample_rate / 44_100.0).round() as usize).max(1);
        let channel = |spread: usize| {
            let combs = COMB_TUNING
                .iter()
                .map(|&len| Comb {
                    buf: vec![0.0; scale(len + spread)].into_boxed_slice(),
                    idx: 0,
                    store: 0.0,
                })
                .collect();
            let allpasses = ALLPASS_TUNING
                .iter()
                .map(|&len| AllPass {
                    buf: vec![0.0; scale(len + spread)].into_boxed_slice(),
                    idx: 0,
                })
                .collect();
            (combs, allpasses)
        };
        let (combs_l, allpasses_l) = channel(0);
        let (combs_r, allpasses_r) = channel(STEREO_SPREAD);
        Self {
            sample_rate,
            combs: [combs_l, combs_r],
            allpasses: [allpasses_l, allpasses_r],
            predelay: vec![0.0; (0.1 * sample_rate) as usize + 2].into_boxed_slice(),
            predelay_write: 0,
            mix: Smoothed::new(0.02, sample_rate),
            width: Smoothed::new(0.02, sample_rate),
            dc_x1: [0.0; 2],
            dc_y1: [0.0; 2],
        }
    }

    fn tail_frames(&self, params: &[f32]) -> u32 {
        // The longest comb sets the decay: each pass through it scales the
        // signal by the comb feedback (the damping low-pass has unity DC gain).
        let longest_comb = self.combs.iter().flatten().map(|comb| comb.buf.len()).max();
        let Some(longest_comb) = longest_comb else {
            return 0;
        };
        let feedback = f64::from(params[SIZE]) * 0.28 + 0.7;
        let decay = tail_from_feedback(
            longest_comb as f64,
            feedback,
            f64::from(params[MIX]),
            f64::from(self.sample_rate),
        );
        if decay == 0 {
            return 0;
        }
        // Pre-delay and the all-pass diffusers delay the decay further.
        let predelay = (f64::from(params[PREDELAY]) * 0.001 * f64::from(self.sample_rate)) as u32;
        let diffusion: usize = self
            .allpasses
            .iter()
            .flatten()
            .map(|ap| ap.buf.len())
            .max()
            .unwrap_or(0)
            * ALLPASS_TUNING.len();
        let cap = (MAX_TAIL_SECONDS * f64::from(self.sample_rate)) as u32;
        decay
            .saturating_add(predelay)
            .saturating_add(diffusion as u32)
            .min(cap)
    }

    fn reset(&mut self) {
        for comb in self.combs.iter_mut().flatten() {
            comb.buf.fill(0.0);
            comb.store = 0.0;
        }
        for allpass in self.allpasses.iter_mut().flatten() {
            allpass.buf.fill(0.0);
        }
        self.predelay.fill(0.0);
        self.mix.reset();
        self.width.reset();
        self.dc_x1 = [0.0; 2];
        self.dc_y1 = [0.0; 2];
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        let feedback = params[SIZE] * 0.28 + 0.7;
        let damp = params[DAMPING] * 0.4;
        let len = self.predelay.len();
        let delay = ((params[PREDELAY] * 0.001 * self.sample_rate) as usize).min(len - 1);
        let [combs_l, combs_r] = &mut self.combs;
        let [allpasses_l, allpasses_r] = &mut self.allpasses;
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let dry_l = if l.is_finite() { *l } else { 0.0 };
            let dry_r = if r.is_finite() { *r } else { 0.0 };
            self.predelay[self.predelay_write] = (dry_l + dry_r) * INPUT_GAIN;
            let input = self.predelay[(self.predelay_write + len - delay) % len];
            self.predelay_write = (self.predelay_write + 1) % len;

            let mut wet_l: f32 = combs_l
                .iter_mut()
                .map(|comb| comb.process(input, feedback, damp))
                .sum();
            let mut wet_r: f32 = combs_r
                .iter_mut()
                .map(|comb| comb.process(input, feedback, damp))
                .sum();
            for allpass in allpasses_l.iter_mut() {
                wet_l = allpass.process(wet_l);
            }
            for allpass in allpasses_r.iter_mut() {
                wet_r = allpass.process(wet_r);
            }
            // Width blends each side toward the mid signal.
            let width = self.width.next(params[WIDTH]);
            let mid = (wet_l + wet_r) * 0.5;
            let wet_l = mid + (wet_l - mid) * width;
            let wet_r = mid + (wet_r - mid) * width;
            // 1-pole DC blocker on the wet output: constant DC input
            // otherwise accumulates ~36x inside the comb bank.
            let block = |x: f32, x1: &mut f32, y1: &mut f32| {
                let mut y = x - *x1 + 0.995 * *y1;
                if y.abs() < 1e-20 {
                    y = 0.0;
                }
                *x1 = x;
                *y1 = y;
                y
            };
            let wet_l = block(wet_l, &mut self.dc_x1[0], &mut self.dc_y1[0]);
            let wet_r = block(wet_r, &mut self.dc_x1[1], &mut self.dc_y1[1]);

            let mix = self.mix.next(params[MIX]);
            *l = dry_l * (1.0 - mix) + wet_l * WET_SCALE * mix;
            *r = dry_r * (1.0 - mix) + wet_r * WET_SCALE * mix;
        }
    }
}
