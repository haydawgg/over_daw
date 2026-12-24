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

#[test]
fn pattern_desk_channel_switches_keep_the_bar_five_variation() {
    let mut w = Window::new(1600., 900.);
    // This check isolates clip selection from optional recording-arm follow.
    w.app.recording.arm_follows = false;
    w.app.set_desk_open(true);
    w.app.new_drum_track();
    let (track, original) = w.app.pattern_target().unwrap();
    w.app.project.track_mut(track).unwrap().name = "Variation channel".into();
    w.app.new_drum_track();
    let (other, other_clip) = w.app.pattern_target().unwrap();
    w.app.project.track_mut(other).unwrap().name = "Other channel".into();
    w.app
        .desk_select(track, Some(crate::SelectedClip::Midi(original)));
    w.app.desk_show_board(Board::Playlist);
    w.settle();
    // Choose bar five in the Playlist, even if the source is one bar long.
    w.click_at(w.find("05").center());
    w.settle();
    w.click_at(w.find("Place copy").center());
    w.settle();
    let (_, copy) = w.app.pattern_target().unwrap();
    assert_ne!(copy, original);
    assert_eq!(
        w.app.project.clip(track, copy).unwrap().start_tick,
        w.app.project.signature_map().bar_tick(4)
    );
    let source_before = w.app.project.clip(track, original).unwrap().clone();
    let copy_before = w.app.project.clip(track, copy).unwrap().clone();
    let before = w.app.project.clone();
    let history = w.app.edits.undo_len();

    // Rightmost matching button is the Playlist's channel row, not the Bank.
    let playlist_row = |w: &Window, label: &str| {
        w.nodes
            .iter()
            .filter(|(name, role, _)| {
                *role == Role::Button && (name == label || name.starts_with(&format!("{label} ")))
            })
            .max_by(|a, b| a.2.left().total_cmp(&b.2.left()))
            .unwrap()
            .2
            .center()
    };
    w.click_at(playlist_row(&w, "Other channel"));
    w.settle();
    assert_eq!(w.app.pattern_target(), Some((other, other_clip)));
    w.click_at(playlist_row(&w, "Variation channel"));
    w.settle();
    assert_eq!(w.app.pattern_target(), Some((track, copy)));

    // The Bank is the leftmost match. Switch to Rack and try that path too.
    w.click_at(w.find("Rack").center());
    w.settle();
    w.click_at(w.find("Other channel").center());
    w.settle();
    assert_eq!(w.app.pattern_target(), Some((other, other_clip)));
    w.click_at(w.find("Variation channel").center());
    w.settle();
    assert_eq!(w.app.pattern_target(), Some((track, copy)));

    // Keyboard users pick tracks using the command palette.
    invoke_palette(&mut w, "Track: Other channel");
    w.settle();
    assert_eq!(w.app.pattern_target(), Some((other, other_clip)));
    invoke_palette(&mut w, "Track: Variation channel");
    w.settle();
    assert_eq!(w.app.pattern_target(), Some((track, copy)));
    assert_eq!(w.app.project, before);
    assert_eq!(w.app.edits.undo_len(), history);

    // Click a real pad. The original must remain untouched, and a single
    // Undo restores the variation without undoing placement.
    let pad = w
        .nodes
        .iter()
        .find(|(name, role, _)| *role == Role::CheckBox && name == "Snare step 3: off")
        .expect("editable variation pad")
        .2
        .center();
    w.click_at(pad);
    w.settle();
    assert_eq!(w.app.project.clip(track, original), Some(&source_before));
    assert_ne!(w.app.project.clip(track, copy), Some(&copy_before));
    assert_eq!(w.app.edits.undo_len(), history + 1);
    assert!(w.app.perform_undo(1.));
    assert_eq!(w.app.project.clip(track, original), Some(&source_before));
    assert_eq!(w.app.project.clip(track, copy), Some(&copy_before));
}
