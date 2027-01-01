//! Clip transfer primitives shared by the arrangement view and Co-Producer.
//! Group membership and gestures are validated by each caller before placement.
use super::*;

#[derive(Debug, Clone, Copy)]
pub enum TimelineClip {
    Midi(u64),
    Audio(u64),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipPlacement {
    Move,
    Copy,
}

impl Project {
    /// Move retains identifiers; copies receive independent clip/note/controller IDs.
    /// Audio is retimed through the tempo map, not simply assigned a new start.
    pub fn place_timeline_clip(
        &mut self,
        source: u64,
        clip: TimelineClip,
        target: u64,
        at: u64,
        op: ClipPlacement,
    ) -> Option<u64> {
        if !self.track(source)?.accepts_clips() || !self.track(target)?.accepts_clips() {
            return None;
        }
        if source == target && op == ClipPlacement::Move {
            return match clip {
                TimelineClip::Midi(id) => self.move_clip(source, id, at).then_some(id),
                TimelineClip::Audio(id) => self.move_audio_clip(source, id, at).then_some(id),
            };
        }
        match clip {
            TimelineClip::Midi(id) => {
                let origin = self.track_mut(source)?;
                let pos = origin.clips.iter().position(|c| c.id == id)?;
                let mut c = if op == ClipPlacement::Copy {
                    origin.clips[pos].clone()
                } else {
                    origin.clips.remove(pos)
                };
                c.start_tick = at;
                if op == ClipPlacement::Copy {
                    c.id = self.allocate_id();
                    c.reassign_note_ids(|| self.allocate_id());
                }
                let copy = c.id;
                self.track_mut(target)?.clips.push(c);
                // A copy of a linked clip plays the same phrase.
                self.link_copy(id, copy);
                Some(copy)
            }
            TimelineClip::Audio(id) => {
                let tempo = self.tempo_map();
                let origin = self.track_mut(source)?;
                let pos = origin.audio_clips.iter().position(|c| c.id == id)?;
                let mut c = if op == ClipPlacement::Copy {
                    origin.audio_clips[pos].clone()
                } else {
                    origin.audio_clips.remove(pos)
                };
                c.retime(&tempo, &tempo, at);
                if op == ClipPlacement::Copy {
                    c.id = self.allocate_id();
                }
                let id = c.id;
                self.track_mut(target)?.audio_clips.push(c);
                Some(id)
            }
        }
    }
}
