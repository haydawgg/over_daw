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

    fn tail_frames(&self, params: &[f32]) -> u32 {
        // Each echo reads at most Delay + Depth ms in the past. Use both
        // the current and target settings: a last-moment automation change
        // cannot instantly shorten the smoothed tap or silence the wet mix.
        let max_ms = self.delay.upper_bound(params[DELAY]) + self.depth.upper_bound(params[DEPTH]);
        let longest_tap = (f64::from(max_ms) * 0.001 * f64::from(self.sample_rate))
            .ceil()
            .max(1.0);
        crate::delay::tail_from_feedback(
            longest_tap,
            f64::from(params[FEEDBACK]),
            f64::from(self.mix.upper_bound(params[MIX])),
            f64::from(self.sample_rate),
        )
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

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults() -> Vec<f32> {
        PARAMS.iter().map(|p| p.default as f32).collect()
    }

    #[test]
    fn auto_tail_covers_rendered_stereo_chorus_echoes() {
        for rate in [44_100., 96_000.] {
            for feedback in [0., 0.7] {
                let mut p = defaults();
                p[DELAY] = 30.;
                p[DEPTH] = 7.3;
                p[MIX] = 1.;
                p[FEEDBACK] = feedback;
                let mut chorus = Chorus::new(rate, 256);
                let mut last_audible = None;
                for block in 0..(rate as usize / 256) {
                    let mut l = [0.; 256];
                    let mut r = [0.; 256];
                    if block == 0 {
                        l[0] = 1.;
                        r[0] = 1.;
                    }
                    chorus.render(&p, &mut l, &mut r);
                    for (i, (l, r)) in l.iter().zip(r).enumerate() {
                        if l.abs().max(r.abs()) > 0.001 {
                            last_audible = Some(block * 256 + i);
                        }
                    }
                }
                let last = last_audible.unwrap();
                assert!(last > (rate * 0.03) as usize);
                let tail = chorus.tail_frames(&p) as usize;
                assert!(tail >= last, "tail {tail} missed a rendered echo at {last}");
                assert!(tail as f32 <= rate * if feedback == 0. { 0.04 } else { 0.78 });
            }
            let mut p = defaults();
            p[MIX] = 0.;
            assert_eq!(Chorus::new(rate, 256).tail_frames(&p), 0);
        }
    }

    #[test]
    fn auto_tail_preserves_a_wet_tap_while_automation_smooths_to_dry() {
        let mut p = defaults();
        p[DELAY] = 30.;
        p[DEPTH] = 0.;
        p[FEEDBACK] = 0.;
        p[MIX] = 1.;
        let mut chorus = Chorus::new(48_000., 128);
        chorus.render(&p, &mut [1.; 32], &mut [1.; 32]);
        p[DELAY] = 4.;
        p[MIX] = 0.;
        chorus.render(&p, &mut [0.; 8], &mut [0.; 8]);
        assert!(chorus.tail_frames(&p) >= 1_400);
        chorus.reset();
        assert_eq!(chorus.tail_frames(&p), 0);
    }
}
