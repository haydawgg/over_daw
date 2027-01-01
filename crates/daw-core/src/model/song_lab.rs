//! Optional Song Lab data. Linked phrases live in `phrase_links`, where the
//! arrangement and Song Lab share them.
use super::*;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SongLab {
    /// Links saved by the first Song Lab prototype. Loading moves them to
    /// `Project::phrase_links`; they are never written again.
    #[serde(skip_serializing)]
    links: Vec<PhraseGroup>,
    pub harmony: Option<Harmony>,
    pub comps: Vec<NamedComp>,
}
impl SongLab {
    pub(super) fn empty(lab: &Shared<Self>) -> bool {
        lab.harmony.is_none() && lab.comps.is_empty()
    }
}
#[derive(Debug, Clone, PartialEq, Deserialize)]
struct PhraseGroup {
    clips: Vec<u64>,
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
    /// Notes and nothing else that a chord update could lose.
    pub fn is_plain_midi(&self) -> bool {
        self.offset_ticks == 0
            && self.takes.is_empty()
            && self.trimmed_notes.is_empty()
            && self.trimmed_takes.is_empty()
            && self.control_events.is_empty()
            && self.trimmed_control_events.is_empty()
            && self.notes.len() <= 4096
    }
}

impl Project {
    /// Whole-project time edits can move both printed chord players without
    /// changing any note. Re-anchor only when their original clips still form
    /// four complete, aligned bars. A split, individual move or missing clip
    /// stays subject to Song Lab's normal custom-bar protection.
    pub(super) fn align_chord_players(&mut self) {
        let Some(h) = self.song_lab.harmony else {
            return;
        };
        let (bass, ids) = h.parts[0];
        let Some(first) = self.clip(bass, ids[0]) else {
            return;
        };
        let grid = self.signature_map();
        let start = grid.bar_index(first.start_tick);
        if start == h.first_bar || start > 9999 || grid.bar_tick(start) != first.start_tick {
            return;
        }
        for (track, ids) in h.parts {
            let Some(row) = self.track(track) else { return };
            for (i, id) in ids.into_iter().enumerate() {
                let at = grid.bar_tick(start + i as u64);
                let end = grid.bar_tick(start + i as u64 + 1);
                if !row
                    .clips
                    .iter()
                    .any(|c| c.id == id && c.start_tick == at && c.length_ticks == end - at)
                {
                    return;
                }
            }
        }
        self.song_lab.harmony = Some(Harmony {
            first_bar: start,
            ..h
        });
    }

    pub(super) fn validate_song_lab(&mut self) {
        if SongLab::empty(&self.song_lab) && self.song_lab.links.is_empty() {
            return;
        }
        let mut lab = (*self.song_lab).clone();
        // The caller drops whatever no longer matches its copies.
        for group in lab.links.drain(..) {
            let id = self.allocate_id();
            self.phrase_links.push(PhraseLink {
                id,
                clips: group.clips,
            });
        }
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
        // Also recover intact lanes in projects saved by older builds.
        self.align_chord_players();
    }
}

impl Project {
    /// Turns take choices saved by the first Song Lab prototype into versions
    /// on their track. Returns a note for each one that no longer fits.
    pub(super) fn adopt_named_comps(&mut self) -> Vec<String> {
        if self.song_lab.comps.is_empty() {
            return Vec::new();
        }
        let comps = std::mem::take(&mut self.song_lab.comps);
        comps
            .into_iter()
            .take(32)
            .filter(|comp| !self.adopt_named_comp(comp))
            .map(|comp| {
                format!(
                    "couldn't bring back the saved take choices “{}”, because the takes have changed since",
                    comp.name.chars().take(60).collect::<String>()
                )
            })
            .collect()
    }

    /// Saves the choices of a first-prototype comp as a version, if its clips
    /// still have the takes it chose from. What plays now stays.
    fn adopt_named_comp(&mut self, comp: &NamedComp) -> bool {
        let Some(track) = self.track(comp.track) else {
            return false;
        };
        let mut switches = Vec::new();
        for choice in &comp.choices {
            // A later swipe may have divided the clip into several pieces.
            let mut pieces: Vec<_> = track
                .audio_clips
                .iter()
                .filter(|c| c.start_tick < choice.end && c.end_tick() > choice.start)
                .filter(|c| c.takes.len() > 1)
                .collect();
            pieces.sort_by_key(|c| c.start_tick);
            let mut tick = choice.start;
            for (i, clip) in pieces.into_iter().enumerate() {
                let same = (i > 0 || clip.id == choice.clip)
                    && clip.start_tick == tick
                    && clip.takes.len() == choice.count
                    && clip
                        .takes
                        .get(choice.index)
                        .is_some_and(|take| take.name == choice.take_name);
                if !same {
                    return false;
                }
                if clip.active_take != choice.index {
                    switches.push((clip.id, choice.index));
                }
                tick = clip.end_tick();
            }
            if tick != choice.end {
                return false;
            }
        }
        let mut chosen = self.clone();
        for (clip, take) in switches {
            if !chosen.set_audio_clip_take(comp.track, clip, take) {
                return false;
            }
        }
        let name = if comp.name.trim().is_empty() {
            chosen.next_take_version_name(comp.track)
        } else {
            comp.name.clone()
        };
        if chosen.save_take_version(comp.track, &name).is_err() {
            return false;
        }
        let next_id = chosen.next_id;
        let Some(saved) = chosen
            .track(comp.track)
            .and_then(|t| t.take_versions.saved.last())
            .cloned()
        else {
            return false;
        };
        if let Some(track) = self.track_mut(comp.track) {
            track.take_versions.saved.push(saved);
        }
        self.next_id = next_id;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;

    /// A song saved by the first Song Lab prototype, as its JSON was written.
    fn prototype_song(swiped: bool) -> serde_json::Value {
        let mut p = Project::default();
        let track = p.tracks[0].id;
        let clip = p.add_audio_clip(track, "Lead", "a.wav", 0, 2880).unwrap();
        p.audio_clip_mut(track, clip).unwrap().takes = ["a.wav", "b.wav"]
            .map(|file| AudioTake {
                recording_gaps: vec![],
                recording_errors: 0,
                name: file.into(),
                file_path: file.into(),
                offset_secs: 0.,
            })
            .to_vec();
        if swiped {
            assert!(p.comp_audio_take_range(track, clip, 1, 960, 1920));
        }
        let choice = |index: usize| {
            let name = ["a.wav", "b.wav"][index];
            serde_json::json!({ "clip": clip, "start": 0, "end": 2880, "index": index,
                "take_name": name, "count": 2 })
        };
        let mut song = serde_json::to_value(&p).unwrap();
        song["song_lab"] = serde_json::json!({ "comps": [
            { "track": track, "name": "First", "choices": [choice(0)] },
            { "track": track, "name": "Second", "choices": [choice(1)] },
        ] });
        song
    }

    #[test]
    fn prototype_comps_become_versions_of_their_track() {
        let song: Project = serde_json::from_value(prototype_song(true)).unwrap();
        let before = song.tracks[0].audio_clips.clone();
        let (mut p, notes) = song.sanitized_with_report();
        assert!(
            notes.iter().all(|n| !n.contains("take choices")),
            "{notes:?}"
        );
        let track = p.tracks[0].id;
        assert_eq!(p.tracks[0].audio_clips, before, "what plays now stays");
        let saved = p.tracks[0].take_versions.saved.clone();
        assert_eq!(
            saved.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(),
            ["First", "Second"]
        );
        assert_eq!(p.playing_take_version(track), None);
        for (version, file) in saved.iter().zip(["a.wav", "b.wav"]) {
            p.switch_take_version(track, version.id, |_| false).unwrap();
            assert!(p.tracks[0].audio_clips.iter().all(|c| c.file_path == file));
        }
        assert!(p.song_lab.comps.is_empty());
        assert_eq!(p.clone().sanitized_with_report().0, p, "done once");
    }

    #[test]
    fn a_prototype_comp_that_no_longer_fits_is_named_on_loading() {
        let mut song: Project = serde_json::from_value(prototype_song(false)).unwrap();
        song.tracks[0].audio_clips[0].takes.pop();
        let (p, notes) = song.sanitized_with_report();
        assert!(p.tracks[0].take_versions.saved.is_empty());
        for name in ["First", "Second"] {
            assert!(notes.iter().any(|n| n.contains(name)), "{notes:?}");
        }
    }
}
