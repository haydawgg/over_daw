//! Sparse sixteenth-note drum patterns. The editor renders a deterministic MIDI
//! take so live playback, offline export and older project readers hear it alike.
use crate::{Clip, MidiNote, PPQ, Project};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const TICKS: u64 = PPQ as u64 / 4;
pub const MAX_CHAIN: usize = 16;
/// A hit may sit up to half a step off the grid, early or late.
pub const MAX_NUDGE: i16 = (TICKS / 2) as i16;
pub const PITCHES: [u8; 16] = [
    36, 38, 42, 46, 39, 37, 45, 49, 51, 41, 43, 47, 48, 50, 40, 44,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hit {
    pub velocity: u8,
    pub chance: u8,
    pub repeats: u8,
    pub accent: bool,
    /// Ticks off the grid: negative plays early, positive late (at most
    /// [`MAX_NUDGE`]). A hit never moves before the pattern's start or past
    /// its end. Older projects have none.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub nudge: i16,
}
fn is_zero(v: &i16) -> bool {
    *v == 0
}
impl Default for Hit {
    fn default() -> Self {
        Self {
            velocity: 96,
            chance: 100,
            repeats: 1,
            accent: false,
            nudge: 0,
        }
    }
}

/// A lane's step size. Triplet and 32nd lanes let hi-hat rolls and triplet
/// flows sit on their real grid instead of being faked with nudges.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepGrid {
    #[default]
    Sixteenth,
    SixteenthTriplet,
    ThirtySecond,
    EighthTriplet,
}

impl StepGrid {
    pub const ALL: [Self; 4] = [
        Self::Sixteenth,
        Self::SixteenthTriplet,
        Self::ThirtySecond,
        Self::EighthTriplet,
    ];
    /// Ticks per step at 960 PPQ.
    pub fn ticks(self) -> u64 {
        match self {
            Self::Sixteenth => TICKS,
            Self::SixteenthTriplet => TICKS * 2 / 3,
            Self::ThirtySecond => TICKS / 2,
            Self::EighthTriplet => TICKS * 4 / 3,
        }
    }
    /// Steps in one 16-sixteenth page.
    pub fn per_page(self) -> u8 {
        match self {
            Self::Sixteenth => 16,
            Self::SixteenthTriplet => 24,
            Self::ThirtySecond => 32,
            Self::EighthTriplet => 12,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Sixteenth => "1/16",
            Self::SixteenthTriplet => "1/16t",
            Self::ThirtySecond => "1/32",
            Self::EighthTriplet => "1/8t",
        }
    }
    /// Accepts the label (`"1/16t"`) or the serialized name (`"sixteenth_triplet"`).
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw.trim().to_ascii_lowercase().as_str() {
            "1/16" | "16th" | "sixteenth" => Self::Sixteenth,
            "1/16t" | "16t" | "sixteenth_triplet" => Self::SixteenthTriplet,
            "1/32" | "32nd" | "thirty_second" => Self::ThirtySecond,
            "1/8t" | "8t" | "eighth_triplet" => Self::EighthTriplet,
            _ => return None,
        })
    }
    /// Half a step, never more than [`MAX_NUDGE`].
    pub fn max_nudge(self) -> i16 {
        ((self.ticks() / 2) as i16).min(MAX_NUDGE)
    }
    /// Swing delays the off step of each pair; triplets have no pairs.
    pub fn swings(self) -> bool {
        matches!(self, Self::Sixteenth | Self::ThirtySecond)
    }
}

fn no_loops(loops: &[u8; 16]) -> bool {
    loops.iter().all(|&steps| steps == 0)
}

fn all_sixteenth(grids: &[StepGrid; 16]) -> bool {
    grids.iter().all(|g| *g == StepGrid::Sixteenth)
}

/// Hits on 1/16 lanes keep the original `lane * 64 + step` keys. Other grids
/// use `DIVIDED_BASE + lane * 128 + step`, which older readers reject as
/// invalid, so they keep playing the stored MIDI instead of misreading it.
const DIVIDED_BASE: u16 = 1024;
const DIVIDED_LANE: u16 = 128;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pattern {
    pub length: u8,
    pub swing: [u8; 16],
    /// When the chain is empty, just play this variation.
    pub solo: u8,
    pub chain: Vec<u8>,
    pub seed: u32,
    /// Step size per lane; see [`Pattern::set_grid`].
    #[serde(default, skip_serializing_if = "all_sixteenth")]
    grids: [StepGrid; 16],
    /// Steps before each lane starts over, 0 for the whole pattern; see
    /// [`Pattern::set_lane_loop`].
    #[serde(default, skip_serializing_if = "no_loops")]
    loops: [u8; 16],
    // See `DIVIDED_BASE`. Shortening a pattern preserves the hidden steps.
    variations: [BTreeMap<u16, Hit>; 4],
}

impl Default for Pattern {
    fn default() -> Self {
        Self {
            length: 16,
            swing: [0; 16],
            solo: 0,
            chain: Vec::new(),
            seed: 0,
            grids: [StepGrid::Sixteenth; 16],
            loops: [0; 16],
            variations: Default::default(),
        }
    }
}

fn key_of(grid: StepGrid, lane: u8, step: u8) -> Option<u16> {
    if lane >= 16 {
        return None;
    }
    if grid == StepGrid::Sixteenth {
        (step < 64).then(|| u16::from(lane) * 64 + u16::from(step))
    } else {
        (u16::from(step) < DIVIDED_LANE)
            .then(|| DIVIDED_BASE + u16::from(lane) * DIVIDED_LANE + u16::from(step))
    }
}

/// `(lane, step, divided)` of a stored key.
fn split_key(key: u16) -> (u8, u8, bool) {
    if key < DIVIDED_BASE {
        ((key / 64) as u8, (key % 64) as u8, false)
    } else {
        let k = key - DIVIDED_BASE;
        ((k / DIVIDED_LANE) as u8, (k % DIVIDED_LANE) as u8, true)
    }
}

#[derive(Clone, Copy)]
enum EndClamp {
    WholeRoll,
    // Before the fix, trailing repetitions were each pinned to the same tick.
    LegacyNotes,
}

impl Pattern {
    pub fn valid(&self) -> bool {
        matches!(self.length, 16 | 32 | 64)
            && self.solo < 4
            && self.chain.len() <= MAX_CHAIN
            && self.chain.iter().all(|&v| v < 4)
            && self.swing.iter().all(|&s| s <= 75)
            && (self.loops.iter().zip(&self.grids)).all(|(&l, g)| l <= 4 * g.per_page())
            && self.variations.iter().all(|v| {
                v.iter().all(|(&k, h)| {
                    let (lane, _, divided) = split_key(k);
                    let grid = self.grids.get(usize::from(lane)).copied();
                    k < DIVIDED_BASE + 16 * DIVIDED_LANE
                        && grid.is_some_and(|g| divided == (g != StepGrid::Sixteenth))
                        && (1..=127).contains(&h.velocity)
                        && (1..=4).contains(&h.repeats)
                        && h.chance <= 100
                        && h.nudge.abs() <= grid.map_or(MAX_NUDGE, StepGrid::max_nudge)
                })
            })
    }
    /// The step size of `lane` (1/16 when out of range).
    pub fn grid(&self, lane: u8) -> StepGrid {
        self.grids
            .get(usize::from(lane))
            .copied()
            .unwrap_or_default()
    }
    /// Steps `lane` has across the whole pattern length.
    pub fn lane_steps(&self, lane: u8) -> u8 {
        self.length / 16 * self.grid(lane).per_page()
    }
    /// Steps `lane` plays before starting over. Fewer than
    /// [`Self::lane_steps`] makes a polyrhythm against the other lanes; it
    /// runs on through the chain and starts again with the pattern.
    pub fn lane_loop(&self, lane: u8) -> u8 {
        let all = self.lane_steps(lane);
        match self.loops.get(usize::from(lane)) {
            Some(&steps) if steps > 0 => steps.min(all),
            _ => all,
        }
    }
    /// Sets [`Self::lane_loop`]. The full length or more follows the pattern.
    /// Hits past the end are kept, silent, for when the lane grows again.
    pub fn set_lane_loop(&mut self, lane: u8, steps: u8) {
        let all = self.lane_steps(lane);
        if let Some(slot) = self.loops.get_mut(usize::from(lane)) {
            *slot = if steps >= all { 0 } else { steps.max(1) };
        }
    }
    /// Change `lane`'s step size in every variation, moving each hit to the
    /// nearest new step in time. A hit whose new step is already taken is
    /// dropped; returns how many were.
    pub fn set_grid(&mut self, lane: u8, grid: StepGrid) -> usize {
        let old = self.grid(lane);
        if lane >= 16 || old == grid {
            return 0;
        }
        self.grids[usize::from(lane)] = grid;
        // Keep the loop's length in time, to the nearest step.
        let steps = &mut self.loops[usize::from(lane)];
        if *steps > 0 {
            let ticks = u64::from(*steps) * old.ticks();
            let steps_now = (ticks + grid.ticks() / 2) / grid.ticks();
            *steps = steps_now.clamp(1, 4 * u64::from(grid.per_page())) as u8;
        }
        let mut dropped = 0;
        for bank in &mut self.variations {
            let moved = bank
                .iter()
                .filter(|(k, _)| split_key(**k).0 == lane)
                .map(|(k, h)| (*k, *h))
                .collect::<Vec<_>>();
            for (key, _) in &moved {
                bank.remove(key);
            }
            for (key, mut hit) in moved {
                let tick = u64::from(split_key(key).1) * old.ticks();
                let step = (tick + grid.ticks() / 2) / grid.ticks();
                let limit = 4 * u64::from(grid.per_page());
                match u8::try_from(step)
                    .ok()
                    .filter(|&s| u64::from(s) < limit)
                    .and_then(|s| key_of(grid, lane, s))
                {
                    Some(k) if !bank.contains_key(&k) => {
                        hit.nudge = hit.nudge.clamp(-grid.max_nudge(), grid.max_nudge());
                        bank.insert(k, hit);
                    }
                    _ => dropped += 1,
                }
            }
        }
        dropped
    }
    pub fn hit(&self, v: u8, lane: u8, step: u8) -> Option<Hit> {
        let key = key_of(self.grid(lane), lane, step)?;
        self.variations.get(v as usize)?.get(&key).copied()
    }
    pub fn set(&mut self, v: u8, lane: u8, step: u8, hit: Option<Hit>) {
        let Some(key) = key_of(self.grid(lane), lane, step) else {
            return;
        };
        let Some(bank) = self.variations.get_mut(v as usize) else {
            return;
        };
        if let Some(hit) = hit {
            bank.insert(key, hit);
        } else {
            bank.remove(&key);
        }
    }
    /// Accent Press: a straight velocity contour on `lane` from one
    /// `(step, velocity)` to another, both ends included. A step without a hit
    /// gains one; an existing hit keeps everything but its velocity. Returns
    /// the steps that gained a hit.
    pub fn press_velocity(&mut self, v: u8, lane: u8, from: (u8, u8), to: (u8, u8)) -> Vec<u8> {
        let last = self.lane_loop(lane).saturating_sub(1);
        let (a, b) = (from.0.min(last), to.0.min(last));
        let span = i32::from(a.abs_diff(b));
        let mut added = Vec::new();
        for step in a.min(b)..=a.max(b) {
            let along = if span == 0 {
                1
            } else {
                i32::from(step.abs_diff(a))
            };
            let (va, vb) = (i32::from(from.1), i32::from(to.1));
            let velocity = (va + (vb - va) * along / span.max(1)).clamp(1, 127) as u8;
            let old = self.hit(v, lane, step);
            if old.is_none() {
                added.push(step);
            }
            self.set(
                v,
                lane,
                step,
                Some(Hit {
                    velocity,
                    ..old.unwrap_or_default()
                }),
            );
        }
        added
    }
    /// How far a hit on `step` may move: half a step either way, except that
    /// the first step never plays before the pattern starts.
    pub fn nudge_range(step: u8) -> std::ops::RangeInclusive<i16> {
        (if step == 0 { 0 } else { -MAX_NUDGE })..=MAX_NUDGE
    }
    /// [`Self::nudge_range`] for a step on `lane`'s own grid.
    pub fn lane_nudge_range(&self, lane: u8, step: u8) -> std::ops::RangeInclusive<i16> {
        let max = self.grid(lane).max_nudge();
        (if step == 0 { 0 } else { -max })..=max
    }
    pub fn copy_variation(&mut self, src: u8, dest: u8) {
        if src < 4 && dest < 4 {
            self.variations[dest as usize] = self.variations[src as usize].clone();
        }
    }
    pub fn duration(&self) -> u64 {
        self.length as u64 * TICKS * self.chain.len().max(1) as u64
    }

    fn render(&self) -> Vec<MidiNote> {
        self.render_with_end_clamp(EndClamp::WholeRoll)
    }

    fn render_with_end_clamp(&self, end_clamp: EndClamp) -> Vec<MidiNote> {
        let mut notes = Vec::new();
        for slot in 0..self.chain.len().max(1) {
            let bank = self.chain.get(slot).copied().unwrap_or(self.solo);
            for (&key, hit) in &self.variations[bank as usize] {
                let (lane, step, _) = split_key(key);
                let cycle = u64::from(self.lane_loop(lane));
                if u64::from(step) >= cycle {
                    continue;
                }
                // A short lane carries on from where the last slot left it.
                let steps = u64::from(self.lane_steps(lane));
                let before = slot as u64 * steps;
                let first = (u64::from(step) + cycle - before % cycle) % cycle;
                for (pass, at) in (first..steps).step_by(cycle as usize).enumerate() {
                    self.render_hit(
                        &mut notes,
                        (lane, before + at, hit),
                        // Independent rolls keep unrelated hits stable during edits.
                        self.seed
                            ^ ((pass as u32) << 20)
                            ^ ((slot as u32) << 16)
                            ^ ((bank as u32) << 12)
                            ^ key as u32,
                        end_clamp,
                    );
                }
            }
        }
        notes.sort_unstable_by_key(|n| (n.start_tick, n.pitch));
        notes
    }

    /// One hit at `step`, counted from the start of the chain.
    fn render_hit(
        &self,
        notes: &mut Vec<MidiNote>,
        (lane, step, hit): (u8, u64, &Hit),
        roll: u32,
        end_clamp: EndClamp,
    ) {
        let total = self.duration();
        let grid = self.grid(lane);
        let (lane, st) = (usize::from(lane), grid.ticks());
        let mut roll = roll.wrapping_add(0x9e3779b9);
        roll = (roll ^ (roll >> 16)).wrapping_mul(0x7feb352d);
        roll = (roll ^ (roll >> 15)).wrapping_mul(0x846ca68b);
        if (roll ^ (roll >> 16)) % 100 >= hit.chance as u32 {
            return;
        }
        // Swing belongs to the beat, so an odd-length lane swings the steps
        // that land off it and not always the same pads.
        let delay = if grid.swings() {
            (step % 2) * st * self.swing[lane] as u64 / 100
        } else {
            0
        };
        let start = step * st + delay;
        let interval = (st - delay) / hit.repeats as u64;
        let duration = interval * 3 / 4;
        let repeats = u64::from(hit.repeats);
        let start = start.saturating_add_signed(i64::from(hit.nudge));
        // Nudge the whole roll together. When a late roll cannot fit,
        // back it up just enough to leave its spacing and gates intact.
        let span = match end_clamp {
            EndClamp::WholeRoll => (repeats - 1) * interval + duration,
            EndClamp::LegacyNotes => duration,
        };
        let start = start.min(total - span);
        for repeat in 0..repeats {
            notes.push(MidiNote {
                channel: None,
                id: 0,
                pitch: PITCHES[lane],
                velocity: if hit.accent {
                    hit.velocity.saturating_add(24).min(127)
                } else {
                    hit.velocity
                },
                // The per-note cap matters only for the legacy rendering.
                start_tick: (start + repeat * interval).min(total - duration),
                duration_ticks: duration,
            });
        }
    }
}

impl Clip {
    /// Timeline operations or imported takes may have changed the rendered MIDI.
    /// Never replace those edits with an obsolete pattern.
    pub fn pattern_in_sync(&self) -> bool {
        let Some(p) = &self.pattern else {
            return false;
        };
        if !p.valid()
            || (if self.looped {
                self.loop_cycle_ticks()
            } else {
                self.length_ticks
            }) != p.duration()
            || self.offset_ticks != 0
            || !self.trimmed_notes.is_empty()
            || !self.trimmed_control_events.is_empty()
            || !self.takes.is_empty()
            || !self.control_events.is_empty()
        {
            return false;
        }
        let matches_take = |rendered: &[MidiNote]| {
            rendered.len() == self.notes.len()
                && rendered
                    .iter()
                    .zip(&self.notes)
                    .all(|(a, b)| *a == MidiNote { id: 0, ..*b })
        };
        if matches_take(&p.render()) {
            return true;
        }
        // Old saves store both pattern and MIDI. Leave their playback untouched
        // on load; only an explicit pattern edit regenerates the take. Accept
        // the old rendering only on an exact match, never a hand-edited take.
        let last_bank = p.chain.last().copied().unwrap_or(p.solo);
        (0..16).any(|lane| {
            p.hit(last_bank, lane, p.length - 1)
                .is_some_and(|hit| hit.repeats > 1 && hit.nudge > 0)
        }) && matches_take(&p.render_with_end_clamp(EndClamp::LegacyNotes))
    }
}

impl Project {
    pub fn add_pattern(&mut self, track: u64, start: u64) -> Option<u64> {
        let pattern = Pattern::default();
        let id = self.add_clip(track, "Step pattern", start, pattern.duration())?;
        self.clip_mut(track, id)?.pattern = Some(Box::new(pattern));
        Some(id)
    }

    pub fn update_pattern(&mut self, track: u64, id: u64, pattern: Pattern) -> bool {
        let Some(clip) = self.clip(track, id) else {
            return false;
        };
        if clip.pattern.as_deref() == Some(&pattern)
            || !pattern.valid()
            || !clip.pattern_in_sync()
            || !self.track(track).is_some_and(|t| t.accepts_clips())
        {
            return false;
        }
        let mut notes = pattern.render();
        // Both lists are sorted. Keep the identity of unchanged hits when
        // inserting or removing earlier steps during playback.
        let mut old = clip.notes.iter().peekable();
        for note in &mut notes {
            let key = (note.start_tick, note.pitch);
            while old.peek().is_some_and(|n| (n.start_tick, n.pitch) < key) {
                old.next();
            }
            if let Some(n) = old.next_if(|n| (n.start_tick, n.pitch) == key) {
                note.id = n.id;
            }
        }
        for note in notes.iter_mut().filter(|n| n.id == 0) {
            note.id = self.allocate_id();
        }
        let clip = self.clip_mut(track, id).expect("clip was found above");
        if clip.looped {
            clip.loop_length_ticks = Some(pattern.duration());
        } else {
            clip.length_ticks = pattern.duration();
            clip.loop_length_ticks = None;
        }
        clip.notes = notes;
        clip.pattern = Some(Box::new(pattern));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn starts(p: &Pattern, pitch: u8) -> Vec<u64> {
        p.render()
            .iter()
            .filter(|n| n.pitch == pitch)
            .map(|n| n.start_tick)
            .collect()
    }

    #[test]
    fn triplet_and_32nd_lanes_render_on_their_own_grid() {
        let mut p = Pattern::default();
        let hat = 2;
        assert_eq!(p.set_grid(hat, StepGrid::SixteenthTriplet), 0);
        assert_eq!(p.lane_steps(hat), 24);
        p.swing[usize::from(hat)] = 50; // Triplets have no off step to swing.
        for step in [0, 1, 2, 3, 23] {
            p.set(0, hat, step, Some(Hit::default()));
        }
        assert_eq!(starts(&p, PITCHES[2]), vec![0, 160, 320, 480, 3680]);
        // A ratchet subdivides its own triplet step.
        p.set(
            0,
            hat,
            4,
            Some(Hit {
                repeats: 2,
                ..Hit::default()
            }),
        );
        assert!(starts(&p, PITCHES[2]).windows(2).any(|w| w == [640, 720]));

        let snare = 1;
        p.set_grid(snare, StepGrid::ThirtySecond);
        p.swing[usize::from(snare)] = 50;
        p.set(0, snare, 30, Some(Hit::default()));
        p.set(0, snare, 31, Some(Hit::default()));
        // 32nds swing in pairs: the odd one moves half of a 32nd late.
        assert_eq!(starts(&p, PITCHES[1]), vec![3600, 3720 + 60]);

        let kick = 0;
        p.set_grid(kick, StepGrid::EighthTriplet);
        p.set(0, kick, 11, Some(Hit::default()));
        assert_eq!(starts(&p, PITCHES[0]), vec![3520]);
        assert!(p.valid());

        // Longer patterns extend every lane by whole pages.
        p.length = 32;
        assert_eq!(
            (p.lane_steps(hat), p.lane_steps(snare), p.lane_steps(kick)),
            (48, 64, 24)
        );
    }

    #[test]
    fn a_short_lane_repeats_through_the_chain_and_restarts_with_the_pattern() {
        let mut p = Pattern::default();
        let plain = serde_json::to_string(&p).unwrap();
        assert!(!plain.contains("loops"), "plain patterns save as before");
        p.set(0, 0, 0, Some(Hit::default()));
        p.set(0, 1, 1, Some(Hit::default()));
        p.set(0, 1, 9, Some(Hit::default()));
        p.set_lane_loop(1, 3);
        let steps = |p: &Pattern, lane: usize| {
            let at = starts(p, PITCHES[lane]);
            at.iter().map(|t| t / TICKS).collect::<Vec<_>>()
        };
        assert_eq!(steps(&p, 0), [0]);
        assert_eq!(steps(&p, 1), [1, 4, 7, 10, 13], "step 10 is out of reach");
        // Sixteen is not a multiple of three, so the second slot starts late
        // and plays its own bank's steps.
        p.copy_variation(0, 1);
        p.set(1, 1, 1, None);
        p.set(1, 1, 0, Some(Hit::default()));
        p.chain = vec![0, 1];
        assert_eq!(steps(&p, 1), [1, 4, 7, 10, 13, 18, 21, 24, 27, 30]);
        let back: Pattern = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert!(back == p && back.valid());
        // Growing the lane brings the silent hit back.
        p.chain.clear();
        p.set_lane_loop(1, 16);
        assert_eq!(steps(&p, 1), [1, 9]);
        assert_eq!(p.lane_loop(1), 16);
        p.length = 32;
        assert_eq!(p.lane_loop(1), 32, "a full lane follows the pattern");
    }

    #[test]
    fn a_short_lane_keeps_its_time_on_a_new_grid_and_swings_with_the_beat() {
        let mut p = Pattern::default();
        p.set_lane_loop(2, 3);
        p.set(0, 2, 0, Some(Hit::default()));
        p.swing[2] = 50;
        let odd = TICKS / 2;
        assert_eq!(
            starts(&p, PITCHES[2])[..3],
            [0, 3 * TICKS + odd, 6 * TICKS],
            "only the passes that land off the beat are late"
        );
        p.set_grid(2, StepGrid::ThirtySecond);
        assert_eq!(p.lane_loop(2), 6);
        assert!(p.valid());
        p.loops[2] = 200;
        assert!(!p.valid());
        // Each pass rolls its own chance.
        let mut p = Pattern::default();
        p.set_lane_loop(0, 1);
        p.set(
            0,
            0,
            0,
            Some(Hit {
                chance: 50,
                ..Hit::default()
            }),
        );
        assert!((1..16).contains(&starts(&p, PITCHES[0]).len()));
    }

    #[test]
    fn changing_a_lane_grid_moves_hits_to_the_nearest_step() {
        let mut p = Pattern {
            length: 64,
            ..Default::default()
        };
        for step in [0, 2, 4, 63] {
            p.set(
                1,
                3,
                step,
                Some(Hit {
                    velocity: 70 + step.min(50),
                    nudge: 100,
                    ..Hit::default()
                }),
            );
        }
        p.set(1, 0, 4, Some(Hit::default()));
        assert_eq!(p.set_grid(3, StepGrid::SixteenthTriplet), 0);
        let on = |p: &Pattern, lane| {
            (0..p.lane_steps(lane))
                .filter(|&s| p.hit(1, lane, s).is_some())
                .collect::<Vec<_>>()
        };
        assert_eq!(on(&p, 3), vec![0, 3, 6, 95]);
        let moved = p.hit(1, 3, 3).unwrap();
        assert_eq!(
            (moved.velocity, moved.nudge),
            (72, 80),
            "nudge clamps to half a triplet step"
        );
        assert_eq!(on(&p, 0), vec![4], "other lanes keep their hits");
        assert!(p.valid());
        // 0 and 120 ticks both round onto the first 8th-triplet step.
        let mut q = Pattern::default();
        q.set_grid(5, StepGrid::ThirtySecond);
        q.set(0, 5, 0, Some(Hit::default()));
        q.set(0, 5, 1, Some(Hit::default()));
        assert_eq!(q.set_grid(5, StepGrid::EighthTriplet), 1);
        assert_eq!(q.set_grid(5, StepGrid::Sixteenth), 0);
        assert!(q.hit(0, 5, 0).is_some() && q.valid());
    }

    #[test]
    fn plain_patterns_serialize_as_before_and_divided_keys_need_their_grid() {
        let mut p = Pattern::default();
        p.set(0, 0, 0, Some(Hit::default()));
        let plain = serde_json::to_value(&p).unwrap();
        assert!(plain.get("grids").is_none());
        p.set_grid(2, StepGrid::SixteenthTriplet);
        p.set(0, 2, 5, Some(Hit::default()));
        let json = serde_json::to_value(&p).unwrap();
        assert_eq!(json["grids"][2], "sixteenth_triplet");
        // Older readers drop `grids`; they must reject the divided keys
        // rather than play them as sixteenths.
        let mut legacy = json.clone();
        legacy.as_object_mut().unwrap().remove("grids");
        let legacy: Pattern = serde_json::from_value(legacy).unwrap();
        assert!(!legacy.valid());
        let back: Pattern = serde_json::from_value(json).unwrap();
        assert_eq!(back, p);
        assert!(back.valid());
        assert_eq!(StepGrid::parse("1/16T"), Some(StepGrid::SixteenthTriplet));
        assert_eq!(
            StepGrid::parse("thirty_second"),
            Some(StepGrid::ThirtySecond)
        );
        assert_eq!(StepGrid::parse("1/12"), None);
    }

    #[test]
    fn chains_render_swung_ratchets_inside_their_steps() {
        let mut p = Pattern {
            chain: vec![0, 1, 0],
            ..Default::default()
        };
        p.swing[0] = 50;
        p.set(
            0,
            0,
            15,
            Some(Hit {
                velocity: 120,
                accent: true,
                repeats: 4,
                ..Default::default()
            }),
        );
        p.set(1, 1, 1, Some(Hit::default()));
        p.set(
            1,
            2,
            0,
            Some(Hit {
                chance: 0,
                ..Default::default()
            }),
        );
        let notes = p.render();
        assert_eq!(notes.len(), 9);
        assert_eq!(notes[0].start_tick, 15 * TICKS + TICKS / 2);
        assert_eq!((notes[0].velocity, notes[0].pitch), (127, 36));
        assert!(notes[3].end_tick() <= 16 * TICKS);
        assert_eq!((notes[4].start_tick, notes[4].pitch), (17 * TICKS, 38));
        assert!(notes[8].end_tick() <= p.duration());
        assert!(notes.windows(2).all(|w| w[0].end_tick() <= w[1].start_tick));
    }

    #[test]
    fn lengths_preserve_hidden_hits_and_copied_variations_are_independent() {
        let mut p = Pattern::default();
        for i in [0, 31, 63] {
            p.set(0, 1, i, Some(Hit::default()));
        }
        p.copy_variation(0, 3);
        p.set(0, 1, 0, None);
        p.solo = 3;
        for (length, count) in [(16, 1), (64, 3), (32, 2), (16, 1)] {
            p.length = length;
            assert_eq!(p.render().len(), count);
        }
        p.solo = 0;
        assert!(p.render().is_empty());
    }

    #[test]
    fn probability_is_reproducible_through_project_save_and_sequence_compile() {
        let mut project = Project::demo_4bar();
        let t = project.add_track("Drums").unwrap();
        let c = project.add_pattern(t, 2 * TICKS).unwrap();
        let mut pattern = Pattern {
            length: 64,
            ..Default::default()
        };
        for i in 0..64 {
            pattern.set(
                0,
                0,
                i,
                Some(Hit {
                    chance: 50,
                    ..Default::default()
                }),
            );
        }
        assert!(project.update_pattern(t, c, pattern.clone()));
        let json = project.to_json_pretty().unwrap();
        let loaded = Project::from_json(&json).unwrap();
        let clip = loaded.clip(t, c).unwrap();
        assert!(clip.pattern_in_sync());
        assert_eq!(clip, project.clip(t, c).unwrap());
        assert!((1..64).contains(&clip.notes.len()));
        let sequence = loaded.compile_sequence();
        for note in &clip.notes {
            assert!(sequence.events.iter().any(|e| e.note_id == note.id
                && e.tick == note.start_tick + 2 * TICKS
                && e.kind == crate::NoteEventKind::NoteOn));
        }
        let bytes = crate::export_project_to_midi_bytes(&loaded).unwrap();
        let midi = crate::import_midi_bytes(&bytes).unwrap();
        let drums = midi.tracks.iter().find(|t| t.name == "Drums").unwrap();
        assert_eq!(drums.notes.len(), clip.notes.len());
        for (note, exported) in clip.notes.iter().zip(&drums.notes) {
            assert_eq!(note.start_tick + clip.start_tick, exported.start_tick);
            assert_eq!(note.velocity, exported.velocity);
        }
        pattern.seed += 1;
        assert!(project.update_pattern(t, c, pattern));
        assert_ne!(clip.notes, project.clip(t, c).unwrap().notes);
    }

    #[test]
    fn a_damaged_pattern_in_a_file_is_dropped_on_load_and_its_notes_kept() {
        let mut project = Project::demo_4bar();
        let t = project.tracks[0].id;
        let c = project.add_pattern(t, 0).unwrap();
        let mut json = serde_json::to_value(&project).unwrap();
        let clips = json["tracks"][0]["clips"].as_array_mut().unwrap();
        let clip = clips.iter_mut().find(|clip| clip["id"] == c).unwrap();
        clip["pattern"]["solo"] = serde_json::json!(200);
        clip["pattern"]["length"] = serde_json::json!(255);
        let loaded: Project = serde_json::from_value(json).unwrap();
        let notes = loaded.clip(t, c).unwrap().notes.clone();
        let (repaired, report) = loaded.sanitized_with_report();
        let clip = repaired.clip(t, c).unwrap();
        assert!(clip.pattern.is_none());
        assert_eq!(clip.notes, notes);
        assert!(
            report.iter().any(|note| note.contains("step pattern")),
            "{report:?}"
        );
    }

    #[test]
    fn invalid_patterns_and_outside_note_edits_cannot_replace_midi() {
        let mut project = Project::demo_4bar();
        let t = project.tracks[0].id;
        let c = project.add_pattern(t, 0).unwrap();
        let before = project.clone();
        let mut p = Pattern::default();
        p.set(
            0,
            0,
            0,
            Some(Hit {
                repeats: 0,
                ..Default::default()
            }),
        );
        assert!(!project.update_pattern(t, c, p.clone()));
        p.set(0, 0, 0, Some(Hit::default()));
        p.chain = vec![4];
        assert!(!project.update_pattern(t, c, p.clone()));
        assert_eq!(project, before);
        p.chain.clear();
        project.add_note(t, c, 49, 100, 0, 120).unwrap();
        assert!(!project.update_pattern(t, c, p));
        assert_eq!(project.clip(t, c).unwrap().notes[0].pitch, 49);
    }

    #[test]
    fn nudged_hits_play_off_the_grid_but_inside_the_pattern() {
        let mut p = Pattern::default();
        let hit = |nudge| {
            Some(Hit {
                nudge,
                ..Hit::default()
            })
        };
        p.set(0, 0, 0, hit(-30));
        p.set(0, 1, 4, hit(-20));
        p.set(0, 2, 8, hit(MAX_NUDGE));
        p.set(0, 3, 15, hit(MAX_NUDGE));
        assert!(p.valid());
        let at = |pitch| {
            p.render()
                .iter()
                .find(|n| n.pitch == PITCHES[pitch])
                .unwrap()
                .start_tick
        };
        assert_eq!(at(0), 0, "never before the pattern starts");
        assert_eq!(at(1), 4 * TICKS - 20, "early");
        assert_eq!(at(2), 8 * TICKS + MAX_NUDGE as u64, "late by half a step");
        let last = p
            .render()
            .into_iter()
            .find(|n| n.pitch == PITCHES[3])
            .unwrap();
        assert!(
            last.start_tick + last.duration_ticks <= p.duration(),
            "ends inside"
        );
        p.set(0, 1, 4, hit(MAX_NUDGE + 1));
        assert!(!p.valid(), "past half a step is not a valid pattern");
    }

    fn late_hat_roll() -> (Project, u64, u64, Pattern) {
        let mut project = Project::default();
        let track = project.add_track("End roll").unwrap();
        let clip = project.add_pattern(track, 0).unwrap();
        let mut pattern = Pattern::default();
        pattern.swing[2] = 75;
        pattern.set(
            0,
            2,
            15,
            Some(Hit {
                repeats: 4,
                nudge: MAX_NUDGE,
                ..Hit::default()
            }),
        );
        assert!(project.update_pattern(track, clip, pattern.clone()));
        (project, track, clip, pattern)
    }

    #[test]
    fn round2_late_ratchet_survives_both_pattern_playback_and_midi_export() {
        let (mut project, track, clip, pattern) = late_hat_roll();
        assert!(project.set_clip_looped(track, clip, true));
        assert!(project.resize_clip(track, clip, 2 * pattern.duration()));
        // A four-hit hat roll on the last swung step, repeated for two bars.
        // Delay as far as possible without stacking notes or spilling over the downbeat.
        let starts = [3784, 3799, 3814, 3829, 7624, 7639, 7654, 7669];
        let seq = project.compile_sequence();
        let compiled: Vec<_> = seq
            .events
            .iter()
            .filter(|e| {
                e.track_id == track
                    && e.pitch == PITCHES[2]
                    && e.kind == crate::NoteEventKind::NoteOn
            })
            .map(|e| e.tick)
            .collect();
        assert_eq!(
            compiled, starts,
            "every ratchet must produce its own attack"
        );
        let file = crate::export_project_to_midi_bytes(&project).unwrap();
        let midi = crate::import_midi_bytes(&file).unwrap();
        let track = midi.tracks.iter().find(|t| t.name == "End roll").unwrap();
        let exported: Vec<_> = track.notes.iter().map(|n| n.start_tick).collect();
        assert_eq!(exported, starts, "the exported beat must match playback");
        assert!(track.notes.iter().all(|n| n.duration_ticks == 11));
    }

    #[test]
    fn round2_reopening_an_old_end_roll_preserves_the_take_and_detects_manual_edits() {
        let (mut project, track, clip, mut pattern) = late_hat_roll();
        // 1.0 individually clamped each of these four notes to cycle_end - 11.
        let notes = &mut project.clip_mut(track, clip).unwrap().notes;
        assert_eq!(notes.len(), 4);
        for n in &mut *notes {
            n.start_tick = 3829;
        }
        let old_take = notes.clone();
        let mut reopened = Project::from_json(&project.to_json_pretty().unwrap()).unwrap();
        assert_eq!(
            reopened.clip(track, clip).unwrap().notes,
            old_take,
            "loading must not silently retime previously saved MIDI"
        );
        assert!(
            reopened.clip(track, clip).unwrap().pattern_in_sync(),
            "a previous-version take that matches exactly remains editable"
        );

        pattern.set(0, 0, 0, Some(Hit::default()));
        let mut manual = reopened.clone();
        manual.clip_mut(track, clip).unwrap().notes[0].velocity = 17;
        let manual_before = manual.clone();
        assert!(!manual.update_pattern(track, clip, pattern.clone()));
        assert_eq!(manual, manual_before, "manual MIDI is never regenerated");

        assert!(reopened.update_pattern(track, clip, pattern));
        let edited = reopened.clip(track, clip).unwrap();
        assert!(edited.pattern_in_sync());
        let hats: Vec<_> = edited
            .notes
            .iter()
            .filter(|n| n.pitch == PITCHES[2])
            .map(|n| n.start_tick)
            .collect();
        assert_eq!(hats, [3784, 3799, 3814, 3829]);
    }

    #[test]
    fn older_projects_without_nudge_still_load_and_unnudged_hits_save_as_before() {
        let old = r#"{"velocity":96,"chance":100,"repeats":1,"accent":false}"#;
        let hit: Hit = serde_json::from_str(old).unwrap();
        assert_eq!(hit, Hit::default());
        assert_eq!(serde_json::to_string(&hit).unwrap(), old);
        let late = Hit { nudge: 12, ..hit };
        let json = serde_json::to_string(&late).unwrap();
        assert!(json.contains(r#""nudge":12"#));
        assert_eq!(serde_json::from_str::<Hit>(&json).unwrap(), late);
    }

    #[test]
    fn accent_press_draws_a_contour_and_fills_empty_steps() {
        let mut p = Pattern::default();
        let kept = Hit {
            chance: 50,
            repeats: 2,
            accent: true,
            nudge: -10,
            ..Hit::default()
        };
        p.set(0, 1, 6, Some(kept));
        let added = p.press_velocity(0, 1, (4, 20), (8, 100));
        assert_eq!(added, vec![4, 5, 7, 8], "empty steps it crosses gain hits");
        let vel = |p: &Pattern, s| p.hit(0, 1, s).unwrap().velocity;
        assert_eq!([4, 5, 6, 7, 8].map(|s| vel(&p, s)), [20, 40, 60, 80, 100]);
        let six = p.hit(0, 1, 6).unwrap();
        assert_eq!(
            six,
            Hit {
                velocity: 60,
                ..kept
            },
            "only velocity changes"
        );
        // Right to left, and a single step.
        p.press_velocity(0, 1, (8, 127), (6, 1));
        assert_eq!([6, 7, 8].map(|s| vel(&p, s)), [1, 64, 127]);
        p.press_velocity(0, 2, (3, 77), (3, 77));
        assert_eq!(p.hit(0, 2, 3).unwrap().velocity, 77);
        // Past the pattern's end clamps to its last step.
        p.press_velocity(0, 3, (15, 90), (40, 90));
        assert_eq!(p.hit(0, 3, 15).unwrap().velocity, 90);
        assert!(p.hit(0, 3, 16).is_none());
        assert!(p.valid());
        assert_eq!(Pattern::nudge_range(0), 0..=MAX_NUDGE);
        assert_eq!(Pattern::nudge_range(1), -MAX_NUDGE..=MAX_NUDGE);
    }
}
