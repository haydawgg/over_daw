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
    app.edits.begin_frame(Some(initial.clone()));
    app.set_field_mix(id, Some(-0.5), Some(1.2), 1.);
    app.commit_frame_edits(true, false);
    app.set_field_mix(id, Some(0.7), Some(0.5), 1.1);
    app.commit_frame_edits(true, false);
    app.commit_frame_edits(false, false);
    assert_eq!(app.edits.undo_len(), 1);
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
    app.edits.begin_frame(Some(app.project.clone()));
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
    assert!(!daw_core::unsaved_change(&before, &app.project));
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

#[test]
fn field_moves_a_vca_as_a_level_only_handle_and_leaves_its_members() {
    let mut app = DawApp::new();
    let member = app.project.tracks[0].id;
    let vca = app.project.add_vca_track("Band").unwrap();
    app.project.track_mut(member).unwrap().vca = Some(vca);
    app.project.track_mut(member).unwrap().pan = -0.4;
    let member_before = app.project.track(member).unwrap().clone();
    app.edits.begin_frame(Some(app.project.clone()));
    // A drag that moves sideways as well: a VCA has no pan to change.
    app.set_field_mix(vca, Some(0.8), Some(0.5), 1.);
    app.commit_frame_edits(false, true);
    let v = app.project.track(vca).unwrap();
    assert_eq!(v.pan, 0.);
    assert_eq!(v.volume, 0.5);
    // The member keeps its own (pre-VCA) position; the VCA scales it.
    assert_eq!(*app.project.track(member).unwrap(), member_before);
    let sources = app.field_sources();
    let handle = sources.iter().find(|s| s.id == vca).unwrap();
    assert!(handle.vca && handle.pan == 0.);
    let follower = sources.iter().find(|s| s.id == member).unwrap();
    assert_eq!(follower.pan, -0.4);
    assert_eq!(follower.under_vca.as_deref(), Some("Band"));
    app.perform_undo(2.);
    assert_eq!(app.project.track(vca).unwrap().volume, 1.0);
}

#[test]
fn field_trim_offsets_the_lane_like_the_fader_does() {
    use crate::timeline::AutoWriteMode;
    let mut app = DawApp::new();
    let id = app.project.tracks[0].id;
    app.timeline.auto_write_mode = AutoWriteMode::Trim;
    app.timeline.touch_return_ms = 0.0;
    app.project.transport.playing = true;
    {
        let t = app.project.track_mut(id).unwrap();
        t.pan = 0.0;
        for (tick, v) in [(0, -0.5), (960, 0.5), (1920, -0.5), (3840, -0.5)] {
            t.pan_automation.insert_point(tick, v);
        }
        t.pan_automation.enabled = true;
    }
    let undo_before = app.edits.undo_len();
    app.edits.begin_frame(Some(app.project.clone()));
    // The dot moves 0.2 to the right and is held there.
    app.transport.playhead_tick = 480;
    app.set_field_mix(id, Some(0.2), None, 0.0);
    for (i, tick) in [960, 1440].into_iter().enumerate() {
        app.transport.playhead_tick = tick;
        app.poll_auto_write(0.1 + i as f64 * 0.1, true);
    }
    app.poll_auto_write(0.5, false);
    let pan = &app.project.track(id).unwrap().pan_automation;
    assert_eq!(pan.value_at(0), Some(-0.5), "before the gesture");
    assert!(
        (pan.value_at(960).unwrap() - 0.7).abs() < 1e-4,
        "offset by the travel"
    );
    assert_eq!(pan.value_at(3840), Some(-0.5), "after the release");
    assert_eq!(app.edits.undo_len(), undo_before + 1);
}

#[test]
fn field_write_mode_records_level_like_the_fader() {
    use crate::timeline::AutoWriteMode;
    let mut app = DawApp::new();
    let id = app.project.tracks[0].id;
    app.timeline.auto_write_mode = AutoWriteMode::Write;
    app.project.transport.playing = true;
    app.edits.begin_frame(Some(app.project.clone()));
    app.transport.playhead_tick = 480;
    app.set_field_mix(id, None, Some(0.3), 0.0);
    let t = app.project.track(id).unwrap();
    assert_eq!(t.volume, 0.3);
    assert_eq!(t.volume_automation.value_at(480), Some(0.3));
    assert!(t.volume_automation.enabled);
}

#[test]
fn queued_section_reveals_its_page_without_seeking() {
    let mut app = DawApp::new();
    app.project = crate::demo::Starter::Song.project();
    app.project.markers.clear();
    for i in 0..32 {
        app.project.add_marker(i * 3840);
    }
    app.project.transport.loop_region.enabled = false;
    let _engine = attach_engine(&mut app);
    app.enter_perform();
    app.project.transport.playing = true;
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let draw = |app: &mut DawApp| {
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1920., 1080.),
                )),
                ..Default::default()
            },
            |ui| {
                ui.allocate_ui(egui::vec2(1600., 216.), |ui| app.draw_cue_panel(ui));
            },
        );
        output.textures_delta.clear();
    };
    draw(&mut app);
    let target = app.project.sections()[15].clone();
    app.choose_cue(&target);
    draw(&mut app);
    assert_eq!(app.live_views.pad_page, 1);
    assert_eq!(app.transport.playhead_tick, 0);
    app.choose_cue(&target);
    draw(&mut app);
    assert_eq!(app.live_views.pad_page, 0);
    app.live_views.browsing_pads = true;
    app.transport.playhead_tick = target.start_tick;
    draw(&mut app);
    assert_eq!(app.live_views.pad_page, 0);
    app.live_views.browsing_pads = false;
    draw(&mut app);
    assert_eq!(app.live_views.pad_page, 1);
}

#[test]
fn closing_the_cue_panel_cancels_its_pending_cue() {
    let mut app = DawApp::new();
    app.project = crate::demo::Starter::Song.project();
    app.project.transport.loop_region.enabled = false;
    let _engine = attach_engine(&mut app);
    let section = app.project.sections()[1].clone();
    app.open_live_view(View::Desk);
    app.sync_cue_panel();
    app.project.transport.playing = true;
    app.choose_cue(&section);
    assert!(app.live_views.pending.is_some());
    app.timeline.cue_panel_open = false;
    app.sync_cue_panel();
    assert!(app.live_views.pending.is_none());
}

#[test]
fn field_two_axis_trim_matches_a_level_only_drag_even_if_pan_starts_earlier() {
    use crate::timeline::AutoWriteMode;
    // Gain alone is the control. Adding an initial or simultaneous pan move
    // must not change how the same vertical movement trims the mix.
    for (pan_first, pan_together) in [(false, false), (false, true), (true, false)] {
        let mut app = DawApp::new();
        let id = app.project.tracks[0].id;
        app.timeline.auto_write_mode = AutoWriteMode::Trim;
        app.timeline.touch_return_ms = 0.0;
        app.project.transport.playing = true;
        let t = app.project.track_mut(id).unwrap();
        t.pan = 0.0;
        t.volume = 1.0;
        for (tick, pan, gain) in [(0, -0.5, 0.4), (960, 0.5, 0.8), (1920, -0.5, 0.4)] {
            t.pan_automation.insert_point(tick, pan);
            t.volume_automation.insert_point(tick, gain);
        }
        t.pan_automation.enabled = true;
        t.volume_automation.enabled = true;
        let before = t.clone();
        app.edits.begin_frame(Some(app.project.clone()));
        if pan_first {
            app.transport.playhead_tick = 240;
            app.set_field_mix(id, Some(0.2), None, 0.0);
            // A continued pointer move need not have its own frame snapshot.
            app.edits.begin_frame(None);
        }
        app.transport.playhead_tick = 480;
        app.set_field_mix(id, pan_together.then_some(0.2), Some(0.5), 0.1);
        app.transport.playhead_tick = 960;
        app.poll_auto_write(0.2, true);
        app.poll_auto_write(0.3, false);

        let after = app.project.track(id).unwrap().clone();
        let gain = after.volume_automation.value_at(960).unwrap();
        assert!(
            (gain - 0.4).abs() < 1e-4,
            "half of 0.8 should sound as 0.4, got {gain} (pan first={pan_first}, together={pan_together})"
        );
        let expected_pan = if pan_first || pan_together { 0.7 } else { 0.5 };
        assert!((after.pan_automation.value_at(960).unwrap() - expected_pan).abs() < 1e-4);
        for tick in [0, 1920] {
            assert_eq!(
                after.volume_automation.value_at(tick),
                before.volume_automation.value_at(tick)
            );
            assert_eq!(
                after.pan_automation.value_at(tick),
                before.pan_automation.value_at(tick)
            );
        }
        assert_eq!(app.edits.undo_len(), 1);
        app.perform_undo(0.4);
        assert_eq!(app.project.track(id), Some(&before));
        app.perform_redo(0.5);
        assert_eq!(app.project.track(id), Some(&after));
    }
}

#[test]
fn field_two_axis_latch_stays_held_after_release_until_transport_stops() {
    let mut app = DawApp::new();
    let id = app.project.tracks[0].id;
    app.timeline.auto_write_mode = crate::timeline::AutoWriteMode::Latch;
    app.project.transport.playing = true;
    let before = app.project.track(id).unwrap().clone();
    app.edits.begin_frame(Some(app.project.clone()));
    app.transport.playhead_tick = 480;
    app.set_field_mix(id, Some(0.4), Some(0.35), 0.0);
    app.transport.playhead_tick = 960;
    app.poll_auto_write(0.2, false);
    assert!(app.auto_write.writing());
    app.project.transport.playing = false;
    app.poll_auto_write(0.3, false);
    let t = app.project.track(id).unwrap();
    assert_eq!(t.pan_automation.value_at(960), Some(0.4));
    assert_eq!(t.volume_automation.value_at(960), Some(0.35));
    assert!(!app.auto_write.writing());
    assert_eq!(app.edits.undo_len(), 1);
    app.perform_undo(0.4);
    assert_eq!(app.project.track(id), Some(&before));
}

#[test]
fn field_overlaps_cycle_at_true_coordinates_and_drag_the_selected_source() {
    let source = |id, pan| super::field::Source {
        id,
        name: String::new(),
        color: crate::theme::role::accent(),
        pan,
        gain: 0.8,
        fixed: false,
        pan_read: false,
        level_read: false,
        muted: false,
        peak: 0.,
        vca: false,
        under_vca: None,
        width: 1.,
        sounds: true,
    };
    let plot = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800., 400.));
    let lone = super::field::dot_positions(plot, &[source(9, -0.8)])[0];
    let sources: Vec<_> = (0..6)
        .map(|id| source(id, 0.))
        .chain([source(9, -0.8)])
        .collect();
    let dots = super::field::dot_positions(plot, &sources);
    assert_eq!(dots[6], lone);
    let edge: Vec<_> = (0..6).map(|id| source(id, 1.)).collect();
    let at_edge = super::field::dot_positions(plot, &edge);
    assert!(
        at_edge
            .iter()
            .all(|p| p.x == plot.right() && *p == at_edge[0])
    );
    assert!(
        dots[..6]
            .iter()
            .all(|p| p.x == plot.center().x && *p == dots[0])
    );
    let hit = |id, click| super::field::hit_source(&sources, &dots, dots[0], id, click);
    assert_eq!(hit(None, true), Some(0));
    for i in 0..6 {
        assert_eq!(hit(Some(i as u64), true), Some((i + 1) % 6));
        assert_eq!(hit(Some(i as u64), false), Some(i));
    }
    assert_eq!(
        super::field::hit_source(&sources, &dots, plot.min, None, true),
        None
    );
}

/// One frame of `draw` in a `width` x `height` panel: its texts, and how far
/// down it drew.
fn drawn(width: f32, height: f32, mut draw: impl FnMut(&mut egui::Ui)) -> (Vec<String>, f32) {
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let mut bottom = 0.;
    let mut texts = Vec::new();
    for _ in 0..3 {
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, height),
                )),
                ..Default::default()
            },
            |ui| {
                draw(ui);
                bottom = ui.min_rect().bottom();
            },
        );
        output.textures_delta.clear();
        texts = output
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            })
            .collect();
    }
    (texts, bottom)
}

#[test]
fn field_hint_fits_under_the_plot() {
    for (width, height) in [(1900., 820.), (1264., 530.), (700., 420.)] {
        let mut app = DawApp::new();
        let (texts, bottom) = drawn(width, height, |ui| {
            app.sound_field(ui, 0., &mut Default::default());
        });
        assert!(texts.iter().any(|t| t == super::field::FIELD_HINT));
        assert!(bottom <= height + 0.5, "{width}x{height}: drew to {bottom}");
    }
}

#[test]
fn cue_pads_never_cut_the_section_state_and_the_hint_keeps_its_keys() {
    let mut app = DawApp::new();
    app.project.markers.clear();
    for (bar, name) in [
        (0, "A very long opening section"),
        (15, "Chorus"),
        (31, "Out"),
    ] {
        let id = app.project.add_marker(bar * 3840);
        app.project.rename_marker(id, name);
    }
    let sections = app.project.sections();
    let _engine = attach_engine(&mut app);
    app.project.transport.loop_region.enabled = false;
    app.live_views.pending = Some(super::Cue {
        marker: sections[1].marker_id,
        start: sections[1].start_tick,
        end: sections[1].end_tick,
        token: 1,
    });
    // The docked bar, then Perform's large pads.
    for height in [114., 200.] {
        for width in [1580., 940.] {
            let (texts, _) = drawn(width, height, |ui| app.cue_desk(ui));
            for state in ["NOW · ", "NEXT · "] {
                let pad = texts
                    .iter()
                    .find(|t| t.starts_with(state))
                    .unwrap_or_else(|| panic!("no {state:?} pad in {texts:?}"));
                assert!(!pad.contains('…'), "{width}x{height}: {pad:?}");
            }
            assert!(
                texts
                    .iter()
                    .any(|t| t.ends_with("1–9 with the pointer here")),
                "{width}x{height}: {texts:?}"
            );
        }
    }
}

#[test]
fn field_width_is_one_undo_step_and_reaches_the_engine() {
    let mut app = DawApp::new();
    let id = app.project.tracks[0].id;
    let before = app.project.clone();
    app.edits.begin_frame(Some(before.clone()));
    app.set_field_width(id, 1.4);
    app.commit_frame_edits(true, false);
    app.set_field_width(id, 9.);
    app.commit_frame_edits(true, false);
    app.commit_frame_edits(false, false);
    assert_eq!(app.project.track(id).unwrap().stereo_width, 2.);
    assert_eq!(app.edits.undo_len(), 1);
    app.perform_undo(0.);
    assert_eq!(app.project, before);
}

#[test]
fn hovering_solos_in_the_engine_only_and_always_lets_go() {
    let mut app = DawApp::new();
    let first = app.project.tracks[0].id;
    let second = app.project.add_track("Other").unwrap();
    let project = app.project.clone();
    let mut engine = attach_engine(&mut app);
    let peak = |app: &mut DawApp, engine: &mut daw_engine::AudioEngine| {
        app.send_command(Command::NoteOn {
            track_id: first,
            pitch: 60,
            velocity: 120,
        });
        let mut out = vec![0.; 9_600];
        for _ in 0..4 {
            engine.render_interleaved_f32(&mut out, 2);
        }
        out.iter().fold(0_f32, |a, b| a.max(b.abs()))
    };
    assert!(peak(&mut app, &mut engine) > 0.01);
    app.live_views.solo_on_hover = true;
    let frame = |app: &mut DawApp, hovered, now| {
        app.live_views.hovered = hovered;
        app.live_views.field_drawn = hovered.is_some();
        app.sync_sound_field(now);
        app.live_views.hover_soloed
    };
    assert_eq!(
        frame(&mut app, Some((second, 1.)), 1.05),
        None,
        "passing over"
    );
    assert_eq!(frame(&mut app, Some((second, 1.)), 1.2), Some(second));
    assert!(
        peak(&mut app, &mut engine) < 1e-3,
        "the first track is silent"
    );
    assert_eq!(app.project, project, "no solo button changed");
    // The Mixer tab closed under the pointer.
    assert_eq!(frame(&mut app, None, 1.3), None);
    assert!(peak(&mut app, &mut engine) > 0.01);
}

#[test]
fn the_now_card_counts_down_to_the_next_section_and_fits_its_bar() {
    let mut app = DawApp::new();
    app.project.markers.clear();
    for (bar, name) in [(0, "Verse"), (8, "Chorus"), (12, "Out")] {
        let id = app.project.add_marker(bar * 3840);
        app.project.rename_marker(id, name);
    }
    let _engine = attach_engine(&mut app);
    app.project.transport.loop_region.enabled = false;
    let has = |texts: &[String], wanted: &str| texts.iter().any(|t| t == wanted);

    app.transport.playhead_tick = 2 * 3840 + 1920;
    for height in [190., 216., 260., 340., 520.] {
        let (texts, bottom) = drawn(1580., height, |ui| app.cue_desk(ui));
        for wanted in ["Bar 3 of 8", "6 bars left", "NEXT", "Chorus"] {
            assert!(has(&texts, wanted), "no {wanted:?} at {height}: {texts:?}");
        }
        assert!(bottom <= height + 0.5, "{bottom} in {height}");
    }
    // The docked bar has one line for what follows.
    let (texts, bottom) = drawn(1580., 114., |ui| app.cue_desk(ui));
    assert!(has(&texts, "NEXT  /  Chorus"), "{texts:?}");
    assert!(bottom <= 114.5, "{bottom}");

    app.transport.playhead_tick = 7 * 3840;
    assert!(has(
        &drawn(1580., 340., |ui| app.cue_desk(ui)).0,
        "1 bar left"
    ));
    app.transport.playhead_tick = 12 * 3840;
    assert!(has(
        &drawn(1580., 340., |ui| app.cue_desk(ui)).0,
        "End of song"
    ));
    // A loop around the verse never reaches the chorus.
    app.transport.playhead_tick = 3840;
    app.project.transport.loop_region = daw_core::LoopRegion {
        enabled: true,
        start_tick: 0,
        end_tick: 4 * 3840,
    };
    let texts = drawn(1580., 340., |ui| app.cue_desk(ui)).0;
    assert!(has(&texts, "Loop repeats"), "{texts:?}");
    // Past its end the loop no longer applies.
    app.transport.playhead_tick = 5 * 3840;
    let texts = drawn(1580., 340., |ui| app.cue_desk(ui)).0;
    assert!(has(&texts, "Chorus") && !has(&texts, "Loop repeats"));
}
