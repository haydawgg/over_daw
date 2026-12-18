use super::*;
use crate::pattern_desk::Board;
#[test]
fn pattern_desk_full_window_keys_selection_pads_and_copy() {
    let mut w = Window::new(1280., 800.);
    w.app.set_desk_open(true);
    w.app.new_drum_track();
    w.settle();
    let (t, c) = w.app.pattern_target().unwrap();
    let pad = w
        .nodes
        .iter()
        .find(|(name, role, _)| *role == Role::CheckBox && name == "Kick step 2: off")
        .expect("accessible pad")
        .2
        .center();
    assert!(w.screen.contains(pad));
    w.click_at(pad);
    assert!(
        w.app
            .project
            .clip(t, c)
            .unwrap()
            .pattern
            .as_ref()
            .unwrap()
            .hit(0, 0, 1)
            .is_some()
    );
    let next = w.find("Playlist").center();
    w.click_at(next);
    w.settle();
    assert_eq!(w.app.desk.board, Some(Board::Playlist));
    let at = w.find("Place copy").center();
    assert!(w.screen.contains(at));
    w.click_at(at);
    let (_, copy) = w.app.pattern_target().expect("copy selected");
    assert_ne!(copy, c);
    w.step(modified_key(egui::Key::Num4, egui::Modifiers::ALT));
    assert_eq!(w.app.bottom_tab, BottomTab::Mixer);
    w.step(modified_key(egui::Key::Num1, egui::Modifiers::ALT));
    assert_eq!(w.app.desk.board, Some(Board::Rack));
    assert_eq!(w.app.pattern_target(), Some((t, copy)));
}
#[test]
fn zoomed_pattern_desk_keeps_navigation_and_all_step_pages_reachable() {
    let mut w = Window::new(600., 420.);
    w.app.set_desk_open(true);
    w.app.new_drum_track();
    w.settle();
    for target in ["Rack", "Playlist", "Clip editor", "Mixer", "Classic view"] {
        assert!(w.screen.contains(w.find(target).center()), "{target}");
    }
    // At this width, the grid pages instead of cropping the last voice/step.
    let last_page = w.find("9–16").center();
    assert!(w.screen.contains(last_page));
    w.click_at(last_page);
    w.settle();
    let pad = w
        .nodes
        .iter()
        .find(|(n, _, _)| n == "Kick step 16: off")
        .expect("last step");
    assert!(w.screen.contains(pad.2.center()));
}
