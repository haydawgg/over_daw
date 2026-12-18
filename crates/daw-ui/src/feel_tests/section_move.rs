// Moving a section moves all of its music, including a short final clip.
use super::*;

fn pointer(pos: egui::Pos2, button: egui::PointerButton, pressed: bool) -> egui::Event {
    egui::Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers: egui::Modifiers::NONE,
    }
}

#[test]
fn timeline_move_earlier_moves_a_short_final_section_completely() {
    const BAR: u64 = 3840;
    let mut song = daw_core::Project::demo_4bar();
    song.tracks.truncate(1);
    song.tracks[0].clips.clear();
    song.markers.clear();
    let track = song.tracks[0].id;
    let a = song.add_clip(track, "A clip", 0, BAR).unwrap();
    let b = song.add_clip(track, "B clip", BAR, BAR / 4).unwrap();
    song.add_section(0, "Alpha");
    song.add_section(BAR, "Bravo");
    let mut w = Window::new(1280., 800.);
    w.app.project = song.clone();
    w.app.selected_track_id = Some(track);
    w.settle();
    let on = w
        .nodes
        .iter()
        .find(|(s, _, _)| s.starts_with("Bravo · "))
        .unwrap_or_else(|| panic!("no Timeline Bravo: {:?}", w.nodes))
        .2
        .center();
    w.step(vec![egui::Event::PointerMoved(on)]);
    w.step(vec![pointer(on, egui::PointerButton::Secondary, true)]);
    w.step(vec![pointer(on, egui::PointerButton::Secondary, false)]);
    w.settle();
    w.click_at(w.find("Move Earlier").center());
    w.settle();
    let project = &w.app.project;
    assert_eq!(
        project.clip(track, b).unwrap().start_tick,
        0,
        "Bravo didn't move"
    );
    assert_eq!(
        project.clip(track, a).unwrap().start_tick,
        BAR,
        "Alpha moved by less than Bravo's complete section"
    );
    assert_eq!(
        project
            .markers
            .iter()
            .map(|m| (m.tick, m.name.as_str()))
            .collect::<Vec<_>>(),
        [(0, "Bravo"), (BAR, "Alpha")]
    );
    w.app.perform_undo(1.);
    assert_eq!(w.app.project, song);
}
