use daw_core::{MidiNote, PPQ, Project};

use crate::SelectedClip;

impl SelectedClip {
    pub(crate) fn bounds(self, project: &Project, track: u64) -> Option<(u64, u64)> {
        match self {
            Self::Midi(id) => project
                .clip(track, id)
                .map(|clip| (clip.start_tick, clip.length_ticks)),
            Self::Audio(id) => project
                .audio_clip(track, id)
                .map(|clip| (clip.start_tick, clip.length_ticks)),
        }
    }

    pub(crate) fn move_to(
        self,
        project: &mut Project,
        source: u64,
        target: u64,
        tick: u64,
    ) -> bool {
        if source == target {
            return match self {
                Self::Midi(id) => project.move_clip(source, id, tick),
                Self::Audio(id) => project.move_audio_clip(source, id, tick),
            };
        }
        let Some(destination) = project.tracks.iter().position(|track| track.id == target) else {
            return false;
        };
        let Some(origin) = project.track_mut(source) else {
            return false;
        };
        match self {
            Self::Midi(id) => {
                let Some(index) = origin.clips.iter().position(|clip| clip.id == id) else {
                    return false;
                };
                let mut clip = origin.clips.remove(index);
                clip.start_tick = tick;
                project.tracks[destination].clips.push(clip);
            }
            Self::Audio(id) => {
                let Some(index) = origin.audio_clips.iter().position(|clip| clip.id == id) else {
                    return false;
                };
                let mut clip = origin.audio_clips.remove(index);
                clip.start_tick = tick;
                project.tracks[destination].audio_clips.push(clip);
            }
        }
        true
    }

    pub(crate) fn duplicate(self, project: &mut Project, track: u64) -> Option<Self> {
        let (start, length) = self.bounds(project, track)?;
        let next = start.checked_add(length)?;
        match self {
            Self::Midi(id) => {
                let mut clip = project.clip(track, id)?.clone();
                clip.id = project.allocate_id();
                clip.start_tick = next;
                for note in &mut clip.notes {
                    note.id = project.allocate_id();
                }
                let selected = Self::Midi(clip.id);
                project.track_mut(track)?.clips.push(clip);
                Some(selected)
            }
            Self::Audio(id) => {
                let mut clip = project.audio_clip(track, id)?.clone();
                clip.id = project.allocate_id();
                clip.start_tick = next;
                let selected = Self::Audio(clip.id);
                project.track_mut(track)?.audio_clips.push(clip);
                Some(selected)
            }
        }
    }

    pub(crate) fn split(self, project: &mut Project, track: u64, tick: u64) -> Option<Self> {
        let (start, length) = self.bounds(project, track)?;
        let cut = tick.checked_sub(start)?;
        if cut == 0 || cut >= length {
            return None;
        }
        match self {
            Self::Midi(id) => {
                let mut right = project.clip(track, id)?.clone();
                right.id = project.allocate_id();
                right.start_tick = tick;
                right.length_ticks = length - cut;
                right.notes = notes_in_range(&right.notes, cut, length);
                for note in &mut right.notes {
                    note.id = project.allocate_id();
                }
                let left = project.clip_mut(track, id)?;
                left.length_ticks = cut;
                left.notes = notes_in_range(&left.notes, 0, cut);
                let selected = Self::Midi(right.id);
                project.track_mut(track)?.clips.push(right);
                Some(selected)
            }
            Self::Audio(id) => {
                let mut right = project.audio_clip(track, id)?.clone();
                right.id = project.allocate_id();
                right.start_tick = tick;
                right.length_ticks = length - cut;
                right.offset_secs += tick_seconds(cut, project);
                project.audio_clip_mut(track, id)?.length_ticks = cut;
                let selected = Self::Audio(right.id);
                project.track_mut(track)?.audio_clips.push(right);
                Some(selected)
            }
        }
    }

    pub(crate) fn trim_start_tick(
        self,
        project: &Project,
        track: u64,
        desired: u64,
    ) -> Option<u64> {
        let (start, length) = self.bounds(project, track)?;
        let earliest = match self {
            Self::Midi(_) => 0,
            Self::Audio(id) => {
                let source_ticks = (project.audio_clip(track, id)?.offset_secs
                    / tick_seconds(1, project))
                .round() as u64;
                start.saturating_sub(source_ticks)
            }
        };
        let end = start.saturating_add(length);
        Some(desired.clamp(earliest, end.saturating_sub(1).max(earliest)))
    }

    pub(crate) fn trim_start(self, project: &mut Project, track: u64, desired: u64) -> bool {
        let Some((start, length)) = self.bounds(project, track) else {
            return false;
        };
        let Some(next) = self.trim_start_tick(project, track, desired) else {
            return false;
        };
        if next == start {
            return false;
        }
        let new_len = start.saturating_add(length).saturating_sub(next).max(1);
        match self {
            Self::Midi(id) => {
                let clip = project.clip_mut(track, id).unwrap();
                if next > start {
                    clip.notes = notes_in_range(&clip.notes, next - start, length);
                } else {
                    let shift = start - next;
                    for note in &mut clip.notes {
                        note.start_tick = note.start_tick.saturating_add(shift);
                    }
                }
                clip.start_tick = next;
                clip.length_ticks = new_len;
            }
            Self::Audio(id) => {
                let elapsed = tick_seconds(next.abs_diff(start), project);
                let clip = project.audio_clip_mut(track, id).unwrap();
                clip.offset_secs = if next > start {
                    clip.offset_secs + elapsed
                } else {
                    (clip.offset_secs - elapsed).max(0.0)
                };
                clip.start_tick = next;
                clip.length_ticks = new_len;
            }
        }
        true
    }
}

fn tick_seconds(tick: u64, project: &Project) -> f64 {
    tick as f64 * 60.0 / (f64::from(PPQ) * project.transport.bpm)
}

fn notes_in_range(notes: &[MidiNote], start: u64, end: u64) -> Vec<MidiNote> {
    notes
        .iter()
        .filter_map(|note| {
            let from = note.start_tick.max(start);
            let to = note.end_tick().min(end);
            (from < to).then(|| MidiNote {
                start_tick: from - start,
                duration_ticks: to - from,
                ..*note
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_move_cross_track_duplicate_split_and_left_trim() {
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let t2 = project.add_track("Track 2");
        let c1 = project.add_clip(t1, "Verse", 1_920, 3_840).unwrap();
        let _ = project.add_note(t1, c1, 60, 100, 0, 1_920).unwrap();
        let _ = project.add_note(t1, c1, 64, 100, 1_920, 960).unwrap();

        // Cross-track move commits exact track & tick.
        assert!(SelectedClip::Midi(c1).move_to(&mut project, t1, t2, 3_840));
        assert!(project.clip(t1, c1).is_none());
        assert_eq!(project.clip(t2, c1).unwrap().start_tick, 3_840);

        // Duplicate places an independent copy immediately after.
        let SelectedClip::Midi(dup) = SelectedClip::Midi(c1).duplicate(&mut project, t2).unwrap()
        else {
            panic!("expected MIDI clip");
        };
        assert_eq!(project.clip(t2, dup).unwrap().start_tick, 7_680);
        assert_ne!(
            project.clip(t2, c1).unwrap().notes[0].id,
            project.clip(t2, dup).unwrap().notes[0].id
        );

        // Split divides notes cleanly across left & right clips.
        let SelectedClip::Midi(right) = SelectedClip::Midi(c1)
            .split(&mut project, t2, 3_840 + 1_920)
            .unwrap()
        else {
            panic!("expected MIDI clip");
        };
        assert_eq!(project.clip(t2, c1).unwrap().length_ticks, 1_920);
        assert_eq!(project.clip(t2, c1).unwrap().notes.len(), 1);
        assert_eq!(project.clip(t2, right).unwrap().start_tick, 3_840 + 1_920);
        assert_eq!(project.clip(t2, right).unwrap().notes[0].pitch, 64);
        assert_eq!(project.clip(t2, right).unwrap().notes[0].start_tick, 0);

        // Left-edge trim inward and leftward extension preserve absolute note timeline position.
        assert!(SelectedClip::Midi(right).trim_start(&mut project, t2, 3_840 + 2_400));
        assert_eq!(
            project.clip(t2, right).unwrap().notes[0].duration_ticks,
            480
        );
        assert!(SelectedClip::Midi(right).trim_start(&mut project, t2, 3_840 + 1_920));
        assert_eq!(project.clip(t2, right).unwrap().notes[0].start_tick, 480);
    }
}
