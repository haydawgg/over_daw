//! OverDAW Chorus: a stereo modulated-delay chorus.

use std::f32::consts::{PI, TAU};

use clack_plugin::plugin::features::{AUDIO_EFFECT, CHORUS, STEREO};

use crate::dsp::Smoothed;
use crate::framework::{Kernel, ParamSpec, PluginInfo, Unit};

const RATE: usize = 0;
const DEPTH: usize = 1;
const DELAY: usize = 2;
const SPREAD: usize = 3;
const FEEDBACK: usize = 4;
const MIX: usize = 5;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "Rate", 0.05, 5.0, 0.6, Unit::Hertz),
    ParamSpec::new(1, "Depth", 0.0, 8.0, 2.5, Unit::Milliseconds),
    ParamSpec::new(2, "Delay", 4.0, 30.0, 11.0, Unit::Milliseconds),
    ParamSpec::new(3, "Width", 0.0, 1.0, 1.0, Unit::Percent),
    ParamSpec::new(4, "Feedback", 0.0, 0.7, 0.0, Unit::Percent),
    ParamSpec::new(5, "Mix", 0.0, 1.0, 0.5, Unit::Percent),
];

const MAX_DELAY_MS: f32 = 30.0 + 8.0 + 2.0;

pub struct Chorus {
    sample_rate: f32,
    buffer_l: Box<[f32]>,
    buffer_r: Box<[f32]>,
    write: usize,
    lfo: f32,
    delay: Smoothed,
    depth: Smoothed,
    mix: Smoothed,
}

fn read(buffer: &[f32], write: usize, delay_samples: f32) -> f32 {
    let len = buffer.len();
    let position = write as f32 + len as f32 - delay_samples;
    let base = position.floor();
    let frac = position - base;
    let a = buffer[base as usize % len];
    let b = buffer[(base as usize + 1) % len];
    a + (b - a) * frac
}

impl Kernel for Chorus {
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.chorus",
        name: "OverDAW Chorus",
        description: "Stereo chorus with width and feedback",
        features: &[AUDIO_EFFECT, CHORUS, STEREO],
        instrument: false,
        has_sidechain: false,
        params: PARAMS,
    };

    fn new(sample_rate: f32, _max_frames: usize) -> Self {
        let len = ((MAX_DELAY_MS * 0.001 * sample_rate) as usize + 4).next_power_of_two();
        Self {
            sample_rate,
            buffer_l: vec![0.0; len].into_boxed_slice(),
            buffer_r: vec![0.0; len].into_boxed_slice(),
            write: 0,
            lfo: 0.0,
            delay: Smoothed::new(0.05, sample_rate),
            depth: Smoothed::new(0.05, sample_rate),
            mix: Smoothed::new(0.02, sample_rate),
        }
    }

    fn reset(&mut self) {
        self.buffer_l.fill(0.0);
        self.buffer_r.fill(0.0);
        self.lfo = 0.0;
        self.delay.reset();
        self.depth.reset();
        self.mix.reset();
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        let ms = self.sample_rate * 0.001;
        let rate = params[RATE] / self.sample_rate;
        let offset = params[SPREAD] * PI;
        let feedback = params[FEEDBACK];
        let len = self.buffer_l.len();
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let base = self.delay.next(params[DELAY]) * ms;
            let depth = self.depth.next(params[DEPTH]) * ms;
            let mix = self.mix.next(params[MIX]);
            self.lfo = (self.lfo + rate).fract();
            let delay_l = base + depth * (0.5 + 0.5 * (self.lfo * TAU).sin());
            let delay_r = base + depth * (0.5 + 0.5 * (self.lfo * TAU + offset).sin());
            let wet_l = read(&self.buffer_l, self.write, delay_l.max(1.0));
            let wet_r = read(&self.buffer_r, self.write, delay_r.max(1.0));
            // Non-finite input must never enter the feedback delay line
            // (one NaN would poison the line until reset); writes are
            // clamped like the Delay kernel's.
            let dry_l = if l.is_finite() { *l } else { 0.0 };
            let dry_r = if r.is_finite() { *r } else { 0.0 };
            self.buffer_l[self.write] = (dry_l + wet_l * feedback).clamp(-4.0, 4.0);
            self.buffer_r[self.write] = (dry_r + wet_r * feedback).clamp(-4.0, 4.0);
            self.write = (self.write + 1) % len;
            // Equal-power crossfade keeps loudness steady across the mix range.
            let dry = (mix * PI * 0.5).cos();
            let wet = (mix * PI * 0.5).sin();
            *l = dry_l * dry + wet_l * wet;
            *r = dry_r * dry + wet_r * wet;
        }
    }
}
