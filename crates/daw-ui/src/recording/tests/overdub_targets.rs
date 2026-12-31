use super::*;

// Drive the same start, input, and stop entry points as a linear MIDI take.
// Use the headless engine so the known playhead replaces the hardware clock.
fn record_overdub(app: &mut DawApp, start: u64) -> Project {
    app.project.tracks[0].armed = true;
    app.project.transport.loop_region.enabled = false;
    app.recording.count_in_bars = 0;
    app.recording.midi_overdub = true;
    app.transport.playhead_tick = start;
    app.project.transport.playhead_tick = start;
    let _engine = crate::edit::tests::attach_engine(app);
    app.start_recording(0.);
    assert!(app.is_recording());
    app.transport.playhead_tick = start + 60;
    app.record_note_on(72, 96, 0);
    app.transport.playhead_tick = start + 90;
    let rel = app.record_rel_tick(0);
    app.record_midi_event(MidiSource::Local, LiveMidiEvent::PitchBend(123), rel);
    app.transport.playhead_tick = start + 180;
    app.record_note_off(72, 0);
    app.transport.playhead_tick = start + 240;
    assert!(app.finish_recording_as_edit(1.));
    Project::from_json(&app.project.to_json_pretty().unwrap()).unwrap()
}

fn check_playable_recording(project: &Project, track: u64, start: u64) {
    let seq = project.compile_sequence();
    let recorded: Vec<_> = seq
        .events
        .iter()
        .filter(|e| e.track_id == track && e.pitch == 72)
        .map(|e| (e.tick, e.kind))
        .collect();
    assert_eq!(
        recorded,
        [
            (start + 60, daw_core::NoteEventKind::NoteOn),
            (start + 180, daw_core::NoteEventKind::NoteOff)
        ]
    );
    assert!(seq.control_events.iter().any(|c| c.track_id == track
        && c.tick == start + 90
        && c.kind == MidiControlKind::PitchBend
        && c.value == 123));
}

#[test]
fn round2_overdub_does_not_hide_new_notes_inside_a_muted_clip() {
    let mut app = DawApp::new();
    let track = app.project.tracks[0].id;
    let old = app.project.add_clip(track, "Muted guide", 0, 3840).unwrap();
    app.project.add_note(track, old, 50, 80, 0, 120).unwrap();
    app.project.clip_mut(track, old).unwrap().muted = true;
    let guide = app.project.clip(track, old).unwrap().clone();

    let saved = record_overdub(&mut app, 120);
    check_playable_recording(&saved, track, 120);
    assert_eq!(saved.clip(track, old), Some(&guide));
    assert_eq!(saved.track(track).unwrap().clips.len(), 2);
    assert!(
        !saved
            .compile_sequence()
            .events
            .iter()
            .any(|e| e.track_id == track && e.pitch == 50)
    );
}

#[test]
fn round2_overdub_uses_the_actual_take_start_not_its_bar_padding() {
    // Both touching the old clip's end and starting later are non-overlaps.
    for start in [480, 960] {
        let mut app = DawApp::new();
        let track = app.project.tracks[0].id;
        let old = app
            .project
            .add_clip(track, "Earlier phrase", 0, 480)
            .unwrap();
        app.project.add_note(track, old, 50, 80, 0, 120).unwrap();
        let earlier = app.project.clip(track, old).unwrap().clone();

        let saved = record_overdub(&mut app, start);
        assert_eq!(saved.clip(track, old), Some(&earlier));
        assert_eq!(saved.track(track).unwrap().clips.len(), 2);
        check_playable_recording(&saved, track, start);
    }
}

#[test]
fn round2_overdub_inside_a_trimmed_clip_does_not_revive_its_hidden_tail() {
    let mut app = DawApp::new();
    let track = app.project.tracks[0].id;
    let old = app
        .project
        .add_clip(track, "Trimmed verse", 0, 1920)
        .unwrap();
    app.project.add_note(track, old, 50, 80, 0, 120).unwrap();
    app.project.add_note(track, old, 52, 80, 960, 120).unwrap();
    assert!(app.project.resize_clip(track, old, 480));

    let saved = record_overdub(&mut app, 120);
    assert_eq!(
        saved.track(track).unwrap().clips.len(),
        1,
        "ordinary overdubs still merge"
    );
    let c = saved.clip(track, old).unwrap();
    assert_eq!(c.length_ticks, 480);
    assert!(
        c.notes.iter().any(|n| n.pitch == 52),
        "non-destructive trim keeps its source"
    );
    assert!(
        !saved
            .compile_sequence()
            .events
            .iter()
            .any(|e| e.track_id == track && e.pitch == 52)
    );
    check_playable_recording(&saved, track, 120);
}

#[test]
fn round2_overdub_leaves_a_step_pattern_playable_and_editable() {
    use daw_core::steps::{Hit, Pattern};
    let mut app = DawApp::new();
    let track = app.project.tracks[0].id;
    let old = app.project.add_pattern(track, 0).unwrap();
    let mut pattern = Pattern::default();
    pattern.set(0, 0, 0, Some(Hit::default()));
    assert!(app.project.update_pattern(track, old, pattern));
    let original = app.project.clip(track, old).unwrap().clone();
    assert!(original.pattern_in_sync());

    let saved = record_overdub(&mut app, 120);
    assert!(saved.clip(track, old).unwrap().pattern_in_sync());
    assert_eq!(saved.clip(track, old), Some(&original));
    assert_eq!(saved.track(track).unwrap().clips.len(), 2);
    check_playable_recording(&saved, track, 120);
}

/// Clip 0..1920 with notes at 0 and 960, right-trimmed to 480.
fn trimmed_verse(app: &mut DawApp) -> (u64, u64) {
    let track = app.project.tracks[0].id;
    let old = app
        .project
        .add_clip(track, "Trimmed verse", 0, 1920)
        .unwrap();
    app.project.add_note(track, old, 50, 80, 0, 120).unwrap();
    app.project.add_note(track, old, 52, 80, 960, 120).unwrap();
    assert!(app.project.resize_clip(track, old, 480));
    (track, old)
}

/// One overdub note from `on` to `off`, then Stop at `stop` (all absolute ticks).
fn overdub_note(app: &mut DawApp, start: u64, on: u64, off: u64, stop: u64) -> Project {
    app.project.tracks[0].armed = true;
    app.project.transport.loop_region.enabled = false;
    app.recording.count_in_bars = 0;
    app.recording.midi_overdub = true;
    app.transport.playhead_tick = start;
    app.project.transport.playhead_tick = start;
    let _engine = crate::edit::tests::attach_engine(app);
    app.start_recording(0.);
    app.transport.playhead_tick = on;
    app.record_note_on(72, 96, 0);
    app.transport.playhead_tick = off;
    app.record_note_off(72, 0);
    app.transport.playhead_tick = stop;
    assert!(app.finish_recording_as_edit(1.));
    Project::from_json(&app.project.to_json_pretty().unwrap()).unwrap()
}

fn sounding(project: &Project, track: u64, pitch: u8) -> Vec<u64> {
    project
        .compile_sequence()
        .events
        .iter()
        .filter(|e| {
            e.track_id == track && e.pitch == pitch && e.kind == daw_core::NoteEventKind::NoteOn
        })
        .map(|e| e.tick)
        .collect()
}

#[test]
fn round3_stopping_after_a_trimmed_end_merges_without_reviving_the_tail() {
    let mut app = DawApp::new();
    let (track, old) = trimmed_verse(&mut app);
    // The note ends inside the trimmed clip; Stop comes well after its end.
    let saved = overdub_note(&mut app, 120, 180, 300, 1100);
    assert_eq!(saved.track(track).unwrap().clips.len(), 1, "still one clip");
    assert_eq!(saved.clip(track, old).unwrap().length_ticks, 480);
    assert_eq!(sounding(&saved, track, 72), [180]);
    assert!(
        sounding(&saved, track, 52).is_empty(),
        "the trimmed tail stays hidden"
    );
}

#[test]
fn round3_playing_past_a_trimmed_end_keeps_the_take_whole_in_a_new_clip() {
    let mut app = DawApp::new();
    let (track, old) = trimmed_verse(&mut app);
    let before = app.project.clip(track, old).unwrap().clone();
    // The overdub note itself runs past the trimmed end.
    let saved = overdub_note(&mut app, 120, 400, 700, 800);
    assert_eq!(
        saved.clip(track, old),
        Some(&before),
        "the trimmed clip is untouched"
    );
    assert_eq!(saved.track(track).unwrap().clips.len(), 2);
    assert_eq!(sounding(&saved, track, 72), [400]);
    assert!(
        sounding(&saved, track, 52).is_empty(),
        "the trimmed tail stays hidden"
    );
    let note_end = saved
        .compile_sequence()
        .events
        .iter()
        .find(|e| {
            e.track_id == track && e.pitch == 72 && e.kind == daw_core::NoteEventKind::NoteOff
        })
        .map(|e| e.tick);
    assert_eq!(note_end, Some(700), "the whole note plays");
}

#[test]
fn stopping_after_a_trimmed_loop_does_not_extend_it_or_repeat_the_overdub() {
    let mut app = DawApp::new();
    let track = app.project.tracks[0].id;
    let old = app
        .project
        .add_clip(track, "Trimmed loop", 0, 1920)
        .unwrap();
    app.project.add_note(track, old, 52, 80, 960, 120).unwrap();
    assert!(app.project.set_clip_looped(track, old, true));
    assert!(app.project.resize_clip(track, old, 480));
    assert!(sounding(&app.project, track, 52).is_empty());
    let saved = overdub_note(&mut app, 120, 180, 300, 1100);
    let overdub = sounding(&saved, track, 72);
    let hidden = sounding(&saved, track, 52);
    assert!(
        hidden.is_empty() && overdub == [180],
        "hidden={hidden:?} overdub={overdub:?}"
    );
}

#[test]
fn an_overdub_into_a_linked_clip_plays_in_every_copy() {
    let mut app = DawApp::new();
    let track = app.project.tracks[0].id;
    app.project.track_mut(track).unwrap().clips.clear();
    let first = app.project.add_clip(track, "Hook", 0, 3840).unwrap();
    app.project.add_note(track, first, 50, 80, 0, 120).unwrap();
    let copy = daw_core::model::ClipPlacement::Copy;
    let source = daw_core::model::TimelineClip::Midi(first);
    let second = app
        .project
        .place_timeline_clip(track, source, track, 7680, copy)
        .unwrap();
    app.project.link_phrases(&[first, second]).unwrap();
    let steps = app.edits.undo_len();

    // Recorded with a bend, which linked clips share as well.
    let saved = record_overdub(&mut app, 7680);
    let clips = [first, second].map(|id| saved.clip(track, id).unwrap());
    let played: Vec<_> = clips[0]
        .notes
        .iter()
        .map(|n| (n.start_tick, n.pitch))
        .collect();
    assert_eq!(played, [(0, 50), (60, 72)]);
    assert!(clips[0].same_phrase(clips[1]));
    assert_eq!(clips[0].control_events.len(), 1);
    assert_eq!(saved.linked_copies(first).len(), 2);
    assert_eq!(app.edits.undo_len(), steps + 1);
}
