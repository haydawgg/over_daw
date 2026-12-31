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
    }
}
