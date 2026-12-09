use daw_core::{MidiControlPoint, MidiNote, Project};

use crate::SelectedClip;

impl SelectedClip {
    pub(crate) fn bounds(self, project: &Project, track: u64) -> Option<(u64, u64)> {
        if project.track(track)?.is_frozen() {
            return None;
        }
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
        // Return tracks take no clips (they play their sends).
        let Some(destination) = project
            .tracks
            .iter()
            .position(|track| track.id == target && track.accepts_clips())
        else {
            return false;
        };
        let tempo = project.tempo_map();
        let Some(origin) = project.track_mut(source).filter(|t| t.accepts_clips()) else {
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
                clip.retime(&tempo, &tempo, tick);
                project.tracks[destination].audio_clips.push(clip);
            }
        }
        true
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
                let source_clip = right.clone();
                right.id = project.allocate_id();
                right.start_tick = tick;
                right.length_ticks = length - cut;
                right.trimmed_notes.clear();
                right.offset_ticks = 0;
                // Looped clips store one pattern cycle: unroll it across the
                // full length first so both halves materialize every repeat
                // (the halves themselves are unlooped). Repeat occurrences
                // get fresh ids so no two notes share one.
                let looped = source_clip.looped;
                let cycle = source_clip.loop_cycle_ticks();
                let full_notes = if looped {
                    unrolled_notes(&source_clip.notes, cycle, length, &mut || {
                        project.allocate_id()
                    })
                } else {
                    source_clip.notes.clone()
                };
                let full_controls = if looped {
                    unrolled_controls(&source_clip.control_events, cycle, length, &mut || {
                        project.allocate_id()
                    })
                } else {
                    source_clip.control_events.clone()
                };
                right.notes = notes_in_range(&full_notes, cut, length);
                for note in &mut right.notes {
                    note.id = project.allocate_id();
                }
                right.control_events = control_points_in_range(&full_controls, cut, length);
                for point in &mut right.control_events {
                    point.id = project.allocate_id();
                }
                // Takes split with the clip so each half can comp independently.
                for (take, source_take) in right.takes.iter_mut().zip(&source_clip.takes) {
                    let take_notes = if looped {
                        unrolled_notes(&source_take.notes, cycle, length, &mut || {
                            project.allocate_id()
                        })
                    } else {
                        source_take.notes.clone()
                    };
                    let take_controls = if looped {
                        unrolled_controls(&source_take.control_events, cycle, length, &mut || {
                            project.allocate_id()
                        })
                    } else {
                        source_take.control_events.clone()
                    };
                    take.notes = notes_in_range(&take_notes, cut, length);
                    take.control_events = control_points_in_range(&take_controls, cut, length);
                }
                right.looped = false;
                right.loop_length_ticks = None;
                right.reassign_note_ids(|| project.allocate_id());
                // Precompute the left takes' slices before borrowing the
                // clip mutably (unrolling needs fresh-id allocation).
                let left_takes: Vec<(Vec<MidiNote>, Vec<MidiControlPoint>)> = source_clip
                    .takes
                    .iter()
                    .map(|source_take| {
                        let take_notes = if looped {
                            unrolled_notes(&source_take.notes, cycle, length, &mut || {
                                project.allocate_id()
                            })
                        } else {
                            source_take.notes.clone()
                        };
                        let take_controls = if looped {
                            unrolled_controls(
                                &source_take.control_events,
                                cycle,
                                length,
                                &mut || project.allocate_id(),
                            )
                        } else {
                            source_take.control_events.clone()
                        };
                        (
                            notes_in_range(&take_notes, 0, cut),
                            control_points_in_range(&take_controls, 0, cut),
                        )
                    })
                    .collect();
                let left = project.clip_mut(track, id)?;
                left.length_ticks = cut;
                left.looped = false;
                left.loop_length_ticks = None;
                left.notes = notes_in_range(&full_notes, 0, cut);
                left.control_events = control_points_in_range(&full_controls, 0, cut);
                for (take, (notes, controls)) in left.takes.iter_mut().zip(left_takes) {
                    take.notes = notes;
                    take.control_events = controls;
                }
                let selected = Self::Midi(right.id);
                project.track_mut(track)?.clips.push(right);
                Some(selected)
            }
            Self::Audio(id) => {
                let mut right = project.audio_clip(track, id)?.clone();
                right.id = project.allocate_id();
                right.start_tick = tick;
                let tempo = project.tempo_map();
                // Looped clips repeat one source window: the right half's
                // offset advances only within the cycle (modulo), not by
                // the full multi-cycle delta. Halves are unlooped slices.
                let delta_secs = if right.looped {
                    let cycle = right.loop_cycle_ticks();
                    let within = (tick - start) % cycle.max(1);
                    source_seconds(&right, &tempo, start, start + within)
                } else {
                    source_seconds(&right, &tempo, start, tick)
                };
                right.offset_secs += delta_secs;
                right.looped = false;
                right.loop_length_ticks = None;
                // Takes ride the same slip so switching stays aligned.
                for take in &mut right.takes {
                    take.offset_secs += delta_secs;
                }
                // Each half keeps only the fade at its outer edge.
                right.fade_in_ticks = 0;
                right.set_length_ticks(length - cut);
                let left = project.audio_clip_mut(track, id)?;
                left.fade_out_ticks = 0;
                left.looped = false;
                left.loop_length_ticks = None;
                left.set_length_ticks(cut);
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
                let tempo = project.tempo_map();
                let clip = project.audio_clip(track, id)?;
                if clip.follow_tempo {
                    let secs_per_tick = clip.source_duration_secs(&tempo) / length.max(1) as f64;
                    start.saturating_sub((clip.offset_secs / secs_per_tick).round() as u64)
                } else {
                    tempo.seconds_to_tick(tempo.tick_to_seconds(start) - clip.offset_secs)
                }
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
                clip.trim_left(next);
            }
            Self::Audio(id) => {
                let tempo = project.tempo_map();
                let clip = project.audio_clip_mut(track, id).unwrap();
                let elapsed = source_seconds(clip, &tempo, start.min(next), start.max(next));
                // Every take rides the same slip so switching stays aligned.
                if next > start {
                    clip.offset_secs += elapsed;
                    for take in &mut clip.takes {
                        take.offset_secs += elapsed;
                    }
                } else {
                    clip.offset_secs = (clip.offset_secs - elapsed).max(0.0);
                    for take in &mut clip.takes {
                        take.offset_secs = (take.offset_secs - elapsed).max(0.0);
                    }
                }
                clip.start_tick = next;
                clip.set_length_ticks(new_len);
            }
        }
        true
    }
}

fn source_seconds(
    clip: &daw_core::AudioClip,
    tempo: &daw_core::TempoMap,
    from: u64,
    to: u64,
) -> f64 {
    if clip.follow_tempo {
        clip.source_duration_secs(tempo) * (to - from) as f64 / clip.length_ticks.max(1) as f64
    } else {
        tempo.tick_to_seconds(to) - tempo.tick_to_seconds(from)
    }
}

fn control_points_in_range(
    points: &[MidiControlPoint],
    start: u64,
    end: u64,
) -> Vec<MidiControlPoint> {
    points
        .iter()
        .filter(|point| point.tick >= start && point.tick < end)
        .map(|point| MidiControlPoint {
            tick: point.tick - start,
            ..*point
        })
        .collect()
}

/// Materializes one loop cycle of notes across `[0, length)`: every
/// occurrence is clipped at the clip end; repeats past the first get
/// fresh ids from `allocate` so no two notes share an id.
fn unrolled_notes(
    notes: &[MidiNote],
    cycle: u64,
    length: u64,
    allocate: &mut impl FnMut() -> u64,
) -> Vec<MidiNote> {
    let mut out = Vec::new();
    let cycle = cycle.max(1);
    for note in notes {
        if note.start_tick >= cycle {
            continue;
        }
        let mut base = 0_u64;
        let mut first = true;
        while base < length {
            let occ_start = base + note.start_tick;
            if occ_start >= length {
                break;
            }
            let occ_end = occ_start
                .saturating_add(note.duration_ticks.max(1))
                .min(length);
            if occ_end > occ_start {
                out.push(MidiNote {
                    id: if first { note.id } else { allocate() },
                    start_tick: occ_start,
                    duration_ticks: occ_end - occ_start,
                    ..*note
                });
            }
            first = false;
            base += cycle;
        }
    }
    out.sort_by_key(|note| note.start_tick);
    out
}

/// Materializes one loop cycle of control points across `[0, length)`.
fn unrolled_controls(
    points: &[MidiControlPoint],
    cycle: u64,
    length: u64,
    allocate: &mut impl FnMut() -> u64,
) -> Vec<MidiControlPoint> {
    let mut out = Vec::new();
    let cycle = cycle.max(1);
    for point in points {
        if point.tick >= cycle {
            continue;
        }
        let mut base = 0_u64;
        let mut first = true;
        while base < length {
            let tick = base + point.tick;
            if tick >= length {
                break;
            }
            out.push(MidiControlPoint {
                id: if first { point.id } else { allocate() },
                tick,
                ..*point
            });
            first = false;
            base += cycle;
        }
    }
    out.sort_by_key(|point| point.tick);
    out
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
        let t2 = project.add_track("Track 2").unwrap();
        let c1 = project.add_clip(t1, "Verse", 1_920, 3_840).unwrap();
        let _ = project.add_note(t1, c1, 60, 100, 0, 1_920).unwrap();
        let _ = project.add_note(t1, c1, 64, 100, 1_920, 960).unwrap();

        // Cross-track move commits exact track & tick.
        assert!(SelectedClip::Midi(c1).move_to(&mut project, t1, t2, 3_840));
        assert!(project.clip(t1, c1).is_none());
        assert_eq!(project.clip(t2, c1).unwrap().start_tick, 3_840);

        // Duplicate places an independent copy immediately after.
        let [(_, SelectedClip::Midi(dup))] =
            crate::clipboard::duplicate_clips(&mut project, &[(t2, SelectedClip::Midi(c1))], false)
                [..]
        else {
            panic!("expected one MIDI clip");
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
        assert_eq!(project.clip(t2, right).unwrap().notes[0].start_tick, 0);
        assert_eq!(
            project.clip(t2, right).unwrap().notes[0].duration_ticks,
            960
        );
    }

    #[test]
    fn split_keeps_control_points_aligned_with_notes() {
        use daw_core::MidiControlKind;

        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let clip = project.add_clip(track, "Ctrl", 0, 3_840).unwrap();
        project.add_note(track, clip, 60, 100, 0, 960).unwrap();
        project
            .add_control_point(track, clip, MidiControlKind::ControlChange(64), 480, 127)
            .unwrap();
        project
            .add_control_point(track, clip, MidiControlKind::PitchBend, 2_400, 4096)
            .unwrap();

        let SelectedClip::Midi(right) = SelectedClip::Midi(clip)
            .split(&mut project, track, 1_920)
            .unwrap()
        else {
            panic!("expected MIDI clip");
        };
        let left_points: Vec<_> = project
            .clip(track, clip)
            .unwrap()
            .control_events
            .iter()
            .map(|p| (p.tick, p.kind, p.value))
            .collect();
        assert_eq!(
            left_points,
            vec![(480, MidiControlKind::ControlChange(64), 127)]
        );
        let right_points: Vec<_> = project
            .clip(track, right)
            .unwrap()
            .control_events
            .iter()
            .map(|p| (p.tick, p.kind, p.value))
            .collect();
        assert_eq!(right_points, vec![(480, MidiControlKind::PitchBend, 4096)]);
        // Right-half points carry fresh IDs.
        assert_ne!(
            project.clip(track, right).unwrap().control_events[0].id,
            project.clip(track, clip).unwrap().control_events[0].id
        );
    }

    #[test]
    fn split_copies_takes_to_both_halves_for_comping() {
        use daw_core::{MidiNote, MidiTake};

        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let clip = project.add_clip(track, "Comp", 0, 3_840).unwrap();
        let main_id = project.add_note(track, clip, 60, 100, 0, 480).unwrap();
        let alt_id = project.allocate_id();
        let main_notes = project.clip(track, clip).unwrap().notes.clone();
        project.clip_mut(track, clip).unwrap().takes = vec![
            MidiTake {
                name: "Take 1".to_owned(),
                notes: main_notes,
                control_events: Vec::new(),
            },
            MidiTake {
                name: "Take 2".to_owned(),
                notes: vec![MidiNote {
                    id: alt_id,
                    pitch: 62,
                    velocity: 100,
                    start_tick: 2_880,
                    duration_ticks: 480,
                }],
                control_events: Vec::new(),
            },
        ];

        let SelectedClip::Midi(right) = SelectedClip::Midi(clip)
            .split(&mut project, track, 1_920)
            .unwrap()
        else {
            panic!("expected MIDI clip");
        };
        let left = project.clip(track, clip).unwrap();
        let right_clip = project.clip(track, right).unwrap();
        assert_eq!(left.takes.len(), 2);
        assert_eq!(right_clip.takes.len(), 2);
        // Take 2 lives only in the right half, rebased to its local ticks.
        assert!(left.takes[1].notes.is_empty());
        assert_eq!(right_clip.takes[1].notes.len(), 1);
        assert_eq!(
            (
                right_clip.takes[1].notes[0].start_tick,
                right_clip.takes[1].notes[0].pitch
            ),
            (960, 62)
        );
        // IDs are fresh on the right half (no collision with the left).
        assert_ne!(right_clip.takes[1].notes[0].id, alt_id);
        // Each half can switch takes independently.
        assert!(project.set_midi_clip_take(track, right, 1));
        assert_eq!(project.clip(track, right).unwrap().notes[0].pitch, 62);
        assert_eq!(project.clip(track, clip).unwrap().active_take, 0);
        let _ = main_id;
    }

    #[test]
    fn split_looped_midi_materializes_repeats_in_both_halves() {
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let clip = project.add_clip(track, "Loop", 0, 3_840).unwrap();
        project.add_note(track, clip, 60, 100, 0, 240).unwrap();
        project.add_note(track, clip, 64, 100, 960, 240).unwrap();
        {
            let c = project.clip_mut(track, clip).unwrap();
            c.looped = true;
            c.loop_length_ticks = Some(1_920);
        }
        let SelectedClip::Midi(right) = SelectedClip::Midi(clip)
            .split(&mut project, track, 1_920)
            .unwrap()
        else {
            panic!("expected MIDI clip");
        };
        let left = project.clip(track, clip).unwrap();
        let right_clip = project.clip(track, right).unwrap();
        assert!(!left.looped && !right_clip.looped, "halves are unlooped");
        assert_eq!(left.notes.len(), 2, "first cycle in the left half");
        assert_eq!(right_clip.notes.len(), 2, "second cycle materialized right");
        assert_eq!(
            right_clip
                .notes
                .iter()
                .map(|n| (n.start_tick, n.pitch))
                .collect::<Vec<_>>(),
            vec![(0, 60), (960, 64)]
        );
        let mut ids: Vec<u64> = left
            .notes
            .iter()
            .chain(right_clip.notes.iter())
            .map(|n| n.id)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 4, "repeat occurrences get unique ids");
    }

    #[test]
    fn split_looped_audio_offsets_by_cycle_modulo_and_unloops() {
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "Loop", "loop.wav", 0, 3_840)
            .unwrap();
        {
            let c = project.audio_clip_mut(track, clip).unwrap();
            c.looped = true;
            c.loop_length_ticks = Some(1_920);
            c.duration_secs = Some(2.0);
        }
        let SelectedClip::Audio(right) = SelectedClip::Audio(clip)
            .split(&mut project, track, 2_880)
            .unwrap()
        else {
            panic!("expected Audio clip");
        };
        let right_clip = project.audio_clip(track, right).unwrap();
        assert!(!right_clip.looped && right_clip.loop_length_ticks.is_none());
        // 2880 ticks into a 1920-tick cycle = 960 ticks in: 0.5 s at 120 BPM.
        assert!(
            (right_clip.offset_secs - 0.5).abs() < 1e-9,
            "offset advances within the cycle only, got {}",
            right_clip.offset_secs
        );
    }

    #[test]
    fn trim_start_shifts_every_take_offset() {
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "Take", "take.wav", 0, 3_840)
            .unwrap();
        {
            let c = project.audio_clip_mut(track, clip).unwrap();
            c.offset_secs = 0.0;
            c.takes = vec![
                daw_core::AudioTake {
                    name: "T1".to_owned(),
                    file_path: "take.wav".to_owned(),
                    offset_secs: 0.1,
                },
                daw_core::AudioTake {
                    name: "T2".to_owned(),
                    file_path: "take.wav".to_owned(),
                    offset_secs: 0.2,
                },
            ];
            c.active_take = 0;
        }
        assert!(SelectedClip::Audio(clip).trim_start(&mut project, track, 960));
        let c = project.audio_clip(track, clip).unwrap();
        assert!((c.offset_secs - 0.5).abs() < 1e-9);
        assert!((c.takes[0].offset_secs - 0.6).abs() < 1e-9);
        assert!((c.takes[1].offset_secs - 0.7).abs() < 1e-9);
    }
}
