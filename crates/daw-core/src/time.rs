//! Musical timing math: PPQ ticks, beats/bars, sample positions, and loop wrapping.

use core::fmt;
use serde::{Deserialize, Serialize};

/// Pulses per quarter note (ticks per beat).
pub const PPQ: u32 = 960;

/// Default project tempo in beats per minute.
pub const DEFAULT_BPM: f64 = 120.0;

/// Minimum allowed tempo in beats per minute.
pub const MIN_BPM: f64 = 20.0;

/// Maximum allowed tempo in beats per minute.
pub const MAX_BPM: f64 = 300.0;

/// Musical meter expressed as beats per bar and beat note value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeSignature {
    pub numerator: u8,
    pub denominator: u8,
}

impl Default for TimeSignature {
    fn default() -> Self {
        Self {
            numerator: 4,
            denominator: 4,
        }
    }
}

impl TimeSignature {
    /// Standard 4/4 common time.
    pub const FOUR_FOUR: Self = Self {
        numerator: 4,
        denominator: 4,
    };

    /// Number of PPQ ticks per beat in this time signature.
    #[must_use]
    pub fn ticks_per_beat(self) -> u64 {
        let denom = u64::from(self.denominator.max(1));
        (u64::from(PPQ) * 4) / denom
    }

    /// Number of PPQ ticks per bar in this time signature.
    #[must_use]
    pub fn ticks_per_bar(self) -> u64 {
        u64::from(self.numerator.max(1)) * self.ticks_per_beat()
    }
}

/// Human-readable 1-based bar/beat position with 0-based sub-beat ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusicalPosition {
    pub bar: u32,
    pub beat: u32,
    pub tick: u32,
}

impl fmt::Display for MusicalPosition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}:{}:{:03}", self.bar, self.beat, self.tick)
    }
}

/// Loop transport bounds in PPQ ticks (`[start_tick, end_tick)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopRegion {
    pub enabled: bool,
    pub start_tick: u64,
    pub end_tick: u64,
}

impl Default for LoopRegion {
    fn default() -> Self {
        Self::bars(0, 4, TimeSignature::FOUR_FOUR, true)
    }
}

/// Automatic punch-in / punch-out bounds in PPQ ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PunchRegion {
    #[serde(default)]
    pub punch_in: bool,
    #[serde(default)]
    pub punch_out: bool,
    #[serde(default)]
    pub start_tick: u64,
    #[serde(default)]
    pub end_tick: u64,
}

impl PunchRegion {
    #[must_use]
    pub const fn is_valid(self) -> bool {
        self.end_tick > self.start_tick
    }
}

impl LoopRegion {
    /// Creates a loop spanning `[start_bar, end_bar)` (0-based bar indices).
    #[must_use]
    pub fn bars(start_bar: u32, end_bar: u32, sig: TimeSignature, enabled: bool) -> Self {
        let bar_ticks = sig.ticks_per_bar();
        let mut start_tick = u64::from(start_bar).saturating_mul(bar_ticks);
        let end_tick =
            u64::from(end_bar.max(start_bar.saturating_add(1))).saturating_mul(bar_ticks);
        if end_tick <= start_tick {
            // Saturated at u64::MAX: shift the start down so the region
            // stays non-empty instead of collapsing to zero length.
            start_tick = end_tick.saturating_sub(bar_ticks.max(1));
        }
        Self {
            enabled,
            start_tick,
            end_tick,
        }
    }

    /// Returns `true` when the loop covers a non-empty tick range.
    #[must_use]
    pub fn is_valid(self) -> bool {
        self.end_tick > self.start_tick
    }

    /// Length of the loop region in ticks (`0` if invalid).
    #[must_use]
    pub fn length_ticks(self) -> u64 {
        self.end_tick.saturating_sub(self.start_tick)
    }
}

/// Musical grid division used for timeline and piano roll snapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum GridDivision {
    Bar,
    Beat,
    Eighth,
    EighthTriplet,
    #[default]
    Sixteenth,
    SixteenthTriplet,
    ThirtySecond,
    Off,
}

impl GridDivision {
    /// Grid step duration in PPQ ticks for `sig` (`1` tick when [`Self::Off`]).
    #[must_use]
    pub fn ticks(self, sig: TimeSignature) -> u64 {
        match self {
            Self::Bar => sig.ticks_per_bar().max(1),
            Self::Beat => sig.ticks_per_beat().max(1),
            Self::Eighth => (u64::from(PPQ) / 2).max(1),
            Self::EighthTriplet => (u64::from(PPQ) / 3).max(1),
            Self::Sixteenth => (u64::from(PPQ) / 4).max(1),
            Self::SixteenthTriplet => (u64::from(PPQ) / 6).max(1),
            Self::ThirtySecond => (u64::from(PPQ) / 8).max(1),
            Self::Off => 1,
        }
    }

    /// Whether this is a triplet subdivision (swing does not apply to it).
    #[must_use]
    pub const fn is_triplet(self) -> bool {
        matches!(self, Self::EighthTriplet | Self::SixteenthTriplet)
    }

    /// Compact label suitable for UI toolbars.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Bar => "Bar",
            // One beat of the time signature: a quarter in 4/4, an eighth in 6/8.
            Self::Beat => "Beat",
            Self::Eighth => "1/8",
            Self::EighthTriplet => "1/8T",
            Self::Sixteenth => "1/16",
            Self::SixteenthTriplet => "1/16T",
            Self::ThirtySecond => "1/32",
            Self::Off => "Off",
        }
    }
}

/// Snaps `tick` to the nearest multiple of `step` (returns `tick` unchanged if `step <= 1`).
#[must_use]
pub const fn snap_tick(tick: u64, step: u64) -> u64 {
    if step <= 1 {
        return tick;
    }
    let rounded = (tick as u128 + (step as u128) / 2) / (step as u128) * (step as u128);
    if rounded > u64::MAX as u128 {
        u64::MAX
    } else {
        rounded as u64
    }
}

/// Quantizes `tick` to `step` with `swing` in `0.0..=1.0`.
/// Odd grid subdivisions shift later by `swing * (step / 3)` (0.0 = straight 50/50, 1.0 = triplet 2:1).
#[must_use]
pub fn snap_tick_with_swing(tick: u64, step: u64, swing: f32) -> u64 {
    if step <= 1 || !swing.is_finite() || swing <= 0.0 {
        return snap_tick(tick, step);
    }
    let swing = swing.min(1.0);
    // u128 math keeps even the widest step / latest tick overflow-safe.
    let step128 = u128::from(step);
    let delay = ((step as f64 / 3.0) * f64::from(swing)).round() as u128;
    let period = step128 * 2;
    let tick128 = u128::from(tick);
    let pair_start = (tick128 / period) * period;
    // Candidates in ascending order; on a distance tie the later line wins
    // (matching `snap_tick`'s round-half-up behaviour).
    let mut candidates = [
        pair_start.saturating_sub(period) + step128 + delay,
        pair_start,
        pair_start + step128 + delay,
        pair_start + period,
    ];
    if pair_start == 0 {
        candidates[0] = pair_start;
    }
    let mut best = candidates[0];
    let mut best_dist = tick128.abs_diff(best);
    for &candidate in &candidates[1..] {
        let dist = tick128.abs_diff(candidate);
        if dist <= best_dist {
            best = candidate;
            best_dist = dist;
        }
    }
    best.min(u128::from(u64::MAX)) as u64
}

/// Floors `tick` down to the previous multiple of `step` (returns `tick` unchanged if `step <= 1`).
#[must_use]
pub const fn snap_tick_floor(tick: u64, step: u64) -> u64 {
    if step <= 1 {
        return tick;
    }
    (tick / step) * step
}

/// Clamps BPM to `[MIN_BPM, MAX_BPM]`, falling back to `DEFAULT_BPM` for non-finite values.
#[must_use]
pub fn clamp_bpm(bpm: f64) -> f64 {
    if !bpm.is_finite() {
        return DEFAULT_BPM;
    }
    bpm.clamp(MIN_BPM, MAX_BPM)
}

/// Exact floating-point samples per quarter-note beat.
#[must_use]
pub fn samples_per_beat(bpm: f64, sample_rate: u32) -> f64 {
    if sample_rate == 0 {
        return 0.0;
    }
    let bpm = clamp_bpm(bpm);
    (f64::from(sample_rate) * 60.0) / bpm
}

/// Exact floating-point samples per PPQ tick.
#[must_use]
pub fn samples_per_tick(bpm: f64, sample_rate: u32) -> f64 {
    samples_per_beat(bpm, sample_rate) / f64::from(PPQ)
}

/// Converts a musical tick position to the nearest integer sample offset.
#[must_use]
pub fn tick_to_sample(tick: u64, bpm: f64, sample_rate: u32) -> u64 {
    if sample_rate == 0 {
        return 0;
    }
    let bpm = clamp_bpm(bpm);
    let samples = (tick as f64) * f64::from(sample_rate) * 60.0 / (bpm * f64::from(PPQ));
    if samples <= 0.0 || !samples.is_finite() {
        0
    } else {
        samples.round() as u64
    }
}

/// Converts an integer sample position to the nearest PPQ tick.
#[must_use]
pub fn sample_to_tick(sample: u64, bpm: f64, sample_rate: u32) -> u64 {
    if sample_rate == 0 {
        return 0;
    }
    let bpm = clamp_bpm(bpm);
    let ticks = (sample as f64) * bpm * f64::from(PPQ) / (f64::from(sample_rate) * 60.0);
    if ticks <= 0.0 || !ticks.is_finite() {
        0
    } else {
        ticks.round() as u64
    }
}

/// Converts an integer sample position to the floored PPQ tick (never rounds forward early).
#[must_use]
pub fn sample_to_tick_floor(sample: u64, bpm: f64, sample_rate: u32) -> u64 {
    if sample_rate == 0 {
        return 0;
    }
    let bpm = clamp_bpm(bpm);
    let ticks = (sample as f64) * bpm * f64::from(PPQ) / (f64::from(sample_rate) * 60.0);
    if ticks <= 0.0 || !ticks.is_finite() {
        0
    } else {
        ticks.floor() as u64
    }
}

/// Converts an integer sample position to fractional quarter-note beats.
#[must_use]
pub fn sample_to_beat_f64(sample: u64, bpm: f64, sample_rate: u32) -> f64 {
    let spb = samples_per_beat(bpm, sample_rate);
    if spb <= 0.0 {
        0.0
    } else {
        (sample as f64) / spb
    }
}

/// Converts a PPQ tick to 1-based bar/beat and 0-based sub-beat tick.
#[must_use]
pub fn tick_to_musical_position(tick: u64, sig: TimeSignature) -> MusicalPosition {
    let ticks_per_beat = sig.ticks_per_beat().max(1);
    let ticks_per_bar = sig.ticks_per_bar().max(1);

    let bar_index = tick / ticks_per_bar;
    let tick_in_bar = tick % ticks_per_bar;
    let beat_index = tick_in_bar / ticks_per_beat;
    let sub_tick = tick_in_bar % ticks_per_beat;

    MusicalPosition {
        bar: (bar_index as u32).saturating_add(1),
        beat: (beat_index as u32).saturating_add(1),
        tick: sub_tick as u32,
    }
}

/// Converts a sample position directly to a 1-based [`MusicalPosition`].
#[must_use]
pub fn sample_to_musical_position(
    sample: u64,
    bpm: f64,
    sample_rate: u32,
    sig: TimeSignature,
) -> MusicalPosition {
    let tick = sample_to_tick_floor(sample, bpm, sample_rate);
    tick_to_musical_position(tick, sig)
}

/// Wraps `tick` into `[loop_start_tick, loop_end_tick)` when the range is valid.
#[must_use]
pub fn wrap_tick_in_loop(tick: u64, loop_start_tick: u64, loop_end_tick: u64) -> u64 {
    if loop_end_tick <= loop_start_tick || tick < loop_start_tick {
        return tick;
    }
    let len = loop_end_tick - loop_start_tick;
    loop_start_tick + ((tick - loop_start_tick) % len)
}

/// Wraps `sample` into `[loop_start_sample, loop_end_sample)` when the range is valid.
#[must_use]
pub fn wrap_sample_in_loop(sample: u64, loop_start_sample: u64, loop_end_sample: u64) -> u64 {
    if loop_end_sample <= loop_start_sample || sample < loop_start_sample {
        return sample;
    }
    let len = loop_end_sample - loop_start_sample;
    loop_start_sample + ((sample - loop_start_sample) % len)
}

/// One contiguous sample segment produced when splitting an audio buffer across a loop boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentStep {
    /// Song sample index at the beginning of this segment.
    pub seg_start_sample: u64,
    /// Number of contiguous frames to render before either buffer end or loop wrap.
    pub frames: u64,
    /// Transport sample cursor after this segment finishes (already wrapped if `hit_loop_end`).
    pub next_cursor_sample: u64,
    /// True when this segment ends exactly at `loop_end_sample` and wraps to `loop_start_sample`.
    pub hit_loop_end: bool,
}

/// Computes the next contiguous segment of `remaining_frames` starting from `cursor_sample`.
///
/// Repeatedly calling this with `cursor_sample = step.next_cursor_sample` and
/// `remaining_frames -= step.frames` splits any audio callback buffer across zero, one, or
/// multiple loop boundaries without allocating memory.
#[must_use]
pub fn next_loop_segment(
    cursor_sample: u64,
    remaining_frames: u64,
    loop_start_sample: u64,
    loop_end_sample: u64,
    loop_enabled: bool,
) -> SegmentStep {
    if remaining_frames == 0 {
        return SegmentStep {
            seg_start_sample: cursor_sample,
            frames: 0,
            next_cursor_sample: cursor_sample,
            hit_loop_end: false,
        };
    }

    if !loop_enabled || loop_end_sample <= loop_start_sample {
        return SegmentStep {
            seg_start_sample: cursor_sample,
            frames: remaining_frames,
            next_cursor_sample: cursor_sample.saturating_add(remaining_frames),
            hit_loop_end: false,
        };
    }

    let effective_cursor = if cursor_sample >= loop_end_sample {
        wrap_sample_in_loop(cursor_sample, loop_start_sample, loop_end_sample)
    } else {
        cursor_sample
    };

    let until_loop_end = loop_end_sample - effective_cursor;
    if remaining_frames < until_loop_end {
        SegmentStep {
            seg_start_sample: effective_cursor,
            frames: remaining_frames,
            next_cursor_sample: effective_cursor + remaining_frames,
            hit_loop_end: false,
        }
    } else {
        SegmentStep {
            seg_start_sample: effective_cursor,
            frames: until_loop_end,
            next_cursor_sample: loop_start_sample,
            hit_loop_end: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_sample_round_trip_at_standard_rates() {
        // 120 BPM at 48 kHz = 24,000 samples/beat = 25 samples/tick (exact).
        assert_eq!(samples_per_beat(120.0, 48_000), 24_000.0);
        assert_eq!(samples_per_tick(120.0, 48_000), 25.0);
        assert_eq!(tick_to_sample(0, 120.0, 48_000), 0);
        assert_eq!(tick_to_sample(u64::from(PPQ), 120.0, 48_000), 24_000);
        assert_eq!(
            tick_to_sample(4 * 4 * u64::from(PPQ), 120.0, 48_000),
            384_000
        );
        assert_eq!(sample_to_tick(384_000, 120.0, 48_000), 15_360);

        // Non-integer samples/tick round-trip (123 BPM at 44.1 kHz).
        for tick in [0_u64, 120, 480, 960, 3_840, 15_360] {
            let sample = tick_to_sample(tick, 123.0, 44_100);
            assert_eq!(sample_to_tick(sample, 123.0, 44_100), tick);
        }
    }

    #[test]
    fn guards_zero_sample_rate_and_extreme_bpm() {
        assert_eq!(tick_to_sample(960, 120.0, 0), 0);
        assert_eq!(sample_to_tick(48_000, 120.0, 0), 0);
        assert_eq!(sample_to_beat_f64(48_000, 120.0, 0), 0.0);
        assert_eq!(clamp_bpm(f64::NAN), DEFAULT_BPM);
        assert_eq!(clamp_bpm(f64::INFINITY), DEFAULT_BPM);
        assert_eq!(clamp_bpm(5.0), MIN_BPM);
        assert_eq!(clamp_bpm(999.0), MAX_BPM);
    }

    #[test]
    fn musical_position_formatting_and_boundaries() {
        let sig = TimeSignature::FOUR_FOUR;
        assert_eq!(sig.ticks_per_beat(), 960);
        assert_eq!(sig.ticks_per_bar(), 3_840);

        assert_eq!(
            tick_to_musical_position(0, sig),
            MusicalPosition {
                bar: 1,
                beat: 1,
                tick: 0
            }
        );
        assert_eq!(
            tick_to_musical_position(960, sig),
            MusicalPosition {
                bar: 1,
                beat: 2,
                tick: 0
            }
        );
        assert_eq!(
            tick_to_musical_position(3_840, sig),
            MusicalPosition {
                bar: 2,
                beat: 1,
                tick: 0
            }
        );
        assert_eq!(
            tick_to_musical_position(15_359, sig),
            MusicalPosition {
                bar: 4,
                beat: 4,
                tick: 959
            }
        );
        assert_eq!(
            tick_to_musical_position(15_359, sig).to_string(),
            "04:4:959"
        );
    }

    #[test]
    fn loop_wrapping_edge_cases() {
        assert_eq!(wrap_sample_in_loop(0, 0, 384_000), 0);
        assert_eq!(wrap_sample_in_loop(383_999, 0, 384_000), 383_999);
        assert_eq!(wrap_sample_in_loop(384_000, 0, 384_000), 0);
        assert_eq!(wrap_sample_in_loop(384_512, 0, 384_000), 512);
        assert_eq!(wrap_sample_in_loop(100_000, 10_000, 50_000), 20_000);

        // Pre-loop and degenerate loop range guards.
        assert_eq!(wrap_sample_in_loop(500, 1_000, 2_000), 500);
        assert_eq!(wrap_sample_in_loop(500, 1_000, 1_000), 500);
        assert_eq!(wrap_tick_in_loop(15_360, 0, 15_360), 0);
    }

    #[test]
    fn next_loop_segment_splits_buffer_at_exact_boundary() {
        // Buffer of 512 frames starting 200 frames before loop end (384_000).
        let step1 = next_loop_segment(383_800, 512, 0, 384_000, true);
        assert_eq!(
            step1,
            SegmentStep {
                seg_start_sample: 383_800,
                frames: 200,
                next_cursor_sample: 0,
                hit_loop_end: true,
            }
        );

        let step2 = next_loop_segment(
            step1.next_cursor_sample,
            512 - step1.frames,
            0,
            384_000,
            true,
        );
        assert_eq!(
            step2,
            SegmentStep {
                seg_start_sample: 0,
                frames: 312,
                next_cursor_sample: 312,
                hit_loop_end: false,
            }
        );
    }

    #[test]
    fn next_loop_segment_handles_exact_end_and_multiple_wraps() {
        // Buffer lands directly on loop end.
        let exact = next_loop_segment(383_488, 512, 0, 384_000, true);
        assert_eq!(exact.frames, 512);
        assert!(exact.hit_loop_end);
        assert_eq!(exact.next_cursor_sample, 0);

        // Buffer larger than loop length [100, 200) wraps cleanly multiple times.
        let mut cursor = 150;
        let mut remaining = 260;
        let mut segments = Vec::new();
        while remaining > 0 {
            let step = next_loop_segment(cursor, remaining, 100, 200, true);
            segments.push(step);
            remaining -= step.frames;
            cursor = step.next_cursor_sample;
        }
        assert_eq!(segments.len(), 4);
        assert_eq!(segments[0].frames, 50); // [150, 200)
        assert!(segments[0].hit_loop_end);
        assert_eq!(segments[1].frames, 100); // [100, 200)
        assert!(segments[1].hit_loop_end);
        assert_eq!(segments[2].frames, 100); // [100, 200)
        assert!(segments[2].hit_loop_end);
        assert_eq!(segments[3].frames, 10); // [100, 110)
        assert!(!segments[3].hit_loop_end);
        assert_eq!(cursor, 110);
    }

    #[test]
    fn next_loop_segment_handles_cursor_past_loop_end_and_disabled_loop() {
        let wrapped = next_loop_segment(400_000, 256, 0, 384_000, true);
        assert_eq!(wrapped.seg_start_sample, 16_000);
        assert_eq!(wrapped.frames, 256);
        assert_eq!(wrapped.next_cursor_sample, 16_256);
        assert!(!wrapped.hit_loop_end);

        let linear = next_loop_segment(383_800, 512, 0, 384_000, false);
        assert_eq!(linear.seg_start_sample, 383_800);
        assert_eq!(linear.frames, 512);
        assert_eq!(linear.next_cursor_sample, 384_312);
        assert!(!linear.hit_loop_end);
    }

    #[test]
    fn grid_division_ticks_and_snap_helpers() {
        let sig = TimeSignature::FOUR_FOUR;
        assert_eq!(GridDivision::Bar.ticks(sig), 3_840);
        assert_eq!(GridDivision::Beat.ticks(sig), 960);
        assert_eq!(GridDivision::Eighth.ticks(sig), 480);
        assert_eq!(GridDivision::EighthTriplet.ticks(sig), 320);
        assert_eq!(GridDivision::Sixteenth.ticks(sig), 240);
        assert_eq!(GridDivision::SixteenthTriplet.ticks(sig), 160);
        assert_eq!(GridDivision::ThirtySecond.ticks(sig), 120);
        assert_eq!(GridDivision::Off.ticks(sig), 1);

        // Nearest snap edge cases.
        assert_eq!(snap_tick(0, 240), 0);
        assert_eq!(snap_tick(119, 240), 0);
        assert_eq!(snap_tick(120, 240), 240);
        assert_eq!(snap_tick(239, 240), 240);
        assert_eq!(snap_tick(500, 0), 500);
        assert_eq!(snap_tick(500, 1), 500);

        // Floor snap edge cases.
        assert_eq!(snap_tick_floor(0, 240), 0);
        assert_eq!(snap_tick_floor(239, 240), 0);
        assert_eq!(snap_tick_floor(240, 240), 240);
        assert_eq!(snap_tick_floor(479, 240), 240);
        assert_eq!(snap_tick_floor(479, 0), 479);
    }

    #[test]
    fn triplet_grids_divide_the_beat_by_three_without_swing() {
        let sig = TimeSignature::FOUR_FOUR;
        assert_eq!(GridDivision::EighthTriplet.ticks(sig), 320);
        assert_eq!(GridDivision::SixteenthTriplet.ticks(sig), 160);
        assert_eq!(GridDivision::EighthTriplet.label(), "1/8T");
        assert_eq!(GridDivision::SixteenthTriplet.label(), "1/16T");
        assert!(GridDivision::EighthTriplet.is_triplet());
        assert!(GridDivision::SixteenthTriplet.is_triplet());
        assert!(!GridDivision::Eighth.is_triplet());
        assert!(!GridDivision::Off.is_triplet());
        // Three triplet steps fit exactly in one beat.
        assert_eq!(
            3 * GridDivision::EighthTriplet.ticks(sig),
            sig.ticks_per_beat()
        );
        assert_eq!(
            6 * GridDivision::SixteenthTriplet.ticks(sig),
            sig.ticks_per_beat()
        );
    }

    #[test]
    fn swing_snap_matches_straight_snap_at_zero_and_triplets_at_full() {
        for tick in (0_u64..2_000).step_by(37) {
            assert_eq!(snap_tick_with_swing(tick, 240, 0.0), snap_tick(tick, 240));
            assert_eq!(snap_tick_with_swing(tick, 240, -1.0), snap_tick(tick, 240));
            assert_eq!(snap_tick_with_swing(tick, 1, 1.0), tick);
        }
        // Step 240 (1/16), swing 1.0: odd slots land on the triplet position.
        assert_eq!(snap_tick_with_swing(0, 240, 1.0), 0);
        assert_eq!(snap_tick_with_swing(240, 240, 1.0), 320);
        assert_eq!(snap_tick_with_swing(480, 240, 1.0), 480);
        assert_eq!(snap_tick_with_swing(720, 240, 1.0), 800);
        assert_eq!(snap_tick_with_swing(960, 240, 1.0), 960);
        // Half swing delays odd slots by half of step/3 = 40 ticks.
        assert_eq!(snap_tick_with_swing(240, 240, 0.5), 280);
        // Swing above 1.0 clamps to full swing.
        assert_eq!(snap_tick_with_swing(240, 240, 9.0), 320);
    }

    #[test]
    fn swing_snap_is_monotonic_and_overflow_safe() {
        let mut previous = 0;
        for tick in 0_u64..5_000 {
            let snapped = snap_tick_with_swing(tick, 240, 0.75);
            assert!(snapped >= previous, "not monotonic at {tick}");
            previous = snapped;
        }
        // Near the top of the tick range (and with a huge step) nothing wraps.
        let _ = snap_tick_with_swing(u64::MAX, 240, 1.0);
        let _ = snap_tick_with_swing(u64::MAX - 10, 240, 0.5);
        let _ = snap_tick_with_swing(u64::MAX, u64::MAX, 1.0);
        let _ = snap_tick_with_swing(123, u64::MAX, 0.5);
    }
}
