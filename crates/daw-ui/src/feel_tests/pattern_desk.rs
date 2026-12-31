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
    let next = w.segment("Playlist").center();
    w.click_at(next);
    w.settle();
    assert_eq!(w.app.desk.board, Some(Board::Playlist));
    let at = w.find("Place Copy").center();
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
    for target in ["Rack", "Playlist", "Clip Editor", "Mixer"] {
        assert!(w.screen.contains(w.segment(target).center()), "{target}");
    }
    assert!(w.screen.contains(w.find("Classic View").center()));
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
    w.click_at(w.find("Place Copy").center());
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
    w.click_at(w.segment("Rack").center());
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

#[test]
fn pattern_desk_paint_cancel_drag_and_erase_with_real_pointer() {
    use super::browser_drop::{drag, press};
    let mut w = Window::new(1600., 900.);
    w.app.set_desk_open(true);
    w.app.new_drum_track();
    let (tid, cid) = w.app.pattern_target().unwrap();
    let bar = w.app.project.signature_map().bar_tick(1);
    w.app.project.clip_mut(tid, cid).unwrap().length_ticks = bar;
    w.app.desk_show_board(Board::Playlist);
    w.settle();
    let count = |w: &Window| w.app.project.track(tid).unwrap().clips.len();
    let first = count(&w);
    let target = |w: &Window, bar| w.find(&format!("Set target to bar {bar} ·")).center();
    w.click_at(w.segment("Paint").center());
    w.settle();
    let from = target(&w, 2);
    let to = target(&w, 4);
    w.step(vec![egui::Event::PointerMoved(from)]);
    w.step(vec![press(from, true)]);
    w.step(vec![egui::Event::PointerMoved(to)]);
    w.step(key_stroke(egui::Key::Escape));
    w.step(vec![press(to, false)]);
    assert_eq!(count(&w), first);
    drag(&mut w, from, to);
    assert_eq!(count(&w), first + 3);
    w.click_at(w.segment("Erase").center());
    w.settle();
    drag(&mut w, from, to);
    assert_eq!(count(&w), first);
    let select = w
        .nodes
        .iter()
        .find(|(text, role, _)| text == "Select" && *role == Role::RadioButton)
        .unwrap()
        .2;
    w.click_at(select.center());
    w.settle();
    let bank = w.find("STEP  /").center();
    drag(&mut w, bank, from);
    assert_eq!(count(&w), first + 1);
    drag(&mut w, from, to);
    assert_eq!(count(&w), first + 2);
    let current = w.app.pattern_target().unwrap();
    let workspace = |w: &Window| {
        w.nodes
            .iter()
            .find(|(label, role, _)| label == "Arrange" && *role == Role::RadioButton)
            .unwrap()
            .2
    };
    let toggle = workspace(&w);
    w.step(modified_key(egui::Key::V, egui::Modifiers::ALT));
    w.settle();
    assert_eq!(
        toggle,
        workspace(&w),
        "long clip names should not move navigation"
    );
    assert!(
        w.nodes.iter().any(
            |(name, _, _)| name.starts_with("EDITING bar 5 · ") && name.contains("Variation 1")
        )
    );
    assert_ne!(w.app.pattern_target().unwrap(), current);
    assert_eq!(w.app.desk.board, Some(Board::Rack));
}

#[test]
fn a_rack_shift_wraps_the_selected_voice_and_undo_restores_the_pattern() {
    let mut w = Window::new(1920., 1032.);
    w.app.set_desk_open(true);
    w.app.new_drum_track();
    w.settle();
    let (t, c) = w.app.pattern_target().unwrap();
    let first = w
        .nodes
        .iter()
        .find(|n| n.0 == "Kick step 1: off")
        .unwrap()
        .2;
    w.click_at(first.center());
    w.settle();
    let before = w.app.project.clip(t, c).unwrap().clone();
    let source = before.pattern.as_ref().unwrap();
    let count = w.app.edits.undo_len();
    w.click_at(w.find("Shift Left").center());
    w.settle();
    let after = w.app.project.clip(t, c).unwrap().pattern.as_ref().unwrap();
    assert!(after.hit(0, 0, 0).is_none());
    assert_eq!(source.hit(0, 0, 0), after.hit(0, 0, source.length - 1));
    assert_eq!(w.app.edits.undo_len(), count + 1);
    w.app.perform_undo(w.time);
    assert_eq!(w.app.project.clip(t, c).unwrap(), &before);
}

#[test]
fn song_lab_playlist_links_and_detaches_without_changing_copy() {
    let mut w = Window::new(1280., 800.);
    w.app.set_desk_open(true);
    w.app.new_drum_track();
    w.settle();
    let (t, c) = w.app.pattern_target().unwrap();
    w.click_at(w.segment("Playlist").center());
    w.settle();
    let at = w.find("Place linked").center();
    assert!(w.screen.contains(at));
    w.click_at(at);
    w.settle();
    assert_eq!(w.app.project.phrase_group(t, c).unwrap().clips.len(), 2);
    w.click_at(w.find("Make unique").center());
    w.settle();
    assert!(w.app.project.phrase_group(t, c).is_none());
    assert!(w.screen.contains(w.find("Place Copy").center()));
}
