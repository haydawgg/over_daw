use super::*;
use crate::edit::tests::attach_engine;

#[test]
fn native_field_makes_one_undoable_two_axis_edit_without_rerouting_or_arming() {
    let mut app = DawApp::new();
    let id = app.project.tracks[0].id;
    let bus = app.project.add_return_track("R").unwrap();
    assert!(app.project.set_send_level(id, bus, 0.32));
    let initial = app.project.clone();
    let selected = app.selected_track_id;
    app.open_live_view(View::Field);
    app.undo.frame_before = Some(initial.clone());
    app.set_field_mix(id, Some(-0.5), Some(1.2), 1.);
    app.commit_frame_edits(true, false);
    app.set_field_mix(id, Some(0.7), Some(0.5), 1.1);
    app.commit_frame_edits(true, false);
    app.commit_frame_edits(false, false);
    assert_eq!(app.undo.history.undo_len(), 1);
    assert_eq!(app.selected_track_id, selected);
    let mut expected = initial.clone();
    let t = expected.track_mut(id).unwrap();
    t.pan = 0.7;
    t.volume = 0.5;
    assert_eq!(app.project, expected);
    app.perform_undo(2.);
    assert_eq!(app.project, initial);
}
#[test]
fn native_field_protects_read_but_writes_touch_to_both_lanes() {
    let mut app = DawApp::new();
    let id = app.project.tracks[0].id;
    let t = app.project.track_mut(id).unwrap();
    t.pan_automation.insert_point(0, -0.3);
    t.pan_automation.enabled = true;
    let pan = t.pan;
    app.project.transport.playing = true;
    app.set_field_mix(id, Some(1.), Some(0.4), 0.1);
    let t = app.project.track(id).unwrap();
    assert_eq!(t.pan, pan);
    assert_eq!(t.volume, 0.4);
    app.project.track_mut(id).unwrap().automation_mode = Some(daw_core::AutomationMode::Touch);
    app.undo.frame_before = Some(app.project.clone());
    app.transport.playhead_tick = 240;
    app.set_field_mix(id, Some(0.7), Some(0.6), 1.);
    let t = app.project.track(id).unwrap();
    assert_eq!(t.pan_automation.value_at(240), Some(0.7));
    assert_eq!(t.volume_automation.value_at(240), Some(0.6));
}
#[test]
fn native_field_changes_rendered_stereo_balance_and_gain() {
    fn energy(pan: f32, volume: f32) -> (f32, f32) {
        let mut app = DawApp::new();
        let id = app.project.tracks[0].id;
        let mut engine = attach_engine(&mut app);
        app.set_field_mix(id, Some(pan), Some(volume), 0.);
        app.send_command(Command::NoteOn {
            track_id: id,
            pitch: 60,
            velocity: 120,
        });
        let mut buf = [0.; 512];
        let (mut l, mut r) = (0., 0.);
        for i in 0..35 {
            engine.render_interleaved_f32(&mut buf, 2);
            if i >= 25 {
                for x in buf.as_chunks::<2>().0 {
                    l += x[0] * x[0];
                    r += x[1] * x[1];
                }
            }
        }
        (l, r)
    }
    let a = energy(-1., 1.);
    let b = energy(1., 1.);
    let low = energy(-1., 0.25);
    assert!(a.0 > 0.01 && a.0 > a.1 * 20.);
    assert!(b.1 > 0.01 && b.1 > b.0 * 20.);
    assert!(low.0 < a.0 * 0.12 && low.0 > 0.);
}
#[test]
fn native_desk_stopped_pick_seeks_without_playing_or_editing_project() {
    let mut app = DawApp::new();
    app.project = daw_core::Project::from_json(include_str!(
        "../../../../docs/live-views/glass-transit.overdaw.json"
    ))
    .expect("native review song");
    assert_eq!(app.project.transport.bpm, 112.);
    app.project.transport.loop_region.enabled = false;
    let mut engine = attach_engine(&mut app);
    let section = app.project.sections()[1].clone();
    let before = app.project.clone();
    app.open_live_view(View::Desk);
    app.choose_cue(&section);
    engine.render_interleaved_f32(&mut [0.; 256], 2);
    let t = app
        .audio
        .engine
        .as_ref()
        .unwrap()
        .telemetry
        .read_and_reset_peaks();
    assert!(!t.playing);
    assert_eq!(t.playhead_tick, section.start_tick);
    assert!(!crate::projects_differ_ignoring_runtime(
        &before,
        &app.project
    ));
}

#[test]
fn native_cue_guards_count_in_and_does_not_move_an_active_take() {
    let mut app = DawApp::new();
    app.project = crate::demo::Starter::Song.project();
    app.project.tracks[0].armed = true;
    app.recording.count_in_bars = 1;
    let _engine = attach_engine(&mut app);
    let target = app.project.sections()[1].clone();
    app.open_live_view(View::Desk);
    app.start_recording(0.);
    assert!(app.recording.timing_locked());
    let start = app.transport.playhead_tick;
    app.choose_cue(&target);
    assert_eq!(app.transport.playhead_tick, start);
    assert!(app.live_views.pending.is_none());
}
