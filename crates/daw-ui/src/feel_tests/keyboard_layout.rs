use super::*;
use crate::{EditorFocus, SelectedClip};
use egui::{Key, Modifiers as M};

fn demo() -> Window {
    let mut w = Window::new(1440., 900.);
    w.app.apply_capture_scenario(crate::capture::Scenario::Demo);
    w.settle();
    w
}

#[test]
fn sample_navigation_never_operates_the_editor_behind_it() {
    for editor in [EditorFocus::Timeline, EditorFocus::PianoRoll] {
        let mut w = demo();
        w.app.samples.open = true;
        w.app.samples.files = vec!["Kick.wav".into(), "Hat.wav".into()];
        w.app.focus.editor = editor;
        if editor == EditorFocus::PianoRoll {
            let notes = &mut w.app.project.tracks[0].clips[0].notes;
            notes.truncate(1);
            notes[0].start_tick = 960;
        }
        w.settle();
        if editor == EditorFocus::PianoRoll {
            w.step(modified_key(Key::A, M::COMMAND));
        }
        let before = w.app.project.clone();
        let selection = (w.app.selected_track_id, w.app.selected_clip);
        w.click_at(w.app.samples.panel_rect.left_bottom() + egui::vec2(30., -20.));
        assert!(w.app.samples.has_focus);
        w.step(key_stroke(Key::ArrowDown));
        assert_eq!(w.app.samples.selected, w.app.samples.files.first().cloned());
        w.step(key_stroke(Key::ArrowRight));
        assert_eq!(
            selection,
            (w.app.selected_track_id, w.app.selected_clip),
            "{editor:?}"
        );
        assert_eq!(
            before.tracks[0].clips[0].notes, w.app.project.tracks[0].clips[0].notes,
            "{editor:?}"
        );
        assert!(!w.app.edits.can_undo());
        w.click_at(egui::pos2(2., 3.));
        w.step(key_stroke(Key::ArrowDown));
        assert!(!w.app.samples.has_focus);
        assert_eq!(w.app.samples.selected, w.app.samples.files.first().cloned());
        if editor == EditorFocus::Timeline {
            assert_ne!(selection.0, w.app.selected_track_id);
        } else {
            assert_ne!(
                before.tracks[0].clips[0].notes,
                w.app.project.tracks[0].clips[0].notes
            );
        }
    }
}

#[test]
fn duplicate_track_works_in_each_editor_and_undo_takes_one_step() {
    for focus in [
        EditorFocus::Mixer,
        EditorFocus::PianoRoll,
        EditorFocus::Timeline,
    ] {
        let mut w = demo();
        if focus == EditorFocus::Mixer {
            w.view(true);
            w.settle();
        }
        w.app.focus.editor = focus;
        let original = w.app.project.tracks.len();
        w.step(modified_key(Key::D, M::COMMAND | M::SHIFT));
        assert_eq!(w.app.project.tracks.len(), original + 1, "{focus:?}");
        w.step(modified_key(Key::Z, M::COMMAND));
        assert_eq!(w.app.project.tracks.len(), original, "{focus:?}");
        assert!(!w.app.edits.can_undo());
    }
}

#[test]
fn saved_layout_recall_retargets_shortcuts_after_the_editors_have_drawn() {
    let mut w = demo();
    w.app.studio.library = serde_json::from_value(serde_json::json!({
        "grooves":{}, "layouts":{
            "Console":{"tab":2,"height":null,"inspector":false,"mixer_inspector":false,"samples":false,"keyboard":false,"overview":false,"zoom":25.},
            "Rack":{"tab":1,"height":null,"inspector":false,"mixer_inspector":false,"samples":false,"keyboard":false,"overview":false,"zoom":25.},
            "Notes":{"tab":0,"height":null,"inspector":false,"mixer_inspector":false,"samples":false,"keyboard":false,"overview":false,"zoom":25.}
        }
    })).unwrap();
    w.click_at(w.find("View").center());
    w.settle();
    w.click_at(w.find("Layouts").center());
    w.settle();
    w.click_at(w.find("Console").center());
    assert_eq!(w.app.bottom_tab, BottomTab::Mixer);
    assert_eq!(w.app.focus.editor, EditorFocus::Mixer);
    assert!(matches!(w.app.selected_clip, Some(SelectedClip::Midi(_))));
    w.click_at(w.find("View").center());
    w.settle();
    w.click_at(w.find("Layouts").center());
    w.settle();
    w.click_at(w.find("Notes").center());
    assert_eq!(w.app.bottom_tab, BottomTab::PianoRoll);
    assert_eq!(w.app.focus.editor, EditorFocus::PianoRoll);
    w.click_at(w.find("View").center());
    w.settle();
    w.click_at(w.find("Layouts").center());
    w.settle();
    w.click_at(w.find("Rack").center());
    assert_eq!(w.app.bottom_tab, BottomTab::Devices);
    assert_eq!(w.app.focus.editor, EditorFocus::Timeline);
    // The menu closes on the next frame.
    w.settle();
    w.step(key_stroke(Key::ArrowDown));
    assert_eq!(w.app.selected_track_id, Some(w.app.project.tracks[1].id));
}

#[test]
fn status_controls_dont_overlap_at_minimum_window_with_250_percent_zoom() {
    let mut w = Window::new(384., 216.);
    w.app
        .set_status("Added return Reverb 2 and selected it", false, w.time);
    w.step(vec![]);
    let dismiss = w.find("Dismiss message");
    let offline = w.find("Offline");
    for (name, role, bounds) in &w.nodes {
        if *role == Role::Button && name == "Set Up Audio" {
            assert!(!bounds.intersects(dismiss), "{bounds:?} vs {dismiss:?}");
        }
    }
    assert!(
        dismiss.right() <= offline.left(),
        "{dismiss:?} vs {offline:?}"
    );
    w.click_at(dismiss.center());
    assert!(w.app.status_messages_for_test().is_empty());
}

#[test]
fn piano_roll_tool_hints_show_the_remapped_keys() {
    let mut w = demo();
    w.ctx.set_os(egui::os::OperatingSystem::Windows);
    w.app.shortcuts = crate::shortcuts::Editor::new(
        serde_json::from_value(serde_json::json!({
            "current":{"EditTool":"alt+F8","DrawTool":"alt+F9","EraseTool":"alt+F10"}
        }))
        .unwrap(),
    );
    w.ctx
        .global_style_mut(|style| style.interaction.tooltip_delay = 0.);
    w.step(vec![]);
    for (name, expected) in [("Edit", "Alt+F8"), ("Draw", "Alt+F9"), ("Erase", "Alt+F10")] {
        let at = w
            .nodes
            .iter()
            .find(|(s, r, _)| s == name && *r == Role::RadioButton)
            .unwrap()
            .2
            .center();
        w.step(vec![egui::Event::PointerMoved(at)]);
        for _ in 0..8 {
            w.step(vec![]);
        }
        w.time += 1. / 60.;
        let mut out = w.ctx.run_ui(
            egui::RawInput {
                time: Some(w.time),
                screen_rect: Some(w.screen),
                ..Default::default()
            },
            |ui| eframe::App::ui(&mut w.app, ui, &mut w.frame),
        );
        out.textures_delta.clear();
        let labels: Vec<_> = out
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text().contains("drag") => Some(t.galley.text()),
                _ => None,
            })
            .collect();
        assert!(
            labels.iter().any(|s| s.contains(expected)),
            "{name} expected {expected}, found {labels:?}"
        );
    }
}

#[test]
fn arrangement_toolbar_stays_on_screen_beside_the_browser() {
    let mut w = Window::new(1024., 640.);
    w.app.layout.show_synth_panel = true;
    w.app.set_sample_browser_open(true);
    w.settle();
    let edge = w.app.samples.panel_rect.left();
    for label in ["Actions", "Arrangement view options"] {
        let at = w.find(label);
        assert!(at.right() <= edge, "{label} at {at:?} runs under {edge}");
    }
    let before = w.app.timeline.pixels_per_beat;
    w.click_at(w.find("Arrangement view options").center());
    w.settle();
    w.click_at(w.find("Zoom In").center());
    w.settle();
    assert!(w.app.timeline.pixels_per_beat > before);
}
