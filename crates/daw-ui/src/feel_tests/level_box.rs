// The mixer's dB value boxes: clicking in and out changes nothing, and a typed
// level is one undo step even though it lands when focus leaves the box.
use super::*;
use crate::commands::CommandId;

fn first_level_box(w: &Window) -> egui::Rect {
    w.nodes
        .iter()
        .filter(|(label, _, _)| label.starts_with("Drag or type a level in dB"))
        .min_by(|a, b| a.2.left().total_cmp(&b.2.left()))
        .expect("a dB value box in the mixer")
        .2
}

fn mixer_window() -> Window {
    let mut w = Window::new(1280.0, 720.0);
    let (ctx, time) = (w.ctx.clone(), w.time);
    w.app.run_command(CommandId::WorkspaceMix, &ctx, time);
    w.settle();
    w
}

/// Somewhere in the window that takes no click (beside the level box).
fn away_from(level: egui::Rect) -> egui::Pos2 {
    egui::pos2(level.center().x + 300.0, 700.0)
}

#[test]
fn clicking_into_a_level_box_and_out_again_leaves_the_level_alone() {
    let mut w = mixer_window();
    let level = first_level_box(&w);
    let before = w.app.project.clone();
    w.click_at(level.center());
    w.settle();
    assert!(
        w.ctx.egui_wants_keyboard_input(),
        "the box is editing its text"
    );
    w.click_at(away_from(level));
    w.settle();
    assert!(
        !daw_core::undoable_change(&before, &w.app.project),
        "a click in and out must not round the level to the displayed tenth of a dB"
    );
    assert_eq!(w.app.edits.undo_len(), 0);
    assert!(!w.app.edits.is_dirty());
}

#[test]
fn a_typed_level_is_one_undo_step_when_focus_leaves_the_box() {
    let mut w = mixer_window();
    let level = first_level_box(&w);
    let before = w.app.project.clone();
    w.click_at(level.center());
    w.settle();
    // Focusing selects all, so typing replaces the shown level.
    w.step(vec![egui::Event::Text("-6".to_owned())]);
    w.click_at(away_from(level));
    w.settle();
    let changed: Vec<_> = before
        .tracks
        .iter()
        .zip(&w.app.project.tracks)
        .filter(|(a, b)| a.volume != b.volume)
        .map(|(_, b)| b.volume)
        .collect();
    assert_eq!(changed.len(), 1, "exactly one fader moved");
    assert!((crate::mixer::gain_to_db(changed[0]) + 6.0).abs() < 1e-3);
    assert_eq!(w.app.edits.undo_len(), 1, "the typed level is undoable");
    let time = w.time;
    assert!(w.app.perform_undo(time));
    assert!(!daw_core::undoable_change(&before, &w.app.project));
}
