// The Mixer's A/B snapshots and VCA faders, driven through the real window.
use super::*;

fn find_role(w: &Window, label: &str, role: Role) -> egui::Rect {
    w.nodes
        .iter()
        .filter(|(text, r, _)| *r == role && (text == label || text.starts_with(label)))
        .min_by(|a, b| a.2.left().total_cmp(&b.2.left()))
        .unwrap_or_else(|| panic!("no {label:?} {role:?}"))
        .2
}

fn right_click(w: &mut Window, at: egui::Pos2) {
    let press = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Secondary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    w.step(vec![egui::Event::PointerMoved(at)]);
    w.step(vec![press(true)]);
    w.step(vec![press(false)]);
    w.settle();
}

#[test]
fn snapshots_store_recall_and_compare_from_the_mixer_header() {
    let mut w = Window::new(1600., 900.);
    w.view(true);
    let track = w.app.project.tracks[0].id;
    let history = w.app.undo.history.undo_len();
    w.click_at(find_role(&w, "Store", Role::ComboBox).center());
    w.settle();
    w.click_at(w.find("Store Current Mix as A").center());
    w.settle();
    assert!(w.app.project.mixes[0].is_some());
    assert_eq!(
        w.app.undo.history.undo_len(),
        history + 1,
        "store is one step"
    );

    let original = w.app.project.track(track).unwrap().volume;
    w.app.project.track_mut(track).unwrap().volume = 0.2;
    w.click_at(find_role(&w, "Store", Role::ComboBox).center());
    w.settle();
    w.click_at(w.find("Store Current Mix as B").center());
    w.settle();
    w.click_at(w.find("Recall mix A").center());
    w.settle();
    assert_eq!(w.app.project.track(track).unwrap().volume, original);
    // Compare flips to the other snapshot, B.
    w.click_at(w.find("A/B").center());
    w.settle();
    assert_eq!(w.app.project.track(track).unwrap().volume, 0.2);
    w.app.perform_undo(w.time);
    assert_eq!(
        w.app.project.track(track).unwrap().volume,
        original,
        "each recall undoes as one step"
    );
}

#[test]
fn add_assign_and_delete_a_vca_from_the_mixer() {
    let mut w = Window::new(1600., 900.);
    w.view(true);
    w.click_at(w.find("Add VCA").center());
    w.settle();
    let vca = w
        .app
        .project
        .tracks
        .iter()
        .find(|t| t.is_vca())
        .expect("a VCA strip")
        .id;
    assert!(w.nodes.iter().any(|(text, _, _)| text == "VCA"), "badge");
    // Assign the first two tracks from their Output menus.
    let members: Vec<u64> = w.app.project.tracks[..2].iter().map(|t| t.id).collect();
    for index in 0..2 {
        let menus: Vec<egui::Rect> = {
            let mut menus: Vec<_> = w
                .nodes
                .iter()
                .filter(|(text, role, _)| *role == Role::ComboBox && text.starts_with("Output:"))
                .map(|n| n.2)
                .collect();
            menus.sort_by(|a, b| a.left().total_cmp(&b.left()));
            menus
        };
        w.click_at(menus[index].center());
        w.settle();
        let name = w.app.project.track(vca).unwrap().name.clone();
        w.click_at(find_role(&w, &name, Role::Button).center());
        w.settle();
    }
    assert_eq!(w.app.project.vca_members(vca), members);

    // Deleting the VCA clears both links in one undo step.
    let before = w.app.project.clone();
    let title = w
        .nodes
        .iter()
        .find(|(text, role, _)| *role == Role::Label && *text == before.track(vca).unwrap().name)
        .expect("VCA title")
        .2;
    right_click(&mut w, title.center());
    w.click_at(w.find("Delete VCA").center());
    w.settle();
    assert!(w.app.project.track(vca).is_none());
    assert!(w.app.project.tracks.iter().all(|t| t.vca.is_none()));
    w.app.perform_undo(w.time);
    assert_eq!(w.app.project.vca_members(vca), members);
    assert!(
        w.app
            .project
            .track(vca)
            .is_some_and(daw_core::Track::is_vca)
    );
}
