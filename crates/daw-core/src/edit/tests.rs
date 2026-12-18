//! Tests for the shared edit/undo rules: one test per row of the
//! [`EditLog`] rules table, plus a randomized sequence test.

use super::*;
use crate::model::Project;

const KNOB: GestureKey = GestureKey::new("knob");
const WINDOW: GestureKey = GestureKey::new("window");

fn demo() -> Project {
    Project::demo_4bar()
}

/// Runs `f` as one immediate command, like a host's edit funnel.
fn command(
    log: &mut EditLog,
    project: &mut Project,
    f: impl FnOnce(&mut Project),
) -> CommitOutcome {
    let before = project.clone();
    f(project);
    log.commit(&before, project, CommitKind::Immediate, None)
}

/// Pushes enough notes into the first clip to exceed the compiled
/// note-event budget the save path and the loader enforce.
fn overfill(project: &mut Project) {
    let track = project.tracks[0].id;
    let clip_id = project.tracks[0].clips[0].id;
    let template = project.tracks[0].clips[0].notes[0];
    let count = crate::MAX_COMPILED_NOTE_EVENTS / 2 + 1;
    let mut next = project.next_id;
    let clip = project.clip_mut(track, clip_id).unwrap();
    clip.looped = false;
    for i in 0..count {
        let mut note = template;
        note.id = next;
        next += 1;
        note.start_tick = (i as u64) % clip.length_ticks;
        clip.notes.push(note);
    }
    project.next_id = next;
}

fn undo_all(log: &mut EditLog, mut project: Project) -> Project {
    while let Some(prev) = log.undo_project(&project) {
        project = prev;
    }
    project
}

#[test]
fn sync_flags_combine_and_test() {
    let mut s = EditSync::SEQUENCE | EditSync::AUDIO;
    assert!(s.contains(EditSync::SEQUENCE));
    assert!(s.contains(EditSync::AUDIO));
    assert!(!s.contains(EditSync::CLAP));
    assert!(EditSync::PLUGINS.contains(EditSync::CLAP));
    assert!(!EditSync::NONE.contains(EditSync::NONE));
    assert!(EditSync::NONE.is_empty());
    s.merge(EditSync::TEMPO);
    assert!(s.contains(EditSync::TEMPO));
}

#[test]
fn change_checks_ignore_playback_and_count_ab_slots_only_for_undo() {
    let a = demo();
    let mut b = a.clone();
    b.transport.playing = true;
    b.transport.playhead_tick = 9_600;
    assert!(!unsaved_change(&a, &b), "playback is not a change");
    assert!(!undoable_change(&a, &b));
    b.master_volume = 0.3;
    assert!(unsaved_change(&a, &b));
    assert!(undoable_change(&a, &b));

    let mut ab = a.clone();
    ab.device_comparisons.insert(
        (1, 2),
        crate::model::DeviceComparison {
            plugin_id: "p".to_owned(),
            bundle_path: "b".to_owned(),
            active_b: true,
            inactive: std::sync::Arc::from(vec![1_u8]),
        },
    );
    assert!(!unsaved_change(&a, &ab), "A/B slots are never saved");
    assert!(undoable_change(&a, &ab), "but an A/B capture can be undone");
}

#[test]
fn a_command_is_one_step_and_an_unchanged_command_none() {
    let mut log = EditLog::default();
    let mut project = demo();
    let outcome = command(&mut log, &mut project, |p| p.master_volume = 0.5);
    assert_eq!(outcome, CommitOutcome::Recorded);
    assert_eq!(log.undo_len(), 1);
    let outcome = command(&mut log, &mut project, |p| {
        p.transport.playhead_tick = 4_800;
    });
    assert_eq!(outcome, CommitOutcome::Unchanged);
    assert_eq!(log.undo_len(), 1);
}

#[test]
fn several_commands_in_one_frame_are_one_step_each_in_order() {
    let mut log = EditLog::default();
    let mut project = demo();
    let original = project.clone();
    log.begin_frame(Some(project.clone()));
    command(&mut log, &mut project, |p| {
        p.add_marker(0);
    });
    command(&mut log, &mut project, |p| p.master_volume = 0.5);
    // A widget edit in the same frame after both commands.
    project.tracks[0].volume = 0.25;
    log.commit_frame(&mut project, false, true);
    assert_eq!(log.undo_len(), 3, "marker, master volume, fader");
    let step1 = log.undo_project(&project).unwrap();
    assert_eq!(step1.tracks[0].volume, original.tracks[0].volume);
    assert_eq!(step1.master_volume, 0.5, "fader undone alone");
    let step2 = log.undo_project(&step1).unwrap();
    assert_eq!(step2.master_volume, original.master_volume);
    assert_eq!(step2.markers.len(), 1);
    let step3 = log.undo_project(&step2).unwrap();
    assert!(!unsaved_change(&step3, &original));
}

#[test]
fn a_command_after_a_same_frame_widget_edit_keeps_both_steps() {
    let mut log = EditLog::default();
    let mut project = demo();
    let original = project.clone();
    log.begin_frame(Some(project.clone()));
    project.tracks[0].volume = 0.25; // widget edit first
    command(&mut log, &mut project, |p| p.master_volume = 0.5);
    log.commit_frame(&mut project, false, true);
    assert_eq!(log.undo_len(), 2);
    let step1 = log.undo_project(&project).unwrap();
    assert_eq!(step1.master_volume, original.master_volume);
    assert_eq!(step1.tracks[0].volume, 0.25, "fader edit survives");
    let step2 = log.undo_project(&step1).unwrap();
    assert_eq!(step2.tracks[0].volume, original.tracks[0].volume);
}

#[test]
fn a_drag_is_one_step_at_release_and_a_round_trip_drag_none() {
    let mut log = EditLog::default();
    let mut project = demo();
    let start = project.tracks[0].volume;
    for volume in [0.6, 0.4, 0.25] {
        log.begin_frame(Some(project.clone()));
        project.tracks[0].volume = volume;
        log.commit_frame(&mut project, true, false);
        assert!(log.dragging());
    }
    log.begin_frame(Some(project.clone()));
    let release = log.commit_frame(&mut project, false, false);
    assert!(release.dirty_may_have_changed);
    assert!(!log.dragging());
    assert_eq!(log.undo_len(), 1);

    // A drag that ends where it started records nothing.
    for pan in [-0.5, 0.0] {
        log.begin_frame(Some(project.clone()));
        project.tracks[0].pan = pan;
        log.commit_frame(&mut project, true, false);
    }
    log.begin_frame(Some(project.clone()));
    log.commit_frame(&mut project, false, false);
    assert_eq!(log.undo_len(), 1);

    let reverted = log.undo_project(&project).unwrap();
    assert_eq!(reverted.tracks[0].volume, start);
}

#[test]
fn commands_during_a_drag_fold_into_the_drag() {
    let mut log = EditLog::default();
    let mut project = demo();
    log.begin_frame(Some(project.clone()));
    project.tracks[0].volume = 0.6;
    log.commit_frame(&mut project, true, false);
    log.begin_frame(Some(project.clone()));
    assert!(command(&mut log, &mut project, |p| p.master_volume = 0.2).is_recorded());
    log.commit_frame(&mut project, true, false);
    log.begin_frame(Some(project.clone()));
    log.commit_frame(&mut project, false, false);
    assert_eq!(
        log.undo_len(),
        1,
        "one step for the drag and what happened during it"
    );
}

#[test]
fn end_drag_records_the_drag_now() {
    let mut log = EditLog::default();
    let mut project = demo();
    log.begin_frame(Some(project.clone()));
    project.tracks[0].volume = 0.1;
    log.commit_frame(&mut project, true, false);
    assert!(log.end_drag(&project));
    assert!(!log.dragging());
    assert!(!log.end_drag(&project), "nothing left to end");
    assert_eq!(log.undo_len(), 1);
}

#[test]
fn undo_or_redo_during_a_drag_records_the_drag_first() {
    let mut log = EditLog::default();
    let mut project = demo();
    let start = project.tracks[0].volume;
    log.begin_frame(Some(project.clone()));
    project.tracks[0].volume = 0.1;
    log.commit_frame(&mut project, true, false);
    assert!(log.redo(&project).is_none(), "nothing to redo");
    assert!(!log.dragging());
    assert_eq!(log.undo_len(), 1, "the drag kept its step");
    let undone = log.undo(&project).unwrap();
    assert_eq!(undone.project.tracks[0].volume, start);

    // After an undo, a new drag makes the old redo step stale.
    project = undone.project;
    log.begin_frame(Some(project.clone()));
    project.tracks[0].pan = 0.5;
    log.commit_frame(&mut project, true, false);
    assert!(
        log.redo(&project).is_none(),
        "the drag replaced what redo held"
    );
    assert_eq!(project.tracks[0].pan, 0.5);
}

#[test]
fn a_param_gesture_during_a_drag_folds_into_the_drag() {
    let mut log = EditLog::default();
    let mut project = demo();
    let original = project.clone();
    log.begin_frame(Some(project.clone()));
    project.tracks[0].volume = 0.1;
    log.commit_frame(&mut project, true, false);
    assert!(log.begin_param_gesture(KNOB, &project));
    project.tracks[0].muted = true;
    log.record_pending_change(&project, Some("Co-Producer: params"));
    assert_eq!(log.undo_len(), 0, "nothing lands mid-drag");
    // A take splits the drag; undoing everything still reaches the start.
    let before = project.clone();
    project.add_marker(0);
    log.commit(&before, &mut project, CommitKind::RecordedTake, None);
    log.end_param_gesture(KNOB);
    log.begin_frame(Some(project.clone()));
    log.commit_frame(&mut project, false, false);
    let start = undo_all(&mut log, project);
    assert!(!unsaved_change(&start, &original));
}

#[test]
fn undo_and_redo_abandon_an_open_param_gesture() {
    let mut log = EditLog::default();
    let mut project = demo();
    command(&mut log, &mut project, |p| p.master_volume = 0.5);
    assert!(log.begin_param_gesture(KNOB, &project));
    let step = log.undo(&project).unwrap();
    assert!(log.param_gesture().is_none());
    project = step.project;
    assert!(log.begin_param_gesture(WINDOW, &project));
    log.redo(&project);
    assert!(log.param_gesture().is_none());
}

#[test]
fn an_automation_batch_is_one_step_and_a_command_splits_it() {
    let mut log = EditLog::default();
    let mut project = demo();
    let original = project.clone();
    assert!(log.begin_batch(project.clone()));
    assert!(!log.begin_batch(project.clone()), "already open");
    project.tracks[0].volume_automation.enabled = true;
    log.note_batch_change(true);
    // A command while the batch is still writing.
    command(&mut log, &mut project, |p| p.master_volume = 0.4);
    assert!(log.batch_open());
    project.tracks[0].pan_automation.enabled = true;
    log.note_batch_change(true);
    assert!(matches!(
        log.end_batch(&mut project),
        BatchEnd::Committed(CommitOutcome::Recorded)
    ));
    assert!(!log.batch_open());
    assert_eq!(log.undo_len(), 3, "batch so far, command, rest of batch");
    let a = log.undo_project(&project).unwrap();
    assert!(!a.tracks[0].pan_automation.enabled);
    assert_eq!(a.master_volume, 0.4);
    let b = log.undo_project(&a).unwrap();
    assert_eq!(b.master_volume, original.master_volume);
    assert!(b.tracks[0].volume_automation.enabled);
    let c = log.undo_project(&b).unwrap();
    assert!(!unsaved_change(&c, &original));
}

#[test]
fn an_unchanged_or_discarded_batch_records_nothing() {
    let mut log = EditLog::default();
    let mut project = demo();
    assert_eq!(log.end_batch(&mut project), BatchEnd::NotOpen);
    log.begin_batch(project.clone());
    assert_eq!(log.end_batch(&mut project), BatchEnd::Unchanged);
    log.begin_batch(project.clone());
    project.master_volume = 0.1;
    log.note_batch_change(true);
    log.discard_batch();
    assert!(!log.batch_open());
    assert_eq!(log.undo_len(), 0);
}

#[test]
fn a_recorded_take_splits_a_held_drag() {
    let mut log = EditLog::default();
    let mut project = demo();
    let original = project.clone();
    log.begin_frame(Some(project.clone()));
    project.tracks[0].volume = 0.5;
    log.commit_frame(&mut project, true, false);
    // The take lands mid-drag.
    let before = project.clone();
    project.add_marker(1_920);
    assert!(
        log.commit(&before, &mut project, CommitKind::RecordedTake, None)
            .is_recorded()
    );
    log.begin_frame(Some(project.clone()));
    project.tracks[0].volume = 0.2;
    log.commit_frame(&mut project, true, false);
    log.begin_frame(Some(project.clone()));
    log.commit_frame(&mut project, false, false);
    assert_eq!(log.undo_len(), 3, "drag after, take, drag before");
    let a = log.undo_project(&project).unwrap();
    assert_eq!(a.tracks[0].volume, 0.5);
    assert_eq!(a.markers.len(), 1);
    let b = log.undo_project(&a).unwrap();
    assert!(b.markers.is_empty());
    assert_eq!(b.tracks[0].volume, 0.5);
    let c = log.undo_project(&b).unwrap();
    assert_eq!(c.tracks[0].volume, original.tracks[0].volume);
}

#[test]
fn an_edit_that_makes_the_project_unsaveable_is_rolled_back_whole() {
    let mut log = EditLog::default();
    let mut project = demo();
    let original = project.clone();
    let outcome = command(&mut log, &mut project, |p| {
        p.master_volume = 0.5;
        overfill(p);
    });
    assert!(matches!(outcome, CommitOutcome::Rejected(_)));
    assert!(log.last_edit_rejected());
    assert!(!unsaved_change(&project, &original), "no part remains");
    assert_eq!(log.undo_len(), 0);

    // Widget edits get the same guard at frame end.
    log.begin_frame(Some(project.clone()));
    overfill(&mut project);
    let frame = log.commit_frame(&mut project, false, true);
    assert!(frame.rejected.is_some());
    assert!(!unsaved_change(&project, &original));
    assert_eq!(log.undo_len(), 0);

    // The next good edit clears the flag.
    command(&mut log, &mut project, |p| p.master_volume = 0.7);
    assert!(!log.last_edit_rejected());
}

#[test]
fn a_recorded_take_is_kept_past_the_budget() {
    let mut log = EditLog::default();
    let mut project = demo();
    let before = project.clone();
    overfill(&mut project);
    let outcome = log.commit(&before, &mut project, CommitKind::RecordedTake, None);
    assert_eq!(outcome, CommitOutcome::Recorded);
    assert!(project.validate_loop_budgets().is_err());
    // Shrinking an already over-budget project is allowed.
    let outcome = command(&mut log, &mut project, |p| {
        p.tracks[0].clips[0].notes.truncate(10);
    });
    assert_eq!(outcome, CommitOutcome::Recorded);
}

#[test]
fn the_same_snapshot_twice_is_recorded_once() {
    let mut log = EditLog::default();
    let mut project = demo();
    let before = project.clone();
    project.master_volume = 0.5;
    log.commit(&before, &mut project, CommitKind::Immediate, None);
    log.record_pending_change(&before, None);
    assert_eq!(log.undo_len(), 1);
}

#[test]
fn undo_and_redo_keep_live_playback() {
    let mut log = EditLog::default();
    let mut project = demo();
    command(&mut log, &mut project, |p| p.transport.bpm = 140.0);
    project.transport.playing = true;
    project.transport.playhead_tick = 7_680;
    let undone = log.undo(&project).unwrap();
    assert_eq!(undone.project.transport.bpm, 120.0);
    assert!(undone.project.transport.playing);
    assert_eq!(undone.project.transport.playhead_tick, 7_680);
    assert_eq!(undone.label, "Change Tempo");
    let redone = log.redo(&undone.project).unwrap();
    assert_eq!(redone.project.transport.bpm, 140.0);
    assert_eq!(redone.project.transport.playhead_tick, 7_680);
    assert_eq!(redone.label, "Change Tempo");
}

#[test]
fn explicit_labels_win_over_guessed_ones_through_undo_and_redo() {
    let mut log = EditLog::default();
    let mut project = demo();
    let before = project.clone();
    project.master_volume = 0.2;
    log.commit(
        &before,
        &mut project,
        CommitKind::Immediate,
        Some("Co-Producer: mix"),
    );
    command(&mut log, &mut project, |p| p.transport.bpm = 100.0);
    assert_eq!(
        log.undo_labels(&project),
        vec!["Co-Producer: mix".to_owned(), "Change Tempo".to_owned()]
    );
    let a = log.undo(&project).unwrap();
    let b = log.undo(&a.project).unwrap();
    assert_eq!(b.label, "Co-Producer: mix");
    assert_eq!(
        log.redo_labels(&b.project),
        vec!["Co-Producer: mix".to_owned(), "Change Tempo".to_owned()]
    );
    let c = log.redo(&b.project).unwrap();
    assert_eq!(c.label, "Co-Producer: mix");
    assert_eq!(
        log.undo_labels(&c.project),
        vec!["Co-Producer: mix".to_owned()]
    );
}

#[test]
fn pending_changes_are_undoable_and_unsaved() {
    let mut log = EditLog::default();
    let project = demo();
    log.reset(&project, false);
    assert!(!log.is_dirty());
    log.record_pending_change(&project, Some("Co-Producer: params"));
    assert!(log.is_dirty());
    assert!(log.can_undo());
    assert_eq!(
        log.undo_labels(&project),
        vec!["Co-Producer: params".to_owned()]
    );
}

#[test]
fn unsaved_state_follows_the_saved_baseline() {
    let mut log = EditLog::default();
    let mut project = demo();
    log.reset(&project, false);
    assert!(!log.is_dirty());
    command(&mut log, &mut project, |p| p.master_volume = 0.1);
    assert!(!log.refresh_dirty(&project));
    assert!(log.is_dirty());
    project = log.undo_project(&project).unwrap();
    assert!(log.refresh_dirty(&project), "back to the saved state");
    assert!(!log.is_dirty());

    // A background save: the project moved on while it ran.
    let saved = project.clone();
    project.master_volume = 0.9;
    log.mark_saved(saved, &project);
    assert!(log.is_dirty());
    log.mark_saved(project.clone(), &project);
    assert!(!log.is_dirty());

    log.forget_saved();
    assert!(log.is_dirty());
    assert!(log.saved().is_none());
    log.refresh_dirty(&project);
    assert!(log.is_dirty(), "no baseline: always unsaved");

    log.mark_clean();
    assert!(!log.is_dirty());
    log.mark_unsaved();
    assert!(log.is_dirty());
}

#[test]
fn reset_starts_a_new_document() {
    let mut log = EditLog::default();
    let mut project = demo();
    command(&mut log, &mut project, |p| p.master_volume = 0.1);
    log.begin_frame(Some(project.clone()));
    project.tracks[0].volume = 0.4;
    log.commit_frame(&mut project, true, false);
    log.begin_param_gesture(KNOB, &project);
    log.reset(&project, true);
    assert_eq!(log.undo_len(), 0);
    assert!(!log.can_redo());
    assert!(!log.dragging());
    assert!(log.param_gesture().is_none());
    assert!(log.is_dirty());
    assert!(log.saved().is_none());
}

#[test]
fn queued_syncs_coalesce_until_taken() {
    let mut log = EditLog::default();
    log.queue_sync(EditSync::SEQUENCE);
    log.queue_sync(EditSync::SEQUENCE | EditSync::AUDIO);
    assert_eq!(log.queued_sync(), EditSync::SEQUENCE | EditSync::AUDIO);
    assert_eq!(log.take_queued_sync(), EditSync::SEQUENCE | EditSync::AUDIO);
    assert!(log.queued_sync().is_empty());
}

#[test]
fn rebase_frame_only_moves_an_open_frame() {
    let mut log = EditLog::default();
    let mut project = demo();
    log.rebase_frame(&project);
    assert!(log.frame_before().is_none(), "no frame, nothing to rebase");
    log.begin_frame(Some(project.clone()));
    project.master_volume = 0.3;
    log.rebase_frame(&project);
    assert_eq!(log.frame_before().unwrap().master_volume, 0.3);
}

/// Random edits, drags, knob gestures, batches, takes, undos and redos.
/// Undoing everything must return the starting project, redoing
/// everything the final one, and the unsaved flag must always match the
/// comparison with the saved baseline.
#[test]
fn random_sequences_undo_and_redo_end_to_end() {
    let seeds = [
        0x1234_5678_u32,
        0x0bad_cafe,
        0x5eed_0001,
        0xfeed_f00d,
        0x0000_0042,
        0xdead_beef,
        0x1357_9bdf,
        0x2468_ace0,
    ];
    for seed in seeds {
        let mut state = seed;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        let mut log = EditLog::default();
        let mut project = demo();
        let original = project.clone();
        log.reset(&project, false);
        let mut drag_open = false;
        let mut deepest = 0;
        for step in 0..120 {
            let r = next();
            let value = (r % 100) as f32 / 100.0;
            match r % 11 {
                0 => {
                    command(&mut log, &mut project, |p| {
                        p.add_marker(u64::from(r % 10_000));
                    });
                }
                1 => {
                    command(&mut log, &mut project, |p| p.master_volume = value);
                }
                2 => {
                    command(&mut log, &mut project, |p| {
                        let _ = p.add_track(format!("T{r}"));
                    });
                }
                3 | 4 => {
                    // One frame of a widget drag (or its release).
                    log.begin_frame(Some(project.clone()));
                    let hold = r % 3 != 0;
                    if hold {
                        project.tracks[0].volume = value;
                    }
                    log.commit_frame(&mut project, hold, false);
                    drag_open = hold;
                }
                5 => {
                    log.begin_frame(Some(project.clone()));
                    project.tracks[0].pan = value * 2.0 - 1.0;
                    log.commit_frame(&mut project, drag_open, true);
                }
                6 => {
                    if log.begin_param_gesture(KNOB, &project) {
                        project.tracks[0].muted = !project.tracks[0].muted;
                    } else {
                        log.end_param_gesture(KNOB);
                    }
                }
                7 => {
                    if log.batch_open() {
                        project.tracks[0].volume_automation.enabled ^= true;
                        log.note_batch_change(true);
                        let _ = log.end_batch(&mut project);
                    } else if !log.dragging() {
                        // A host opens a batch with the state from before
                        // the touch that started it, so a batch never
                        // starts in the middle of an unrelated drag.
                        log.begin_batch(project.clone());
                        project.tracks[0].pan_automation.enabled ^= true;
                        log.note_batch_change(true);
                    }
                }
                8 => {
                    let before = project.clone();
                    project.add_marker(u64::from(r % 7_680));
                    log.commit(&before, &mut project, CommitKind::RecordedTake, None);
                }
                9 => {
                    // Like a host: an open batch commits before the jump.
                    let _ = log.end_batch(&mut project);
                    if let Some(step) = log.undo(&project) {
                        project = step.project;
                    }
                    drag_open = false;
                }
                _ => {
                    let _ = log.end_batch(&mut project);
                    if let Some(step) = log.redo(&project) {
                        project = step.project;
                    }
                    drag_open = false;
                }
            }
            deepest = deepest.max(log.undo_len());
            // Whenever everything open is closed, undoing every step
            // returns the start.
            if deepest < 100 {
                let mut closed_log = log.clone();
                let mut closed = project.clone();
                closed_log.begin_frame(Some(closed.clone()));
                closed_log.commit_frame(&mut closed, false, false);
                closed_log.abandon_param_gesture();
                let _ = closed_log.end_batch(&mut closed);
                let back = undo_all(&mut closed_log, closed);
                assert!(
                    !unsaved_change(&back, &original),
                    "seed {seed:#x}, step {step}: undo-all returns the start"
                );
            }
            log.refresh_dirty(&project);
            assert_eq!(
                log.is_dirty(),
                unsaved_change(&original, &project),
                "seed {seed:#x}"
            );
            assert!(project.validate_loop_budgets().is_ok());
        }
        // Close whatever is still open, then walk the whole history.
        log.begin_frame(Some(project.clone()));
        log.commit_frame(&mut project, false, false);
        log.abandon_param_gesture();
        let _ = log.end_batch(&mut project);
        let last = project.clone();
        deepest = deepest.max(log.undo_len());
        let undone = log.undo_len();
        let start = undo_all(&mut log, project);
        if deepest < 100 {
            assert!(
                !unsaved_change(&start, &original),
                "seed {seed:#x}: undo-all returns the start"
            );
        }
        // Steps undone earlier in the run may still wait above these.
        let mut end = start;
        for _ in 0..undone {
            end = log.redo_project(&end).unwrap();
        }
        assert!(
            !unsaved_change(&end, &last),
            "seed {seed:#x}: redo-all returns the end"
        );
    }
}

/// Guard: undo steps are recorded only through [`EditLog`]. A direct call
/// on the history from any crate would bypass the dirty flag, the drag and
/// batch ordering and the frame rebase again, which is how the same bugs
/// kept coming back when each surface kept its own copy of the rules.
#[test]
fn undo_steps_are_only_recorded_through_the_funnel() {
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates directory")
        .to_path_buf();
    let own = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/edit");
    let mut dirs = vec![crates.clone()];
    let mut offenders = Vec::new();
    let mut scanned = 0;
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if path.starts_with(&own) || path.file_name().is_some_and(|n| n == "target") {
                    continue;
                }
                dirs.push(path);
                continue;
            }
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            scanned += 1;
            // Match rustfmt line breaks as well as single-line calls.
            let compact: String = text
                .lines()
                .map(|line| line.split("//").next().unwrap_or_default())
                .flat_map(str::split_whitespace)
                .collect();
            for call in [
                ".record_snapshot(",
                ".record_labeled_snapshot(",
                ".begin_gesture(",
            ] {
                if compact.contains(call) {
                    let name = path.strip_prefix(&crates).unwrap_or(&path);
                    offenders.push(format!("{}: {call}", name.display()));
                }
            }
        }
    }
    assert!(scanned > 50, "the guard found the workspace sources");
    assert!(
        offenders.is_empty(),
        "record undo through daw_core::EditLog instead:\n{}",
        offenders.join("\n")
    );
}
