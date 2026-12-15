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

/// Shapes a segment position `t` (`0..=1`) by `curve` (`-1..=1`).
#[must_use]
pub fn automation_curve(t: f32, curve: f32) -> f32 {
    if curve.abs() < 1e-3 {
        t
    } else {
        t.powf(2.0_f32.powf(curve * 2.5))
    }
}
