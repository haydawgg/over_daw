//! Stereo-linked dynamics using the same fixed-size kernel on playback and export.
use crate::{
    Kernel, ParamSpec, PluginInfo, Unit,
    dsp::{Smoothed, Svf, db_to_gain, gain_to_db, smoothing_coefficient},
};
use clack_plugin::plugin::features::{AUDIO_EFFECT, MIXING, STEREO};

fn clean(v: f32) -> f32 {
    if v.is_finite() { v } else { 0. }
}
pub struct DynamicEq<const AHEAD: bool> {
    rate: f32,
    band: [Svf; 4],
    control: [Smoothed; 2],
    connected: bool,
    source: Box<[[f32; 2]]>,
    frames: usize,
    reduction: f32,
    hold: usize,
    delay: Box<[[f32; 2]]>,
    cursor: usize,
}
impl<const AHEAD: bool> Kernel for DynamicEq<AHEAD> {
    const INFO: PluginInfo = PluginInfo {
        id: if AHEAD {
            crate::LOOKAHEAD_EQ_ID
        } else {
            crate::DYNAMIC_EQ_ID
        },
        name: if AHEAD {
            "OverDAW Dynamic EQ (5 ms lookahead)"
        } else {
            "OverDAW Dynamic EQ"
        },
        description: "One dynamic bell with a filtered stereo detector and optional external key",
        features: &[AUDIO_EFFECT, MIXING, STEREO],
        instrument: false,
        has_sidechain: true,
        params: &[
            ParamSpec::new(0, "Frequency", 20., 18000., 100., Unit::Hertz),
            ParamSpec::new(1, "Q", 0.2, 16., 1., Unit::Plain),
            ParamSpec::new(2, "Threshold", -80., 0., -24., Unit::Decibels),
            ParamSpec::new(3, "Max reduction", 0., 24., 4., Unit::Decibels),
            ParamSpec::new(4, "Attack", 0.1, 200., 3., Unit::Milliseconds),
            ParamSpec::new(5, "Hold", 0., 500., 25., Unit::Milliseconds),
            ParamSpec::new(6, "Release", 5., 2000., 120., Unit::Milliseconds),
            ParamSpec::new(7, "Key frequency", 0., 18000., 0., Unit::Hertz),
        ],
    };
    fn latency_samples(rate: f32) -> u32 {
        if AHEAD {
            (rate * 0.005).round() as u32
        } else {
            0
        }
    }
    fn new(rate: f32, n: usize) -> Self {
        Self {
            rate,
            band: [Svf::default(); 4],
            control: [Smoothed::new(0.006, rate); 2],
            connected: false,
            source: vec![[0.; 2]; n].into_boxed_slice(),
            frames: 0,
            reduction: 0.,
            hold: 0,
            delay: vec![[0.; 2]; Self::latency_samples(rate) as usize].into_boxed_slice(),
            cursor: 0,
        }
    }
    fn reset(&mut self) {
        for f in &mut self.band {
            f.reset();
        }
        for c in &mut self.control {
            c.reset();
        }
        self.frames = 0;
        self.reduction = 0.;
        self.hold = 0;
        self.cursor = 0;
        self.delay.fill([0.; 2]);
    }
    fn set_sidechain_connected(&mut self, on: bool) {
        self.connected = on;
    }
    fn set_sidechain(&mut self, l: &[f32], r: &[f32]) {
        self.frames = l.len().min(r.len()).min(self.source.len());
        for i in 0..self.frames {
            self.source[i] = [clean(l[i]), clean(r[i])];
        }
    }
    fn tail_frames(&self, p: &[f32]) -> u32 {
        // Lookahead is already reported as latency. No band signal is mixed
        // when the cut is flat; a just-disabled cut may still be releasing.
        if p[3] == 0. && self.reduction == 0. {
            return 0;
        }
        // A driven SVF can ring after its input stops, including while the
        // external key is silent. Bound the poles over the current AND target
        // settings so an automated last-block frequency jump cannot crop it.
        let (f0, f1) = self.control[0].bounds(p[0]);
        let (q0, q1) = self.control[1].bounds(p[1]);
        let clamp = |f: f32| f.max(10.).min(self.rate * 0.49);
        let edge = clamp(f0).min(self.rate * 0.5 - clamp(f1));
        let x = std::f64::consts::TAU * f64::from(edge) / f64::from(self.rate);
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

    fn publish_meter(&self) -> u32 {
        self.reduction.to_bits()
    }
    fn render(&mut self, p: &[f32], l: &mut [f32], r: &mut [f32]) {
        let coeff = |v| smoothing_coefficient(v, self.rate);
        let attack = coeff(p[4] * 0.001);
        let release = coeff(p[6] * 0.001);
        let hold = (p[5] * 0.001 * self.rate) as usize;
        for (i, (left, right)) in l.iter_mut().zip(r).enumerate() {
            let x = [clean(*left), clean(*right)];
            let freq = self.control[0].next(p[0]);
            let q = self.control[1].next(p[1]);
            let key = if !self.connected {
                x
            } else if i < self.frames {
                self.source[i]
            } else {
                [0.; 2]
            };
            let mut dry = x;
            if !self.delay.is_empty() {
                std::mem::swap(&mut dry, &mut self.delay[self.cursor]);
                self.cursor = (self.cursor + 1) % self.delay.len();
            }
            let mut detector = 0f32;
            let mut band = [0.; 2];
            for c in 0..2 {
                self.band[c].set(freq, q, self.rate);
                // SVF band response peaks at Q. Unit normalization keeps the center cut bounded.
                band[c] = self.band[c].process(dry[c]).band / q;
                self.band[c + 2].set(if p[7] >= 20. { p[7] } else { freq }, q, self.rate);
                detector = detector.max((self.band[c + 2].process(key[c]).band / q).abs());
            }
            let target = (gain_to_db(detector) - p[2]).clamp(0., p[3]);
            if target > self.reduction {
                self.reduction += attack * (target - self.reduction);
                self.hold = hold;
            } else if self.hold > 0 {
                self.hold -= 1;
            } else {
                self.reduction += release * (target - self.reduction);
            }
            // As in the compressor: the release otherwise settles on a
            // subnormal value and stays there.
            if (target - self.reduction).abs() < 1e-6 {
                self.reduction = target;
            }
            let scale = db_to_gain(-self.reduction) - 1.;
            *left = dry[0] + band[0] * scale;
            *right = dry[1] + band[1] * scale;
        }
    }
}

pub struct TransientShaper {
    rate: f32,
    fast: f32,
    slow: f32,
    gain: Smoothed,
}
impl Kernel for TransientShaper {
    const INFO: PluginInfo = PluginInfo {
        id: crate::TRANSIENT_ID,
        name: "OverDAW Transient Shaper",
        description: "Shape attacks and sustain with linked stereo envelopes",
        features: &[AUDIO_EFFECT, MIXING, STEREO],
        instrument: false,
        has_sidechain: false,
        params: &[
            ParamSpec::new(0, "Attack", -18., 18., 0., Unit::Decibels),
            ParamSpec::new(1, "Sustain", -18., 18., 0., Unit::Decibels),
            ParamSpec::new(2, "Sensitivity", 0., 1., 0.5, Unit::Percent),
            ParamSpec::new(3, "Output", -24., 12., 0., Unit::Decibels),
        ],
    };
    fn new(rate: f32, _: usize) -> Self {
        Self {
            rate,
            fast: 0.,
            slow: 0.,
            gain: Smoothed::new(0.001, rate),
        }
    }
    fn reset(&mut self) {
        self.fast = 0.;
        self.slow = 0.;
        self.gain.reset();
    }
    fn render(&mut self, p: &[f32], l: &mut [f32], r: &mut [f32]) {
        let a = smoothing_coefficient(0.001, self.rate);
        let b = smoothing_coefficient(0.035, self.rate);
        for (left, right) in l.iter_mut().zip(r) {
            let x = clean(*left);
            let y = clean(*right);
            let peak = x.abs().max(y.abs());
            self.fast += a * (peak - self.fast);
            self.slow += b * (peak - self.slow);
            let onset =
                ((self.fast - self.slow) / (self.fast + 1e-5) * (0.5 + 2. * p[2])).clamp(0., 1.);
            let gain = self
                .gain
                .next(db_to_gain(p[3] + p[0] * onset + p[1] * (1. - onset)));
            *left = x * gain;
            *right = y * gain;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn key_moves_cut_only_in_band_and_connected_silence_releases() {
        let mut eq = DynamicEq::<false>::new(48000., 48000);
        let mut p = eq_params();
        p[3] = 9.;
        let tone = |f: f32| {
            (0..48000)
                .map(|i| 0.4 * (std::f32::consts::TAU * f * i as f32 / 48000.).sin())
                .collect::<Vec<_>>()
        };
        let key = tone(100.);
        let mut l = key.clone();
        let mut r = tone(4000.);
        eq.set_sidechain_connected(true);
        let mut moved = key.clone();
        moved[..12000].fill(0.);
        moved[24000..].fill(0.);
        assert_no_alloc::assert_no_alloc(|| {
            eq.set_sidechain(&moved, &moved);
            eq.render(&p, &mut l, &mut r);
        });
        assert_eq!(l[..12000], key[..12000]);
        let peak = |s: &[f32]| s.iter().map(|v| v.abs()).fold(0., f32::max);
        assert!(peak(&l[18000..24000]) < 0.16);
        assert!(peak(&r[18000..24000]) > 0.39);
        assert!(peak(&l[47000..]) > 0.38);
        eq.reset();
        eq.set_sidechain_connected(false);
        eq.render(&p, &mut l, &mut r);
        assert!(f32::from_bits(eq.publish_meter()) > 1.);
    }
    #[test]
    fn dynamic_eq_reduction_releases_to_exactly_zero_in_silence() {
        let params = eq_params();
        let mut eq = DynamicEq::<false>::new(48000., 512);
        let mut l: Vec<_> = (0..4800)
            .map(|i| 0.9 * (std::f32::consts::TAU * 100. * i as f32 / 48000.).sin())
            .collect();
        let mut r = l.clone();
        eq.render(&params, &mut l, &mut r);
        assert!(f32::from_bits(eq.publish_meter()) > 1.);
        for _ in 0..(48000 * 20 / 512) {
            eq.render(&params, &mut [0.; 512], &mut [0.; 512]);
        }
        assert_eq!(
            f32::from_bits(eq.publish_meter()),
            0.,
            "release must not stall on a subnormal"
        );
    }
    #[test]
    fn automated_controls_and_sidechain_are_block_size_independent() {
        fn run(block: usize) -> Vec<f32> {
            let mut eq = DynamicEq::<true>::new(48000., block);
            let mut shaper = TransientShaper::new(48000., block);
            eq.set_sidechain_connected(true);
            let mut p = eq_params();
            let mut l: Vec<_> = (0..8192).map(|i| 0.3 * (i as f32 * 0.027).sin()).collect();
            let mut r = l.clone();
            let mut key = l.clone();
            key[..2048].fill(0.);
            for (n, ((x, y), k)) in l
                .chunks_mut(block)
                .zip(r.chunks_mut(block))
                .zip(key.chunks(block))
                .enumerate()
            {
                if n * block >= 4096 {
                    p[0] = 700.;
                    p[1] = 2.;
                }
                assert_no_alloc::assert_no_alloc(|| {
                    eq.set_sidechain(k, k);
                    eq.render(&p, x, y);
                    shaper.render(&[3., -1., 0.5, 0.], x, y);
                });
            }
            assert_eq!(l, r);
            assert!(l.iter().all(|x| x.is_finite() && x.abs() < 1.));
            assert!(l.windows(2).all(|s| (s[1] - s[0]).abs() < 0.06));
            l
        }
        assert_eq!(run(64), run(1024));
    }

    #[test]
    #[ignore = "release timing probe, run on an idle machine with --nocapture"]
    fn dynamics_block_budget() {
        let mut eq = DynamicEq::<true>::new(48000., 128);
        let mut shaper = TransientShaper::new(48000., 128);
        eq.set_sidechain_connected(true);
        let mut p = eq_params();
        let mut times = Vec::with_capacity(20000);
        let source: [f32; 128] = std::array::from_fn(|i| 0.4 * (i as f32 * 0.049).sin());
        for i in 0..20100 {
            let (mut l, mut r) = (source, source);
            p[0] = 40. + (i % 400) as f32;
            let start = std::time::Instant::now();
            eq.set_sidechain(&source, &source);
            eq.render(&p, &mut l, &mut r);
            shaper.render(&[4., -2., 0.5, 0.], &mut l, &mut r);
            std::hint::black_box((&l, &r));
            let ns = start.elapsed().as_nanos();
            assert!(l.iter().chain(&r).all(|x| x.is_finite()));
            if i >= 100 {
                times.push(ns);
            }
        }
        times.sort_unstable();
        println!(
            "128 frames at 48 kHz, 20000 blocks, ns median={} p99={} max={} above_budget={}",
            times[10000],
            times[19800],
            times[19999],
            times.iter().filter(|&&t| t > 2_666_666).count()
        );
    }
    fn verify_duck_tail<const AHEAD: bool>(rate: f32) {
        let mut eq = DynamicEq::<AHEAD>::new(rate, 256);
        let mut p = eq_params();
        p[..7].copy_from_slice(&[46.25, 14.0, -60.0, 13.0, 1.5, 190.0, 540.0]);
        let mut pos = 0;
        for _ in 0..(rate as usize / 256) {
            let mut left: [f32; 256] = std::array::from_fn(|i| {
                0.5 * (std::f32::consts::TAU * 46.25 * (pos + i) as f32 / rate).sin()
            });
            pos += left.len();
            let mut right = left;
            eq.render(&p, &mut left, &mut right);
        }
        let advertised = eq.tail_frames(&p) as usize;
        let mut last = 0;
        // In a lookahead device, compensated latency is drained separately.
        let latency = DynamicEq::<AHEAD>::latency_samples(rate) as usize;
        for block in 0..(rate as usize * 3 / 256) {
            let mut left = [0.; 256];
            let mut right = left;
            eq.render(&p, &mut left, &mut right);
            if let Some(i) = left.iter().rposition(|x| x.abs() > 1.0 / 65536.0) {
                last = block * 256 + i + 1;
            }
        }
        assert!(
            last > rate as usize / 8,
            "expected a measurable post-input ring"
        );
        assert!(
            last <= latency + advertised,
            "audible frame {last} beyond budget {advertised} at {rate} Hz"
        );
        assert!(advertised < rate as usize * 3);
        eq.reset();
        p[3] = 0.;
        assert_eq!(eq.tail_frames(&p), 0, "a flat device needs no padding");
    }

    #[test]
    fn dynamic_duck_tail_covers_the_measured_ring() {
        for rate in [44_100.0, 48_000.0, 96_000.0] {
            verify_duck_tail::<false>(rate);
            verify_duck_tail::<true>(rate);
        }
    }

    #[test]
    fn dynamic_duck_tail_tracks_a_still_ringing_automated_band() {
        let rate = 48_000.;
        let mut eq = DynamicEq::<false>::new(rate, 512);
        let mut p = eq_params();
        p[..7].copy_from_slice(&[46.25, 14., -60., 14., 1., 190., 540.]);
        let mut left: Vec<f32> = (0..8192)
            .map(|i| 0.8 * (std::f32::consts::TAU * 46.25 * i as f32 / rate).sin())
            .collect();
        let mut right = left.clone();
        eq.render(&p, &mut left, &mut right);
        let ringing = eq.tail_frames(&p);
        p[0] = 3900.;
        p[1] = 1.;
        p[3] = 0.;
        assert_no_alloc::assert_no_alloc(|| {
            assert_eq!(eq.tail_frames(&p), ringing);
        });
        eq.reset();
        assert_eq!(eq.tail_frames(&p), 0);
        p[3] = 6.;
        // Near-Nyquist frequencies approach a long-lived pole on the other
        // side of the unit circle. At Q below 0.5, test the slower real pole.
        let mut low_rate = DynamicEq::<false>::new(8000., 512);
        p[0] = 18_000.;
        p[1] = 0.2;
        let bound = low_rate.tail_frames(&p);
        let mut x = [0.; 512];
        x[511] = 1.;
        let mut y = x;
        low_rate.render(&p, &mut x, &mut y);
        assert!(bound > 0 && bound < 8000);
        let mut x = vec![0.; 8000];
        let mut y = x.clone();
        low_rate.render(&p, &mut x, &mut y);
        assert!(x.iter().any(|v| v.abs() > 1. / 65536.));
        assert!(x[bound as usize..].iter().all(|v| v.abs() < 1. / 65536.));
    }

    fn eq_params() -> Vec<f32> {
        DynamicEq::<false>::INFO
            .params
            .iter()
            .map(|s| s.default as f32)
            .collect()
    }
    #[test]
    fn reported_delay_and_transient_controls() {
        let mut x = [0.; 512];
        x[0] = 0.5;
        let mut y = x;
        let mut eq = DynamicEq::<true>::new(48000., 512);
        let mut p = eq_params();
        p[3] = 0.;
        eq.render(&p, &mut x, &mut y);
        assert_eq!(x[240], 0.5);
        assert_eq!(x[0], 0.);
        let mut shaper = TransientShaper::new(48000., 512);
        assert_no_alloc::assert_no_alloc(|| shaper.render(&[6., 0., 0.5, 0.], &mut x, &mut y));
        assert!(x[240] > 0.5);
        assert_eq!(x, y);
    }
}
