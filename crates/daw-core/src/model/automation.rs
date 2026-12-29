//! Automation points and lanes, thinning, lane keys and curve evaluation.

use super::*;

/// One automation breakpoint: a parameter value at a song tick. `curve` bends the segment
/// that starts here (0 is a straight line; positive starts slowly, negative starts fast).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AutomationPoint {
    pub tick: u64,
    pub value: f32,
    #[serde(default)]
    pub curve: f32,
}

/// Live automation write mode. Persisted per track (and for the master
/// bus) as an optional override of the global toolbar mode; modes control
/// only writing — a lane's `enabled` flag still controls playback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AutomationMode {
    /// Lanes play back as written; moving a control does not write.
    #[default]
    Read,
    /// Write while a control is held, then glide back.
    Touch,
    /// Write from the first move and hold the value until stop.
    Latch,
    /// Overwrite fader and pan from play start until stop, touched or not;
    /// touched controls hold their last value.
    Write,
    /// While a control is held, offset the lane's existing points by how
    /// far the control moved from where the gesture started, then glide back.
    Trim,
}

/// Breakpoint automation for one track parameter. While `enabled` (Read) and holding at
/// least one point, the parameter follows the lane; otherwise the fader or knob rules.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AutomationLane {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub points: Vec<AutomationPoint>,
}

impl AutomationLane {
    /// The lane drives its parameter.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.enabled && !self.points.is_empty()
    }

    /// The lane's value at `tick`, or `None` without points.
    #[must_use]
    pub fn value_at(&self, tick: u64) -> Option<f32> {
        automation_value(&self.points, tick)
    }

    /// Adds a point (replacing one at the same tick), keeps points sorted, and returns its index.
    pub fn insert_point(&mut self, tick: u64, value: f32) -> usize {
        match self.points.binary_search_by_key(&tick, |p| p.tick) {
            Ok(index) => {
                self.points[index].value = value;
                index
            }
            Err(index) => {
                self.points.insert(
                    index,
                    AutomationPoint {
                        tick,
                        value,
                        curve: 0.0,
                    },
                );
                index
            }
        }
    }

    /// Whether removing, shifting or copying `[start, end)` can change what the
    /// lane plays outside that span: a point lies inside it or a sloped segment
    /// crosses it. A lane holding one value everywhere is reshaped only if
    /// every breakpoint would be removed. For an insertion pass `start == end`.
    #[must_use]
    pub fn reshaped_by_span(&self, start: u64, end: u64) -> bool {
        let Some(first) = self.points.first() else {
            return false;
        };
        if self.points.iter().all(|p| p.value == first.value) {
            // A lone (or repeated equal) value holds across the entire song.
            // Losing its last point disables playback of that lane and falls
            // back to the static fader/knob. Anchor a survivor in that case.
            return self.points.iter().all(|p| (start..end).contains(&p.tick));
        }
        let inside = self.points.iter().any(|p| (start..end).contains(&p.tick));
        let before = first.tick < start;
        let after = self.points.iter().any(|p| p.tick >= end);
        inside || (before && after)
    }

    /// Adds breakpoints at `ticks` holding the values the lane plays there now,
    /// so a later splice at those ticks cannot reshape a ramp that crosses them.
    /// Playback is unchanged: the left part of a split curve keeps its exact
    /// shape and the right part is approximated by linear subdivisions. Ticks that already hold a
    /// point are left alone.
    pub fn anchor_at(&mut self, ticks: &[u64]) {
        if self.points.is_empty() {
            return;
        }
        // Values come from the lane as it was, so one anchor's fitted bend
        // cannot shift the value of the next.
        // A single fitted power curve cannot represent the right side of a
        // split ramp. Subdivide it against the original lane until the
        // interpolation error is below the control precision.
        let mut cuts = ticks.to_vec();
        for &tick in ticks {
            let i = self.points.partition_point(|p| p.tick < tick);
            if i == 0
                || i == self.points.len()
                || self.points[i].tick == tick
                || self.points[i - 1].curve.abs() < 1e-3
            {
                continue;
            }
            // A fixed recursion depth leaves very long, steep ramps with
            // sizable errors near a cut even when most of the tail needs
            // little refinement. Stop at actual tick resolution instead;
            // bound generated points per cut to keep even extreme spans safe.
            const MAX_REFINEMENTS_PER_CUT: usize = 4096;
            let mut refinements = 0;
            let mut queue = std::collections::VecDeque::from([(tick, self.points[i].tick)]);
            while let Some((a, b)) = queue.pop_front() {
                if b - a <= 1 || refinements >= MAX_REFINEMENTS_PER_CUT {
                    continue;
                }
                let mid = a + (b - a) / 2;
                let va = self.value_at(a).expect("non-empty lane");
                let vb = self.value_at(b).expect("non-empty lane");
                let linear = va + (vb - va) * ((mid - a) as f32 / (b - a) as f32);
                if (linear - self.value_at(mid).expect("non-empty lane")).abs()
                    > 1e-5 * (vb - va).abs().max(1.)
                {
                    cuts.push(mid);
                    refinements += 1;
                    queue.push_back((a, mid));
                    queue.push_back((mid, b));
                }
            }
        }
        cuts.sort_unstable();
        cuts.dedup();
        let anchors: Vec<(u64, f32)> = cuts
            .iter()
            .filter_map(|&tick| Some((tick, self.value_at(tick)?)))
            .collect();
        if anchors.is_empty() {
            return;
        }
        let mut merged = Vec::with_capacity(self.points.len() + anchors.len());
        let mut existing = self.points.drain(..).peekable();
        for (tick, value) in anchors {
            while let Some(point) = existing.next_if(|p| p.tick < tick) {
                merged.push(point);
            }
            if existing.peek().is_some_and(|p| p.tick == tick) {
                continue;
            }
            merged.push(AutomationPoint {
                tick,
                value,
                curve: 0.,
            });
        }
        merged.extend(existing);
        self.points = merged;
    }

    /// The bend a breakpoint added at `tick` needs so the rest of the
    /// segment it splits keeps its shape (`0.0` outside any segment).
    #[must_use]
    pub fn split_curve_at(&self, tick: u64) -> f32 {
        let index = self.points.partition_point(|p| p.tick < tick);
        match (index.checked_sub(1), self.points.get(index)) {
            (Some(prev), Some(next)) => {
                let a = self.points[prev];
                let t = (tick - a.tick) as f32 / next.tick.saturating_sub(a.tick).max(1) as f32;
                split_curve_tail(a.curve, t)
            }
            _ => 0.0,
        }
    }

    /// Sorts points, drops duplicates and non-finite values, and clamps values to `range`.
    pub fn sanitize(&mut self, range: std::ops::RangeInclusive<f32>) {
        self.points.retain(|p| p.value.is_finite());
        for point in &mut self.points {
            point.value = point.value.clamp(*range.start(), *range.end());
            point.curve = if point.curve.is_finite() {
                point.curve.clamp(-1.0, 1.0)
            } else {
                0.0
            };
        }
        self.points.sort_by_key(|p| p.tick);
        self.points.dedup_by_key(|p| p.tick);
    }
}

/// Thins a recorded automation gesture with a Ramer–Douglas–Peucker pass:
/// keeps the endpoints and only the interior points whose value deviates
/// from the straight line between kept neighbors by more than
/// `value_epsilon`, never keeping a point closer than `min_tick_gap` to a
/// kept neighbor. Points carrying a curve bend are always kept.
pub fn thin_automation_points(
    points: &mut Vec<AutomationPoint>,
    min_tick_gap: u64,
    value_epsilon: f32,
) {
    if points.len() <= 2 || !value_epsilon.is_finite() || value_epsilon <= 0.0 {
        return;
    }
    points.sort_by_key(|p| p.tick);
    points.dedup_by_key(|p| p.tick);
    let count = points.len();
    if count <= 2 {
        return;
    }
    let mut keep = vec![false; count];
    keep[0] = true;
    keep[count - 1] = true;
    let mut stack: Vec<(usize, usize)> = vec![(0, count - 1)];
    while let Some((start, end)) = stack.pop() {
        if end <= start + 1 {
            continue;
        }
        // A bent segment must split at the bend so curves survive thinning.
        if let Some(bend) = (start + 1..end).find(|&i| points[i].curve != 0.0) {
            keep[bend] = true;
            stack.push((start, bend));
            stack.push((bend, end));
            continue;
        }
        let (t0, v0) = (points[start].tick as f64, f64::from(points[start].value));
        let (t1, v1) = (points[end].tick as f64, f64::from(points[end].value));
        let mut worst: Option<(usize, f32)> = None;
        for index in start + 1..end {
            let point = &points[index];
            if point.tick.saturating_sub(points[start].tick) < min_tick_gap
                || points[end].tick.saturating_sub(point.tick) < min_tick_gap
            {
                continue;
            }
            let expected = if t1 > t0 {
                v0 + (v1 - v0) * ((point.tick as f64 - t0) / (t1 - t0))
            } else {
                v0
            };
            let deviation = (f64::from(point.value) - expected).abs() as f32;
            if worst.is_none_or(|(_, worst_dev)| deviation > worst_dev) {
                worst = Some((index, deviation));
            }
        }
        if let Some((index, deviation)) = worst
            && deviation > value_epsilon
        {
            keep[index] = true;
            stack.push((start, index));
            stack.push((index, end));
        }
    }
    let mut index = 0;
    points.retain(|_| {
        let kept = keep[index];
        index += 1;
        kept
    });
}

/// Identifies one automation lane on a track (for clip-follow transfers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoLaneKey {
    Volume,
    Pan,
    Send { return_id: u64 },
    Param { slot: u8, param_id: u32 },
}

/// One automation point in transit between tracks (clip move/duplicate follow).
#[derive(Debug, Clone)]
pub struct AutomationTransfer {
    pub key: AutoLaneKey,
    /// Source parameter-lane metadata when the key is a plug-in lane.
    pub template: Option<ParamLane>,
    pub enabled: bool,
    pub point: AutomationPoint,
    /// Track the point was taken/copied from (cross-track plug-in checks).
    pub source_track: u64,
}

/// Automation of one plug-in parameter. Points hold the value normalized to `0..=1`
/// across `min..=max`, so the lane draws the same way for every parameter.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ParamLane {
    /// `0` = the track's CLAP instrument, `n` = insert effect `n - 1`.
    /// Derived from `plugin_uid` (see [`Project::normalize_plugin_refs`]).
    pub slot: u8,
    /// Stable [`ClapPluginConfig::uid`] of the automated plug-in (`0` = unbound).
    #[serde(default)]
    pub plugin_uid: u64,
    pub param_id: u32,
    /// Parameter name as the plug-in reported it (shown on the lane).
    pub name: String,
    pub min: f64,
    pub max: f64,
    #[serde(default)]
    pub stepped: bool,
    pub lane: AutomationLane,
}

impl ParamLane {
    /// The plug-in value for a normalized lane value.
    #[must_use]
    pub fn denormalize(&self, norm: f32) -> f64 {
        let value = self.min + f64::from(norm.clamp(0.0, 1.0)) * (self.max - self.min);
        if self.stepped { value.round() } else { value }
    }

    /// The normalized lane value for a plug-in value.
    #[must_use]
    pub fn normalize(&self, value: f64) -> f32 {
        let span = self.max - self.min;
        if span.abs() < f64::EPSILON {
            0.0
        } else {
            ((value - self.min) / span).clamp(0.0, 1.0) as f32
        }
    }
}

/// Interpolates breakpoint automation at `tick`: flat before the first and after the last
/// point, and along each segment's curve in between.
#[must_use]
pub fn automation_value(points: &[AutomationPoint], tick: u64) -> Option<f32> {
    let first = points.first()?;
    if tick <= first.tick {
        return Some(first.value);
    }
    let index = points.partition_point(|p| p.tick <= tick);
    let a = points[index - 1];
    let Some(b) = points.get(index) else {
        return Some(a.value);
    };
    let span = b.tick.saturating_sub(a.tick).max(1) as f32;
    let t = ((tick - a.tick) as f32 / span).clamp(0.0, 1.0);
    Some(a.value + (b.value - a.value) * automation_curve(t, a.curve))
}

/// The bend for the part of a curved segment after position `t` (`0..1`)
/// once a breakpoint splits it there. The part before `t` keeps `curve`
/// exactly (a power curve scales into itself); the part after is matched at
/// its midpoint, the closest single bend.
fn split_curve_tail(curve: f32, t: f32) -> f32 {
    if curve.abs() < 1e-3 || !(t > 0.0 && t < 1.0) {
        return 0.0;
    }
    let at = |x: f32| automation_curve(x, curve);
    let (start, span) = (at(t), 1.0 - at(t));
    if span <= f32::EPSILON {
        return 0.0;
    }
    let mid = (at(t + (1.0 - t) * 0.5) - start) / span;
    if !(mid > 0.0 && mid < 1.0) {
        return 0.0;
    }
    // mid = 0.5^k with k = 2^(2.5 * bend).
    let exponent = mid.ln() / 0.5_f32.ln();
    let bend = exponent.log2() / 2.5;
    if bend.is_finite() && bend.abs() >= 1e-3 {
        bend.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

/// Shapes a segment position `t` (`0..=1`) by `curve` (`-1..=1`).
#[must_use]
pub fn automation_curve(t: f32, curve: f32) -> f32 {
    if curve.abs() < 1e-3 {
        t
    } else {
        t.powf(2.0_f32.powf(curve * 2.5))
    }
}
