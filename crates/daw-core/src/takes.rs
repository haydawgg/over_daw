//! Single source of truth for the active take (Architecture plan, Phase 3.5).
//!
//! A clip's active take is what plays, and it lives in the clip's own fields
//! (`notes`/`control_events` for MIDI, `file_path`/`offset_secs` for
//! audio); `takes[active_take]` is a stored copy used by take lanes and
//! comping. Editors only ever edit the clip, so the copy used to drift
//! until the next take switch. [`Project::sync_active_takes`] re-mirrors
//! the clip into its active take; the edit funnel and project load call it
//! (via [`Project::normalize_derived_state`]), so the copy can never be
//! observed stale.

use crate::model::{AudioClip, Clip, Project, Track};

fn midi_needs_sync(clip: &Clip) -> bool {
    clip.takes
        .get(clip.active_take)
        .is_some_and(|take| take.notes != clip.notes || take.control_events != clip.control_events)
}

fn audio_needs_sync(clip: &AudioClip) -> bool {
    clip.takes.get(clip.active_take).is_some_and(|take| {
        take.file_path != clip.file_path || take.offset_secs.to_bits() != clip.offset_secs.to_bits()
    })
}

fn clamp_active(len: usize, active: usize) -> usize {
    if len == 0 { 0 } else { active.min(len - 1) }
}

fn track_needs_sync(track: &Track) -> bool {
    track
        .clips
        .iter()
        .any(|c| midi_needs_sync(c) || c.active_take != clamp_active(c.takes.len(), c.active_take))
        || track.audio_clips.iter().any(|c| {
            audio_needs_sync(c) || c.active_take != clamp_active(c.takes.len(), c.active_take)
        })
}

impl Project {
    /// Mirrors every clip's playing content into its active take (and
    /// clamps out-of-range active indices). Only tracks that need it are
    /// copied, so shared undo snapshots stay shared.
    pub fn sync_active_takes(&mut self) {
        for shared in &mut self.tracks {
            if !track_needs_sync(shared) {
                continue;
            }
            let track = &mut **shared;
            for clip in &mut track.clips {
                clip.active_take = clamp_active(clip.takes.len(), clip.active_take);
                if let Some(take) = clip.takes.get_mut(clip.active_take) {
                    take.notes.clone_from(&clip.notes);
                    take.control_events.clone_from(&clip.control_events);
                }
            }
            for clip in &mut track.audio_clips {
                clip.active_take = clamp_active(clip.takes.len(), clip.active_take);
                if let Some(take) = clip.takes.get_mut(clip.active_take) {
                    take.file_path.clone_from(&clip.file_path);
                    take.offset_secs = clip.offset_secs;
                }
            }
        }
    }

    /// Re-derives every cached/duplicated field from its source of truth:
    /// plug-in reference slots from uids, active-take copies from clips.
    /// Idempotent; called after every edit and on load.
    pub fn normalize_derived_state(&mut self) {
        self.normalize_plugin_refs();
        self.sync_active_takes();
    }
}

#[cfg(test)]
mod tests {
    use crate::model::{AudioTake, MidiTake, Project};

    #[test]
    fn active_take_copies_follow_clip_edits() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip_id = project.tracks[0].clips[0].id;
        {
            let clip = project.clip_mut(track, clip_id).unwrap();
            clip.takes = vec![
                MidiTake {
                    name: "A".into(),
                    notes: clip.notes.clone(),
                    control_events: Vec::new(),
                },
                MidiTake {
                    name: "B".into(),
                    notes: Vec::new(),
                    control_events: Vec::new(),
                },
            ];
            clip.active_take = 0;
            // An editor changes the playing notes only.
            clip.notes.truncate(3);
        }
        let synced_before = project.clone();
        project.sync_active_takes();
        let clip = project.clip(track, clip_id).unwrap();
        assert_eq!(clip.takes[0].notes, clip.notes);
        assert!(clip.takes[1].notes.is_empty(), "other takes untouched");
        // Switching away and back keeps the edit.
        assert!(project.set_midi_clip_take(track, clip_id, 1));
        assert!(project.set_midi_clip_take(track, clip_id, 0));
        assert_eq!(project.clip(track, clip_id).unwrap().notes.len(), 3);
        assert_ne!(synced_before, project.clone());

        // Idempotent and copy-free once synced.
        let before = project.clone();
        project.sync_active_takes();
        assert!(crate::Shared::ptr_eq(&project.tracks[0], &before.tracks[0]));
    }

    #[test]
    fn audio_active_take_mirrors_slip_and_relink() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Vox", "take1.wav", 0, 960)
            .unwrap();
        {
            let clip = project.audio_clip_mut(track, id).unwrap();
            clip.takes = vec![
                AudioTake {
                    recording_gaps: Vec::new(),
                    recording_errors: 0,
                    name: "1".into(),
                    file_path: "take1.wav".into(),
                    offset_secs: 0.0,
                },
                AudioTake {
                    recording_gaps: Vec::new(),
                    recording_errors: 0,
                    name: "2".into(),
                    file_path: "take2.wav".into(),
                    offset_secs: 0.0,
                },
            ];
            clip.offset_secs = 0.25;
            clip.file_path = "moved/take1.wav".into();
            clip.active_take = 7;
        }
        project.sync_active_takes();
        let clip = project.audio_clip(track, id).unwrap();
        assert_eq!(clip.active_take, 1, "clamped into range");
        assert_eq!(clip.takes[1].file_path, "moved/take1.wav");
        assert_eq!(clip.takes[1].offset_secs, 0.25);
        assert_eq!(clip.takes[0].file_path, "take1.wav");
    }

    #[test]
    fn left_trim_keeps_alternate_takes() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip_id = project.tracks[0].clips[0].id;
        let clip = project.clip_mut(track, clip_id).unwrap();
        let alt = clip.notes.clone();
        clip.takes = vec![
            MidiTake {
                name: "A".into(),
                notes: clip.notes.clone(),
                control_events: Vec::new(),
            },
            MidiTake {
                name: "B".into(),
                notes: alt.clone(),
                control_events: Vec::new(),
            },
        ];
        clip.trim_left(1_920);
        assert_eq!(clip.takes.len(), 2, "takes survive a left trim");
        // Take B shifted by the trim: nothing before the new start.
        let first = alt
            .iter()
            .filter(|n| n.start_tick >= 1_920)
            .map(|n| n.start_tick - 1_920)
            .min();
        assert_eq!(
            clip.takes[1].notes.iter().map(|n| n.start_tick).min(),
            first
        );
        assert!(
            clip.takes[1]
                .notes
                .iter()
                .all(|n| n.end_tick() <= clip.length_ticks)
        );
        assert_eq!(
            clip.takes[0].notes, clip.notes,
            "active take mirrors the clip"
        );
    }

    /// Builds a clip with `take_count` takes whose active take mirrors the
    /// clip (shared IDs, the normal state after recording), with a
    /// controller point so both collections are exercised.
    fn project_with_takes(take_count: usize, active: usize) -> (Project, u64, u64) {
        use crate::model::MidiControlKind;
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip_id = project.tracks[0].clips[0].id;
        project
            .add_control_point(track, clip_id, MidiControlKind::ControlChange(1), 0, 64)
            .unwrap();
        let mut next = project.next_id;
        let clip = project.clip_mut(track, clip_id).unwrap();
        let mut takes = Vec::new();
        for index in 0..take_count {
            let (notes, control_events) = if index == active {
                (clip.notes.clone(), clip.control_events.clone())
            } else {
                // Inactive takes own distinct IDs.
                let mut notes = clip.notes.clone();
                for note in &mut notes {
                    note.id = next;
                    next += 1;
                }
                let mut controls = clip.control_events.clone();
                for point in &mut controls {
                    point.id = next;
                    next += 1;
                }
                (notes, controls)
            };
            takes.push(MidiTake {
                name: format!("Take {}", index + 1),
                notes,
                control_events,
            });
        }
        clip.takes = takes;
        clip.active_take = active;
        project.next_id = next;
        (project, track, clip_id)
    }

    #[test]
    fn valid_midi_takes_load_without_repair_notes() {
        for (count, active) in [(1, 0), (2, 0), (2, 1), (4, 2)] {
            let (project, track, clip_id) = project_with_takes(count, active);
            let original_clip = project.clip(track, clip_id).unwrap().clone();
            let (clean, notes) = project.sanitized_with_report();
            assert!(
                notes.is_empty(),
                "{count} takes / active {active}: spurious repair notes {notes:?}"
            );
            let clip = clean.clip(track, clip_id).unwrap();
            assert_eq!(clip.notes, original_clip.notes, "note IDs preserved");
            assert_eq!(clip.control_events, original_clip.control_events);
            assert_eq!(clip.takes, original_clip.takes, "takes untouched");
            assert_eq!(
                clip.takes[active].notes, clip.notes,
                "shared-ID mirror kept"
            );
        }
    }

    #[test]
    fn json_round_trip_of_take_clip_reports_nothing() {
        let (project, _, _) = project_with_takes(3, 1);
        let json = project.to_json_pretty().unwrap();
        let loaded: Project = serde_json::from_str(&json).unwrap();
        let (_, notes) = loaded.sanitized_with_report();
        assert!(notes.is_empty(), "{notes:?}");
    }

    #[test]
    fn out_of_range_active_take_is_clamped_before_repair() {
        // Active index past the end: the last take is the mirror and must
        // be treated as active (no repair), not as a duplicate.
        let (mut project, track, clip_id) = project_with_takes(3, 2);
        project.clip_mut(track, clip_id).unwrap().active_take = 99;
        let (clean, notes) = project.sanitized_with_report();
        assert!(notes.is_empty(), "{notes:?}");
        let clip = clean.clip(track, clip_id).unwrap();
        assert_eq!(clip.active_take, 2);
        assert_eq!(clip.takes[2].notes, clip.notes);
    }

    #[test]
    fn genuinely_duplicated_inactive_take_ids_are_still_repaired() {
        let (mut project, track, clip_id) = project_with_takes(2, 0);
        {
            let clip = project.clip_mut(track, clip_id).unwrap();
            // Corrupt: inactive take reuses the clip's IDs.
            clip.takes[1].notes = clip.notes.clone();
        }
        let (clean, notes) = project.sanitized_with_report();
        assert!(
            notes.iter().any(|n| n.contains("zero/duplicate")),
            "{notes:?}"
        );
        let clip = clean.clip(track, clip_id).unwrap();
        for note in &clip.takes[1].notes {
            assert!(clip.notes.iter().all(|n| n.id != note.id));
        }
    }
}
