use super::*;
use crate::live_views::View;

#[test]
fn native_views_open_from_real_search_handle_keys_and_restore_the_editor() {
    for (width, height) in [(1280., 800.), (620., 520.)] {
        let mut w = Window::new(width, height);
        // Deliberately off the fine controls' displayed increments. Opening the
        // panel, refreshing idle frames or moving focus must not quantize the mix.
        w.app.project.tracks[0].pan = -0.3471;
        w.app.project.tracks[0].volume = 0.7312;
        let expected = w.app.project.clone();
        let selected = (
            w.app.selected_track_id,
            w.app.selected_clip,
            w.app.focus.editor,
            w.app.bottom_tab,
        );
        invoke_palette(&mut w, "Sound Field");
        w.settle();
        assert_eq!(w.app.live_views.view, Some(View::Field));
        assert!(w.screen.contains_rect(w.find("Back to DAW")));
        w.step(key_stroke(egui::Key::Delete));
        w.settle();
        assert_eq!(
            w.app.project, expected,
            "background editor must not receive Delete"
        );
        let toggle = w
            .nodes
            .iter()
            .find(|(label, _, _)| label.contains("03  Cue Desk"))
            .expect("in-app switch")
            .2
            .center();
        w.click_at(toggle);
        w.settle();
        assert_eq!(w.app.live_views.view, Some(View::Desk));
        w.step(key_stroke(egui::Key::Num2));
        w.settle();
        assert_eq!(
            w.app.transport.playhead_tick,
            expected.sections()[1].start_tick
        );
        w.step(key_stroke(egui::Key::Escape));
        w.settle();
        assert_eq!(w.app.live_views.view, None);
        assert_eq!(
            (
                w.app.selected_track_id,
                w.app.selected_clip,
                w.app.focus.editor,
                w.app.bottom_tab
            ),
            selected
        );
        assert!(!crate::projects_differ_ignoring_runtime(
            &w.app.project,
            &expected
        ));
    }
}
