//! Built-in real-time safe DSP effects: per-track 12 dB/oct ZDF State-Variable
//! low-pass filter, master stereo circular delay line, and master reverb.

use core::f64::consts::PI;

use daw_core::FilterParams;

/// Crossfade length (samples) when the compensation delay changes
/// mid-stream: the output blends from the old-delay tap to the new-delay
/// tap instead of jumping (click) or silencing (hole).
const COMPENSATION_FADE_FRAMES: usize = 64;

/// Preallocated integer delay for aligning paths with plug-in latency.
/// Implemented as a fixed-size ring: `cursor` is the write position and
/// a sample `d` frames ago is read at `cursor - d` (modulo capacity), so
/// changing the delay preserves already-buffered samples. `reset()` is
/// reserved for transport stops / project switches.
pub(crate) struct CompensationDelay {
    buffer: Vec<[f32; 2]>,
    /// Current target delay in frames.
    frames: usize,
    cursor: usize,
    /// Samples written since `reset()` (capped at buffer capacity).
    filled: usize,
    /// Delay being faded away from (valid while `fade_remaining > 0`).
    fade_from: usize,
    fade_remaining: usize,
    /// Largest delay asked for beyond the buffer's capacity since the last
    /// growth (0 = the buffer is big enough). See [`Self::growth_request`].
    wanted: usize,
    /// Capacity already requested from the host (avoids re-requesting).
    requested: usize,
}

impl CompensationDelay {
    pub(crate) fn new(max_frames: usize) -> Self {
        Self {
            buffer: vec![[0.0; 2]; max_frames],
            frames: 0,
            cursor: 0,
            filled: 0,
            fade_from: 0,
            fade_remaining: 0,
            wanted: 0,
            requested: 0,
        }
    }

    /// A delay line that starts empty and grows on demand (live engine):
    /// delays beyond capacity are clamped until the host installs a larger
    /// buffer via [`Self::install_buffer`].
    pub(crate) fn growable() -> Self {
        Self::new(0)
    }

    /// Offline engines only (allocates): grows the line in place so a
    /// delay of `frames` fits, up to `max_frames`. Live engines must use
    /// [`Self::growth_request`] / [`Self::install_buffer`] instead.
    pub(crate) fn grow_inline(&mut self, frames: usize, max_frames: usize) {
        let want = frames.min(max_frames);
        if want <= self.buffer.len() {
            return;
        }
        let mut bigger = vec![[0.0_f32; 2]; want.next_power_of_two().min(max_frames).max(want)];
        self.install_buffer(&mut bigger);
    }

    /// Capacity (frames) to allocate for this line, if it needs more than it
    /// has and that size was not already requested. Marks it requested.
    pub(crate) fn growth_request(&mut self, max_frames: usize) -> Option<usize> {
        let wanted = self.wanted.min(max_frames);
        if wanted <= self.buffer.len() || wanted <= self.requested {
            return None;
        }
        self.requested = wanted;
        Some(wanted)
    }

    /// The host could not accept the growth request (ring full); allow the
    /// same request to be retried on a later callback.
    pub(crate) fn cancel_growth_request(&mut self) {
        self.requested = 0;
    }

    pub(crate) fn awaiting_growth(&self, max_frames: usize) -> bool {
        self.wanted.min(max_frames) > self.buffer.len()
    }

    /// Swaps in a larger buffer allocated off the audio thread; `buffer`
    /// comes back holding the old one (to be freed off the audio thread).
    /// Smaller buffers are ignored (returned unchanged).
    pub(crate) fn install_buffer(&mut self, buffer: &mut Vec<[f32; 2]>) {
        if buffer.len() <= self.buffer.len() {
            return;
        }
        let old_len = self.buffer.len();
        let filled = self.filled.min(old_len);
        let old_cursor = self.cursor;
        std::mem::swap(&mut self.buffer, buffer);
        let new_len = self.buffer.len();
        self.buffer.fill([0.0; 2]);
        if old_len > 0 && filled > 0 {
            // Preserve the already-buffered ring history at the same ages
            // behind the cursor instead of discarding it and going silent.
            for age in 1..=filled {
                let old_idx = (old_cursor + old_len - age) % old_len;
                let new_idx = (old_cursor + new_len - age) % new_len;
                self.buffer[new_idx] = buffer[old_idx];
            }
        }
        self.cursor = if new_len == 0 {
            0
        } else {
            old_cursor % new_len
        };
        self.filled = filled;
        if self.wanted <= self.buffer.len() {
            self.wanted = 0;
        }
    }

    pub(crate) fn reset(&mut self) {
        self.cursor = 0;
        self.filled = 0;
        self.frames = 0;
        self.fade_remaining = 0;
    }

    /// Frames the buffer can hold (0 for an ungrown live line).
    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.buffer.capacity()
    }

    /// Current delay in frames (test introspection only).
    #[cfg(test)]
    pub(crate) fn delay_frames(&self) -> usize {
        self.frames
    }

    /// Sample `delay` frames ago (the current input when `delay == 0`,
    /// silence when that far back has not been written yet).
    fn tap(&self, delay: usize, current: [f32; 2]) -> [f32; 2] {
        if delay == 0 {
            return current;
        }
        if self.filled < delay {
            return [0.0; 2];
        }
        let len = self.buffer.len();
        let index = (self.cursor + len - delay % len) % len;
        self.buffer[index]
    }

    pub(crate) fn process(&mut self, delay: usize, l: &mut [f32], r: &mut [f32]) {
        if delay > self.buffer.len() {
            self.wanted = self.wanted.max(delay);
        }
        let delay = delay.min(self.buffer.len());
        if delay != self.frames {
            // Mid-stream change while primed at the old delay: crossfade
            // taps over a short fixed window instead of punching a
            // silence hole. Same-delay calls never enter here.
            if self.filled > self.frames {
                self.fade_from = self.frames;
                self.fade_remaining = COMPENSATION_FADE_FRAMES;
            } else {
                self.fade_remaining = 0;
            }
            self.frames = delay;
        }
        if self.buffer.is_empty() {
            return;
        }
        let len = self.buffer.len();
        for (l, r) in l.iter_mut().zip(r) {
            let current = [*l, *r];
            let delayed = self.tap(delay, current);
            let out = if self.fade_remaining > 0 {
                let old = self.tap(self.fade_from, current);
                let step = COMPENSATION_FADE_FRAMES - self.fade_remaining + 1;
                let t = step as f32 / COMPENSATION_FADE_FRAMES as f32;
                self.fade_remaining -= 1;
                [
                    old[0] + (delayed[0] - old[0]) * t,
                    old[1] + (delayed[1] - old[1]) * t,
                ]
            } else {
                delayed
            };
            self.buffer[self.cursor] = current;
            self.cursor = (self.cursor + 1) % len;
            self.filled = (self.filled + 1).min(len);
            *l = if out[0].abs() < 1e-20 { 0.0 } else { out[0] };
            *r = if out[1].abs() < 1e-20 { 0.0 } else { out[1] };
        }
    }
}

/// The track's high-pass: a fixed Butterworth-like slope with a smoothed corner.
#[derive(Debug, Clone)]
struct HighPass {
    cutoff: f32,
    wet: f32,
    /// `[ic1, ic2]` for left and right.
    state: [[f64; 2]; 2],
    /// Corner the cached `coefs` were computed for (`NAN` forces a recompute).
    coef_cutoff: f64,
    coefs: (f64, f64, f64),
}

impl HighPass {
    const K: f64 = core::f64::consts::SQRT_2;

    fn new(params: FilterParams) -> Self {
        let mut filter = Self {
            cutoff: 0.0,
            wet: 0.0,
            state: [[0.0; 2]; 2],
            coef_cutoff: f64::NAN,
            coefs: (1.0, 0.0, 0.0),
        };
        filter.settle(params);
        filter
    }

    fn settle(&mut self, params: FilterParams) {
        self.cutoff = params.high_pass_hz;
        self.wet = if params.high_pass { 1.0 } else { 0.0 };
        self.state = [[0.0; 2]; 2];
    }

    fn process_block(
        &mut self,
        params: FilterParams,
        sample_rate: u32,
        smooth: f32,
        left: &mut [f32],
        right: &mut [f32],
    ) {
        if !params.high_pass && self.wet < 1e-5 {
            self.settle(params);
            return;
        }
        let target_wet = if params.high_pass { 1.0 } else { 0.0 };
        let sr = f64::from(sample_rate);
        for (l, r) in left.iter_mut().zip(right) {
            self.cutoff += (params.high_pass_hz - self.cutoff) * smooth;
            self.wet += (target_wet - self.wet) * smooth;
            let cutoff = f64::from(self.cutoff).clamp(20.0, (0.45 * sr).max(20.0));
            if self.coef_cutoff.is_nan() || (cutoff - self.coef_cutoff).abs() > cutoff * 1e-6 {
                let g = (PI * cutoff / sr).tan();
                let a1 = 1.0 / (1.0 + g * (g + Self::K));
                self.coefs = (a1, g * a1, g * g * a1);
                self.coef_cutoff = cutoff;
            }
            let (a1, a2, a3) = self.coefs;
            for (sample, [ic1, ic2]) in [l, r].into_iter().zip(&mut self.state) {
                let dry = sanitize_f32(*sample);
                let x = f64::from(dry);
                // The low-pass step leaves the band output in the first state:
                // v1 = (new ic1 + old ic1) / 2.
                let old_ic1 = *ic1;
                let low = step_svf(x, a1, a2, a3, ic1, ic2);
                let band = 0.5 * (*ic1 + old_ic1);
                let high = x - Self::K * band - low;
                *sample = dry * (1.0 - self.wet) + high as f32 * self.wet;
            }
        }
    }
}

/// Real-time safe 12 dB/oct Cytomic/ZDF trapezoidal low-pass filter (stereo),
/// after an optional high-pass.
#[derive(Debug, Clone)]
pub struct StereoSvfFilter {
    high_pass: HighPass,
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
            high_pass: HighPass::new(params),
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
        self.high_pass.settle(self.params);
    }

    /// Updates sample rate and resets smoothing coefficients.
    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let sr = sample_rate.max(1);
        self.sample_rate = sr;
        self.smooth_coeff = compute_smooth_coeff(0.01, sr);
        self.coef_cutoff = f64::NAN;
        self.high_pass.coef_cutoff = f64::NAN;
        self.reset();
    }

    /// Clears internal filter state.
    pub fn reset(&mut self) {
        self.ic1_l = 0.0;
        self.ic2_l = 0.0;
        self.ic1_r = 0.0;
        self.ic2_r = 0.0;
        self.high_pass.state = [[0.0; 2]; 2];
    }

    /// Whether the filter's state is below -180 dBFS, so silence in gives
    /// silence out.
    pub(crate) fn is_silent(&self) -> bool {
        const QUIET: f64 = 1e-9;
        self.ic1_l.abs() < QUIET
            && self.ic2_l.abs() < QUIET
            && self.ic1_r.abs() < QUIET
            && self.ic2_r.abs() < QUIET
            && self
                .high_pass
                .state
                .iter()
                .flatten()
                .all(|s| s.abs() < QUIET)
    }

    /// Jumps parameter smoothing to its targets and clears the state, for a
    /// track that skips rendering while it is silent: rendering silence
    /// would only have moved these toward the same values.
    pub(crate) fn settle(&mut self) {
        self.current_cutoff = self.params.cutoff_hz;
        self.current_resonance = self.params.resonance;
        self.current_wet = if self.params.enabled { 1.0 } else { 0.0 };
        self.reset();
        self.high_pass.settle(self.params);
    }

    /// Processes `frames` stereo samples in-place with zero allocations.
    pub fn process_block(&mut self, left: &mut [f32], right: &mut [f32], frames: usize) {
        let frames = frames.min(left.len()).min(right.len());
        if frames == 0 {
            return;
        }

        self.high_pass.process_block(
            self.params,
            self.sample_rate,
            self.smooth_coeff,
            &mut left[..frames],
            &mut right[..frames],
        );

        let target_wet = if self.params.enabled { 1.0 } else { 0.0 };
        if !self.params.enabled && self.current_wet < 1e-5 {
            self.current_wet = 0.0;
            self.current_cutoff = self.params.cutoff_hz;
            self.current_resonance = self.params.resonance;
            self.ic1_l = 0.0;
            self.ic2_l = 0.0;
            self.ic1_r = 0.0;
            self.ic2_r = 0.0;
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
            ..FilterParams::DEFAULT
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
    fn high_pass_removes_lows_keeps_highs_and_never_allocates() {
        use assert_no_alloc::assert_no_alloc;

        let sr = 48_000_u32;
        // Peak level of a sine at `hz` after the filter has settled.
        let level = |high_pass: bool, hz: f32| {
            let mut left: Vec<f32> = (0..9_600)
                .map(|n| (2.0 * core::f32::consts::PI * hz * n as f32 / sr as f32).sin())
                .collect();
            let mut right = left.clone();
            let mut filter = StereoSvfFilter::new(sr);
            filter.set_params_immediate(FilterParams {
                high_pass,
                high_pass_hz: 200.0,
                ..FilterParams::DEFAULT
            });
            assert_no_alloc(|| {
                for (l, r) in left.chunks_mut(512).zip(right.chunks_mut(512)) {
                    let frames = l.len();
                    filter.process_block(l, r, frames);
                }
            });
            assert_eq!(left, right);
            left[4_800..]
                .iter()
                .fold(0.0_f32, |peak, s| peak.max(s.abs()))
        };
        assert!(level(true, 40.0) < 0.06, "12 dB/oct: two octaves down");
        assert!(
            (level(true, 200.0) - 0.707).abs() < 0.02,
            "-3 dB at the corner"
        );
        assert!((level(true, 4_000.0) - 1.0).abs() < 0.01);
        assert!(
            (level(false, 40.0) - 1.0).abs() < 1.0e-3,
            "off is untouched"
        );
    }

    #[test]
    fn compensation_delay_change_crossfades_without_silence_hole() {
        use assert_no_alloc::assert_no_alloc;

        let sr = 48_000_f32;
        let total = 20 * 512_usize;
        let mut left: Vec<f32> = (0..total)
            .map(|n| (2.0 * core::f32::consts::PI * 440.0 * n as f32 / sr).sin())
            .collect();
        let mut right = left.clone();
        let mut delay = CompensationDelay::new(1_024);
        let mut out: Vec<f32> = Vec::with_capacity(total);
        assert_no_alloc(|| {
            for (l, r) in left.chunks_mut(512).zip(right.chunks_mut(512)).take(10) {
                delay.process(200, l, r);
            }
        });
        out.extend_from_slice(&left[..10 * 512]);
        let mut max_jump = 0.0_f32;
        let mut prev = out[out.len() - 1];
        assert_no_alloc(|| {
            for (l, r) in left.chunks_mut(512).zip(right.chunks_mut(512)).skip(10) {
                delay.process(50, l, r);
                for &s in l.iter() {
                    max_jump = max_jump.max((s - prev).abs());
                    prev = s;
                }
            }
        });
        out.extend_from_slice(&left[10 * 512..]);
        let transition = &out[10 * 512..10 * 512 + 512];
        assert!(
            transition.iter().any(|&s| s.abs() > 0.2),
            "no silence hole after the delay switch"
        );
        assert!(
            max_jump < 0.2,
            "no step discontinuity click, max jump {max_jump}"
        );
    }
}
