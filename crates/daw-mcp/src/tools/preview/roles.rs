//! Roles belong to one resolved preview. Never join independent projects
//! on note IDs or infer identity from matching pitch and timing.
use super::*;

type Key = (u64, u64, u64); // track, clip, note
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Origin {
    Writer,
    Auto,
    User,
}

#[derive(Clone, Copy, Serialize)]
pub(super) struct Tag {
    pub role: MidiVoice,
    pub origin: Origin,
}

#[derive(Default, Clone)]
pub(crate) struct Roles(BTreeMap<Key, Tag>);

impl Roles {
    pub(crate) fn written(&mut self, track: u64, clip: u64, note: u64, role: MidiVoice) {
        self.0.insert(
            (track, clip, note),
            Tag {
                role,
                origin: Origin::Writer,
            },
        );
    }

    pub(super) fn get(&self, key: Key) -> Option<Tag> {
        self.0.get(&key).copied()
    }

    pub(super) fn set(&mut self, key: Key, tag: Tag) {
        self.0.insert(key, tag);
    }

    pub(super) fn prune(&mut self, project: &Project) {
        if self.0.is_empty() {
            return;
        }
        let mut kept = Self::default();
        for t in &project.tracks {
            for c in &t.clips {
                for n in &c.notes {
                    let key = (t.id, c.id, n.id);
                    if let Some(tag) = self.get(key) {
                        kept.set(key, tag);
                    }
                }
            }
        }
        *self = kept;
    }

    pub(super) fn len(&self) -> usize {
        self.0.len()
    }
}

// The repair worker knows the source of each transplanted note, including
// duplicate attacks. Fresh variations have no mapping and inherit no labels.
#[derive(Default)]
pub struct NoteRemap(BTreeMap<Key, Key>);
impl NoteRemap {
    pub fn copied(
        &mut self,
        track: u64,
        from_clip: u64,
        from_note: u64,
        to_clip: u64,
        to_note: u64,
    ) {
        self.0
            .insert((track, from_clip, from_note), (track, to_clip, to_note));
    }

    pub(super) fn transfer(self, source: &Roles) -> Roles {
        let mut roles = Roles::default();
        for (from, to) in self.0 {
            if let Some(tag) = source.get(from) {
                roles.set(to, tag);
            }
        }
        roles
    }
}
