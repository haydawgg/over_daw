use super::*;
use eframe::egui::{Event, Key, Modifiers};

fn release_key(window: &mut Window, key: Key, modifiers: Modifiers) {
    window.step(vec![
        Event::ModifiersChanged(modifiers),
        Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers,
        },
    ]);
    window.step(vec![
        Event::Key {
            key,
            physical_key: Some(key),
            pressed: false,
            repeat: false,
            modifiers,
        },
        Event::ModifiersChanged(Modifiers::NONE),
    ]);
    for _ in 0..4 {
        window.step(vec![]);
    }
}

fn click(window: &mut Window, label: &str, role: Role) {
    let rect = window
        .nodes
        .iter()
        .find(|(text, node, _)| text == label && *node == role)
        .unwrap_or_else(|| panic!("missing {label:?} ({role:?}) in {:?}", window.nodes))
        .2;
    assert!(window.screen.contains_rect(rect), "{label}: {rect:?}");
    window.click_at(rect.center());
    for _ in 0..4 {
        window.step(vec![]);
    }
}

#[test]
fn mixer_submix_routes_the_chosen_channels_as_one_undo_step() {
    for (width, height) in [(768., 540.), (960., 600.), (1280., 720.), (1920., 1080.)] {
        let mut w = Window::new(width, height);
        let a = w.app.project.tracks[0].id;
        let b = w.app.project.tracks[1].id;
        let name_b = w.app.project.tracks[1].name.clone();
        let before = w.app.project.clone();

        w.view(true);
        w.settle();
        click(&mut w, "Create Submix…", Role::Button);
        assert!(w.app.submix_prompt.is_some());
        click(&mut w, &name_b, Role::CheckBox);
        assert_eq!(w.app.project, before);
        click(&mut w, "Create Submix", Role::Button);
        let bus = w.app.selected_track_id.unwrap();
        assert!(w.app.submix_prompt.is_none());
        assert!(w.app.project.track(bus).unwrap().is_group());
        assert_eq!(w.app.project.track(a).unwrap().output_bus, Some(bus));
        assert_eq!(w.app.project.track(b).unwrap().output_bus, Some(bus));
        assert_eq!(w.app.undo.history.undo_len(), 1);
        assert_eq!(
            w.app.undo.history.undo_labels(&w.app.project),
            ["Create Submix"]
        );

        let after = w.app.project.clone();
        release_key(&mut w, Key::Z, Modifiers::COMMAND);
        assert_eq!(w.app.project, before);
        assert!(!w.app.undo.history.can_undo());
        release_key(&mut w, Key::Z, Modifiers::COMMAND.plus(Modifiers::SHIFT));
        assert_eq!(w.app.project, after);
    }
}

#[test]
fn mixer_submix_mixed_outputs_and_escape_do_not_change_the_project() {
    let mut w = Window::new(960., 600.);
    let b = w.app.project.tracks[1].id;
    let name_b = w.app.project.tracks[1].name.clone();
    assert!(w.app.project.set_hardware_output(b, Some(0)));
    w.view(true);
    w.settle();
    let before = w.app.project.clone();
    click(&mut w, "Create Submix…", Role::Button);
    click(&mut w, &name_b, Role::CheckBox);
    // Click the visible action even though its mixed-route preflight disables it.
    click(&mut w, "Create Submix", Role::Button);
    assert!(w.app.submix_prompt.is_some());
    assert_eq!(w.app.project, before);
    release_key(&mut w, Key::Escape, Modifiers::NONE);
    assert!(w.app.submix_prompt.is_none());
    assert_eq!(w.app.project, before);
    assert!(!w.app.undo.history.can_undo());
}

#[test]
fn mixer_submix_escape_from_focused_name_is_not_a_global_command() {
    let mut w = Window::new(768., 540.);
    w.view(true);
    w.settle();
    let before = w.app.project.clone();
    click(&mut w, "Create Submix…", Role::Button);
    assert!(w.ctx.text_edit_focused());
    release_key(&mut w, Key::Escape, Modifiers::NONE);
    assert!(w.app.submix_prompt.is_none());
    assert!(!w.app.undo.history.can_undo());
    assert_eq!(w.app.project, before);
}
