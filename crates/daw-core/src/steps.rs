//! Sparse sixteenth-note drum patterns. The editor renders a deterministic MIDI
//! take so live playback, offline export and older project readers hear it alike.
use crate::{Clip, MidiNote, PPQ, Project};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const TICKS: u64 = PPQ as u64 / 4;
pub const MAX_CHAIN: usize = 16;
pub const PITCHES: [u8; 16] = [
    36, 38, 42, 46, 39, 37, 45, 49, 51, 41, 43, 47, 48, 50, 40, 44,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hit {
    pub velocity: u8,
    pub chance: u8,
    pub repeats: u8,
    pub accent: bool,
}
impl Default for Hit {
    fn default() -> Self {
        Self {
            velocity: 96,
            chance: 100,
            repeats: 1,
            accent: false,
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
    pub fn copy_variation(&mut self, src: u8, dest: u8) {
        if src < 4 && dest < 4 {
            self.variations[dest as usize] = self.variations[src as usize].clone();
        }
    }
    pub fn duration(&self) -> u64 {
        self.length as u64 * TICKS * self.chain.len().max(1) as u64
    }

    fn render(&self) -> Vec<MidiNote> {
        let mut notes = Vec::new();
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
                for repeat in 0..hit.repeats as u64 {
                    notes.push(MidiNote {
                        channel: None,
                        id: 0,
                        pitch: PITCHES[lane],
                        velocity: if hit.accent {
                            hit.velocity.saturating_add(24).min(127)
                        } else {
                            hit.velocity
                        },
                        start_tick: start + repeat * interval,
                        duration_ticks: interval * 3 / 4,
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
        let rendered = p.render();
        rendered.len() == self.notes.len()
            && rendered
                .iter()
                .zip(&self.notes)
                .all(|(a, b)| *a == MidiNote { id: 0, ..*b })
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
}
