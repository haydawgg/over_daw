//! BS.1770-4 gated loudness measurement for the master bus.
//!
//! K-weighting (shelf + high-pass biquads, coefficients designed per sample
//! rate with the RBJ formulae at the ITU reference frequencies), 400 ms
//! momentary and 3 s short-term windows, and gated integrated loudness
//! (absolute gate −70 LUFS, relative gate −10 LU below the preliminary
//! absolute-gated value). Gating uses a 0.1 LU histogram of 400 ms block
//! energies, so memory stays fixed and `push_frame` never allocates.

/// −0.691 offset from BS.1770 (compensates the K-weighting calibration).
const OFFSET_DB: f64 = -0.691;
/// Absolute gate floor.
const ABS_GATE_LUFS: f64 = -70.0;
/// Relative gate depth below the preliminary integrated value.
const REL_GATE_LU: f64 = 10.0;
/// Histogram: 0.1 LU bins from −70 to +10 LUFS.
const HIST_BINS: usize = 800;
const HIST_BIN_LU: f64 = 0.1;

#[derive(Debug, Clone, Copy)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

#[derive(Debug, Clone, Copy, Default)]
struct BiquadState {
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl Biquad {
    fn process(&self, state: &mut BiquadState, input: f32) -> f32 {
        let out = self.b0 * f64::from(input)
            + self.b1 * f64::from(state.x1)
            + self.b2 * f64::from(state.x2)
            - self.a1 * f64::from(state.y1)
            - self.a2 * f64::from(state.y2);
        // Flush denormals (and any non-finite value) like the other engine
        // filters (`fx::flush_denormal`): after silence the feedback state
        // decays into subnormal floats, which are pathologically slow on
        // x86 and contribute nothing (< -360 dBFS) to the measurement.
        let out = if !out.is_finite() || out.abs() < 1e-18 {
            0.0
        } else {
            out as f32
        };
        state.x2 = state.x1;
        state.x1 = input;
        state.y2 = state.y1;
        state.y1 = out;
        out
    }

    /// RBJ high shelf at the BS.1770 pre-filter reference (1681.97 Hz, +4 dB).
    fn shelf(sample_rate: f64) -> Self {
        let (f0, gain_db, q) = (1681.974450955533, 3.999843853973347, 0.7071752369554196);
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f64::consts::PI * f0 / sample_rate;
        let alpha = w0.sin() / (2.0 * q);
        let cos = w0.cos();
        let sqrt_a = a.sqrt();
        let b0 = a * ((a + 1.0) + (a - 1.0) * cos + 2.0 * sqrt_a * alpha);
        let b1 = -2.0 * a * ((a - 1.0) + (a + 1.0) * cos);
        let b2 = a * ((a + 1.0) + (a - 1.0) * cos - 2.0 * sqrt_a * alpha);
        let a0 = (a + 1.0) - (a - 1.0) * cos + 2.0 * sqrt_a * alpha;
        let a1 = 2.0 * ((a - 1.0) - (a + 1.0) * cos);
        let a2 = (a + 1.0) - (a - 1.0) * cos - 2.0 * sqrt_a * alpha;
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        }
    }

    /// RBJ high-pass at the BS.1770 RLB reference (38.14 Hz, Q ≈ 0.5).
    fn high_pass(sample_rate: f64) -> Self {
        let (f0, q) = (38.13547087602444, 0.5003270373238773);
        let w0 = 2.0 * std::f64::consts::PI * f0 / sample_rate;
        let alpha = w0.sin() / (2.0 * q);
        let cos = w0.cos();
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 + cos) / 2.0) / a0,
            b1: (-(1.0 + cos)) / a0,
            b2: ((1.0 + cos) / 2.0) / a0,
            a1: (-2.0 * cos) / a0,
            a2: (1.0 - alpha) / a0,
        }
    }
}

/// Real-time loudness meter: feed post-master-gain, pre-soft-clip stereo
/// frames with [`Self::push_frame`] (zero allocation).
#[derive(Debug)]
pub struct LoudnessMeter {
    shelf: Biquad,
    high_pass: Biquad,
    /// Per-filter (shelf, high-pass) × per-channel state.
    states: [[BiquadState; 2]; 2],
    /// Ring of per-frame summed squares (L²+R² after K-weighting), 3 s long.
    /// f64 throughout: subtracting f32-truncated values from f64 running
    /// sums drifts over long sessions.
    ring: Box<[f64]>,
    momentary_len: usize,
    short_term_len: usize,
    hop_len: usize,
    pos: usize,
    frames: u64,
    sum_momentary: f64,
    sum_short_term: f64,
    frames_since_hop: usize,
    hist_count: Box<[u32]>,
    hist_energy: Box<[f64]>,
    integrated: f32,
}

impl LoudnessMeter {
    /// Creates a meter for `sample_rate` Hz (all buffers pre-allocated here).
    #[must_use]
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(1) as usize;
        let momentary_len = (sr * 400 / 1000).max(1);
        let short_term_len = (sr * 3).max(1);
        let hop_len = (sr / 10).max(1);
        let rate = f64::from(sample_rate.max(1));
        Self {
            shelf: Biquad::shelf(rate),
            high_pass: Biquad::high_pass(rate),
            states: [[BiquadState::default(); 2]; 2],
            ring: vec![0.0_f64; short_term_len].into_boxed_slice(),
            momentary_len,
            short_term_len,
            hop_len,
            pos: 0,
            frames: 0,
            sum_momentary: 0.0,
            sum_short_term: 0.0,
            frames_since_hop: 0,
            hist_count: vec![0_u32; HIST_BINS].into_boxed_slice(),
            hist_energy: vec![0.0_f64; HIST_BINS].into_boxed_slice(),
            integrated: f32::NEG_INFINITY,
        }
    }

    /// Clears all windows, filter state, and the gated histogram.
    pub fn reset(&mut self) {
        self.states = [[BiquadState::default(); 2]; 2];
        self.pos = 0;
        self.frames = 0;
        self.sum_momentary = 0.0;
        self.sum_short_term = 0.0;
        self.frames_since_hop = 0;
        self.hist_count.fill(0);
        self.hist_energy.fill(0.0);
        self.integrated = f32::NEG_INFINITY;
    }

    /// Feeds one stereo frame (post master gain, pre soft-clip).
    pub fn push_frame(&mut self, left: f32, right: f32) {
        let left = if left.is_finite() { left } else { 0.0 };
        let right = if right.is_finite() { right } else { 0.0 };
        let filtered_l = self.weight(0, left);
        let filtered_r = self.weight(1, right);
        let z = f64::from(filtered_l * filtered_l + filtered_r * filtered_r);

        let len = self.short_term_len;
        if self.frames >= self.momentary_len as u64 {
            let out_pos = (self.pos + len - self.momentary_len) % len;
            self.sum_momentary -= self.ring[out_pos];
        }
        if self.frames >= self.short_term_len as u64 {
            self.sum_short_term -= self.ring[self.pos];
        }
        // Guard against any residual float drift going negative.
        self.sum_momentary = self.sum_momentary.max(0.0);
        self.sum_short_term = self.sum_short_term.max(0.0);
        self.ring[self.pos] = z;
        self.sum_momentary += z;
        self.sum_short_term += z;
        self.pos = (self.pos + 1) % len;
        self.frames = self.frames.saturating_add(1);

        self.frames_since_hop += 1;
        if self.frames_since_hop >= self.hop_len {
            self.frames_since_hop = 0;
            if self.frames >= self.momentary_len as u64 {
                self.push_gated_block();
            }
        }
    }

    fn weight(&mut self, channel: usize, input: f32) -> f32 {
        let shelved = self.shelf.process(&mut self.states[0][channel], input);
        self.high_pass
            .process(&mut self.states[1][channel], shelved)
    }

    fn push_gated_block(&mut self) {
        let block_energy = self.sum_momentary / self.momentary_len as f64;
        if block_energy <= 0.0 {
            return;
        }
        let loudness = OFFSET_DB + 10.0 * block_energy.log10();
        if loudness < ABS_GATE_LUFS {
            return;
        }
        let bin = ((loudness - ABS_GATE_LUFS) / HIST_BIN_LU) as usize;
        let bin = bin.min(HIST_BINS - 1);
        self.hist_count[bin] += 1;
        self.hist_energy[bin] += block_energy;
        self.recompute_integrated();
    }

    fn recompute_integrated(&mut self) {
        let (mut total_count, mut total_energy) = (0_f64, 0.0_f64);
        for bin in 0..HIST_BINS {
            total_count += f64::from(self.hist_count[bin]);
            total_energy += self.hist_energy[bin];
        }
        if total_count <= 0.0 || total_energy <= 0.0 {
            self.integrated = f32::NEG_INFINITY;
            return;
        }
        let preliminary = OFFSET_DB + 10.0 * (total_energy / total_count).log10();
        let threshold = (preliminary - REL_GATE_LU).max(ABS_GATE_LUFS);
        let (mut gated_count, mut gated_energy) = (0_f64, 0.0_f64);
        for bin in 0..HIST_BINS {
            let bin_loudness = ABS_GATE_LUFS + (bin as f64 + 0.5) * HIST_BIN_LU;
            if bin_loudness >= threshold {
                gated_count += f64::from(self.hist_count[bin]);
                gated_energy += self.hist_energy[bin];
            }
        }
        let mean = if gated_count > 0.0 {
            gated_energy / gated_count
        } else {
            total_energy / total_count
        };
        self.integrated = (OFFSET_DB + 10.0 * mean.log10()) as f32;
        if !self.integrated.is_finite() {
            self.integrated = f32::NEG_INFINITY;
        }
    }

    fn window_lufs(sum: f64, frames: u64, window_len: usize) -> f32 {
        if frames == 0 || sum <= 0.0 {
            return f32::NEG_INFINITY;
        }
        let count = (frames as usize).min(window_len) as f64;
        let value = OFFSET_DB + 10.0 * (sum / count).log10();
        let value = value as f32;
        if value.is_finite() {
            value
        } else {
            f32::NEG_INFINITY
        }
    }

    /// 400 ms momentary loudness in LUFS (−∞ for silence).
    #[must_use]
    pub fn momentary_lufs(&self) -> f32 {
        Self::window_lufs(self.sum_momentary, self.frames, self.momentary_len)
    }

    /// 3 s short-term loudness in LUFS (−∞ for silence).
    #[must_use]
    pub fn short_term_lufs(&self) -> f32 {
        Self::window_lufs(self.sum_short_term, self.frames, self.short_term_len)
    }

    /// Momentary (400 ms) and short-term (3 s) readings for completed windows.
    /// Unlike the responsive live-meter getters, these cannot turn a startup
    /// transient into a reported maximum for a window that did not yet exist.
    #[must_use]
    pub fn complete_window_lufs(&self) -> (Option<f32>, Option<f32>) {
        (
            (self.frames >= self.momentary_len as u64).then(|| self.momentary_lufs()),
            (self.frames >= self.short_term_len as u64).then(|| self.short_term_lufs()),
        )
    }

    /// Gated integrated loudness in LUFS (−∞ until a block passes the gate).
    #[must_use]
    pub fn integrated_lufs(&self) -> f32 {
        self.integrated
    }
}

#[cfg(test)]
mod tests {
    use assert_no_alloc::assert_no_alloc;

    use super::*;

    fn sine_frames(seconds: f64, amplitude: f32) -> Vec<(f32, f32)> {
        let frames = (48_000.0 * seconds) as usize;
        (0..frames)
            .map(|i| {
                let sample =
                    amplitude * (2.0 * std::f32::consts::PI * 1_000.0 * i as f32 / 48_000.0).sin();
                (sample, sample)
            })
            .collect()
    }

    fn measure(frames: &[(f32, f32)]) -> LoudnessMeter {
        let mut meter = LoudnessMeter::new(48_000);
        for &(l, r) in frames {
            meter.push_frame(l, r);
        }
        meter
    }

    #[test]
    fn integrated_loudness_reads_minus_14_lufs_without_allocating() {
        // Direct BS.1770 calibration (not a self-calibrating round-trip):
        // a 1 kHz stereo sine at amplitude 10^(-14/20) must read −14 LUFS
        // ±0.5 through filters, windows, and gating.
        let frames = sine_frames(6.0, 10f32.powf(-14.0 / 20.0));

        let mut meter = LoudnessMeter::new(48_000);
        assert_no_alloc(|| {
            for &(l, r) in &frames {
                meter.push_frame(l, r);
            }
        });
        let integrated = meter.integrated_lufs();
        assert!(
            (integrated + 14.0).abs() <= 0.5,
            "integrated should be −14 ±0.5 LUFS, got {integrated}"
        );
        let momentary = meter.momentary_lufs();
        assert!(
            (momentary + 14.0).abs() <= 0.5,
            "momentary should settle at −14 ±0.5 LUFS, got {momentary}"
        );
        let short_term = meter.short_term_lufs();
        assert!(
            (short_term + 14.0).abs() <= 0.5,
            "short-term should settle at −14 ±0.5 LUFS, got {short_term}"
        );
    }

    #[test]
    fn silence_measures_minus_infinity_and_reset_clears() {
        let mut meter = measure(&sine_frames(1.0, 0.4));
        assert!(meter.integrated_lufs().is_finite());
        meter.reset();
        assert_eq!(meter.momentary_lufs(), f32::NEG_INFINITY);
        assert_eq!(meter.short_term_lufs(), f32::NEG_INFINITY);
        assert_eq!(meter.integrated_lufs(), f32::NEG_INFINITY);
        for _ in 0..48_000 {
            meter.push_frame(0.0, 0.0);
        }
        assert_eq!(meter.momentary_lufs(), f32::NEG_INFINITY);
        assert_eq!(meter.integrated_lufs(), f32::NEG_INFINITY);
    }

    #[test]
    fn quiet_passages_are_gated_out_of_the_integrated_value() {
        // 2 s loud, then 4 s very quiet: the relative gate excludes the
        // quiet tail, so integrated stays close to the loud section alone.
        let loud_only = measure(&sine_frames(2.0, 0.4)).integrated_lufs();
        let mut frames = sine_frames(2.0, 0.4);
        frames.extend(sine_frames(4.0, 0.004));
        let mixed = measure(&frames).integrated_lufs();
        assert!(
            (mixed - loud_only).abs() < 1.0,
            "gated integrated {mixed} should track loud-only {loud_only}"
        );
    }

    #[test]
    fn biquad_state_never_goes_subnormal_after_silence() {
        let filter = Biquad::shelf(48_000.0);
        let mut state = BiquadState::default();
        filter.process(&mut state, 1.0);
        for _ in 0..200_000 {
            let out = filter.process(&mut state, 0.0);
            assert!(out == 0.0 || out.is_normal(), "subnormal output {out:e}");
            assert!(state.y1 == 0.0 || state.y1.is_normal());
            assert!(state.y2 == 0.0 || state.y2.is_normal());
        }
        assert_eq!(state.y1, 0.0, "decayed to exact silence");
        // Non-finite input cannot poison the state either.
        let mut state = BiquadState::default();
        assert_eq!(filter.process(&mut state, f32::NAN), 0.0);
        assert!(filter.process(&mut state, 0.5).is_finite());
    }
}
