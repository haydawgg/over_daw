use super::*;

fn transport_buttons(w: &Window) -> usize {
    w.nodes
        .iter()
        .filter(|(label, role, _)| {
            *role == Role::Button
                && ["Play", "Pause", "Stop", "Stop & rewind", "Back to DAW"]
                    .iter()
                    .any(|t| label == t || label.starts_with(&format!("{t} ")))
        })
        .count()
}

#[test]
fn sound_field_sits_in_the_mixer_and_cue_desk_by_the_sections() {
    for (width, height) in [(1280., 800.), (900., 600.)] {
        let mut w = Window::new(width, height);
        // Deliberately off the fine controls' displayed increments. Showing the
        // field, refreshing idle frames or moving focus must not quantize the mix.
        w.app.project.tracks[0].pan = -0.3471;
        w.app.project.tracks[0].volume = 0.7312;
        let expected = w.app.project.clone();

        // Sound Field: the Mixer header's Faders | Field toggle.
        w.view(true);
        w.settle();
        let field = w.segment("Field");
        w.click_at(field.center());
        w.settle();
        assert!(w.app.mixer.field_mode);
        assert_eq!(w.app.bottom_tab, BottomTab::Mixer);
        assert!(
            w.nodes
                .iter()
                .any(|(label, _, _)| label.starts_with("Stereo field")),
            "the field replaces the strips"
        );
        let faders = w.segment("Faders");
        w.click_at(faders.center());
        w.settle();
        assert!(!w.app.mixer.field_mode);
        assert!(!daw_core::unsaved_change(&w.app.project, &expected));

        // Cue Desk: the Sections lane's Cue button docks it by the arrangement,
        // with no transport of its own.
        w.view(false);
        w.settle();
        let transport = transport_buttons(&w);
        let cue = w.find("Cue Desk");
        w.click_at(cue.center());
        w.settle();
        assert!(w.app.timeline.cue_panel_open);
        assert_eq!(transport_buttons(&w), transport, "one transport");
        // 1–9 pick a section while the pointer is over the panel.
        let close = w.find("Close Cue Desk");
        w.step(vec![egui::Event::PointerMoved(
            close.center() + egui::vec2(-24., 24.),
        )]);
        w.step(key_stroke(egui::Key::Num2));
        w.settle();
        assert_eq!(
            w.app.transport.playhead_tick,
            expected.sections()[1].start_tick
        );
        w.click_at(close.center());
        w.settle();
        assert!(!w.app.timeline.cue_panel_open);
        assert!(!daw_core::unsaved_change(&w.app.project, &expected));
    }
}

/// A short window (1080p at 200%, or a small laptop at 150%) once squeezed the
/// track list below egui's minimum scroll height: it overflowed past the
/// arrangement's clip, leaving a sliver of the first track above a blank band.
#[test]
fn a_short_window_keeps_a_visible_track_row_with_or_without_the_cue_desk() {
    for (width, height) in [(600., 394.), (853., 480.)] {
        for cue in [false, true] {
            let mut w = Window::new(width, height);
            w.app.timeline.cue_panel_open = cue;
            w.settle();
            if width > 800. {
                // 1080p at 150%: the slim Cue Desk docks.
                assert_eq!(
                    w.app.timeline.cue_panel_open, cue,
                    "{width}x{height} docks it"
                );
            }
            let (tracks, bottom) = w.app.timeline.last_tracks_viewport;
            assert!(
                tracks.bottom() <= bottom + 0.5,
                "{width}x{height} cue={cue}: track list {tracks:?} overflows {bottom}"
            );
            assert!(
                tracks.height() >= 40.0,
                "{width}x{height} cue={cue}: only {} of the tracks shows",
                tracks.height()
            );
        }
    }
}

/// The ruler, sections and tempo rows are laid out apart from the lanes, after
/// buttons placed by hand in the header column. Bar 1 has to land on the same
/// pixel in all of them, or every clip looks early or late.
#[test]
fn the_ruler_sections_and_tempo_rows_start_exactly_above_the_lanes() {
    for (width, height) in [(1440., 900.), (1280., 800.), (900., 600.), (600., 480.)] {
        for tempo in [false, true] {
            let mut w = Window::new(width, height);
            w.view(false);
            w.app.timeline.tempo_lane.visible = tempo;
            w.settle();
            let rows = &w.app.timeline.last_bar_one;
            assert_eq!(rows.len(), if tempo { 4 } else { 2 });
            for (row, (left, lanes)) in rows.iter().enumerate() {
                assert!(
                    (left - lanes).abs() < 0.1,
                    "{width}x{height} tempo={tempo}: row {row} starts at {left}, the lanes at {lanes}"
                );
            }
        }
    }
}

#[test]
fn release_regression_cue_desk_command_reveals_the_dock() {
    for pattern in [false, true] {
        let mut w = Window::new(1280., 800.);
        if pattern {
            w.app.set_desk_open(true);
        } else {
            w.view(true);
        }
        w.settle();
        let before = w.app.project.clone();
        w.app.palette.open();
        w.settle();
        w.step(vec![egui::Event::Text("cue desk".into())]);
        w.settle();
        w.find("Run Sections: Cue Desk");
        w.step(key_stroke(egui::Key::Enter));
        w.settle();
        assert!(!w.app.palette.is_open());
        assert!(
            w.app.timeline_visible(false),
            "launch from pattern={pattern}"
        );
        assert!(w.screen.contains(w.find("Close Cue Desk").center()));
        assert!(
            !daw_core::unsaved_change(&w.app.project, &before),
            "showing the launcher must not edit the project"
        );
    }
}

#[test]
fn release_regression_cue_keys_do_not_seek_while_renaming_a_track() {
    let mut w = Window::new(1280., 800.);
    w.app.project.transport.loop_region.enabled = false;
    let id = w.app.project.tracks[0].id;
    w.app.selected_track_id = Some(id);
    w.app.focus.editor = crate::EditorFocus::Timeline;
    w.app.run_command(crate::CommandId::CueDesk, &w.ctx, w.time);
    w.settle();
    w.app
        .run_command(crate::CommandId::RenameTrack, &w.ctx, w.time);
    w.settle();
    assert!(
        w.ctx.text_edit_focused(),
        "inline track name owns the keyboard"
    );
    let close = w.find("Close Cue Desk").center();
    w.step(vec![egui::Event::PointerMoved(
        close + egui::vec2(-24., 24.),
    )]);
    let start = w.app.transport.playhead_tick;
    assert_ne!(start, w.app.project.sections()[1].start_tick);
    let mut input = key_stroke(egui::Key::Num2);
    input.insert(1, egui::Event::Text("2".into()));
    w.step(input);
    w.step(key_stroke(egui::Key::Enter));
    w.settle();
    assert!(w.app.project.track(id).unwrap().name.contains('2'));
    assert_eq!(
        w.app.transport.playhead_tick, start,
        "typing 2 must not stage section 2"
    );
}

#[test]
fn release_regression_record_into_timeline_from_mixer_reveals_destination() {
    let mut w = Window::new(1280., 800.);
    w.view(true);
    w.settle();
    // The existing armed destination is deliberately not the clip being edited.
    let armed = w.app.project.tracks[1].id;
    let edited = w.app.project.tracks[0].id;
    for track in &mut w.app.project.tracks {
        track.armed = track.id == armed;
    }
    w.app.selected_track_id = Some(edited);
    w.app.set_desk_open(true);
    w.settle();
    w.click_at(w.find("Record into Timeline").center());
    w.settle();
    assert!(!w.app.desk.open);
    assert_eq!(w.app.selected_track_id, Some(armed));
    assert_eq!(w.app.focus.editor, crate::EditorFocus::Timeline);
    assert!(
        w.app.timeline_visible(false),
        "show the armed track, not the Mixer"
    );
    assert!(
        w.screen.contains(w.find("Cue Desk").center()),
        "the arrangement is drawn"
    );
    assert!(w.app.project.track(armed).unwrap().armed);
    assert!(!w.app.project.track(edited).unwrap().armed);
}

#[test]
fn release_regression_cue_desk_can_dock_over_a_compact_drum_editor() {
    // 1440x1080 at 150%: a newly selected step clip defaults to full-height
    // the first time its native editor is drawn. The cue command must win.
    let mut w = Window::new(960., 720.);
    w.app.set_desk_open(true);
    w.app.new_drum_track();
    w.settle();
    let target = w.app.pattern_target().expect("a step clip is selected");
    assert!(w.app.on_desk_board());
    w.app.run_command(crate::CommandId::CueDesk, &w.ctx, w.time);
    w.settle();
    assert!(
        w.app.timeline_visible(true),
        "the arrangement must be drawn"
    );
    assert!(w.screen.contains(w.find("Close Cue Desk").center()));
    assert_eq!(
        w.app.pattern_target(),
        Some(target),
        "retain the selected beat"
    );
    // Closing the dock does not destroy step-editor navigation or edit state.
    w.click_at(w.find("Close Cue Desk").center());
    w.settle();
    w.click_at(w.find("Expand").center());
    w.settle();
    assert!(!w.app.timeline_visible(true), "explicit Expand still works");
    assert_eq!(w.app.pattern_target(), Some(target));
}

#[test]
fn field_two_axis_touch_drag_returns_pan_and_gain_to_the_audible_mix() {
    let mut w = Window::new(1280., 800.);
    w.view(true);
    w.settle();
    w.click_at(w.segment("Field").center());
    w.settle();
    let id = w.app.project.tracks[0].id;
    w.app.selected_track_id = Some(id);
    let t = w.app.project.track_mut(id).unwrap();
    t.pan = -0.62;
    t.volume = 0.9;
    t.pan_automation = Default::default();
    t.volume_automation = Default::default();
    t.automation_mode = Some(daw_core::AutomationMode::Touch);
    let before = t.clone();
    w.app.project.transport.playing = true;
    w.app.timeline.touch_return_ms = 0.;
    w.app.transport.playhead_tick = 480;
    w.step(vec![]);

    let outer = w
        .nodes
        .iter()
        .find(|(label, _, _)| label.starts_with("Stereo field"))
        .unwrap()
        .2;
    // Locate the painted dot inside the widget's labelled plotting area.
    let plot = egui::Rect::from_min_max(
        outer.min + egui::vec2(41., 20.),
        outer.max - egui::vec2(20., 23.),
    );
    let from = egui::pos2(
        plot.left() + plot.width() * (1. + before.pan) * 0.5,
        plot.bottom() - plot.height() * crate::mixer::gain_to_fader(before.volume),
    );
    let to = from + egui::vec2(plot.width() * 0.16, plot.height() * 0.22);
    let press = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let undo_steps = w.app.edits.undo_len();
    w.step(vec![egui::Event::PointerMoved(from)]);
    w.step(vec![press(from, true)]);
    w.step(vec![egui::Event::PointerMoved(to)]);
    let t = w.app.project.track(id).unwrap();
    assert!(
        t.pan > before.pan + 0.15 && t.volume < before.volume * 0.8,
        "the real pointer drag must move both axes"
    );
    let moved = (t.pan, t.volume);
    // Window::step dispatches the UI. Supply the transport heartbeats that
    // eframe normally dispatches in App::logic before the release frame.
    w.app.transport.playhead_tick = 960;
    w.app.poll_auto_write(w.time, true);
    w.app.poll_auto_write(w.time + 1. / 60., false);
    w.step(vec![press(to, false)]);
    let t = w.app.project.track(id).unwrap();
    assert_eq!(
        (
            t.pan_automation.value_at(960),
            t.volume_automation.value_at(960)
        ),
        (Some(moved.0), Some(moved.1))
    );
    for tick in [479, 961] {
        assert_eq!(
            (
                t.pan_automation.value_at(tick),
                t.volume_automation.value_at(tick)
            ),
            (Some(before.pan), Some(before.volume)),
            "original audible mix outside the gesture at {tick}"
        );
    }
    assert_eq!(w.app.edits.undo_len(), undo_steps + 1);
    w.app.perform_undo(w.time);
    assert_eq!(w.app.project.track(id), Some(&before));
}

#[test]
fn maximized_workspace_controls_restore_the_editor_and_follow_cues() {
    use crate::app_state::Panes;
    let mut w = Window::new(1920., 1032.);
    w.settle();
    let key = w.app.project.tracks[0].id;
    let clip = w.app.project.tracks[0].clips[0].id;
    w.app.selected_clip = Some(crate::SelectedClip::Midi(clip));
    let sections = w.app.project.sections();
    w.choose_segment("Tracks");
    assert_eq!(w.app.layout.panes, Panes::Timeline);
    w.choose_segment("Editor");
    assert!(!w.app.timeline_visible(false));
    w.choose_segment("Split");
    assert!(w.app.timeline_visible(false));
    w.choose_segment("Patterns");
    assert!(w.app.on_desk_board());
    w.choose_segment("Mixer");
    assert_eq!(w.app.bottom_tab, BottomTab::Mixer);
    w.choose_segment("Perform");
    assert!(w.app.timeline.cue_panel_open && !w.app.desk.open);
    let tap = |w: &mut Window, name: &str| {
        let at = w.find(name).center();
        assert!(w.screen.contains(at));
        w.click_at(at);
        w.settle();
    };
    tap(&mut w, "Next section");
    assert_eq!(w.app.transport.playhead_tick, sections[1].start_tick);
    assert_eq!(
        w.app.piano_roll.reveal,
        Some(((key, clip), sections[1].start_tick))
    );
    tap(&mut w, "Previous section");
    assert_eq!(w.app.transport.playhead_tick, sections[0].start_tick);
    w.choose_segment("Arrange");
    assert!(!w.app.timeline.cue_panel_open);
    assert_eq!(w.app.layout.panes, Panes::Split);
    assert!(w.app.piano_roll.reveal.is_none());
    tap(&mut w, "Co-Producer");
    assert!(w.app.coproducer.visible());
    let setup = w.nodes.iter().find(|n| n.0 == "Setup").unwrap().2;
    assert!(setup.left() > w.app.timeline.last_tracks_viewport.0.right());
    w.click_at(setup.center());
    w.settle();
    assert!(w.nodes.iter().any(|n| n.0 == "Allow AI clients"));
    tap(&mut w, "Co-Producer");
    assert!(!w.app.coproducer.visible());
}

#[test]
fn perform_promotes_an_already_docked_cue_desk() {
    let mut w = Window::new(1920., 1009.);
    w.click_at(w.find("Cue Desk").center());
    w.settle();
    assert!(w.app.timeline.cue_panel_open);
    assert!(!w.nodes.iter().any(|n| n.0 == "Next section"));
    w.choose_segment("Perform");
    assert!(w.app.timeline.cue_panel_open);
    assert_eq!(w.app.layout.panes, crate::app_state::Panes::Timeline);
    for name in ["Previous section", "Next section"] {
        assert!(w.screen.contains_rect(w.find(name)));
    }
    w.view(false);
    w.settle();
    assert!(!w.app.timeline.cue_panel_open);
    assert_eq!(w.app.layout.panes, crate::app_state::Panes::Split);
}

#[test]
fn perform_leaves_the_editing_tools_and_inspector_to_arrange() {
    let mut w = Window::new(1600., 900.);
    w.settle();
    let shown = |w: &Window, name: &str| w.nodes.iter().any(|(label, _, _)| label == name);
    assert!(shown(&w, "Split"), "the pane tabs belong to Arrange");
    let inspector = *w.app.inspector_open_mut(false);
    let segment = w.segment("Perform");
    w.click_at(segment.center());
    w.settle();
    assert!(w.app.performing());
    assert!(!*w.app.inspector_open_mut(false));
    assert!(!shown(&w, "Split"));
    let segment = w.segment("Arrange");
    w.click_at(segment.center());
    w.settle();
    assert!(!w.app.performing());
    assert_eq!(
        *w.app.inspector_open_mut(false),
        inspector,
        "Arrange keeps its own"
    );
    assert!(shown(&w, "Split"));
}
