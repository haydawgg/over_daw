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
        let field = w.find("Field");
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
        let faders = w.find("Faders");
        w.click_at(faders.center());
        w.settle();
        assert!(!w.app.mixer.field_mode);
        assert!(!crate::projects_differ_ignoring_runtime(
            &w.app.project,
            &expected
        ));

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
        assert!(!crate::projects_differ_ignoring_runtime(
            &w.app.project,
            &expected
        ));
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
            !crate::projects_differ_ignoring_runtime(&w.app.project, &before),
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
    w.click_at(w.find("● Record into timeline").center());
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
