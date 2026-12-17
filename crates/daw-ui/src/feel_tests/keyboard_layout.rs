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
        assert!(!w.app.undo.history.can_undo());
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
        assert!(!w.app.undo.history.can_undo());
    }
}

#[test]
fn mixer_shift_tab_opens_devices_without_a_focused_widget() {
    let mut w = demo();
    w.view(true);
    w.settle();
    assert_eq!(w.app.focus.editor, EditorFocus::Mixer);
    w.step(modified_key(Key::Tab, M::SHIFT));
    assert_eq!(w.app.bottom_tab, BottomTab::Devices);
    assert_eq!(w.app.focus.editor, EditorFocus::Timeline);
}

#[test]
fn project_switch_clears_learn_and_plugin_gestures_even_when_track_ids_repeat() {
    use crate::edit::ParamGestureKey;
    for key in [
        ParamGestureKey::ClapWindow,
        ParamGestureKey::DeviceChain,
        ParamGestureKey::MidiLearn,
    ] {
        let mut app = DawApp::new();
        app.midi_learn.mode = true;
        app.arm_midi_learn(daw_core::MidiLearnTarget::MasterVolume, 0.);
        app.midi_learn.high_ccs.insert((0, 1, 5));
        app.midi_learn.gesture_last = Some(0.);
        app.begin_param_gesture(key);
        let generation = app.doc.generation;
        app.request_project_action(crate::ProjectAction::New, 1.);
        assert_ne!(app.doc.generation, generation);
        assert!(!app.midi_learn.mode && app.midi_learn.target.is_none());
        assert!(app.midi_learn.high_ccs.is_empty() && app.midi_learn.gesture_last.is_none());
        assert!(app.undo.param_gesture.is_none());
        assert!(!app.undo.history.can_undo());
        assert!(app.begin_param_gesture(key));
        app.project.master_volume = 0.55;
        app.end_param_gesture(key);
        assert!(app.undo.history.can_undo());
    }
}

#[test]
fn studio_take_jump_restores_the_timeline_and_its_arrows() {
    let mut w = demo();
    w.view(true);
    let track = w.app.project.tracks[0].id;
    let clip = w
        .app
        .project
        .add_audio_clip(track, "Guitar", "guitar.wav", 0, 3840)
        .unwrap();
    w.app
        .project
        .audio_clip_mut(track, clip)
        .unwrap()
        .recording_gaps
        .push((0.1, 0.2));
    w.app.studio.recorded("Guitar".into(), 2., 1, 0);
    w.settle();
    w.click_at(w.find("Jump to").center());
    assert_eq!(w.app.selected_clip, Some(SelectedClip::Audio(clip)));
    assert_eq!(w.app.focus.editor, EditorFocus::Timeline);
    w.step(key_stroke(Key::ArrowDown));
    assert_ne!(w.app.selected_track_id, Some(track));
}

#[test]
fn studio_layout_recall_retargets_shortcuts_after_the_editors_have_drawn() {
    let mut w = demo();
    w.app.studio.library = serde_json::from_value(serde_json::json!({
        "grooves":{}, "layouts":{
            "Console":{"tab":2,"height":null,"inspector":false,"mixer_inspector":false,"samples":false,"keyboard":false,"overview":false,"zoom":25.},
            "Rack":{"tab":1,"height":null,"inspector":false,"mixer_inspector":false,"samples":false,"keyboard":false,"overview":false,"zoom":25.}
        }
    })).unwrap();
    w.app.studio.open = true;
    w.settle();
    let at = w
        .nodes
        .iter()
        .find(|(name, _, _)| name == "Library")
        .expect("Library tab")
        .2
        .center();
    w.click_at(at);
    w.settle();
    w.click_at(w.find("Layout · Console").center());
    assert_eq!(w.app.bottom_tab, BottomTab::Mixer);
    assert_eq!(w.app.focus.editor, EditorFocus::Mixer);
    w.click_at(w.find("Layout · Rack").center());
    assert_eq!(w.app.bottom_tab, BottomTab::Devices);
    assert_eq!(w.app.focus.editor, EditorFocus::Timeline);
    w.step(key_stroke(Key::ArrowDown));
    assert_eq!(w.app.selected_track_id, Some(w.app.project.tracks[1].id));
}

#[test]
fn export_buttons_fit_at_minimum_window_with_250_percent_zoom() {
    let mut w = Window::new(384., 216.);
    w.app.files.export.open = true;
    w.settle();
    for label in ["Export…", "Choose destination…"] {
        let rect = w.find(label);
        assert!(w.screen.contains_rect(rect), "{label}: {rect:?}");
    }
}

#[test]
fn transport_at_minimum_window_with_250_percent_zoom() {
    let mut w = Window::new(384., 216.);
    w.app.meters.master_clipped = true;
    w.settle();
    let meter = w
        .nodes
        .iter()
        .find(|(name, role, _)| *role == Role::Meter && name.starts_with("Master level meter"))
        .unwrap()
        .2;
    assert!(w.screen.contains_rect(meter), "{meter:?}");
    assert!(w.screen.contains_rect(w.find("More transport controls")));
    w.click_at(meter.center());
    assert!(!w.app.meters.master_clipped);
    w.view(true);
    assert_eq!(w.app.bottom_tab, BottomTab::Mixer);
}
fn controls(w: &mut Window) -> Vec<(egui::accesskit::NodeId, egui::accesskit::Node)> {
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
    out.platform_output.accesskit_update.take().unwrap().nodes
}

#[test]
fn studio_slider_owns_arrows_even_though_it_draws_after_notes() {
    let mut w = demo();
    let notes = &mut w.app.project.tracks[0].clips[0].notes;
    notes.truncate(1);
    notes[0].start_tick = 960;
    w.app.studio.open = true;
    w.app.focus.editor = EditorFocus::PianoRoll;
    w.settle();
    w.click_at(
        w.nodes
            .iter()
            .find(|n| n.0 == "Snapshots")
            .unwrap()
            .2
            .center(),
    );
    w.settle();
    w.step(modified_key(Key::A, M::COMMAND));
    let nodes = controls(&mut w);
    let (target, slider) = nodes
        .iter()
        .find(|(_, node)| node.role() == Role::Slider && node.numeric_value() == Some(-14.))
        .unwrap();
    let before = w.app.project.tracks[0].clips[0].notes.clone();
    w.step(vec![egui::Event::AccessKitActionRequest(
        egui::accesskit::ActionRequest {
            target_tree: egui::accesskit::TreeId::ROOT,
            target_node: *target,
            action: egui::accesskit::Action::Focus,
            data: None,
        },
    )]);
    w.step(vec![]);
    assert_eq!(
        w.ctx.memory(|m| m.focused().map(|i| i.accesskit_id())),
        Some(*target)
    );
    w.step(key_stroke(Key::ArrowRight));
    let updated = controls(&mut w);
    let after = updated.iter().find(|(id, _)| id == target).unwrap();
    assert_eq!(before, w.app.project.tracks[0].clips[0].notes);
    assert_ne!(slider.numeric_value(), after.1.numeric_value());
}

#[test]
fn inspector_routes_only_the_committed_value_in_one_undo_step() {
    use egui::Event::{PointerButton, PointerMoved};
    for field in ["members", "st", "Ch"] {
        let mut w = Window::new(1640., 1300.);
        w.app.layout.show_synth_panel = true;
        w.app.project.tracks[0].midi_output_port = Some("Port".into());
        w.app.project.tracks[0].patch.mpe.members = 7;
        let mut engine = crate::edit::tests::attach_engine(&mut w.app);
        w.settle();
        if field == "Ch" {
            let at = w
                .nodes
                .iter()
                .find(|(s, _, _)| s.starts_with("I/O & Routing"))
                .unwrap()
                .2
                .center();
            w.click_at(at);
            w.settle();
        }
        let original = w.app.project.tracks[0].clone();
        let at = w
            .nodes
            .iter()
            .find(|(s, r, _)| s == field && *r == Role::SpinButton)
            .unwrap_or_else(|| {
                panic!(
                    "Missing {field}: {:?}",
                    w.nodes
                        .iter()
                        .filter(|n| n.1 == Role::SpinButton)
                        .collect::<Vec<_>>()
                )
            })
            .2
            .center();
        let button = |pos, pressed| PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: M::NONE,
        };
        w.step(vec![PointerMoved(at)]);
        w.step(vec![button(at, true)]);
        engine.render_interleaved_f32(&mut [0.; 256], 2);
        let queued = |w: &Window| w.app.audio.engine.as_ref().unwrap().cmd_tx.queue_stats().0;
        for delta in [6., 8., 10.] {
            w.step(vec![PointerMoved(at + egui::vec2(delta, 0.))]);
            assert_eq!(
                w.app.project.tracks[0].patch.mpe, original.patch.mpe,
                "{field}"
            );
            assert_eq!(
                w.app.project.tracks[0].midi_output_channel,
                original.midi_output_channel
            );
            assert_eq!(queued(&w), 0, "{field}: no intermediate rerouting");
        }
        w.step(vec![button(at + egui::vec2(10., 0.), false)]);
        let changed = &w.app.project.tracks[0];
        match field {
            "Ch" => assert_ne!(changed.midi_output_channel, original.midi_output_channel),
            "st" => assert_ne!(
                changed.patch.mpe.bend_semitones,
                original.patch.mpe.bend_semitones
            ),
            _ => assert_ne!(changed.patch.mpe.members, original.patch.mpe.members),
        }
        assert!(queued(&w) > 0);
        let sent = queued(&w);
        w.step(vec![]);
        assert_eq!(queued(&w), sent);
        w.app.perform_undo(w.time);
        assert_eq!(w.app.project.tracks[0], original);
        assert!(!w.app.undo.history.can_undo());
    }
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
