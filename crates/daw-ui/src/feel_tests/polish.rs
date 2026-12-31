//! Small layout promises that are easy to break without noticing.
use super::*;

fn demo(width: f32, height: f32) -> Window {
    let mut w = Window::new(width, height);
    w.app.project = crate::demo::starter_demo();
    let project = w.app.project.clone();
    w.app.edits.reset(&project, false);
    let track = &project.tracks[0];
    w.app.selected_track_id = Some(track.id);
    w.app.selected_clip = Some(crate::SelectedClip::Midi(track.clips[0].id));
    w.settle();
    w
}

fn right_click(w: &mut Window, at: egui::Pos2) {
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Secondary,
        pressed,
        modifiers: egui::Modifiers::default(),
    };
    w.step(vec![egui::Event::PointerMoved(at), button(true)]);
    w.step(vec![button(false)]);
    w.settle();
}

#[test]
fn a_tall_menu_scrolls_to_its_last_row_in_a_small_window() {
    for (width, height) in [(1280., 720.), (1024., 640.)] {
        let mut w = demo(width, height);
        w.click_at(w.find("Notes").center());
        w.settle();
        let first = w.find("Insert Chord").center();
        assert!(w.screen.contains(first), "{width}x{height}");
        w.step(vec![egui::Event::PointerMoved(first)]);
        for _ in 0..20 {
            w.step(vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0., -80.),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: egui::Modifiers::default(),
            }]);
        }
        w.settle();
        let last = w.find("Clear Clip");
        assert!(w.screen.contains_rect(last), "{width}x{height}: {last}");
    }
}

#[test]
fn the_first_edit_and_midi_learn_leave_the_view_switch_whole() {
    let mut w = demo(1280., 720.);
    let saved = w.segment("Arrange");
    w.app.edits.mark_unsaved();
    w.settle();
    assert_eq!(w.segment("Arrange"), saved, "the unsaved dot moved it");

    w.app.midi_learn.mode = true;
    w.settle();
    let last = w.segment("Perform");
    for name in ["Export", "AI", "Learn"] {
        assert!(last.right() < w.find(name).left(), "{name} covers it");
    }
}

#[test]
fn a_return_lane_offers_no_clip_it_cannot_hold() {
    let mut w = demo(1280., 720.);
    let lane = |w: &Window, name: &str| {
        let row = w.find(name);
        egui::pos2(w.screen.right() - 60., row.center().y)
    };
    let at = lane(&w, "Reverb");
    right_click(&mut w, at);
    assert!(!w.nodes.iter().any(|n| n.0 == "New MIDI Clip Here"));
}
