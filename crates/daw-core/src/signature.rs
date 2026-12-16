//! Meter changes use absolute PPQ ticks. Each change starts a new bar,
//! shortening the previous bar when imported off its natural boundary.
use crate::{GridDivision, MusicalPosition, TimeSignature};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignaturePoint {
    pub tick: u64,
    pub signature: TimeSignature,
}

pub fn normalize_signature_points(points: &mut Vec<SignaturePoint>) {
    points.retain(|p| p.tick != 0);
    for p in points.iter_mut() {
        p.signature = clean(p.signature);
    }
    points.sort_by_key(|p| p.tick);
    points.dedup_by(|later, earlier| {
        if later.tick != earlier.tick {
            return false;
        }
        *earlier = *later;
        true
    });
}

fn clean(mut sig: TimeSignature) -> TimeSignature {
    sig.numerator = sig.numerator.max(1);
    if !matches!(sig.denominator, 1 | 2 | 4 | 8 | 16 | 32) {
        sig.denominator = 4;
    }
    sig
}

#[derive(Clone, Debug, PartialEq)]
struct Segment {
    point: SignaturePoint,
    bar: u64,
    beat: u64,
}

/// Precomputed on the control thread. All indices are zero-based except position().
#[derive(Clone, Debug, PartialEq)]
pub struct SignatureMap(Vec<Segment>);

impl SignatureMap {
    pub fn new(base: TimeSignature, points: &[SignaturePoint]) -> Self {
        let mut points = points.to_vec();
        normalize_signature_points(&mut points);
        let mut segments = vec![Segment {
            point: SignaturePoint {
                tick: 0,
                signature: clean(base),
            },
            bar: 0,
            beat: 0,
        }];
        for point in points {
            let prev = segments.last().expect("segments start with one entry");
            let span = point.tick - prev.point.tick;
            segments.push(Segment {
                point,
                bar: prev.bar + span.div_ceil(prev.point.signature.ticks_per_bar()),
                beat: prev.beat + span.div_ceil(prev.point.signature.ticks_per_beat()),
            });
        }
        Self(segments)
    }

    fn segment(&self, tick: u64) -> &Segment {
        &self.0[self.0.partition_point(|s| s.point.tick <= tick) - 1]
    }

    pub fn at(&self, tick: u64) -> TimeSignature {
        self.segment(tick).point.signature
    }

    pub fn bar_index(&self, tick: u64) -> u64 {
        let s = self.segment(tick);
        s.bar + (tick - s.point.tick) / s.point.signature.ticks_per_bar()
    }

    pub fn beat_index(&self, tick: u64) -> u64 {
        let s = self.segment(tick);
        s.beat + (tick - s.point.tick) / s.point.signature.ticks_per_beat()
    }

    pub fn bar_tick(&self, bar: u64) -> u64 {
        let s = &self.0[self.0.partition_point(|s| s.bar <= bar) - 1];
        s.point
            .tick
            .saturating_add((bar - s.bar).saturating_mul(s.point.signature.ticks_per_bar()))
    }

    pub fn beat_tick(&self, beat: u64) -> u64 {
        let s = &self.0[self.0.partition_point(|s| s.beat <= beat) - 1];
        s.point
            .tick
            .saturating_add((beat - s.beat).saturating_mul(s.point.signature.ticks_per_beat()))
    }

    pub fn position(&self, tick: u64) -> MusicalPosition {
        let s = self.segment(tick);
        let mut pos = crate::tick_to_musical_position(tick - s.point.tick, s.point.signature);
        pos.bar = self.bar_index(tick).saturating_add(1).min(u32::MAX as u64) as u32;
        pos
    }

    /// Fractional bar coordinate for selection lengths and pre-roll.
    pub fn bars_at(&self, tick: u64) -> f64 {
        let index = self.bar_index(tick);
        let start = self.bar_tick(index);
        let length = self.bar_tick(index + 1).saturating_sub(start).max(1);
        index as f64 + (tick - start) as f64 / length as f64
    }

    /// Move a whole number of bars while preserving the tick offset where possible.
    pub fn shift_bars(&self, tick: u64, delta: i64) -> u64 {
        let index = self.bar_index(tick);
        if delta < 0 && delta.unsigned_abs() > index {
            return 0;
        }
        let target = index.saturating_add_signed(delta);
        self.bar_tick(target)
            .saturating_add(tick - self.bar_tick(index))
            .min(self.bar_tick(target.saturating_add(1)).saturating_sub(1))
    }

    pub fn floor(&self, tick: u64, division: GridDivision) -> u64 {
        let start = self.bar_tick(self.bar_index(tick));
        start + crate::snap_tick_floor(tick - start, division.ticks(self.at(tick)))
    }

    pub fn next(&self, tick: u64, division: GridDivision) -> u64 {
        self.floor(tick, division)
            .saturating_add(division.ticks(self.at(tick)))
            .min(self.bar_tick(self.bar_index(tick).saturating_add(1)))
    }

    /// Quantize clip-relative transients in half beats. The grid starts at
    /// the clip onset and restarts at each subsequent meter change.
    pub fn snap_half_beat_offset(&self, start: u64, offset: u64) -> u64 {
        let tick = start.saturating_add(offset);
        let end = self.0.partition_point(|s| s.point.tick <= tick);
        let point = self.0[end - 1].point;
        let origin = start.max(point.tick);
        let step = point.signature.ticks_per_beat() / 2;
        let low = origin + crate::snap_tick_floor(tick - origin, step);
        let mut high = low.saturating_add(step);
        if let Some(next) = self.0.get(end) {
            high = high.min(next.point.tick);
        }
        let snapped = if tick - low < high - tick { low } else { high };
        snapped - start
    }

    pub fn snap(&self, tick: u64, division: GridDivision) -> u64 {
        let low = self.floor(tick, division);
        let high = self.next(tick, division);
        if tick - low < high - tick { low } else { high }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transient_grid_restarts_at_meter_changes_inside_a_clip() {
        let map = SignatureMap::new(
            TimeSignature::default(),
            &[SignaturePoint {
                tick: 4100,
                signature: TimeSignature {
                    numerator: 7,
                    denominator: 8,
                },
            }],
        );
        assert_eq!(map.snap_half_beat_offset(100, 250), 480);
        assert_eq!(map.snap_half_beat_offset(100, 3990), 4000);
        assert_eq!(map.snap_half_beat_offset(100, 4130), 4240);
        assert_eq!(map.snap_half_beat_offset(4200, 130), 240);
    }

    #[test]
    fn signature_map_section_edits_preserve_meter() {
        let mut project = crate::Project::demo_4bar();
        let triple = TimeSignature {
            numerator: 3,
            denominator: 4,
        };
        project.signature_points = vec![SignaturePoint {
            tick: 3840,
            signature: triple,
        }];
        project.duplicate_time(0, 6720);
        let map = project.signature_map();
        assert_eq!(map.at(6720), TimeSignature::default());
        assert_eq!(map.at(10560), triple);
        project.delete_time(0, 6720);
        assert_eq!(
            project.signature_points,
            vec![SignaturePoint {
                tick: 3840,
                signature: triple
            }]
        );
        project.insert_time(3840, 960);
        assert_eq!(project.signature_points[0].tick, 4800);
    }

    #[test]
    fn signature_map_handles_partial_bars_and_duplicate_changes() {
        let change = TimeSignature {
            numerator: 7,
            denominator: 8,
        };
        let point = SignaturePoint {
            tick: 4100,
            signature: change,
        };
        let map = SignatureMap::new(
            TimeSignature::default(),
            &[
                SignaturePoint {
                    signature: TimeSignature::default(),
                    ..point
                },
                point,
            ],
        );
        assert_eq!(map.bar_tick(2), 4100);
        assert_eq!(map.bar_tick(3), 7460);
        assert_eq!(
            map.position(4581),
            MusicalPosition {
                bar: 3,
                beat: 2,
                tick: 1
            }
        );
        assert_eq!(map.snap(4099, GridDivision::Beat), 4100);
        assert_eq!(map.floor(4600, GridDivision::Beat), 4580);
        assert_eq!(map.next(3840, GridDivision::Bar), 4100);
        for i in 0..100 {
            assert_eq!(map.bar_index(map.bar_tick(i)), i);
            assert_eq!(map.beat_index(map.beat_tick(i)), i);
        }
    }
}
