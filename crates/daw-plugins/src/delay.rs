//! OverDAW Delay: a stereo echo with ping-pong, a darkening feedback filter, and mix.

use clack_plugin::plugin::features::{AUDIO_EFFECT, DELAY, STEREO};

use crate::dsp::{Smoothed, Svf};
use crate::framework::{Kernel, ParamSpec, PluginInfo, Unit};

const TIME: usize = 0;
const FEEDBACK: usize = 1;
const PING_PONG: usize = 2;
const TONE: usize = 3;
const MIX: usize = 4;

pub(crate) const MIX_ID: u32 = 4;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "Time", 10.0, 2000.0, 375.0, Unit::Milliseconds),
    ParamSpec::new(1, "Feedback", 0.0, 0.95, 0.35, Unit::Percent),
    ParamSpec::new(2, "Ping-pong", 0.0, 1.0, 0.5, Unit::Percent),
    ParamSpec::new(3, "Tone", 500.0, 20_000.0, 6000.0, Unit::Hertz),
    ParamSpec::new(MIX_ID, "Mix", 0.0, 1.0, 0.25, Unit::Percent),
];

const MAX_SECONDS: f32 = 2.05;
/// Longest tail any built-in reports, in seconds.
pub(crate) const MAX_TAIL_SECONDS: f64 = 30.0;

/// Frames until an echo loop of `loop_frames` with gain `feedback` per pass
/// decays to -60 dB (amplitude 0.001), capped at [`MAX_TAIL_SECONDS`].
pub(crate) fn tail_from_feedback(
    loop_frames: f64,
    feedback: f64,
    mix: f64,
    sample_rate: f64,
) -> u32 {
    let cap = (MAX_TAIL_SECONDS * sample_rate.max(0.0)).min(f64::from(u32::MAX));
    if mix.is_nan() || mix <= 0.0 || loop_frames.is_nan() || loop_frames <= 0.0 {
        return 0;
    }
    let frames = if feedback.is_nan() || feedback <= 0.0 {
        loop_frames
    } else if feedback < 0.999 {
        let repeats = (-3.0_f64 / feedback.log10()).ceil().max(1.0);
        loop_frames * repeats
    } else {
        cap
    };
    frames.ceil().clamp(0.0, cap) as u32
}

pub struct Delay {
    sample_rate: f32,
    buffer_l: Box<[f32]>,
    buffer_r: Box<[f32]>,
    write: usize,
    time: Smoothed,
    mix: Smoothed,
    tone_l: Svf,
    tone_r: Svf,
    tone_hz: f32,
}

fn read(buffer: &[f32], write: usize, delay: f32) -> f32 {
    let len = buffer.len();
    let position = write as f32 + len as f32 - delay;
    let base = position.floor();
    let frac = position - base;
    let a = buffer[base as usize % len];
    let b = buffer[(base as usize + 1) % len];
    a + (b - a) * frac
}

impl Kernel for Delay {
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.delay",
        name: "OverDAW Delay",
        description: "Stereo echo with ping-pong and a darkening feedback filter",
        features: &[AUDIO_EFFECT, DELAY, STEREO],
        instrument: false,
        has_sidechain: false,
        params: PARAMS,
    };

    fn new(sample_rate: f32, _max_frames: usize) -> Self {
        let len = (MAX_SECONDS * sample_rate) as usize + 4;
        Self {
            sample_rate,
            buffer_l: vec![0.0; len].into_boxed_slice(),
            buffer_r: vec![0.0; len].into_boxed_slice(),
            write: 0,
            // Slow enough that sweeping the time gives a tape-like pitch glide, not clicks.
            time: Smoothed::new(0.08, sample_rate),
            mix: Smoothed::new(0.02, sample_rate),
            tone_l: Svf::new(6000.0, 0.707, sample_rate),
            tone_r: Svf::new(6000.0, 0.707, sample_rate),
            tone_hz: 6000.0,
        }
    }

    fn tail_frames(&self, params: &[f32]) -> u32 {
        let delay_frames = f64::from(params[TIME]) * 0.001 * f64::from(self.sample_rate);
        tail_from_feedback(
            delay_frames,
            f64::from(params[FEEDBACK]),
            f64::from(params[MIX]),
            f64::from(self.sample_rate),
        )
    }

    fn reset(&mut self) {
        self.buffer_l.fill(0.0);
        self.buffer_r.fill(0.0);
        self.time.reset();
        self.mix.reset();
        self.tone_l.reset();
        self.tone_r.reset();
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        if (params[TONE] - self.tone_hz).abs() > 1.0 {
            self.tone_hz = params[TONE];
            self.tone_l.set(self.tone_hz, 0.707, self.sample_rate);
            self.tone_r.set(self.tone_hz, 0.707, self.sample_rate);
        }
        let feedback = params[FEEDBACK];
        let cross = params[PING_PONG];
        let len = self.buffer_l.len();
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let delay = (self.time.next(params[TIME]) * 0.001 * self.sample_rate)
                .clamp(1.0, len as f32 - 2.0);
            let echo_l = read(&self.buffer_l, self.write, delay);
            let echo_r = read(&self.buffer_r, self.write, delay);
            // Ping-pong feeds each side's echo into the other side.
            let back_l = self
                .tone_l
                .process(echo_l * (1.0 - cross) + echo_r * cross)
                .low;
            let back_r = self
                .tone_r
                .process(echo_r * (1.0 - cross) + echo_l * cross)
                .low;
            let dry_l = if l.is_finite() { *l } else { 0.0 };
            let dry_r = if r.is_finite() { *r } else { 0.0 };
            let input_l = dry_l * (1.0 - cross * 0.5) + dry_r * cross * 0.5;
            let input_r = dry_r * (1.0 - cross);
            self.buffer_l[self.write] = (input_l + back_l * feedback).clamp(-4.0, 4.0);
            self.buffer_r[self.write] = (input_r + back_r * feedback).clamp(-4.0, 4.0);
            self.write = (self.write + 1) % len;
            let mix = self.mix.next(params[MIX]);
            *l = dry_l * (1.0 - mix) + echo_l * mix;
            *r = dry_r * (1.0 - mix) + echo_r * mix;
        }
    }
}
