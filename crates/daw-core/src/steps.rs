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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pattern {
    pub length: u8,
    pub swing: [u8; 16],
    /// When the chain is empty, just play this variation.
    pub solo: u8,
    pub chain: Vec<u8>,
    pub seed: u32,
    // Lane * 64 + step. Shortening a pattern preserves the hidden steps.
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
            variations: Default::default(),
        }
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
            && self.variations.iter().all(|v| {
                v.iter().all(|(&k, h)| {
                    k < 1024
                        && (1..=127).contains(&h.velocity)
                        && (1..=4).contains(&h.repeats)
                        && h.chance <= 100
                        && h.nudge.abs() <= MAX_NUDGE
                })
            })
    }
    pub fn hit(&self, v: u8, lane: u8, step: u8) -> Option<Hit> {
        if lane >= 16 || step >= 64 {
            return None;
        }
        self.variations
            .get(v as usize)?
            .get(&(lane as u16 * 64 + step as u16))
            .copied()
    }
    pub fn set(&mut self, v: u8, lane: u8, step: u8, hit: Option<Hit>) {
        if lane >= 16 || step >= 64 {
            return;
        }
        let Some(bank) = self.variations.get_mut(v as usize) else {
            return;
        };
        let key = lane as u16 * 64 + step as u16;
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
        let last = self.length.saturating_sub(1);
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
        let total = self.duration();
        for slot in 0..self.chain.len().max(1) {
            let bank = self.chain.get(slot).copied().unwrap_or(self.solo);
            for (&key, hit) in &self.variations[bank as usize] {
                let lane = (key / 64) as usize;
                let step = (key % 64) as u64;
                if step >= self.length as u64 {
                    continue;
                }
                // Independent rolls keep unrelated hits stable during edits.
                let mut roll =
                    self.seed ^ ((slot as u32) << 16) ^ ((bank as u32) << 12) ^ key as u32;
                roll = roll.wrapping_add(0x9e3779b9);
                roll = (roll ^ (roll >> 16)).wrapping_mul(0x7feb352d);
                roll = (roll ^ (roll >> 15)).wrapping_mul(0x846ca68b);
                if (roll ^ (roll >> 16)) % 100 >= hit.chance as u32 {
                    continue;
                }
                let delay = (step % 2) * TICKS * self.swing[lane] as u64 / 100;
                let start = (slot as u64 * self.length as u64 + step) * TICKS + delay;
                let interval = (TICKS - delay) / hit.repeats as u64;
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
        notes.sort_unstable_by_key(|n| (n.start_tick, n.pitch));
        notes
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
