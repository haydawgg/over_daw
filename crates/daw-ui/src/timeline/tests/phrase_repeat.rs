use super::*;
use crate::timeline::repeat::{Extent, Plan};

#[test]
fn phrase_repeat_is_one_undo_preserves_the_grabbed_row_and_keeps_the_pickup() {
    let mut app = crate::DawApp::new();
    app.project = crate::empty_project();
    // Grabbing a row selects its track, and the record arm follows the
    // selection once the drag ends; this test compares whole tracks.
    app.recording.arm_follows = false;
    let p = &mut app.project;
    let a = p.tracks[0].id;
    let b = p.add_track("Room").unwrap();
    let midi = p.add_clip(a, "Pickup", 0, 480).unwrap();
    let note = p.add_note(a, midi, 58, 92, 60, 240).unwrap();
    let hit = p.add_audio_clip(b, "Room", "room.wav", 960, 960).unwrap();
    p.track_mut(a)
        .unwrap()
        .pan_automation
        .insert_point(120, 0.25);
    app.timeline.auto_follow = true;
    app.timeline.selection = vec![(a, SelectedClip::Midi(midi)), (b, SelectedClip::Audio(hit))];
    app.selected_track_id = Some(a);
    app.selected_clip = Some(SelectedClip::Midi(midi));
    let before = p.clone();
    // Grab the second row after the gap and drift vertically. The phrase
    // still occupies the same tracks, not the row under the pointer.
    for (to, cancel) in [((0, 7.5), true), ((1, 0.5), false), ((1, 2.25), false)] {
        drag_clips(&mut app, (1, 1.5), to, cancel, true);
        assert_eq!(app.project.tracks, before.tracks);
        assert_eq!(app.edits.undo_len(), 0);
    }
    let cursor = drag_clips(&mut app, (1, 1.5), (0, 7.5), false, true);
    let after = app.project.clone();
    assert_eq!(cursor, egui::CursorIcon::Copy);
    assert_eq!(app.edits.undo_len(), 1);
    let lead = &after.tracks[0];
    let room = &after.tracks[1].audio_clips;
    assert_eq!(lead.clips.len(), 4);
    assert_eq!(room.len(), 4);
    assert_eq!(lead.pan_automation.points.len(), 4);
    for (i, clip) in lead.clips.iter().enumerate() {
        let tick = i as u64 * 1920;
        assert_eq!(clip.start_tick, tick);
        assert_eq!(room[i].start_tick, tick + 960);
        assert_eq!(lead.pan_automation.points[i].tick, tick + 120);
        assert_eq!(clip.notes[0].id == note, i == 0);
    }
    assert_eq!(app.timeline.selection.len(), 2);
    assert_eq!(app.selected_track_id, Some(b));
    assert_eq!(app.selected_clip, Some(SelectedClip::Audio(room[3].id)));
    app.perform_undo(0.);
    assert_eq!(app.project.tracks, before.tracks);
    app.perform_redo(0.);
    assert_eq!(app.project.tracks, after.tracks);
}

#[test]
fn phrase_repeat_refuses_a_late_clip_or_automation_collision_without_partial_changes() {
    let mut p = crate::empty_project();
    let t = p.tracks[0].id;
    let id = p.add_clip(t, "Keys", 0, 960).unwrap();
    let group = [(t, SelectedClip::Midi(id))];
    let lane = &mut p.tracks[0].volume_automation;
    lane.insert_point(120, 1.);
    lane.insert_point(3000, 0.4);
    let plan = Plan::new(&p, &group, Extent::Drag(2880)).unwrap();
    let before = p.clone();
    assert!(plan.commit(&mut p, &group, true).is_err());
    assert_eq!(p, before);
    plan.commit(&mut p, &group, false).unwrap();
    assert_eq!(
        p.tracks[0].volume_automation,
        before.tracks[0].volume_automation
    );
    let mut p = before;
    p.add_audio_clip(t, "Vox", "vox.wav", 3800, 240).unwrap();
    assert!(Plan::new(&p, &group, Extent::Drag(2880)).is_err());
    assert!(Plan::new(&p, &group, Extent::Drag(1920)).is_ok());
}

#[test]
fn phrase_repeat_loop_end_leaves_remainders_and_survives_reopen() {
    let mut app = crate::DawApp::new();
    app.project = crate::demo::starter_demo();
    app.project.transport.loop_region.end_tick = 3 * 15360 + 120;
    let group = app
        .project
        .tracks
        .iter()
        .filter_map(|t| t.clips.first().map(|c| (t.id, SelectedClip::Midi(c.id))))
        .collect::<Vec<_>>();
    assert_eq!(group.len(), 3);
    app.selected_track_id = Some(group[0].0);
    app.selected_clip = Some(group[0].1);
    app.timeline.selection = group;
    let before = app.project.clone();
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let mut frame = eframe::Frame::_new_kittest();
    let mut draw = |app: &mut crate::DawApp| {
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280., 720.),
                )),
                ..Default::default()
            },
            |ui| eframe::App::ui(app, ui, &mut frame),
        );
        output.textures_delta.clear();
    };
    draw(&mut app);
    app.focus.editor = EditorFocus::Timeline;
    assert!(app.command_enabled(Id::RepeatToLoopEnd, &ctx));
    app.run_command(Id::RepeatToLoopEnd, &ctx, 0.);
    draw(&mut app);
    assert_eq!(app.edits.undo_len(), 1);
    assert_eq!(
        app.project.transport.loop_region,
        before.transport.loop_region
    );
    for track in &app.project.tracks[..3] {
        assert_eq!(track.clips.len(), 3);
        assert_eq!(track.clips[2].start_tick, 30720);
    }
    assert_eq!(app.timeline.selection.len(), 3);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("repeat.overdaw");
    app.project.save_to_file(&path).unwrap();
    let loaded = Project::load_from_file(&path).unwrap();
    assert_eq!(loaded.tracks, app.project.tracks);
    app.perform_undo(0.);
    assert_eq!(app.project.tracks, before.tracks);
}

#[test]
fn phrase_repeat_reveals_the_end_without_losing_the_whole_source_phrase() {
    let mut project = crate::empty_project();
    let t = project.tracks[0].id;
    let id = project.add_clip(t, "Motif", 0, 3840).unwrap();
    let group = [(t, SelectedClip::Midi(id))];
    let plan = Plan::new(&project, &group, Extent::Drag(3840)).unwrap();
    assert_eq!(plan.reveal_tick((0, 6000), 3840), 1680);
    assert_eq!(plan.reveal_tick((0, 2000), 3840), 3840);
    assert_eq!(plan.reveal_tick((4000, 9000), 3840), 3840);
}

#[test]
fn phrase_repeat_rejects_invalid_loops_and_limits_without_clamping() {
    let mut p = crate::empty_project();
    let t = p.tracks[0].id;
    let id = p.add_clip(t, "Motif", 960, 960).unwrap();
    let group = [(t, SelectedClip::Midi(id))];
    for (enabled, start, end) in [
        (false, 0, 3840),
        (true, 1000, 3840),
        (true, 0, 2879),
        (true, 0, u64::MAX),
    ] {
        let region = &mut p.transport.loop_region;
        region.enabled = enabled;
        region.start_tick = start;
        region.end_tick = end;
        assert!(Plan::new(&p, &group, Extent::LoopEnd).is_err());
    }
    assert!(Plan::new(&p, &group, Extent::Drag(64 * 960)).is_ok());
    assert!(Plan::new(&p, &group, Extent::Drag(u64::MAX)).is_err());
}

#[test]
fn phrase_repeat_drag_previews_late_tempo_change_before_drop() {
    let mut app = crate::DawApp::new();
    app.project = crate::empty_project();
    let t = app.project.tracks[0].id;
    let id = app
        .project
        .add_audio_clip(t, "Hit", "hit.wav", 0, 960)
        .unwrap();
    app.project.tempo_points.push(daw_core::TempoPoint {
        tick: 1920,
        bpm: 60.,
    });
    app.project.transport.loop_region = daw_core::LoopRegion {
        enabled: true,
        start_tick: 0,
        end_tick: 2880,
    };
    app.selected_track_id = Some(t);
    app.selected_clip = Some(SelectedClip::Audio(id));
    app.timeline.selection = vec![(t, SelectedClip::Audio(id))];
    let before = app.project.clone();
    // The first copy fits at the original tempo. Only the second changes length.
    let cursor = drag_clips(&mut app, (0, 0.5), (0, 2.5), false, true);
    assert_eq!(cursor, egui::CursorIcon::NotAllowed);
    assert_eq!(app.project, before);
    assert_eq!(app.edits.undo_len(), 0);
    let ctx = egui::Context::default();
    app.focus.editor = EditorFocus::Timeline;
    assert!(!app.command_enabled(Id::RepeatToLoopEnd, &ctx));
    assert!(Plan::new(&app.project, &app.timeline.selection, Extent::Drag(960)).is_ok());
    // Musical-time audio keeps its beat length, so the same drop is valid.
    let tempo = app.project.tempo_map();
    app.project
        .audio_clip_mut(t, id)
        .unwrap()
        .set_follow_tempo(true, &tempo);
    assert!(app.command_enabled(Id::RepeatToLoopEnd, &ctx));
    let cursor = drag_clips(&mut app, (0, 0.5), (0, 2.5), false, true);
    assert_eq!(cursor, egui::CursorIcon::Copy);
    assert_eq!(app.project.tracks[0].audio_clips.len(), 3);
    assert_eq!(app.edits.undo_len(), 1);
}

#[test]
fn phrase_repeat_includes_linked_mics_and_rejects_retimed_audio_that_would_drift() {
    let mut p = crate::empty_project();
    let a = p.tracks[0].id;
    let b = p.add_track("Stereo pair").unwrap();
    for t in [a, b] {
        p.track_mut(t).unwrap().edit_group = 1;
        p.add_audio_clip(t, "Mic", "mic.wav", 0, 3840).unwrap();
    }
    let mut group = vec![(a, SelectedClip::Audio(p.tracks[0].audio_clips[0].id))];
    assert!(link_selection(&p, &mut group));
    assert_eq!(group.len(), 2);
    p.tempo_points.push(daw_core::TempoPoint {
        tick: 7680,
        bpm: 60.,
    });
    p.signature_points.push(daw_core::SignaturePoint {
        tick: 7680,
        signature: daw_core::TimeSignature {
            numerator: 3,
            denominator: 4,
        },
    });
    assert!(Plan::new(&p, &group, Extent::Drag(3840)).is_ok());
    // Even if the selected mic follows the tempo, its linked partner may not.
    p.tracks[0].audio_clips[0].follow_tempo = true;
    assert_eq!(
        Plan::new(&p, &group, Extent::Drag(11520)).unwrap_err(),
        clipboard::REPEAT_TEMPO_MISMATCH
    );
    p.tracks[1].audio_clips[0].follow_tempo = true;
    let plan = Plan::new(&p, &group, Extent::Drag(11520)).unwrap();
    plan.commit(&mut p, &group, false).unwrap();
    for row in &p.tracks {
        assert_eq!(row.audio_clips.len(), 4);
        for c in &row.audio_clips {
            assert_eq!(members(&p, row.id, c.id).unwrap().len(), 2);
        }
    }
}

// Diagnostic entry point for this PR's comparable WAV and frame profiles. Not
// part of CI: renders three 16-bar WAVs and preserves them in a temporary folder.
#[test]
#[ignore = "manual demo renders, null comparison and frame timings"]
fn phrase_repeat_render_comparison() {
    use daw_engine::{ExportConfig, ExportRange, WavFormat, export_project_to_wav};
    use std::time::Instant;

    let mut app = crate::DawApp::new();
    app.apply_capture_scenario(crate::capture::Scenario::Repeat);
    let group = app
        .project
        .tracks
        .iter()
        .filter_map(|t| t.clips.first().map(|c| (t.id, SelectedClip::Midi(c.id))))
        .collect::<Vec<_>>();
    let dir = tempfile::tempdir().unwrap().keep();
    println!("Repeat captures: {}", dir.display());
    let mut before = app.project.clone();
    clipboard::drag_copy_clips(&mut before, &group, 46080, 0, false).unwrap();
    let mut manual = app.project.clone();
    for tick in [15360, 30720, 46080] {
        clipboard::drag_copy_clips(&mut manual, &group, tick, 0, false).unwrap();
    }
    let plan = Plan::new(&app.project, &group, Extent::LoopEnd).unwrap();
    plan.commit(&mut app.project, &group, false).unwrap();
    let path = dir.join("after.overdaw");
    app.project.save_to_file(&path).unwrap();
    let after = Project::load_from_file(&path).unwrap();
    assert_eq!(after.tracks, manual.tracks);
    for (label, project) in [("before", before), ("after", after), ("manual", manual)] {
        let config = ExportConfig {
            range: ExportRange::LoopRegion,
            format: WavFormat::Float32,
            tail_secs: 0.,
            dither: false,
            ..Default::default()
        };
        let result =
            export_project_to_wav(&project, &dir.join(format!("{label}.wav")), config).unwrap();
        println!("{label}: {result:?}");
        if label == "manual" {
            continue;
        }
        app.project = project;
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut frame = eframe::Frame::_new_kittest();
        let mut timings = Vec::new();
        for step in 0..340 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1920., 1080.),
                )),
                time: Some(f64::from(step) / 60.),
                ..Default::default()
            };
            let start = Instant::now();
            let mut out = ctx.run_ui(input, |ui| eframe::App::ui(&mut app, ui, &mut frame));
            if step >= 40 {
                timings.push(start.elapsed().as_nanos());
            }
            out.textures_delta.clear();
        }
        timings.sort_unstable();
        println!(
            "UI {label} p50={} p99={} max={} ns",
            timings[149], timings[296], timings[299]
        );
    }
    assert!(
        std::fs::read(dir.join("after.wav")).unwrap()
            == std::fs::read(dir.join("manual.wav")).unwrap()
    );
}

#[test]
fn phrase_repeat_keeps_original_volume_and_replays_sparse_curves() {
    for sparse in [false, true] {
        let mut p = crate::empty_project();
        let t = p.tracks[0].id;
        let id = p.add_clip(t, "Keys", 240, 960).unwrap();
        let group = [(t, SelectedClip::Midi(id))];
        let lane = &mut p.tracks[0].volume_automation;
        lane.enabled = true;
        lane.insert_point(0, 0.2);
        if !sparse {
            lane.insert_point(360, 0.3);
            lane.insert_point(840, 0.9);
        }
        lane.insert_point(4800, 0.7);
        for point in &mut lane.points {
            point.curve = 0.6;
        }
        let before = lane.clone();
        Plan::new(&p, &group, Extent::Drag(2880))
            .unwrap()
            .commit(&mut p, &group, true)
            .unwrap();
        let lane = &p.tracks[0].volume_automation;
        for tick in 0..4800 {
            let source = if (1200..4080).contains(&tick) {
                240 + (tick - 1200) % 960
            } else {
                tick
            };
            let error = lane.value_at(tick).unwrap() - before.value_at(source).unwrap();
            assert!(
                error.abs() < 0.00003,
                "sparse={sparse}, tick={tick}, error={error}"
            );
        }
    }
}
