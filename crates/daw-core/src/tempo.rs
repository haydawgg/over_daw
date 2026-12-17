//! Step tempo changes and conversions between song ticks and elapsed time.
//! Tick and sample conversions that take a sample rate return zero at a rate of zero.

use serde::{Deserialize, Serialize};

use crate::time::{self, PPQ, clamp_bpm};

/// A tempo that takes effect at `tick` and lasts until the next tempo change.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TempoPoint {
    pub tick: u64,
    pub bpm: f64,
}

/// Sorts points by tick, drops tick zero, and clamps BPM with [`clamp_bpm`].
/// The last point in the input wins when ticks are duplicated.
pub fn normalize_tempo_points(points: &mut Vec<TempoPoint>) {
    points.retain(|point| point.tick != 0);
    points.sort_by_key(|point| point.tick);
    points.dedup_by(|later, earlier| {
        if later.tick != earlier.tick {
            return false;
        }
        *earlier = *later;
        true
    });
    for point in points {
        point.bpm = clamp_bpm(point.bpm);
    }
}

/// An immutable tempo map with precomputed segment times and allocation-free lookups.
#[derive(Debug, Clone, PartialEq)]
pub struct TempoMap {
    base_bpm: f64,
    changes: Vec<Segment>,
}

#[derive(Debug, Clone, PartialEq)]
struct Segment {
    tick: u64,
    bpm: f64,
    // Measuring from the first change lets sample conversion use the legacy
    // arithmetic through that change, including at half-sample ties.
    elapsed_seconds: f64,
}

impl Segment {
    fn elapsed_seconds_at(&self, tick: u64) -> f64 {
        self.elapsed_seconds + tick_duration(tick - self.tick, self.bpm, 1.0)
    }

    fn unrounded_start_sample(&self, sample_rate: f64, first_sample: f64) -> f64 {
        first_sample + self.elapsed_seconds * sample_rate
    }
}

struct TickPosition {
    anchor_tick: u64,
    offset_ticks: f64,
    next_tick: Option<u64>,
}

impl TempoMap {
    /// Builds a map with `bpm` at tick zero and normalized tempo points after it.
    /// Points that repeat the active tempo create no change in the map.
    #[must_use]
    pub fn new(bpm: f64, points: &[TempoPoint]) -> Self {
        let mut map = Self::constant(bpm);
        let mut points = points.to_vec();
        normalize_tempo_points(&mut points);

        let mut active_bpm = map.base_bpm;
        for point in points {
            if point.bpm == active_bpm {
                continue;
            }
            let elapsed_seconds = map
                .changes
                .last()
                .map_or(0.0, |previous| previous.elapsed_seconds_at(point.tick));
            map.changes.push(Segment {
                tick: point.tick,
                bpm: point.bpm,
                elapsed_seconds,
            });
            active_bpm = point.bpm;
        }
        map
    }

    /// Builds a constant tempo map without allocating.
    #[must_use]
    pub fn constant(bpm: f64) -> Self {
        Self {
            base_bpm: clamp_bpm(bpm),
            changes: Vec::new(),
        }
    }

    /// Returns the clamped tempo at tick zero.
    #[must_use]
    pub fn base_bpm(&self) -> f64 {
        self.base_bpm
    }

    /// Returns whether the base tempo applies throughout the map.
    #[must_use]
    pub fn is_constant(&self) -> bool {
        self.changes.is_empty()
    }

    /// Returns the tempo active at `tick`.
    #[must_use]
    pub fn bpm_at_tick(&self, tick: u64) -> f64 {
        self.change_at_tick(tick)
            .map_or(self.base_bpm, |change| change.bpm)
    }

    /// Returns the tempo active at `sample`, using rounded change boundaries.
    /// When changes share a sample, the last one takes effect there.
    /// A zero sample rate returns the base tempo.
    #[must_use]
    pub fn bpm_at_sample(&self, sample: u64, sample_rate: u32) -> f64 {
        if self.is_constant() || sample_rate == 0 {
            return self.base_bpm;
        }
        let rate = f64::from(sample_rate);
        let first_sample = self.first_change_time(rate);
        let index = self.change_index_at_sample(sample, rate, first_sample);
        index
            .checked_sub(1)
            .map_or(self.base_bpm, |i| self.changes[i].bpm)
    }

    /// Returns elapsed song time in seconds at `tick`.
    #[must_use]
    pub fn tick_to_seconds(&self, tick: u64) -> f64 {
        match self.change_at_tick(tick) {
            Some(change) => self.first_change_time(1.0) + change.elapsed_seconds_at(tick),
            None => tick_duration(tick, self.base_bpm, 1.0),
        }
    }

    /// Converts a fractional tick position to elapsed seconds.
    pub fn tick_to_seconds_f64(&self, tick: f64) -> f64 {
        let tick = tick.clamp(0.0, u64::MAX as f64);
        if !tick.is_finite() {
            return 0.0;
        }
        let whole = tick as u64;
        self.tick_to_seconds(whole)
            + (tick - whole as f64) * 60.0 / (self.bpm_at_tick(whole) * f64::from(PPQ))
    }

    /// Converts elapsed song time to the nearest tick.
    pub fn seconds_to_tick(&self, seconds: f64) -> u64 {
        if !seconds.is_finite() || seconds <= 0.0 {
            return 0;
        }
        let first = self.first_change_time(1.0);
        let index = self
            .changes
            .partition_point(|change| first + change.elapsed_seconds <= seconds);
        let (tick, bpm, start) = index.checked_sub(1).map_or((0, self.base_bpm, 0.0), |i| {
            let change = &self.changes[i];
            (change.tick, change.bpm, first + change.elapsed_seconds)
        });
        tick.saturating_add(((seconds - start) * bpm * f64::from(PPQ) / 60.0).round() as u64)
    }

    /// Converts a song tick to the nearest sample offset.
    #[must_use]
    pub fn tick_to_sample(&self, tick: u64, sample_rate: u32) -> u64 {
        let Some(change) = self.change_at_tick(tick) else {
            return time::tick_to_sample(tick, self.base_bpm, sample_rate);
        };
        let rate = f64::from(sample_rate);
        (self.first_change_time(rate) + change.elapsed_seconds_at(tick) * rate).round() as u64
    }

    /// Converts a sample offset to the nearest song tick.
    /// A sample on a rounded tempo boundary returns the tick of the last change there.
    #[must_use]
    pub fn sample_to_tick(&self, sample: u64, sample_rate: u32) -> u64 {
        if self.is_constant() {
            return time::sample_to_tick(sample, self.base_bpm, sample_rate);
        }
        let position = self.tick_position_at_sample(sample, sample_rate);
        position
            .anchor_tick
            .saturating_add(position.offset_ticks.round() as u64)
            .min(position.next_tick.unwrap_or(u64::MAX))
    }

    /// Converts a sample offset to the floored song tick.
    /// A sample on a rounded tempo boundary returns the tick of the last change there.
    #[must_use]
    pub fn sample_to_tick_floor(&self, sample: u64, sample_rate: u32) -> u64 {
        if self.is_constant() {
            return time::sample_to_tick_floor(sample, self.base_bpm, sample_rate);
        }
        let position = self.tick_position_at_sample(sample, sample_rate);
        position
            .anchor_tick
            .saturating_add(position.offset_ticks.floor() as u64)
            .min(position.next_tick.map_or(u64::MAX, |tick| tick - 1))
    }

    /// Converts a sample offset to a fractional song tick, anchored at rounded tempo boundaries.
    #[must_use]
    pub fn sample_to_tick_f64(&self, sample: u64, sample_rate: u32) -> f64 {
        let position = self.tick_position_at_sample(sample, sample_rate);
        let tick = position.anchor_tick as f64 + position.offset_ticks;
        position
            .next_tick
            .map_or(tick, |next| tick.min(next as f64))
    }

    /// Exact tempo-change ticks strictly inside the window, in timeline order.
    /// Unlike rounded sample boundaries, these retain the musical position.
    pub fn change_ticks_between(&self, start: u64, end: u64) -> impl Iterator<Item = u64> + '_ {
        let first = self.changes.partition_point(|change| change.tick <= start);
        self.changes[first..]
            .iter()
            .map(|change| change.tick)
            .take_while(move |&tick| tick < end)
    }

    /// Returns the next rounded tempo change sample strictly after `after_sample`.
    /// A zero sample rate has no change samples.
    #[must_use]
    pub fn next_change_sample(&self, after_sample: u64, sample_rate: u32) -> Option<u64> {
        if self.is_constant() || sample_rate == 0 {
            return None;
        }
        let rate = f64::from(sample_rate);
        let first_sample = self.first_change_time(rate);
        let index = self.change_index_at_sample(after_sample, rate, first_sample);
        self.changes
            .get(index)
            .map(|change| change.unrounded_start_sample(rate, first_sample).round() as u64)
    }

    fn change_at_tick(&self, tick: u64) -> Option<&Segment> {
        let index = self.changes.partition_point(|change| change.tick <= tick);
        index.checked_sub(1).map(|i| &self.changes[i])
    }

    fn first_change_time(&self, units_per_second: f64) -> f64 {
        self.changes.first().map_or(0.0, |change| {
            tick_duration(change.tick, self.base_bpm, units_per_second)
        })
    }

    // The partition ends at the first change strictly after the sample.
    fn change_index_at_sample(&self, sample: u64, sample_rate: f64, first_sample: f64) -> usize {
        self.changes.partition_point(|change| {
            let boundary = change.unrounded_start_sample(sample_rate, first_sample);
            boundary.round() as u64 <= sample
        })
    }

    fn tick_position_at_sample(&self, sample: u64, sample_rate: u32) -> TickPosition {
        if sample_rate == 0 {
            return TickPosition {
                anchor_tick: 0,
                offset_ticks: 0.0,
                next_tick: None,
            };
        }
        let rate = f64::from(sample_rate);
        let first_sample = self.first_change_time(rate);
        let index = self.change_index_at_sample(sample, rate, first_sample);
        let next_tick = self.changes.get(index).map(|change| change.tick);

        let Some(active) = index.checked_sub(1).map(|i| &self.changes[i]) else {
            return TickPosition {
                anchor_tick: 0,
                offset_ticks: samples_to_ticks(sample as f64, self.base_bpm, rate),
                next_tick,
            };
        };

        let exact_sample = active.unrounded_start_sample(rate, first_sample);
        let rounded_sample = exact_sample.round();
        let samples_since_change = sample - rounded_sample as u64;
        let offset_ticks = if samples_since_change == 0 {
            0.0
        } else {
            // Subtract the integer boundary first to preserve small offsets at large samples.
            let elapsed_samples = samples_since_change as f64 + (rounded_sample - exact_sample);
            samples_to_ticks(elapsed_samples, active.bpm, rate)
        };
        TickPosition {
            anchor_tick: active.tick,
            offset_ticks,
            next_tick,
        }
    }
}

fn tick_duration(ticks: u64, bpm: f64, units_per_second: f64) -> f64 {
    (ticks as f64) * units_per_second * 60.0 / (bpm * f64::from(PPQ))
}

fn samples_to_ticks(samples: f64, bpm: f64, sample_rate: f64) -> f64 {
    samples * bpm * f64::from(PPQ) / (sample_rate * 60.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::{DEFAULT_BPM, MAX_BPM, MIN_BPM};

    fn point(tick: u64, bpm: f64) -> TempoPoint {
        TempoPoint { tick, bpm }
    }

    #[test]
    fn normalizes_points_and_preserves_the_base_tempo() {
        let mut points = vec![
            point(200, 999.0),
            point(0, 150.0),
            point(90, 88.0),
            point(150, f64::NAN),
            point(90, 5.0),
            point(100, f64::INFINITY),
        ];
        let map = TempoMap::new(140.0, &points);
        normalize_tempo_points(&mut points);
        assert_eq!(
            points,
            [
                point(90, MIN_BPM),
                point(100, DEFAULT_BPM),
                point(150, DEFAULT_BPM),
                point(200, MAX_BPM),
            ]
        );
        let serialized = serde_json::to_string(&points).unwrap();
        assert_eq!(
            serde_json::from_str::<Vec<TempoPoint>>(&serialized).unwrap(),
            points
        );

        assert_eq!(map.base_bpm(), 140.0);
        assert_eq!(map.bpm_at_tick(89), 140.0);
        assert_eq!(map.bpm_at_tick(90), MIN_BPM);
        assert_eq!(map.bpm_at_tick(100), DEFAULT_BPM);
        assert_eq!(map.bpm_at_tick(200), MAX_BPM);

        let rate = 48_000;
        assert_eq!(
            map.next_change_sample(map.tick_to_sample(100, rate), rate),
            Some(map.tick_to_sample(200, rate))
        );
    }

    #[test]
    fn switches_at_rounded_boundaries_and_accumulates_unrounded_time() {
        let map = TempoMap::new(120.0, &[point(69, 200.0), point(70, 96.0)]);
        let rate = 24_000;
        // The first change is at 862.5 samples. The next is 7.5 samples later.
        assert_eq!(map.tick_to_sample(69, rate), 863);
        assert_eq!(map.tick_to_sample(70, rate), 870);
        assert!((map.tick_to_seconds(70) - 870.0 / f64::from(rate)).abs() < 1e-12);
        assert_eq!(map.bpm_at_sample(862, rate), 120.0);
        assert_eq!(map.bpm_at_sample(863, rate), 200.0);
        assert_eq!(map.bpm_at_sample(869, rate), 200.0);
        assert_eq!(map.bpm_at_sample(870, rate), 96.0);
        assert_eq!(map.next_change_sample(862, rate), Some(863));
        assert_eq!(map.next_change_sample(863, rate), Some(870));
        assert_eq!(map.next_change_sample(870, rate), None);
        for (sample, tick) in [(863, 69), (870, 70)] {
            assert_eq!(map.sample_to_tick(sample, rate), tick);
            assert_eq!(map.sample_to_tick_floor(sample, rate), tick);
            assert_eq!(map.sample_to_tick_f64(sample, rate), tick as f64);
        }
        assert_eq!(map.sample_to_tick_floor(862, rate), 68);
        assert_eq!(map.sample_to_tick_floor(869, rate), 69);
        assert!((map.sample_to_tick_f64(864, rate) - 69.2).abs() < 1e-12);
    }

    #[test]
    fn uses_the_last_change_at_a_shared_sample() {
        let map = TempoMap::new(120.0, &[point(1, 60.0), point(2, 240.0), point(30, 120.0)]);
        let rate = 100;
        assert_eq!(map.tick_to_sample(1, rate), 0);
        assert_eq!(map.tick_to_sample(2, rate), 0);
        assert_eq!(map.bpm_at_tick(0), 120.0);
        assert_eq!(map.bpm_at_sample(0, rate), 240.0);
        assert_eq!(map.sample_to_tick(0, rate), 2);
        assert_eq!(map.sample_to_tick_floor(0, rate), 2);
        assert_eq!(map.sample_to_tick_f64(0, rate), 2.0);
        assert_eq!(map.next_change_sample(0, rate), Some(1));
        assert_eq!(map.next_change_sample(1, rate), None);
    }

    #[test]
    fn handles_zero_sample_rate() {
        let map = TempoMap::new(115.0, &[point(1, 85.0)]);
        assert_eq!(map.tick_to_sample(20, 0), 0);
        assert_eq!(map.sample_to_tick(20, 0), 0);
        assert_eq!(map.sample_to_tick_floor(20, 0), 0);
        assert_eq!(map.sample_to_tick_f64(20, 0), 0.0);
        assert_eq!(map.bpm_at_sample(20, 0), 115.0);
        assert_eq!(map.next_change_sample(0, 0), None);
    }

    #[test]
    fn constant_map_matches_legacy_integer_conversions() {
        for bpm in [20.0, 120.0, 123.456, 300.0, f64::NAN, 600.0] {
            let map = TempoMap::new(bpm, &[point(0, 140.0), point(90, bpm)]);
            assert_eq!(map, TempoMap::constant(bpm));
            assert!(map.is_constant());
            for rate in [0, 1, 44_100, 48_000, u32::MAX] {
                assert_eq!(map.next_change_sample(0, rate), None);
                for position in [0, 1, 69, 176, 3_840, u64::MAX] {
                    assert_eq!(
                        map.tick_to_sample(position, rate),
                        time::tick_to_sample(position, bpm, rate)
                    );
                    assert_eq!(
                        map.sample_to_tick(position, rate),
                        time::sample_to_tick(position, bpm, rate)
                    );
                    assert_eq!(
                        map.sample_to_tick_floor(position, rate),
                        time::sample_to_tick_floor(position, bpm, rate)
                    );
                }
            }
        }
    }

    #[test]
    fn conversions_are_monotone_and_nearest_ticks_round_trip() {
        let points = [point(2_137, 42.9), point(4_015, 275.6), point(4_016, 87.2)];
        let map = TempoMap::new(129.7, &points);
        for rate in [8_000, 44_100, 48_000, 192_000] {
            let mut previous_sample = 0;
            for tick in 0..=5_000 {
                let sample = map.tick_to_sample(tick, rate);
                assert!(sample >= previous_sample);
                assert_eq!(map.sample_to_tick(sample, rate), tick);
                previous_sample = sample;
            }
            for point in points {
                let boundary = map.tick_to_sample(point.tick, rate);
                assert_eq!(map.sample_to_tick_floor(boundary, rate), point.tick);
                assert_eq!(map.sample_to_tick_f64(boundary, rate), point.tick as f64);
            }
        }
        for rate in [1, 100, 44_100] {
            let mut previous = (0, 0, 0.0);
            for sample in 0..=map.tick_to_sample(5_000, rate) {
                let nearest = map.sample_to_tick(sample, rate);
                let floor = map.sample_to_tick_floor(sample, rate);
                let fractional = map.sample_to_tick_f64(sample, rate);
                assert!(nearest >= previous.0);
                assert!(floor >= previous.1);
                assert!(fractional >= previous.2);
                previous = (nearest, floor, fractional);
            }
        }
    }

    #[test]
    fn keeps_large_integer_tick_anchors_and_small_sample_offsets() {
        let tick = (1_u64 << 53) + 5;
        let rate = 48_000;
        let map = TempoMap::new(120.0, &[point(tick, 60.0)]);
        let boundary = map.tick_to_sample(tick, rate);
        assert_eq!(map.bpm_at_sample(boundary - 1, rate), 120.0);
        assert_eq!(map.bpm_at_sample(boundary, rate), 60.0);
        assert_eq!(map.sample_to_tick(boundary, rate), tick);
        assert_eq!(map.sample_to_tick_floor(boundary, rate), tick);
        assert_eq!(map.sample_to_tick_floor(boundary + 50, rate), tick + 1);
    }
}
