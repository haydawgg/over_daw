//! Optional Song Lab data. Linked placements have their own IDs and survive
//! export to readers that know only standard MIDI and audio clips.
use super::*;
use std::collections::HashMap;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SongLab {
    pub links: Vec<PhraseGroup>,
    pub harmony: Option<Harmony>,
    pub comps: Vec<NamedComp>,
}
impl SongLab {
    pub(super) fn empty(lab: &Shared<Self>) -> bool {
        lab.links.is_empty() && lab.harmony.is_none() && lab.comps.is_empty()
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PhraseGroup {
    pub track: u64,
    pub clips: Vec<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Harmony {
    pub first_bar: u64,
    /// Pitch class and minor quality, one triad per bar.
    pub chords: [(u8, bool); 4],
    pub locked: [bool; 4],
    /// Track and clip IDs, one per bar for bass and keys respectively.
    pub parts: [(u64, [u64; 4]); 2],
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NamedComp {
    pub track: u64,
    pub name: String,
    pub choices: Vec<TakeChoice>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TakeChoice {
    pub clip: u64,
    pub start: u64,
    pub end: u64,
    pub index: usize,
    pub take_name: String,
    pub count: usize,
}

impl Clip {
    pub fn can_link_phrase(&self) -> bool {
        self.offset_ticks == 0
            && self.takes.is_empty()
            && self.trimmed_notes.is_empty()
            && self.trimmed_takes.is_empty()
            && self.control_events.is_empty()
            && self.trimmed_control_events.is_empty()
            && self.notes.len() <= 4096
    }
    fn same_phrase(&self, other: &Self) -> bool {
        self.pattern == other.pattern
            && self.notes.len() == other.notes.len()
            && self
                .notes
                .iter()
                .zip(&other.notes)
                .all(|(a, b)| *a == MidiNote { id: a.id, ..*b })
    }
}

impl Project {
    pub fn phrase_group(&self, track: u64, clip: u64) -> Option<&PhraseGroup> {
        self.song_lab
            .links
            .iter()
            .find(|g| g.track == track && g.clips.contains(&clip))
    }
    pub fn make_unique(&mut self, track: u64, clip: u64) {
        self.song_lab.links.retain_mut(|g| {
            if g.track == track {
                g.clips.retain(|id| *id != clip);
            }
            g.clips.len() > 1
        });
    }
    pub fn link_placement(
        &mut self,
        track: u64,
        source: u64,
        dest: u64,
    ) -> Result<(), &'static str> {
        let a = self.clip(track, source).ok_or("Missing source")?;
        let b = self.clip(track, dest).ok_or("Missing copy")?;
        if source == dest
            || self.phrase_group(track, dest).is_some()
            || !a.can_link_phrase()
            || !b.can_link_phrase()
            || !a.same_phrase(b)
            || a.editable_midi_ticks() != b.editable_midi_ticks()
        {
            return Err("Link a plain MIDI or step clip without takes, controllers or trims.");
        }
        let groups = &mut self.song_lab.links;
        if let Some(g) = groups
            .iter_mut()
            .find(|g| g.track == track && g.clips.contains(&source))
        {
            if g.clips.len() >= 16 {
                return Err("Limit of 16 placements per phrase.");
            }
            g.clips.push(dest);
        } else {
            if groups.len() >= 16 {
                return Err("Limit of 16 linked phrases.");
            }
            groups.push(PhraseGroup {
                track,
                clips: vec![source, dest],
            });
        }
        Ok(())
    }
    pub(super) fn validate_song_lab(&mut self) {
        if SongLab::empty(&self.song_lab) {
            return;
        }
        let mut lab = (*self.song_lab).clone();
        lab.links.truncate(16);
        let mut seen = HashSet::new();
        lab.links.retain(|g| {
            if !(2..=16).contains(&g.clips.len()) {
                return false;
            }
            let Some(src) = self.clip(g.track, g.clips[0]) else {
                return false;
            };
            g.clips.iter().all(|&id| {
                seen.insert(id)
                    && self.clip(g.track, id).is_some_and(|c| {
                        c.can_link_phrase()
                            && c.editable_midi_ticks() == src.editable_midi_ticks()
                            && c.same_phrase(src)
                    })
            })
        });
        lab.comps.truncate(32);
        lab.comps.retain(|c| {
            c.choices.len() <= 256 && c.name.len() <= 160 && self.track(c.track).is_some()
        });
        if lab
            .harmony
            .is_some_and(|h| h.first_bar > 9999 || h.chords.iter().any(|(root, _)| *root >= 12))
        {
            lab.harmony = None;
        }
        self.song_lab = lab.into();
    }

    /// Fan out an unambiguous single-placement edit before budget checks.
    /// Changes of shape or conflicting edits break links instead of choosing
    /// a winner and losing an edit. Mute, color and position remain local.
    pub(crate) fn sync_phrase_links(&mut self, before: &Self) {
        if self.song_lab.links.is_empty() || self.tracks == before.tracks {
            return;
        }
        let groups = self.song_lab.clone();
        for group in &groups.links {
            if !before.song_lab.links.contains(group) {
                continue;
            }
            let tid = group.track;
            let mut changed = None;
            let mut broken = false;
            for &id in &group.clips {
                let (Some(old), Some(now)) = (before.clip(tid, id), self.clip(tid, id)) else {
                    broken = true;
                    break;
                };
                if !now.can_link_phrase()
                    || old.editable_midi_ticks() != now.editable_midi_ticks()
                    || (old.length_ticks, old.looped) != (now.length_ticks, now.looped)
                {
                    broken = true;
                    break;
                }
                if (old.notes != now.notes || old.pattern != now.pattern)
                    && changed.replace(id).is_some()
                {
                    broken = true;
                    break;
                }
            }
            if broken {
                self.song_lab.links.retain(|g| g != group);
                continue;
            }
            let Some(id) = changed else {
                continue;
            };
            let Some(old) = before.clip(tid, id) else {
                continue;
            };
            let Some(src) = self.clip(tid, id).cloned() else {
                continue;
            };
            for &dest in group.clips.iter().filter(|&&other| other != id) {
                let Some(previous) = before.clip(tid, dest) else {
                    continue;
                };
                let ids: HashMap<_, _> = old
                    .notes
                    .iter()
                    .zip(&previous.notes)
                    .map(|(a, b)| (a.id, b.id))
                    .collect();
                let mut notes = src.notes.clone();
                for n in &mut notes {
                    n.id = ids
                        .get(&n.id)
                        .copied()
                        .unwrap_or_else(|| self.allocate_id());
                }
                if let Some(target) = self.clip_mut(tid, dest) {
                    target.notes = notes;
                    target.pattern.clone_from(&src.pattern);
                }
            }
        }
    }
}
