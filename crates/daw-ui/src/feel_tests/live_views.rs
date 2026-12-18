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
