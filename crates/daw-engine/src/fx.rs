//! Built-in real-time safe DSP effects: per-track 12 dB/oct ZDF State-Variable
//! low-pass filter, master stereo circular delay line, and master reverb.

use core::f64::consts::PI;

use daw_core::{FilterParams, MasterDelayParams, MasterReverbParams};

/// Preallocated integer delay for aligning paths with plug-in latency.
pub(crate) struct CompensationDelay {
    buffer: Vec<[f32; 2]>,
    frames: usize,
    cursor: usize,
    primed: bool,
}

impl CompensationDelay {
    pub(crate) fn new(max_frames: usize) -> Self {
        Self {
            buffer: vec![[0.0; 2]; max_frames],
            frames: 0,
            cursor: 0,
            primed: false,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.cursor = 0;
        self.primed = false;
    }

    pub(crate) fn process(&mut self, delay: usize, l: &mut [f32], r: &mut [f32]) {
        let delay = delay.min(self.buffer.len());
        if delay != self.frames {
            self.frames = delay;
            self.reset();
        }
        if delay == 0 {
            return;
        }
        for (l, r) in l.iter_mut().zip(r) {
            let delayed = std::mem::replace(&mut self.buffer[self.cursor], [*l, *r]);
            [*l, *r] = if self.primed { delayed } else { [0.0; 2] };
            self.cursor += 1;
            if self.cursor == delay {
                self.cursor = 0;
                self.primed = true;
            }
        }
    }
}

const MAX_DELAY_SECS: f32 = 2.0;

/// Real-time safe 12 dB/oct Cytomic/ZDF trapezoidal low-pass filter (stereo).
#[derive(Debug, Clone)]
pub struct StereoSvfFilter {
    sample_rate: u32,
    params: FilterParams,
    current_cutoff: f32,
    current_resonance: f32,
    current_wet: f32,
    smooth_coeff: f32,
    ic1_l: f64,
    ic2_l: f64,
    ic1_r: f64,
    ic2_r: f64,
    /// Cutoff/resonance the cached `coefs` were computed for (`NAN` forces a recompute).
    coef_cutoff: f64,
    coef_res: f64,
    coefs: (f64, f64, f64),
}

impl StereoSvfFilter {
    /// Creates a new stereo low-pass SVF initialized with default parameters.
    #[must_use]
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(1);
        let params = FilterParams::default().sanitized();
        Self {
            sample_rate: sr,
            params,
            current_cutoff: params.cutoff_hz,
            current_resonance: params.resonance,
            current_wet: if params.enabled { 1.0 } else { 0.0 },
            smooth_coeff: compute_smooth_coeff(0.01, sr),
            ic1_l: 0.0,
            ic2_l: 0.0,
            ic1_r: 0.0,
            ic2_r: 0.0,
            coef_cutoff: f64::NAN,
            coef_res: f64::NAN,
            coefs: (1.0, 0.0, 0.0),
        }
    }

    /// Updates target filter parameters (smoothed per-sample on the audio thread).
    pub fn set_params(&mut self, params: FilterParams) {
        self.params = params.sanitized();
    }

    /// Updates filter parameters immediately without smoothing and resets integrator state.
    pub fn set_params_immediate(&mut self, params: FilterParams) {
        self.params = params.sanitized();
        self.current_cutoff = self.params.cutoff_hz;
        self.current_resonance = self.params.resonance;
        self.current_wet = if self.params.enabled { 1.0 } else { 0.0 };
        self.reset();
    }

    /// Updates sample rate and resets smoothing coefficients.
    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let sr = sample_rate.max(1);
        self.sample_rate = sr;
        self.smooth_coeff = compute_smooth_coeff(0.01, sr);
        self.coef_cutoff = f64::NAN;
        self.reset();
    }

    /// Clears internal filter state.
    pub fn reset(&mut self) {
        self.ic1_l = 0.0;
        self.ic2_l = 0.0;
        self.ic1_r = 0.0;
        self.ic2_r = 0.0;
    }

    /// Processes `frames` stereo samples in-place with zero allocations.
    pub fn process_block(&mut self, left: &mut [f32], right: &mut [f32], frames: usize) {
        let frames = frames.min(left.len()).min(right.len());
        if frames == 0 {
            return;
        }

        let target_wet = if self.params.enabled { 1.0 } else { 0.0 };
        if !self.params.enabled && self.current_wet < 1e-5 {
            self.current_wet = 0.0;
            self.current_cutoff = self.params.cutoff_hz;
            self.current_resonance = self.params.resonance;
            self.reset();
            return;
        }

        let sr = f64::from(self.sample_rate);
        let max_cutoff = (0.45 * sr).max(20.0);
        let target_cutoff = self.params.cutoff_hz;
        let target_res = self.params.resonance;
        let coeff = self.smooth_coeff;

        for i in 0..frames {
            self.current_cutoff += (target_cutoff - self.current_cutoff) * coeff;
            self.current_resonance += (target_res - self.current_resonance) * coeff;
            self.current_wet += (target_wet - self.current_wet) * coeff;

            let cutoff = f64::from(self.current_cutoff).clamp(20.0, max_cutoff);
            let res = f64::from(self.current_resonance).clamp(0.0, 0.95);

            // Cytomic trapezoidal ZDF SVF coefficients. The `tan` and divisions only run while
            // the smoothed parameters are still moving; steady settings reuse the cached set.
            if !((cutoff - self.coef_cutoff).abs() <= cutoff * 1e-6
                && (res - self.coef_res).abs() <= 1e-6)
            {
                let g = (PI * cutoff / sr).tan();
                let q = 0.707 + res * 9.3;
                let k = 1.0 / q;
                let a1 = 1.0 / (1.0 + g * (g + k));
                let a2 = g * a1;
                self.coefs = (a1, a2, g * a2);
                self.coef_cutoff = cutoff;
                self.coef_res = res;
            }
            let (a1, a2, a3) = self.coefs;

            let dry_l = sanitize_f32(left[i]);
            let dry_r = sanitize_f32(right[i]);

            let lp_l = step_svf(
                f64::from(dry_l),
                a1,
                a2,
                a3,
                &mut self.ic1_l,
                &mut self.ic2_l,
            );
            let lp_r = step_svf(
                f64::from(dry_r),
                a1,
                a2,
                a3,
                &mut self.ic1_r,
                &mut self.ic2_r,
            );

            let wet = self.current_wet;
            left[i] = dry_l * (1.0 - wet) + (lp_l as f32) * wet;
            right[i] = dry_r * (1.0 - wet) + (lp_r as f32) * wet;
        }
    }
}

#[inline]
fn step_svf(x: f64, a1: f64, a2: f64, a3: f64, ic1: &mut f64, ic2: &mut f64) -> f64 {
    let v3 = x - *ic2;
    let v1 = a1 * *ic1 + a2 * v3;
    let v2 = *ic2 + a2 * *ic1 + a3 * v3;
    *ic1 = flush_denormal(2.0 * v1 - *ic1);
    *ic2 = flush_denormal(2.0 * v2 - *ic2);
    if v2.is_finite() { v2 } else { 0.0 }
}

/// Pre-allocated stereo circular delay line with smoothed delay time and feedback.
#[derive(Debug, Clone)]
pub struct StereoDelay {
    sample_rate: u32,
    params: MasterDelayParams,
    buf_l: Vec<f32>,
    buf_r: Vec<f32>,
    write_idx: usize,
    current_time_ms: f32,
    current_feedback: f32,
    current_mix: f32,
    smooth_coeff: f32,
    buffer_cleared: bool,
}

impl StereoDelay {
    /// Pre-allocates stereo circular delay buffers (up to 2.0 seconds at `sample_rate`).
    #[must_use]
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(1);
        let capacity = ((MAX_DELAY_SECS * sr as f32).ceil() as usize).max(16) + 4;
        let params = MasterDelayParams::default().sanitized();
        Self {
            sample_rate: sr,
            params,
            buf_l: vec![0.0; capacity],
            buf_r: vec![0.0; capacity],
            write_idx: 0,
            current_time_ms: params.time_ms,
            current_feedback: params.feedback,
            current_mix: if params.enabled { params.mix } else { 0.0 },
            smooth_coeff: compute_smooth_coeff(0.015, sr),
            buffer_cleared: true,
        }
    }

    /// Updates target master delay parameters (smoothed per-sample on the audio thread).
    pub fn set_params(&mut self, params: MasterDelayParams) {
        self.params = params.sanitized();
    }

    /// Updates master delay parameters immediately and clears delay buffers cleanly.
    pub fn set_params_immediate(&mut self, params: MasterDelayParams) {
        self.params = params.sanitized();
        self.current_time_ms = self.params.time_ms;
        self.current_feedback = if self.params.enabled {
            self.params.feedback
        } else {
            0.0
        };
        self.current_mix = if self.params.enabled {
            self.params.mix
        } else {
            0.0
        };
        self.buf_l.fill(0.0);
        self.buf_r.fill(0.0);
        self.write_idx = 0;
        self.buffer_cleared = true;
    }

    /// Processes `frames` stereo samples in-place with zero heap allocations.
    pub fn process_block(&mut self, left: &mut [f32], right: &mut [f32], frames: usize) {
        let frames = frames.min(left.len()).min(right.len());
        if frames == 0 || self.buf_l.is_empty() {
            return;
        }

        let len = self.buf_l.len();
        let max_delay_samples = (len - 2) as f32;
        let sr_ms = (self.sample_rate as f32) * 0.001;
        let target_time = self.params.time_ms;
        let target_fb = if self.params.enabled {
            self.params.feedback
        } else {
            0.0
        };
        let target_mix = if self.params.enabled {
            self.params.mix
        } else {
            0.0
        };
        let coeff = self.smooth_coeff;

        if !self.params.enabled && self.current_mix < 1e-5 {
            self.current_mix = 0.0;
            self.current_time_ms = target_time;
            self.current_feedback = 0.0;
            if !self.buffer_cleared {
                self.buf_l.fill(0.0);
                self.buf_r.fill(0.0);
                self.write_idx = 0;
                self.buffer_cleared = true;
            }
            return;
        }

        for i in 0..frames {
            self.current_time_ms += (target_time - self.current_time_ms) * coeff;
            self.current_feedback += (target_fb - self.current_feedback) * coeff;
            self.current_mix += (target_mix - self.current_mix) * coeff;

            let dry_l = sanitize_f32(left[i]);
            let dry_r = sanitize_f32(right[i]);

            if !self.params.enabled && self.current_mix < 1e-5 {
                self.current_mix = 0.0;
                self.current_time_ms = target_time;
                self.current_feedback = 0.0;
                if !self.buffer_cleared {
                    self.buf_l.fill(0.0);
                    self.buf_r.fill(0.0);
                    self.write_idx = 0;
                    self.buffer_cleared = true;
                }
                break;
            }

            let delay_l = (self.current_time_ms * sr_ms).clamp(1.0, max_delay_samples);
            let delay_r = ((self.current_time_ms * 1.03) * sr_ms).clamp(1.0, max_delay_samples);

            let tap_l = read_interpolated(&self.buf_l, self.write_idx, delay_l);
            let tap_r = read_interpolated(&self.buf_r, self.write_idx, delay_r);

            // Subtle cross-feed stereo echo with gentle saturation to guarantee stability.
            let fb = self.current_feedback;
            let write_l = (dry_l + (tap_l * 0.85 + tap_r * 0.15) * fb).tanh();
            let write_r = (dry_r + (tap_r * 0.85 + tap_l * 0.15) * fb).tanh();

            self.buf_l[self.write_idx] = write_l;
            self.buf_r[self.write_idx] = write_r;
            self.buffer_cleared = false;
            self.write_idx = (self.write_idx + 1) % len;

            let mix = self.current_mix;
            left[i] = dry_l * (1.0 - mix * 0.5) + tap_l * mix;
            right[i] = dry_r * (1.0 - mix * 0.5) + tap_r * mix;
        }
    }
}

#[inline]
fn read_interpolated(buf: &[f32], write_idx: usize, delay_samples: f32) -> f32 {
    let len = buf.len();
    let int_part = delay_samples.floor() as usize;
    let frac = delay_samples - (int_part as f32);
    let idx0 = (write_idx + len - (int_part % len)) % len;
    let idx1 = (write_idx + len - ((int_part + 1) % len)) % len;
    let s0 = buf[idx0];
    let s1 = buf[idx1];
    s0 + (s1 - s0) * frac
}

/// Freeverb comb and all-pass lengths at 44.1 kHz; the right channel adds `STEREO_SPREAD`.
const COMB_TUNING: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const ALLPASS_TUNING: [usize; 4] = [556, 441, 341, 225];
const STEREO_SPREAD: usize = 23;
const REVERB_INPUT_GAIN: f32 = 0.015;
const REVERB_WET_SCALE: f32 = 3.0;

#[derive(Debug, Clone)]
struct Comb {
    buf: Vec<f32>,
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
        self.idx += 1;
        if self.idx == self.buf.len() {
            self.idx = 0;
        }
        out
    }
}

#[derive(Debug, Clone)]
struct AllPass {
    buf: Vec<f32>,
    idx: usize,
}

impl AllPass {
    #[inline]
    fn process(&mut self, input: f32) -> f32 {
        let delayed = self.buf[self.idx];
        let delayed = if delayed.abs() < 1e-20 { 0.0 } else { delayed };
        self.buf[self.idx] = input + delayed * 0.5;
        self.idx += 1;
        if self.idx == self.buf.len() {
            self.idx = 0;
        }
        delayed - input
    }
}

/// Pre-allocated stereo Schroeder/Moorer ("Freeverb") reverb for the master bus.
///
/// All buffers are sized in [`StereoReverb::new`]; processing never allocates. The wet
/// level is smoothed, and the tail is cleared once the effect is off and fully faded.
#[derive(Debug, Clone)]
pub struct StereoReverb {
    params: MasterReverbParams,
    combs: [Vec<Comb>; 2],
    allpasses: [Vec<AllPass>; 2],
    current_mix: f32,
    smooth_coeff: f32,
    cleared: bool,
}

impl StereoReverb {
    /// Allocates the comb and all-pass delay lines scaled to `sample_rate`.
    #[must_use]
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(1);
        let scale = |len: usize| ((len as f64 * f64::from(sr) / 44_100.0).round() as usize).max(1);
        let channel = |spread: usize| {
            let combs = COMB_TUNING
                .iter()
                .map(|&len| Comb {
                    buf: vec![0.0; scale(len + spread)],
                    idx: 0,
                    store: 0.0,
                })
                .collect();
            let allpasses = ALLPASS_TUNING
                .iter()
                .map(|&len| AllPass {
                    buf: vec![0.0; scale(len + spread)],
                    idx: 0,
                })
                .collect();
            (combs, allpasses)
        };
        let (combs_l, allpasses_l) = channel(0);
        let (combs_r, allpasses_r) = channel(STEREO_SPREAD);
        Self {
            params: MasterReverbParams::default().sanitized(),
            combs: [combs_l, combs_r],
            allpasses: [allpasses_l, allpasses_r],
            current_mix: 0.0,
            smooth_coeff: compute_smooth_coeff(0.02, sr),
            cleared: true,
        }
    }

    /// Sets new target parameters; the wet level glides to avoid clicks.
    pub fn set_params(&mut self, params: MasterReverbParams) {
        self.params = params.sanitized();
    }

    /// Sets parameters with no glide and clears the tail (used for offline export setup).
    pub fn set_params_immediate(&mut self, params: MasterReverbParams) {
        self.params = params.sanitized();
        self.current_mix = if self.params.enabled {
            self.params.mix
        } else {
            0.0
        };
        self.clear();
    }

    fn clear(&mut self) {
        for comb in self.combs.iter_mut().flatten() {
            comb.buf.fill(0.0);
            comb.idx = 0;
            comb.store = 0.0;
        }
        for allpass in self.allpasses.iter_mut().flatten() {
            allpass.buf.fill(0.0);
            allpass.idx = 0;
        }
        self.cleared = true;
    }

    /// Adds the reverb tail to `frames` stereo samples in place, with zero heap allocations.
    pub fn process_block(&mut self, left: &mut [f32], right: &mut [f32], frames: usize) {
        let frames = frames.min(left.len()).min(right.len());
        let target_mix = if self.params.enabled {
            self.params.mix
        } else {
            0.0
        };
        if frames == 0 {
            return;
        }
        if !self.params.enabled && self.current_mix < 1e-5 {
            self.current_mix = 0.0;
            if !self.cleared {
                self.clear();
            }
            return;
        }
        self.cleared = false;

        let feedback = self.params.size * 0.28 + 0.7;
        let damp = self.params.damping * 0.4;
        let coeff = self.smooth_coeff;
        let [combs_l, combs_r] = &mut self.combs;
        let [allpasses_l, allpasses_r] = &mut self.allpasses;
        for i in 0..frames {
            self.current_mix += (target_mix - self.current_mix) * coeff;
            let dry_l = sanitize_f32(left[i]);
            let dry_r = sanitize_f32(right[i]);
            let input = (dry_l + dry_r) * REVERB_INPUT_GAIN;

            let mut wet_l = 0.0;
            for comb in combs_l.iter_mut() {
                wet_l += comb.process(input, feedback, damp);
            }
            let mut wet_r = 0.0;
            for comb in combs_r.iter_mut() {
                wet_r += comb.process(input, feedback, damp);
            }
            for allpass in allpasses_l.iter_mut() {
                wet_l = allpass.process(wet_l);
            }
            for allpass in allpasses_r.iter_mut() {
                wet_r = allpass.process(wet_r);
            }

            let wet = self.current_mix * REVERB_WET_SCALE;
            left[i] = dry_l + sanitize_f32(wet_l) * wet;
            right[i] = dry_r + sanitize_f32(wet_r) * wet;
        }
    }
}

#[inline]
fn sanitize_f32(x: f32) -> f32 {
    if x.is_finite() { x } else { 0.0 }
}

#[inline]
fn flush_denormal(x: f64) -> f64 {
    if !x.is_finite() || x.abs() < 1e-18 {
        0.0
    } else {
        x
    }
}

fn compute_smooth_coeff(tau_secs: f32, sample_rate: u32) -> f32 {
    let tau_samples = (tau_secs * sample_rate as f32).max(1.0);
    1.0 - (-1.0 / tau_samples).exp()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render_impulse(reverb: &mut StereoReverb, l: &mut [f32], r: &mut [f32]) {
        l.fill(0.0);
        r.fill(0.0);
        l[0] = 1.0;
        r[0] = 1.0;
        for start in (0..l.len()).step_by(512) {
            let n = 512.min(l.len() - start);
            reverb.process_block(&mut l[start..], &mut r[start..], n);
        }
    }

    fn impulse_response(reverb: &mut StereoReverb, frames: usize) -> (Vec<f32>, Vec<f32>) {
        let mut l = vec![0.0_f32; frames];
        let mut r = vec![0.0_f32; frames];
        render_impulse(reverb, &mut l, &mut r);
        (l, r)
    }

    fn energy(samples: &[f32]) -> f32 {
        samples.iter().map(|s| s * s).sum()
    }

    #[test]
    fn reverb_off_is_bit_transparent() {
        let mut reverb = StereoReverb::new(48_000);
        reverb.set_params_immediate(MasterReverbParams::default());
        let (l, r) = impulse_response(&mut reverb, 4_096);
        assert_eq!(l[0], 1.0);
        assert!(l[1..].iter().chain(&r[1..]).all(|&s| s == 0.0));
    }

    #[test]
    fn reverb_adds_decaying_decorrelated_tail_without_allocating() {
        let sr = 48_000;
        let mut reverb = StereoReverb::new(sr);
        reverb.set_params_immediate(MasterReverbParams {
            enabled: true,
            ..Default::default()
        });
        let frames = sr as usize * 2;
        let mut l = vec![0.0_f32; frames];
        let mut r = vec![0.0_f32; frames];
        assert_no_alloc::assert_no_alloc(|| render_impulse(&mut reverb, &mut l, &mut r));

        // Dry impulse passes through untouched.
        assert_eq!(l[0], 1.0);
        let early = energy(&l[2_000..12_000]);
        let late = energy(&l[frames - 10_000..]);
        assert!(early > 1e-4, "expected an audible tail, got {early}");
        assert!(
            late < early * 0.05,
            "tail should decay: early {early}, late {late}"
        );
        assert!(l.iter().chain(&r).all(|s| s.is_finite() && s.abs() < 4.0));
        // Stereo spread makes the channels differ.
        assert!(l[2_000..12_000] != r[2_000..12_000]);
    }

    #[test]
    fn larger_room_and_less_damping_ring_longer() {
        let sr = 48_000;
        let tail = |size, damping| {
            let mut reverb = StereoReverb::new(sr);
            reverb.set_params_immediate(MasterReverbParams {
                enabled: true,
                size,
                damping,
                mix: 0.3,
            });
            let (l, _) = impulse_response(&mut reverb, sr as usize * 2);
            energy(&l[sr as usize..])
        };
        assert!(tail(1.0, 0.0) > tail(0.1, 0.0) * 4.0);
        assert!(tail(0.8, 0.0) > tail(0.8, 1.0));
    }

    #[test]
    fn disabling_reverb_fades_then_clears_the_tail() {
        let sr = 48_000;
        let mut reverb = StereoReverb::new(sr);
        reverb.set_params_immediate(MasterReverbParams {
            enabled: true,
            ..Default::default()
        });
        let _ = impulse_response(&mut reverb, 4_096);
        reverb.set_params(MasterReverbParams::default());
        let mut l = vec![0.0_f32; 512];
        let mut r = vec![0.0_f32; 512];
        // The wet level glides out instead of cutting off.
        reverb.process_block(&mut l, &mut r, 512);
        assert!(l.iter().any(|&s| s != 0.0));
        for _ in 0..200 {
            l.fill(0.0);
            r.fill(0.0);
            reverb.process_block(&mut l, &mut r, 512);
        }
        assert!(l.iter().chain(&r).all(|&s| s == 0.0));
        assert!(reverb.cleared);
        // Turning it back on starts from silence, not the old tail.
        reverb.set_params(MasterReverbParams {
            enabled: true,
            ..Default::default()
        });
        reverb.process_block(&mut l, &mut r, 512);
        assert!(l.iter().chain(&r).all(|&s| s == 0.0));
    }

    #[test]
    fn svf_lowpass_attenuates_high_frequency_saw_content() {
        let sr = 48_000_u32;
        let frames = 2048_usize;

        // Generate a bright 440 Hz sawtooth wave.
        let mut dry_l = vec![0.0_f32; frames];
        let mut dry_r = vec![0.0_f32; frames];
        for i in 0..frames {
            let phase = ((i as f32) * 440.0 / (sr as f32)).fract();
            let s = 2.0 * phase - 1.0;
            dry_l[i] = s;
            dry_r[i] = s;
        }

        let mut filter = StereoSvfFilter::new(sr);
        filter.set_params(FilterParams {
            enabled: true,
            cutoff_hz: 220.0,
            resonance: 0.1,
        });

        // Allow 10 ms parameter smoothers to settle over 4,096 frames (~85 ms).
        let mut warmup_l = vec![0.0_f32; 4_096];
        let mut warmup_r = vec![0.0_f32; 4_096];
        filter.process_block(&mut warmup_l, &mut warmup_r, 4_096);

        let mut filt_l = dry_l.clone();
        let mut filt_r = dry_r.clone();
        filter.process_block(&mut filt_l, &mut filt_r, frames);

        assert!(filt_l.iter().all(|s| s.is_finite()));
        assert!(filt_r.iter().all(|s| s.is_finite()));

        // High-frequency energy approximated via sample-to-sample difference energy.
        let hf_dry: f32 = dry_l[512..].windows(2).map(|w| (w[1] - w[0]).powi(2)).sum();
        let hf_filt: f32 = filt_l[512..]
            .windows(2)
            .map(|w| (w[1] - w[0]).powi(2))
            .sum();

        assert!(
            hf_filt < hf_dry * 0.05,
            "expected >95% high-frequency attenuation, dry={hf_dry}, filt={hf_filt}"
        );
    }

    #[test]
    fn stereo_delay_emits_echo_after_dry_impulse_ends() {
        let sr = 48_000_u32;
        let mut delay = StereoDelay::new(sr);
        delay.set_params(MasterDelayParams {
            enabled: true,
            time_ms: 50.0, // 2,400 samples
            feedback: 0.5,
            mix: 0.5,
        });

        let total = 6_000_usize;
        let mut left = vec![0.0_f32; total];
        let mut right = vec![0.0_f32; total];

        // Feed a short 100-sample pulse at start (allow mix smoother to settle slightly first).
        for i in 500..600 {
            left[i] = 0.8;
            right[i] = 0.8;
        }

        delay.process_block(&mut left, &mut right, total);

        assert!(left.iter().all(|s| s.is_finite()));
        assert!(right.iter().all(|s| s.is_finite()));

        // Silence between dry end (600) and echo arrival (~2,900).
        let mid_peak = left[1_200..2_000]
            .iter()
            .fold(0.0_f32, |acc, &x| acc.max(x.abs()));
        assert!(
            mid_peak < 1e-4,
            "expected silent gap before delay tap, got {mid_peak}"
        );

        // Echo arrives around sample 2,900..3,200 (after dry input stopped at 600).
        let echo_peak_l = left[2_800..3_300]
            .iter()
            .fold(0.0_f32, |acc, &x| acc.max(x.abs()));
        let echo_peak_r = right[2_800..3_300]
            .iter()
            .fold(0.0_f32, |acc, &x| acc.max(x.abs()));
        assert!(
            echo_peak_l > 0.1,
            "expected delayed echo on L, got {echo_peak_l}"
        );
        assert!(
            echo_peak_r > 0.1,
            "expected delayed echo on R, got {echo_peak_r}"
        );
    }

    #[test]
    fn stereo_delay_bypass_clears_buffer_so_reenabling_emits_no_stale_echo() {
        let sr = 48_000_u32;
        let mut delay = StereoDelay::new(sr);
        let active_params = MasterDelayParams {
            enabled: true,
            time_ms: 400.0, // 19,200 samples — longer than our bypass gap
            feedback: 0.6,
            mix: 0.5,
        };
        delay.set_params_immediate(active_params);

        // 1. Feed loud impulse into the delay line for 1,024 frames.
        let mut left = vec![0.8_f32; 1_024];
        let mut right = vec![0.8_f32; 1_024];
        delay.process_block(&mut left, &mut right, 1_024);

        // 2. Bypass delay and process ~200 ms (9,600 samples) so mix decays < 1e-5 and buffer clears.
        delay.set_params(MasterDelayParams {
            enabled: false,
            ..active_params
        });
        let mut bypass_l = vec![0.0_f32; 9_600];
        let mut bypass_r = vec![0.0_f32; 9_600];
        delay.process_block(&mut bypass_l, &mut bypass_r, 9_600);

        // 3. Re-enable with silent input across >500 ms (24,000 samples): zero stale echo must appear.
        delay.set_params(active_params);
        let mut silent_l = vec![0.0_f32; 24_000];
        let mut silent_r = vec![0.0_f32; 24_000];
        delay.process_block(&mut silent_l, &mut silent_r, 24_000);

        let residual = silent_l
            .iter()
            .chain(silent_r.iter())
            .fold(0.0_f32, |acc, &x| acc.max(x.abs()));
        assert!(
            residual < 1e-6,
            "expected cleared delay buffer after bypass, got residual {residual}"
        );
    }
}
