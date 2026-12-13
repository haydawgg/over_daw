//! OverDAW Limiter: a stereo-linked lookahead brickwall limiter. The input
//! is delayed by the lookahead while a sliding-window peak detector looks
//! ahead, so gain reductions land instantly on the delayed signal — output
//! never overshoots the ceiling on transients.

use clack_plugin::plugin::features::{AUDIO_EFFECT, LIMITER, MASTERING, STEREO};

use crate::dsp::{Smoothed, db_to_gain, gain_to_db, smoothing_coefficient};
use crate::framework::{Kernel, ParamSpec, PluginInfo, Unit};

const DRIVE: usize = 0;
const CEILING: usize = 1;
const RELEASE: usize = 2;
const SOFT_CLIP: usize = 3;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "Input Drive", 0.0, 24.0, 0.0, Unit::Decibels),
    ParamSpec::new(1, "Ceiling", -12.0, 0.0, -0.3, Unit::Decibels),
    ParamSpec::new(2, "Release", 10.0, 1000.0, 80.0, Unit::Milliseconds),
    ParamSpec::new(3, "Soft Clip", 0.0, 1.0, 0.0, Unit::Plain).stepped(),
];

/// Fixed lookahead in milliseconds.
pub const LOOKAHEAD_SECS: f32 = 0.005;

fn soft_clip(sample: f32) -> f32 {
    let magnitude = sample.abs();
    if magnitude <= 0.7 {
        sample
    } else {
        sample.signum() * (0.7 + 0.3 * ((magnitude - 0.7) / 0.3).tanh())
    }
}

pub struct Limiter {
    sample_rate: f32,
    lookahead: usize,
    /// Delay line of driven input frames, `lookahead + 1` long.
    delay: Vec<(f32, f32)>,
    write_pos: usize,
    /// Monotonic deque of (sample index, peak) in a fixed circular buffer.
    deque: Vec<(u64, f32)>,
    deque_head: usize,
    deque_len: usize,
    index: u64,
    /// Current applied gain (linear, <= 1): the lookahead-length moving
    /// average of `env`, so reductions ramp over the full lookahead window
    /// instead of stepping (click-free).
    gain: f32,
    /// Instant-attack/exponential-release gain envelope (pre-averaging).
    env: f32,
    /// Ring of recent gain targets, `lookahead + 1` long, preallocated.
    gain_ring: Vec<f32>,
    gain_pos: usize,
    gain_sum: f64,
    drive: Smoothed,
}

impl Limiter {
    /// The gain reduction currently being applied, in dB (positive = reducing).
    pub fn reduction_db(&self) -> f32 {
        -gain_to_db(self.gain)
    }

    fn deque_push(&mut self, index: u64, level: f32) {
        let capacity = self.deque.len();
        while self.deque_len > 0 {
            let back = self.deque[(self.deque_head + self.deque_len - 1) % capacity];
            if back.1 > level {
                break;
            }
            self.deque_len -= 1;
        }
        self.deque[(self.deque_head + self.deque_len) % capacity] = (index, level);
        self.deque_len += 1;
    }

    fn deque_front(&self) -> (u64, f32) {
        self.deque[self.deque_head]
    }

    fn deque_pop_front(&mut self) {
        self.deque_head = (self.deque_head + 1) % self.deque.len();
        self.deque_len -= 1;
    }
}

impl Kernel for Limiter {
    fn publish_meter(&self) -> u32 {
        self.reduction_db().to_bits()
    }

    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.limiter",
        name: "OverDAW Limiter",
        description: "Lookahead brickwall limiter with drive, ceiling and soft clipping",
        features: &[AUDIO_EFFECT, LIMITER, MASTERING, STEREO],
        instrument: false,
        has_sidechain: false,
        params: PARAMS,
    };

    fn latency_samples(sample_rate: f32) -> u32 {
        ((LOOKAHEAD_SECS * sample_rate).round() as usize).max(1) as u32
    }

    fn new(sample_rate: f32, _max_frames: usize) -> Self {
        let lookahead = Self::latency_samples(sample_rate) as usize;
        Self {
            sample_rate,
            lookahead,
            delay: vec![(0.0, 0.0); lookahead + 1],
            write_pos: 0,
            deque: vec![(0, 0.0); lookahead + 2],
            deque_head: 0,
            deque_len: 0,
            index: 0,
            gain: 1.0,
            env: 1.0,
            gain_ring: vec![1.0; lookahead + 1],
            gain_pos: 0,
            gain_sum: (lookahead + 1) as f64,
            drive: Smoothed::new(0.005, sample_rate),
        }
    }

    fn reset(&mut self) {
        self.delay.fill((0.0, 0.0));
        self.write_pos = 0;
        self.deque_head = 0;
        self.deque_len = 0;
        self.index = 0;
        self.gain = 1.0;
        self.env = 1.0;
        self.gain_ring.fill(1.0);
        self.gain_pos = 0;
        self.gain_sum = self.gain_ring.len() as f64;
        self.drive.reset();
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        let ceiling_db = if params[CEILING].is_finite() {
            params[CEILING].clamp(-12.0, 0.0)
        } else {
            -0.3
        };
        let ceiling = db_to_gain(ceiling_db);
        let release_coeff = smoothing_coefficient(params[RELEASE] * 0.001, self.sample_rate);
        let soft = params[SOFT_CLIP] >= 0.5;
        let delay_len = self.delay.len();
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let drive_gain = db_to_gain(self.drive.next(params[DRIVE]));
            // Non-finite input must never poison the detector or delay line.
            let sanitize = |v: f32| if v.is_finite() { v } else { 0.0 };
            let (mut in_l, mut in_r) = (sanitize(*l * drive_gain), sanitize(*r * drive_gain));
            if soft {
                in_l = soft_clip(in_l);
                in_r = soft_clip(in_r);
            }
            let level = in_l.abs().max(in_r.abs());
            let index = self.index;
            self.index += 1;

            // Sliding-window peak over [index - lookahead, index].
            self.deque_push(index, level);
            while self.deque_len > 0 && self.deque_front().0 + (self.lookahead as u64) < index {
                self.deque_pop_front();
            }
            let peak = if self.deque_len > 0 {
                self.deque_front().1
            } else {
                level
            };
            let allowed = (ceiling / peak.max(1e-12)).min(1.0);
            // Instant attack / exponential release envelope, then applied
            // through the lookahead-length moving average: the sliding peak
            // holds `allowed` for the whole window, so the applied gain
            // ramps across the full lookahead instead of stepping in one
            // sample (which clicked on the still-exiting pre-transient).
            if allowed < self.env {
                self.env = allowed;
            } else {
                self.env += (allowed - self.env) * release_coeff;
            }
            let ring_len = self.gain_ring.len();
            let evicted = self.gain_ring[self.gain_pos];
            self.gain_sum += f64::from(self.env) - f64::from(evicted);
            self.gain_ring[self.gain_pos] = self.env;
            self.gain_pos = (self.gain_pos + 1) % ring_len;
            let applied = (self.gain_sum / ring_len as f64) as f32;
            self.gain = applied.clamp(0.0, 1.0);

            self.delay[self.write_pos] = (in_l, in_r);
            let read_pos = (self.write_pos + delay_len - self.lookahead) % delay_len;
            let (delayed_l, delayed_r) = self.delay[read_pos];
            self.write_pos = (self.write_pos + 1) % delay_len;
            // Brickwall cap: stepping Ceiling down mid-stream outpaces the
            // lookahead-averaged gain ring for up to one lookahead window.
            *l = (delayed_l * self.gain).clamp(-ceiling, ceiling);
            *r = (delayed_r * self.gain).clamp(-ceiling, ceiling);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soft_clip_is_identity_below_the_knee_and_bounded_above_it() {
        assert_eq!(soft_clip(0.5), 0.5);
        assert!(soft_clip(2.0) < 1.0 && soft_clip(2.0) > 0.7);
        assert!((soft_clip(-2.0) + soft_clip(2.0)).abs() < 1e-6);
    }
}
