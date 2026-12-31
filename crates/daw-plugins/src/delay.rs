//! OverDAW Delay: a stereo echo with ping-pong, a darkening feedback filter, and mix.

use clack_plugin::plugin::features::{AUDIO_EFFECT, DELAY, STEREO};

use crate::dsp::{Smoothed, Svf, gain_to_db, smoothing_coefficient};
use crate::framework::{Kernel, ParamSpec, PluginInfo, Unit};
use crate::host_api::delay as grid;

const TIME: usize = 0;
const FEEDBACK: usize = 1;
const PING_PONG: usize = 2;
const TONE: usize = 3;
const MIX: usize = 4;

const SYNC: usize = grid::SYNC as usize;
const DUCK: usize = grid::DUCK as usize;
pub(crate) const MIX_ID: u32 = grid::MIX;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "Time", 10.0, 2000.0, 375.0, Unit::Milliseconds),
    ParamSpec::new(1, "Feedback", 0.0, 0.95, 0.35, Unit::Percent),
    ParamSpec::new(2, "Ping-pong", 0.0, 1.0, 0.5, Unit::Percent),
    ParamSpec::new(3, "Tone", 500.0, 20_000.0, 6000.0, Unit::Hertz),
    ParamSpec::new(MIX_ID, "Mix", 0.0, 1.0, 0.25, Unit::Percent),
    ParamSpec::new(
        grid::SYNC,
        "Sync",
        0.0,
        (grid::DIVISIONS.len() - 1) as f64,
        0.,
        Unit::DelayDivision,
    )
    .stepped(),
    ParamSpec::new(grid::DUCK, "Duck", 0., 1., 0., Unit::Percent),
];

const MAX_SECONDS: f32 = 3.0;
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
    // Original 2.05-second ring clock preserves the exact interpolation
    // rounding of free-time projects despite the larger backing storage.
    free_len: usize,
    free_write: usize,
    tempo: Option<f64>,
    tap: Option<f32>,
    old_tap: f32,
    fade_len: usize,
    remaining: usize,
    synced: bool,
    attack: f32,
    release: f32,
    duck_gain: f32,
    time: Smoothed,
    mix: Smoothed,
    tone_l: Svf,
    tone_r: Svf,
    tone_hz: f32,
}

fn read(buffer: &[f32], write: usize, delay: f32) -> f32 {
    let len = buffer.len();
    let whole = delay.ceil();
    let frac = whole - delay;
    let base = write + len - whole as usize;
    let a = buffer[base % len];
    let b = buffer[(base + 1) % len];
    a + (b - a) * frac
}

impl Delay {
    // Crossfade two fixed read heads on grid changes: unlike slewing time,
    // this does not bend the pitch of a sustained note. Finish the current
    // transition before accepting the latest value, even under rapid automation.
    fn echo(&mut self, target: f32, synced: bool) -> (f32, f32) {
        if self.remaining == 0 {
            if let Some(tap) = self.tap
                && (synced || self.synced)
                && tap != target
            {
                self.old_tap = tap;
                self.remaining = self.fade_len;
            }
            self.tap = Some(target);
            self.synced = synced;
        }
        let tap = self.tap.unwrap_or(target);
        let mut l = read(&self.buffer_l, self.write, tap);
        let mut r = read(&self.buffer_r, self.write, tap);
        if self.remaining > 0 {
            let w = self.remaining as f32 / self.fade_len as f32;
            l += (read(&self.buffer_l, self.write, self.old_tap) - l) * w;
            r += (read(&self.buffer_r, self.write, self.old_tap) - r) * w;
            self.remaining -= 1;
        }
        (l, r)
    }
}

impl Kernel for Delay {
    const LEGACY_PARAM_COUNT: Option<usize> = Some(SYNC);

    fn set_tempo(&mut self, bpm: f64) {
        if bpm.is_finite() && bpm > 0. {
            self.tempo = Some(bpm);
        }
    }

    fn publish_meter(&self) -> u32 {
        (-gain_to_db(self.duck_gain.max(0.001))).to_bits()
    }

    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.delay",
        name: "OverDAW Delay",
        description: "Tempo-synced ping-pong echo with wet ducking",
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
            free_len: (2.05 * sample_rate) as usize + 4,
            free_write: 0,
            tempo: None,
            tap: None,
            old_tap: 0.,
            fade_len: (0.015 * sample_rate).max(1.) as usize,
            remaining: 0,
            synced: false,
            attack: smoothing_coefficient(0.0025, sample_rate),
            release: smoothing_coefficient(0.120, sample_rate),
            duck_gain: 1.,
            // Slow enough that sweeping the time gives a tape-like pitch glide, not clicks.
            time: Smoothed::new(0.08, sample_rate),
            mix: Smoothed::new(0.02, sample_rate),
            tone_l: Svf::new(6000.0, 0.707, sample_rate),
            tone_r: Svf::new(6000.0, 0.707, sample_rate),
            tone_hz: 6000.0,
        }
    }

    fn tail_frames(&self, params: &[f32]) -> u32 {
        // The host can query Auto Tail before sending its first transport.
        // In that case use the longest interval on this grid, not 120 BPM.
        let seconds = grid::seconds(params[SYNC].round() as usize, self.tempo.unwrap_or(20.))
            .unwrap_or_else(|| f64::from(params[TIME]) * 0.001);
        let delay_frames = seconds * f64::from(self.sample_rate);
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
        self.tap = None;
        self.remaining = 0;
        self.duck_gain = 1.;
        self.write = 0;
        self.free_write = 0;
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
        // Up to halfway the echoes only cross over in the feedback, so both
        // sides are treated alike. From there the input moves to the left,
        // where a full ping-pong starts its bounce.
        let lead = (cross * 2.0 - 1.0).max(0.0);
        let len = self.buffer_l.len();
        let sync = grid::seconds(params[SYNC].round() as usize, self.tempo.unwrap_or(120.))
            .map(|sec| (sec * f64::from(self.sample_rate)) as f32);
        let duck = params[DUCK];
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let free = self.time.next(params[TIME]) * 0.001 * self.sample_rate;
            let delay = sync
                .unwrap_or_else(|| {
                    let origin = (self.free_write + self.free_len) as f32;
                    origin - (origin - free)
                })
                .clamp(1., len as f32 - 2.);
            self.free_write = (self.free_write + 1) % self.free_len;
            let (echo_l, echo_r) = self.echo(delay, sync.is_some());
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
            let input_l = dry_l * (1.0 - lead * 0.5) + dry_r * lead * 0.5;
            let input_r = dry_r * (1.0 - lead);
            self.buffer_l[self.write] = (input_l + back_l * feedback).clamp(-4.0, 4.0);
            self.buffer_r[self.write] = (input_r + back_r * feedback).clamp(-4.0, 4.0);
            self.write = (self.write + 1) % len;
            let mix = self.mix.next(params[MIX]);
            // Link both channels, but attenuate only the audible repeats.
            // A busy phrase cannot erase the echoes waiting in feedback.
            let target = 1. - duck * (dry_l.abs().max(dry_r.abs()) * 8.).min(1.);
            let coef = if target < self.duck_gain {
                self.attack
            } else {
                self.release
            };
            self.duck_gain += (target - self.duck_gain) * coef;
            if (target - self.duck_gain).abs() < 1e-7 || (duck == 0. && self.duck_gain > 0.999) {
                self.duck_gain = target;
            }
            let wet = mix * self.duck_gain;
            *l = dry_l * (1.0 - mix) + echo_l * wet;
            *r = dry_r * (1.0 - mix) + echo_r * wet;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_no_alloc::assert_no_alloc;

    fn wet() -> [f32; 7] {
        [375., 0., 0., 6000., 1., grid::DOTTED_EIGHTH as f32, 0.]
    }

    #[test]
    fn all_divisions_arrive_on_the_grid_even_at_the_slowest_tempo() {
        for (rate, tempo) in [(44100., 137.), (48000., 20.), (96000., 300.)] {
            let mut delay = Delay::new(rate, 128);
            delay.set_tempo(tempo);
            for (d, (_, quarters)) in grid::DIVISIONS.iter().enumerate().skip(1) {
                delay.reset();
                let mut params = wet();
                params[SYNC] = d as f32;
                let frames = quarters * 60. * f64::from(rate) / tempo;
                let mut l = vec![0.; frames.ceil() as usize + 2];
                let mut r = l.clone();
                l[0] = 1.;
                for (a, b) in l.chunks_mut(127).zip(r.chunks_mut(127)) {
                    assert_no_alloc(|| delay.render(&params, a, b));
                }
                let centre = l
                    .iter()
                    .enumerate()
                    .map(|(i, &v)| i as f64 * f64::from(v))
                    .sum::<f64>();
                assert!(
                    (centre - frames).abs() < 0.02,
                    "division {d}, {centre} != {frames}"
                );
                assert_eq!(l.iter().sum::<f32>(), 1.);
                assert!(r.iter().all(|&x| x == 0.));
            }
        }
    }

    #[test]
    fn duck_only_attenuates_repeats_not_the_source_or_feedback_memory() {
        let process = |amount| {
            let mut delay = Delay::new(48000., 256);
            let mut params = wet();
            params[MIX] = 0.5;
            params[FEEDBACK] = 0.65;
            params[DUCK] = amount;
            let mut l = vec![0.; 55_000];
            let mut r = l.clone();
            l[0] = 1.;
            r[15_000..19_000].fill(0.25);
            for (a, b) in l.chunks_mut(256).zip(r.chunks_mut(256)) {
                assert_no_alloc(|| delay.render(&params, a, b));
            }
            (l, r)
        };
        let (l, r) = process(0.);
        let (dl, dr) = process(0.8);
        assert_eq!(dl[0], l[0]);
        assert_eq!(dr[..19_000], r[..19_000]);
        assert!((dl[18_000] / l[18_000] - 0.2).abs() < 0.001);
        assert!(dl[36_002] > l[36_002] * 0.95);
        assert!(dl[54_004] > l[54_004] * 0.99);
    }

    #[test]
    fn sync_moves_between_stationary_taps_and_reset_clears_the_tail() {
        let mut delay = Delay::new(48000., 128);
        let params = wet();
        assert_eq!(delay.tail_frames(&params), 108000);
        delay.set_tempo(120.);
        delay.set_tempo(f64::NAN);
        delay.set_tempo(-1.);
        assert_eq!(delay.tail_frames(&params), 18000);
        let mut l = vec![0.; 24000];
        let mut r = l.clone();
        l[6000..8000].fill(0.5);
        delay.render(&params, &mut l, &mut r);
        delay.set_tempo(96.);
        assert_eq!(delay.tail_frames(&params), 22500);
        let mut tail = [0.; 1024];
        delay.render(&params, &mut tail, &mut [0.; 1024]);
        assert_eq!(tail[0], 0.5);
        assert!(tail.windows(2).all(|p| (p[1] - p[0]).abs() < 0.001));
        assert_eq!(tail[1023], 0.);
        delay.reset();
        l.fill(0.);
        delay.render(&params, &mut l, &mut r);
        assert!(l.iter().all(|&v| v == 0.));
    }

    #[test]
    fn free_time_ignores_host_tempo_even_after_multiple_ring_wraps() {
        let render = |chunk: usize, bpm: f64| {
            let mut delay = Delay::new(44100., 256);
            let mut p = wet();
            p[SYNC] = 0.;
            p[TIME] = 238.75;
            p[FEEDBACK] = 0.45;
            let mut l = vec![0.; 320_000];
            let mut r = l.clone();
            for i in (0..l.len()).step_by(4097) {
                l[i] = 0.8;
            }
            for (a, b) in l.chunks_mut(chunk).zip(r.chunks_mut(chunk)) {
                delay.set_tempo(bpm);
                delay.render(&p, a, b);
            }
            l
        };
        let a = render(64, 110.);
        let b = render(197, 170.);
        assert!(a.iter().eq(b.iter()));
        assert_eq!(a.iter().position(|&x| x != 0.), Some(10528));
    }
}
