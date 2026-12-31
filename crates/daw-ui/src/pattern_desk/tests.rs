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
    let count = a.edits.undo_labels(&a.project).len();
    assert!(a.desk_place(0).is_err(), "no stacking on the source");
    a.desk_place(2).unwrap();
    assert_eq!(a.edits.undo_labels(&a.project).len(), count + 1);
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
    assert_eq!(a.desk_place_plan(2).unwrap().start, at);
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
    a.edits.mark_clean();
    a.edits.mark_saved(a.project.clone(), &a.project);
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
#[test]
fn rack_velocity_lane_draws_a_contour_on_the_chosen_voice_in_one_undo() {
    use daw_core::steps::{Hit, Pattern};
    use egui::{Event, PointerButton, pos2};
    let (mut a, t, c) = seed();
    let mut p = Pattern::default();
    for step in [0, 4] {
        p.set(0, 0, step, Some(Hit::default()));
    }
    p.set(0, 1, 4, Some(Hit::default()));
    assert!(a.project.update_pattern(t, c, p.clone()));
    let ctx = egui::Context::default();
    theme::install(&ctx);
    ctx.enable_accesskit();
    let mut frame = eframe::Frame::_new_kittest();
    let mut draw = |a: &mut DawApp, events| {
        let raw = egui::RawInput {
            events,
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1600., 900.),
            )),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| eframe::App::ui(a, ui, &mut frame));
        out.textures_delta.clear();
        out.platform_output.accesskit_update.unwrap()
    };
    let pointer = |pos, pressed: Option<bool>| {
        let mut events = vec![Event::PointerMoved(pos)];
        if let Some(pressed) = pressed {
            events.push(Event::PointerButton {
                pos,
                pressed,
                button: PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            });
        }
        events
    };
    let label_of = |tree: &egui::accesskit::TreeUpdate, prefix: &str| {
        tree.nodes
            .iter()
            .find(|(_, n)| n.label().is_some_and(|l| l.starts_with(prefix)))
            .map(|(_, n)| (n.label().unwrap().to_owned(), n.bounds()))
    };
    draw(&mut a, vec![]);
    let tree = draw(&mut a, vec![]);
    assert!(a.on_desk_board());
    let (plot, cols) = a.desk.lane_plot.clone().expect("velocity lane drawn");
    assert_eq!(cols.len(), 16, "one bar per visible step");
    assert!(plot.height() > 30., "{plot:?}");
    assert_eq!(
        label_of(&tree, "Kick velocity").unwrap().0,
        "Kick velocity, steps 1–16"
    );
    assert!(label_of(&tree, "Kick step 5: on, velocity 96").is_some());

    // One stroke from quiet to loud across Kick steps 1-8.
    let history = a.edits.undo_len();
    let at =
        |col: usize, level: f32| pos2(cols[col].center(), plot.bottom() - plot.height() * level);
    draw(&mut a, pointer(at(0, 0.1), None));
    draw(&mut a, pointer(at(0, 0.1), Some(true)));
    draw(&mut a, pointer(at(3, 0.5), None));
    draw(&mut a, pointer(at(7, 0.95), None));
    assert!(a.edits.dragging(), "the stroke is one gesture");
    draw(&mut a, pointer(at(7, 0.95), Some(false)));
    draw(&mut a, vec![]);
    let clip = a.project.clip(t, c).unwrap();
    assert!(clip.pattern_in_sync(), "the MIDI follows the pattern");
    let pressed = clip.pattern.as_deref().unwrap();
    let ramp: Vec<u8> = (0..8)
        .map(|s| {
            pressed
                .hit(0, 0, s)
                .expect("crossed steps become hits")
                .velocity
        })
        .collect();
    assert!(
        ramp.windows(2).all(|w| w[0] <= w[1]) && ramp[0] < 30 && ramp[7] > 110,
        "{ramp:?}"
    );
    assert!(pressed.hit(0, 0, 8).is_none());
    assert_eq!(
        pressed.hit(0, 1, 4),
        p.hit(0, 1, 4),
        "other voices untouched"
    );
    assert_eq!(a.edits.undo_len(), history + 1, "one drag, one Undo");
    a.perform_undo(1.);
    assert_eq!(a.project.clip(t, c).unwrap().pattern.as_deref(), Some(&p));

    // Clicking a voice name moves the lane to that voice.
    let tree = draw(&mut a, vec![]);
    let bounds = label_of(&tree, "Show Snare velocities").unwrap().1.unwrap();
    let name = pos2(
        ((bounds.x0 + bounds.x1) / 2.) as f32,
        ((bounds.y0 + bounds.y1) / 2.) as f32,
    );
    draw(&mut a, pointer(name, Some(true)));
    draw(&mut a, pointer(name, Some(false)));
    let tree = draw(&mut a, vec![]);
    assert_eq!(a.desk.lane, 1);
    assert!(label_of(&tree, "Snare velocity, steps 1–16").is_some());
    assert_eq!(
        a.project.clip(t, c).unwrap().pattern.as_deref(),
        Some(&p),
        "choosing a voice edits nothing"
    );

    // No velocity edits while a take is recording.
    a.project.track_mut(t).unwrap().armed = true;
    let _engine = crate::edit::tests::attach_engine(&mut a);
    a.start_recording(1.);
    let mut edits = FrameEdits::default();
    assert!(!a.desk_press_velocity(t, c, 0, 1, (0, 20), (3, 120), &mut edits));
    assert!(!edits.discrete);
    a.finish_recording(1.5, false);
}

#[test]
fn channel_focus_remembers_live_midi_and_audio_by_id() {
    let (mut a, t, c) = seed();
    let other = a.project.add_track("Audio").unwrap();
    let first_audio = a
        .project
        .add_audio_clip(other, "A", "a.wav", 0, 100)
        .unwrap();
    let second_audio = a
        .project
        .add_audio_clip(other, "B", "b.wav", 200, 100)
        .unwrap();
    a.desk_place(4).unwrap();
    let (_, copy) = a.pattern_target().unwrap();
    assert_ne!(copy, c);
    let before = a.project.clone();
    let undo_count = a.edits.undo_len();

    a.desk_select(other, None);
    assert_eq!(a.selected_clip, Some(SelectedClip::Audio(first_audio)));
    a.desk_select(other, Some(SelectedClip::Audio(second_audio)));
    a.desk_select(t, None);
    assert_eq!(a.pattern_target(), Some((t, copy)));
    a.desk_select(other, None);
    assert_eq!(a.selected_clip, Some(SelectedClip::Audio(second_audio)));

    // Explicit clip/cell choices override the remembered channel focus.
    a.desk_select(t, Some(SelectedClip::Midi(c)));
    a.desk_select(other, None);
    a.desk_select(t, None);
    assert_eq!(a.pattern_target(), Some((t, c)));
    assert_eq!(a.timeline.selection, vec![(t, SelectedClip::Midi(c))]);
    assert_eq!(a.project, before);
    assert_eq!(a.edits.undo_len(), undo_count);
}

#[test]
fn deleted_variation_falls_back_and_reopened_document_forgets_selection() {
    let (mut a, t, c) = seed();
    let other = a.project.add_track("Other").unwrap();
    a.desk_place(4).unwrap();
    let (_, copy) = a.pattern_target().unwrap();
    a.desk_select(other, None);
    assert_eq!(a.selected_clip, None, "empty channels remain empty");

    a.edit(edit::Sync::SEQUENCE, |app| {
        assert!(app.project.delete_clip(t, copy));
    });
    assert!(
        !a.desk
            .last_clips
            .values()
            .any(|&clip| clip == SelectedClip::Midi(copy))
    );
    a.desk_select(t, None);
    assert_eq!(a.pattern_target(), Some((t, c)));
    // Undo restores the clip, not discarded transient focus.
    assert!(a.perform_undo(1.));
    a.desk_select(other, None);
    a.desk_select(t, None);
    assert_eq!(a.pattern_target(), Some((t, c)));

    // A replacement with the same valid track and clip IDs must not inherit
    // the current document's selection.
    a.desk_select(t, Some(SelectedClip::Midi(copy)));
    a.desk_select(other, None);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("other.overdaw.json");
    a.project.save_to_file(&path).unwrap();
    a.edits.mark_clean();
    a.edits.mark_saved(a.project.clone(), &a.project);
    a.request_project_action(ProjectAction::Open(path), 2.);
    assert!(a.project.clip(t, copy).is_some());
    assert!(a.desk.last_clips.is_empty());
    a.desk_select(t, None);
    assert_eq!(a.pattern_target(), Some((t, c)));
}

#[test]
fn pattern_source_label_includes_musical_position() {
    let (mut a, t, c) = seed();
    a.desk_place(4).unwrap();
    let (_, copy) = a.pattern_target().unwrap();
    let meter = a.project.signature_map();
    for (id, expected) in [(c, "bar 1"), (copy, "bar 5")] {
        let clip = a.project.clip(t, id).unwrap();
        let label = source_label(&clip.name, meter.position(clip.start_tick));
        assert!(label.ends_with(expected), "{label}");
    }
    assert!(source_label("Same name", meter.position(meter.bar_tick(4) + 1)).ends_with("05:1:001"));
}

#[test]
fn targets_describe_same_track_multiple_arms_and_live_take() {
    let (mut app, t, _) = seed();
    let other = app.project.add_track("Keys").unwrap();
    for track in &mut app.project.tracks {
        track.armed = track.id == t;
    }
    let (name, detail) = app.editing_target().unwrap();
    assert_eq!(detail.unwrap().0, 1);
    assert_eq!(app.recording_target(), Some(name.clone()));
    app.project.track_mut(other).unwrap().armed = true;
    assert_eq!(app.recording_target(), Some(format!("{name} +1")));
    app.project.track_mut(other).unwrap().armed = false;
    let _engine = crate::edit::tests::attach_engine(&mut app);
    app.start_recording(1.);
    app.project.track_mut(t).unwrap().armed = false;
    app.project.track_mut(other).unwrap().armed = true;
    assert_eq!(app.recording_target(), Some(name));
    app.finish_recording(1.5, false);
    app.project.track_mut(other).unwrap().armed = false;
    assert_eq!(app.recording_target(), None);
}

#[test]
fn loop_pattern_wraps_then_switches_only_on_command() {
    let (mut app, t, c) = seed();
    app.desk_hit(t, c, hit(0, 0, false));
    app.project.clip_mut(t, c).unwrap().length_ticks = 480;
    let mut engine = crate::edit::tests::attach_engine(&mut app);
    let ctx = egui::Context::default();
    app.run_command(CommandId::LoopPattern, &ctx, 0.);
    let mut peaks = [0.0_f32; 2];
    for block in 0..190 {
        let mut out = [0.; 512];
        engine.render_interleaved_f32(&mut out, 2);
        app.drain_engine_queues(256. / 48000.);
        for s in out {
            let peak = &mut peaks[block / 95];
            *peak = peak.max(s.abs());
        }
    }
    assert!(peaks.iter().all(|&p| p > 0.001), "{peaks:?}");
    assert!(app.transport.playhead_tick < 480);
    let region = app.project.transport.loop_region;
    assert!(region.enabled && region.end_tick == 480);
    app.desk_place(4).unwrap();
    assert_eq!(app.project.transport.loop_region, region);
    app.run_command(CommandId::LoopPattern, &ctx, 1.);
    assert_eq!(
        app.project.transport.loop_region.start_tick,
        app.project.signature_map().bar_tick(4)
    );
    app.run_command(CommandId::LoopPattern, &ctx, 2.);
    assert!(!app.project.transport.loop_region.enabled);
    assert!(app.transport.playing_target(&app.project.transport));
}

#[test]
fn variation_respects_target_and_preserves_source_across_undo() {
    let (mut a, t, c) = seed();
    a.desk_hit(t, c, hit(0, 1, false));
    let original = a.project.clip(t, c).unwrap().clone();
    a.desk_show_board(Board::Playlist);
    a.desk.target_bar = Some(4);
    a.run_command(CommandId::MakeVariation, &egui::Context::default(), 0.);
    let (_, copy) = a.pattern_target().unwrap();
    let placed = a.project.clip(t, copy).unwrap().clone();
    assert_eq!(placed.start_tick, a.project.signature_map().bar_tick(4));
    assert_eq!(placed.name, format!("{} – Variation 1", original.name));
    assert_eq!(placed.pattern, original.pattern);
    assert_eq!(a.desk.board, Some(Board::Rack));
    a.desk_hit(t, copy, hit(1, 2, false));
    assert!(a.perform_undo(1.));
    assert_eq!(a.project.clip(t, copy), Some(&placed));
    assert!(a.perform_undo(2.));
    assert_eq!(a.project.clip(t, c), Some(&original));
    assert!(a.project.clip(t, copy).is_none());
}

#[test]
fn eight_bars_paint_and_erase_are_atomic() {
    use gesture::Stroke;
    let (mut a, t, c) = seed();
    let source = (t, SelectedClip::Midi(c));

    let track_len = |a: &DawApp| a.project.track(t).unwrap().clips.len();
    let before = track_len(&a);
    let stride = a.project.clip(t, c).unwrap().length_ticks;
    let meter = a.project.signature_map();
    let start = meter.bar_index(stride);
    let paint = Stroke::Paint(source, start);
    let last = meter.bar_index(stride * 8);
    let plan = a.plan_stroke(paint, t, last).unwrap();
    a.commit_batch(plan).unwrap();
    assert_eq!(track_len(&a), before + 8);
    assert!(a.plan_stroke(paint, t, last).is_err());
    assert!(a.perform_undo(1.));
    assert_eq!(track_len(&a), before);
    a.perform_redo(2.);
    assert_eq!(track_len(&a), before + 8);
    let plan = a.plan_stroke(Stroke::Erase(t, last), t, start).unwrap();
    a.commit_batch(plan).unwrap();
    assert_eq!(track_len(&a), before);
    assert!(a.perform_undo(3.));
    assert_eq!(track_len(&a), before + 8);
}

#[test]
fn placement_rejects_late_audio_collision_and_over_limit_without_changes() {
    use gesture::Stroke;
    let (mut app, t, c) = seed();
    let src = (t, SelectedClip::Midi(c));
    let bar = app.desk_next_bar();
    let len = app.project.clip(t, c).unwrap().length_ticks;
    assert!(app.placement(src, bar, bar * 66).is_err());
    let at = app.project.signature_map().bar_tick(bar) + len * 3 + 3;
    app.project
        .add_audio_clip(t, "occupied", "audio.wav", at, 240)
        .unwrap();
    let before = app.project.clone();
    assert!(
        app.plan_stroke(Stroke::Paint(src, bar), t, bar * 5)
            .is_err()
    );
    assert!(app.plan_stroke(Stroke::Erase(t, bar), t, bar * 5).is_err());
    assert!(app.plan_stroke(Stroke::Copy(src), t + 1, bar).is_err());
    assert_eq!(before, app.project);
}

#[test]
fn patterns_and_the_step_editor_name_every_lane_alike() {
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let mut frame = eframe::Frame::_new_kittest();
    let mut texts = |a: &mut DawApp| {
        let mut texts = Vec::new();
        for _ in 0..3 {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1900., 1600.),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| eframe::App::ui(a, ui, &mut frame));
            out.textures_delta.clear();
            texts = out
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                    _ => None,
                })
                .collect();
        }
        texts
    };
    let mut a = DawApp::new();
    a.apply_capture_scenario(crate::capture::Scenario::PatternDesk);
    let names = crate::step_editor::lane_names(None);
    let desk = texts(&mut a);
    a.set_desk_open(false);
    a.set_panes(crate::app_state::Panes::Editor);
    let steps = texts(&mut a);
    for name in &names {
        assert!(!name.is_empty());
        assert!(desk.contains(name), "Patterns has no {name:?}: {desk:?}");
        assert!(steps.contains(name), "steps have no {name:?}: {steps:?}");
    }
    // A rack's own names win, and an empty pad says which pad it is.
    let mut pads: [String; 16] = Default::default();
    pads[6] = "Dusty hat".into();
    let names = crate::step_editor::lane_names(Some(&pads));
    assert_eq!(
        (names[0].as_str(), names[2].as_str()),
        ("Pad 1", "Dusty hat")
    );
}

#[test]
fn the_rack_fills_a_tall_window_and_scrolls_a_short_one() {
    let (row, lane) = rack::rack_heights(900.);
    assert!(row > 30. && lane > 100., "{row} {lane}");
    assert!(16. * (row + 3.) + 18. + lane + 6. <= 900.);
    assert_eq!(rack::rack_heights(280.).0, 21.);
    assert_eq!(rack::rack_heights(4000.), (44., 130.));
}

#[test]
fn placed_copies_of_a_linked_pattern_are_independent() {
    let (mut a, t, c) = seed();
    a.desk_place(2).unwrap();
    let (_, copy) = a.pattern_target().unwrap();
    a.edit(crate::edit::Sync::NONE, |a| {
        a.project.link_phrases(&[c, copy]).unwrap()
    });
    a.desk_place(5).unwrap();
    let (_, placed) = a.pattern_target().unwrap();
    assert!(a.project.linked_copies(placed).is_empty());
    assert_eq!(a.project.linked_copies(c), [c, copy]);
    // A hit in one linked pattern plays in both, and only there.
    assert!(a.desk_hit(t, copy, hit(0, 1, false)));
    assert_eq!(a.project.clip(t, c).unwrap().notes.len(), 1);
    assert!(a.project.clip(t, placed).unwrap().notes.is_empty());
}
