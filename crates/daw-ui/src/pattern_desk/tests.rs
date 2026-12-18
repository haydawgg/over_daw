use super::*;
use crate::pattern_desk::rack::Cell;
fn seed() -> (DawApp, u64, u64) {
    let mut a = DawApp::new();
    a.new_drum_track();
    let (t, c) = a.pattern_target().unwrap();
    a.set_desk_open(true);
    (a, t, c)
}
fn hit(lane: u8, step: u8, accent: bool) -> Cell {
    Cell {
        lane,
        step,
        bank: 0,
        accent,
    }
}

#[test]
fn edit_place_reopen_and_undo_touch_only_the_target() {
    let (mut a, t, c) = seed();
    assert!(a.desk_hit(t, c, hit(0, 1, false)));
    assert!(a.desk_hit(t, c, hit(0, 1, true)));
    let source = a.project.clip(t, c).unwrap().clone();
    let count = a.undo.history.undo_labels(&a.project).len();
    assert!(a.desk_place(0).is_err(), "no stacking on the source");
    a.desk_place(2).unwrap();
    assert_eq!(a.undo.history.undo_labels(&a.project).len(), count + 1);
    let (tid, copy) = a.pattern_target().unwrap();
    assert_eq!(tid, t);
    assert_ne!(copy, c);
    let duplicate = a.project.clip(t, copy).unwrap();
    assert_ne!(source.notes[0].id, duplicate.notes[0].id);
    assert_eq!(source.pattern, duplicate.pattern);
    assert_eq!(a.project.clip(t, c), Some(&source));
    assert!(a.desk_hit(t, copy, hit(1, 2, false)));
    assert_eq!(a.project.clip(t, c), Some(&source));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("phrase.overdaw.json");
    a.project.save_to_file(&path).unwrap();
    let reopened = Project::load_from_file(&path).unwrap();
    assert_eq!(reopened.clip(t, copy), a.project.clip(t, copy));
    assert!(reopened.clip(t, copy).unwrap().pattern_in_sync());
    assert_eq!(reopened.clip(t, c), Some(&source));
    assert_eq!(
        reopened.compile_sequence().events,
        a.project.compile_sequence().events
    );
    a.perform_undo(1.);
    assert!(a.project.clip(t, copy).is_some());
    a.perform_undo(2.);
    assert!(a.project.clip(t, copy).is_none());
    assert_eq!(a.project.clip(t, c), Some(&source));
}
#[test]
fn whole_span_includes_audio_and_signature_changes() {
    let (mut a, t, _) = seed();
    a.project.signature_points.push(daw_core::SignaturePoint {
        tick: 3840,
        signature: daw_core::TimeSignature {
            numerator: 3,
            denominator: 4,
        },
    });
    let at = a.project.signature_map().bar_tick(2);
    assert_eq!(at, 6720);
    assert_eq!(a.desk_place_plan(2).unwrap().2, at);
    a.project
        .add_audio_clip(t, "occupied", "not-loaded.wav", at + 1, 180)
        .unwrap();
    let before = a.project.clone();
    assert!(a.desk_place(2).is_err());
    assert_eq!(a.project, before);
    assert!(a.desk_place(u64::MAX).is_err());
    assert_eq!(a.project, before);
}
#[test]
fn divergent_notes_recording_and_invalid_cells_are_never_replaced() {
    let (mut a, t, c) = seed();
    assert!(!a.desk_hit(t, c, hit(0, 64, false)));
    assert!(a.desk_hit(t, c, hit(0, 1, false)));
    a.project.clip_mut(t, c).unwrap().notes[0].velocity = 37;
    let before = a.project.clone();
    assert!(!a.desk_hit(t, c, hit(2, 3, false)));
    assert_eq!(a.project, before);
    a.project.track_mut(t).unwrap().armed = true;
    let _engine = crate::edit::tests::attach_engine(&mut a);
    a.start_recording(1.);
    assert!(
        a.recording.timing_locked(),
        "MIDI take begins without hardware"
    );
    assert!(
        !a.on_desk_board(),
        "native take and recovery UI remain on screen"
    );
    assert!(a.desk_place(5).is_err());
    assert!(!a.desk_hit(t, c, hit(0, 0, false)));
    a.finish_recording(1.5, false);
}
#[test]
fn navigation_changes_only_the_workspace_and_new_documents_reset_destination() {
    let (mut a, t, c) = seed();
    let p = a.project.clone();
    a.desk_show_board(Board::Playlist);
    a.desk.target_bar = Some(99);
    a.desk_native(BottomTab::Mixer);
    a.set_desk_open(false);
    assert_eq!(a.project, p);
    assert_eq!(a.selected_clip, Some(SelectedClip::Midi(c)));
    assert_eq!(a.selected_track_id, Some(t));
    a.set_desk_open(true);
    a.doc.dirty = false;
    a.doc.saved = Some(a.project.clone());
    a.request_project_action(ProjectAction::Demo, 1.);
    assert!(a.desk.open);
    assert_eq!(a.desk.target_bar, None);
}

#[test]
fn play_from_clip_seeks_the_real_engine_and_yields_stereo_audio() {
    let mut app = DawApp::new();
    let t = app.project.tracks[0].id;
    let start = app.project.signature_map().bar_tick(4);
    let c = app.project.add_clip(t, "Pulse", start, 1920).unwrap();
    app.project.add_note(t, c, 60, 108, 0, 1500).unwrap();
    let original_loop = app.project.transport.loop_region;
    app.set_desk_open(true);
    app.desk_select(t, Some(SelectedClip::Midi(c)));
    let mut engine = crate::edit::tests::attach_engine(&mut app);
    let ctx = egui::Context::default();
    app.desk_listen(&ctx, 0.);
    // A second click before the first callback acknowledges Play must not toggle it off.
    app.desk_listen(&ctx, 0.001);
    let mut peaks = [0.0_f32; 2];
    for _ in 0..20 {
        let mut output = [0.; 512];
        engine.render_interleaved_f32(&mut output, 2);
        for s in output.as_chunks::<2>().0 {
            for (peak, sample) in peaks.iter_mut().zip(s) {
                assert!(sample.is_finite());
                *peak = peak.max(sample.abs());
            }
        }
        app.drain_engine_queues(256.0 / 48_000.0);
    }
    assert!(
        peaks.into_iter().all(|p| p > 0.001),
        "selected phrase must sound on both channels: {peaks:?}"
    );
    assert!(app.project.transport.playing);
    assert!(app.transport.playhead_tick >= start && app.transport.playhead_tick < start + 1920);
    assert_eq!(app.project.transport.loop_region, original_loop);
    assert!(!app.project.track(t).unwrap().solo);
}

/// The 1.0 core flow: program a beat, place a copy at bar 5, edit the copy,
/// undo that edit, then export the song and hear both phrases.
#[test]
fn beat_to_export_keeps_the_original_and_undo_restores_the_variation() {
    use daw_engine::{ExportConfig, decode_audio_file, export_project_to_wav};
    let (mut a, t, c) = seed();
    for step in [0, 4, 8, 12] {
        assert!(a.desk_hit(t, c, hit(0, step, false)), "kick on {step}");
    }
    let original = a.project.clip(t, c).unwrap().clone();
    a.desk_place(4).unwrap();
    let (_, copy) = a.pattern_target().unwrap();
    assert_ne!(copy, c);
    let meter = a.project.signature_map();
    assert_eq!(
        a.project.clip(t, copy).unwrap().start_tick,
        meter.bar_tick(4)
    );
    let placed = a.project.clip(t, copy).unwrap().clone();

    // Editing the variation leaves the original alone.
    assert!(a.desk_hit(t, copy, hit(1, 2, false)));
    assert_ne!(a.project.clip(t, copy), Some(&placed));
    assert_eq!(a.project.clip(t, c), Some(&original));

    // One Undo takes back just that edit.
    a.perform_undo(1.);
    assert_eq!(a.project.clip(t, copy), Some(&placed));
    assert_eq!(a.project.clip(t, c), Some(&original));

    // The exported song sounds in both the original and the copy.
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("beat.wav");
    let config = ExportConfig {
        dither: false,
        ..Default::default()
    };
    let summary = export_project_to_wav(&a.project, &wav, config).unwrap();
    assert!(summary.peak_amplitude > 0.01, "{summary:?}");
    let mix = decode_audio_file(&wav).unwrap();
    let tempo = a.project.tempo_map();
    let frame = |tick| tempo.tick_to_sample(tick, mix.sample_rate) as usize;
    for (label, bar) in [("original", 0), ("copy at bar 5", 4)] {
        let from = frame(meter.bar_tick(bar));
        let to = frame(meter.bar_tick(bar + 1)).min(mix.left_slice().len());
        assert!(
            mix.left_slice()[from..to].iter().any(|v| v.abs() > 0.01),
            "{label} is audible"
        );
    }
}

#[test]
fn record_into_timeline_leaves_the_desk_with_the_record_track_armed() {
    let (mut a, t, _) = seed();
    for track in &mut a.project.tracks {
        track.armed = false;
    }
    let keys = a.project.add_track("Lead Synth 2").unwrap();
    a.selected_track_id = Some(keys);
    assert!(a.desk.open);
    a.record_into_timeline(1.);
    assert!(!a.desk.open, "back in the classic workspace");
    assert!(a.project.track(keys).unwrap().armed);
    assert!(!a.project.track(t).unwrap().armed);
    assert_eq!(a.selected_track_id, Some(keys));
    assert_eq!(a.recording_target().as_deref(), Some("Lead Synth 2"));

    // Editing another track keeps both targets visible and distinct.
    a.selected_track_id = Some(t);
    let (editing, _) = a.editing_target().unwrap();
    assert_ne!(Some(editing), a.recording_target());
}
