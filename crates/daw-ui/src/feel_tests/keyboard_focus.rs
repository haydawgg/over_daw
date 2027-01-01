use super::*;
use crate::EditorFocus;
use egui::{Key, Modifiers};

#[test]
fn replacing_the_project_clears_controller_and_parameter_gestures() {
    use crate::edit::ParamGestureKey;
    let mut w = Window::new(1280., 800.);
    w.app.midi_learn.mode = true;
    w.app.midi_learn.target = Some(daw_core::MidiLearnTarget::TransportPlay);
    assert!(w.app.begin_param_gesture(ParamGestureKey::DeviceChain));
    let generation = w.app.doc.generation;
    w.step(modified_key(Key::N, Modifiers::COMMAND));
    assert_ne!(w.app.doc.generation, generation);
    assert!(!w.app.midi_learn.mode);
    assert!(w.app.midi_learn.target.is_none());
    assert!(!w.app.midi_learn.local.learn_armed());
    assert!(!w.app.edits.can_undo());
    assert!(w.app.begin_param_gesture(ParamGestureKey::DeviceChain));
}

#[test]
fn browser_arrows_audition_without_changing_the_arrangement() {
    let mut w = Window::new(1280., 800.);
    w.app.samples.open = true;
    w.app.samples.files = vec!["a.wav".into(), "b.wav".into()];
    w.app.samples.selected = Some(w.app.samples.files[0].clone());
    w.app.focus.editor = EditorFocus::Timeline;
    w.settle();
    w.click_at(w.app.samples.panel_rect.min + egui::vec2(8., 8.));
    assert!(w.app.samples.has_focus);
    let before = (w.app.selected_track_id, w.app.selected_clip);
    w.step(key_stroke(Key::ArrowDown));
    assert_eq!(
        w.app.samples.selected.as_ref(),
        Some(&w.app.samples.files[1])
    );
    assert_eq!(before, (w.app.selected_track_id, w.app.selected_clip));
    w.step(key_stroke(Key::ArrowUp));
    assert_eq!(
        w.app.samples.selected.as_ref(),
        Some(&w.app.samples.files[0])
    );
    assert_eq!(before, (w.app.selected_track_id, w.app.selected_clip));
    w.app.samples.filter = "no match".into();
    w.step(key_stroke(Key::ArrowDown));
    assert_eq!(before, (w.app.selected_track_id, w.app.selected_clip));
    w.click_at(egui::pos2(1., 1.));
    assert!(!w.app.samples.has_focus);
    w.step(key_stroke(Key::ArrowDown));
    assert_ne!(before.0, w.app.selected_track_id);
}

#[test]
fn compact_inspector_allows_transport_and_owns_escape() {
    let mut w = Window::new(900., 540.);
    w.app.layout.show_compact_inspector = true;
    w.settle();
    let enabled = w.app.metronome.enabled;
    w.step(key_stroke(Key::C));
    assert_ne!(w.app.metronome.enabled, enabled);
    // A real modal above the inspector still has exclusive ownership.
    w.app.layout.show_audio_settings = true;
    w.settle();
    w.step(key_stroke(Key::C));
    assert_ne!(w.app.metronome.enabled, enabled);
    w.app.layout.show_audio_settings = false;
    w.settle();
    w.app.midi_learn.mode = true;
    w.step(key_stroke(Key::Escape));
    assert!(!w.app.layout.show_compact_inspector);
    assert!(w.app.midi_learn.mode);
}

#[test]
fn mixer_duplicate_and_device_shortcuts_match_the_command_palette() {
    let mut w = Window::new(1280., 800.);
    w.view(true);
    w.settle();
    assert_eq!(w.app.bottom_tab, BottomTab::Mixer);
    let count = w.app.project.tracks.len();
    w.step(modified_key(
        Key::D,
        Modifiers::COMMAND | Modifiers::CTRL | Modifiers::SHIFT,
    ));
    assert_eq!(w.app.project.tracks.len(), count + 1);
    w.step(modified_key(Key::T, Modifiers::COMMAND));
    assert_eq!(w.app.project.tracks.len(), count + 2);
    w.step(modified_key(Key::Tab, Modifiers::SHIFT));
    assert_eq!(w.app.bottom_tab, BottomTab::Devices);
    assert_eq!(w.app.focus.editor, EditorFocus::Timeline);
}

#[test]
fn compact_master_controls_fit() {
    let mut w = Window::new(1280., 800.);
    for (x, y) in [(1280., 800.), (384., 216.), (480., 270.)] {
        w.screen.set_width(x);
        w.screen.set_height(y);
        w.settle();
        if x == 384. {
            let mixer = w
                .nodes
                .iter()
                .find(|n| n.0 == "Mixer" && n.1 == Role::RadioButton)
                .unwrap()
                .2;
            let audio = w
                .nodes
                .iter()
                .find(|n| matches!(n.0.as_str(), "Set up audio" | "Audio") && n.1 == Role::Button)
                .unwrap()
                .2;
            assert!(!mixer.intersects(audio), "{mixer:?} overlaps {audio:?}");
        }
        let rect = w
            .nodes
            .iter()
            .find(|n| n.0.starts_with("Master level meter"))
            .expect("master meter")
            .2;
        assert!(w.screen.contains_rect(rect), "{rect:?}");
        if x <= 384. {
            let more = w.find("More transport controls");
            assert!(
                w.screen.contains_rect(more) && rect.right() <= more.left(),
                "{more:?}"
            );
            w.click_at(more.center());
            assert!(w.ctx.any_popup_open() || egui::Popup::is_any_open(&w.ctx));
            w.step(key_stroke(Key::Escape));
        }
    }
}

#[test]
fn compact_export_actions_fit() {
    let mut w = Window::new(1280., 800.);
    w.app.files.export.open = true;
    for (x, y) in [(1280., 800.), (384., 216.), (480., 270.)] {
        w.screen.set_width(x);
        w.screen.set_height(y);
        w.settle();
        let go = w.find("Export…");
        let choose = w.find("Choose destination…");
        assert!(
            w.screen.contains_rect(go) && w.screen.contains_rect(choose) && !go.intersects(choose),
            "{go:?} {choose:?}"
        );
    }
}

#[test]
fn inspector_commits_each_midi_routing_drag_just_once() {
    for label in ["Ch", "members", "st"] {
        let mut w = Window::new(1280., 1000.);
        w.app.layout.show_synth_panel = true;
        w.app.project.tracks[0].midi_output_port = Some("Test".into());
        w.app.project.tracks[0].patch.mpe.members = 8;
        w.settle();
        let section = if label == "Ch" {
            "I/O & Routing"
        } else {
            "Folder, Edit Group"
        };
        // A tall panel starts with its sections open.
        let shown = |w: &Window| {
            w.nodes
                .iter()
                .any(|n| n.0 == label && n.1 == Role::SpinButton)
        };
        if !shown(&w) {
            let at = w
                .nodes
                .iter()
                .find(|n| n.0.starts_with(section))
                .unwrap()
                .2
                .center();
            w.click_at(at);
            w.settle();
        }
        let at = w
            .nodes
            .iter()
            .find(|n| n.0 == label && n.1 == Role::SpinButton)
            .unwrap_or_else(|| {
                panic!(
                    "missing {label}: {:?}",
                    w.nodes
                        .iter()
                        .filter(|n| n.1 == Role::SpinButton)
                        .collect::<Vec<_>>()
                )
            })
            .2
            .center();
        let press = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: Modifiers::NONE,
        };
        let before = w.app.project.clone();
        let history = w.app.edits.undo_len();
        let mut engine = crate::edit::tests::attach_engine(&mut w.app);
        let queued = |w: &Window| w.app.audio.engine.as_ref().unwrap().cmd_tx.queue_stats().0;
        w.step(vec![]);
        assert_eq!(queued(&w), 3 * before.tracks.len());
        engine.render_interleaved_f32(&mut [0.; 256], 2);
        w.step(vec![]);
        assert_eq!(
            queued(&w),
            0,
            "unchanged routing should not refill the ring"
        );
        w.step(vec![egui::Event::PointerMoved(at)]);
        w.step(vec![press(at, true)]);
        let mut end = at;
        for dx in [7., 11., 14.] {
            end = at + egui::vec2(dx, 0.);
            w.step(vec![egui::Event::PointerMoved(end)]);
            assert_eq!(queued(&w), 0, "sent a {label} update before release");
            assert!(w.app.project == before, "published {label} during drag");
        }
        w.step(vec![press(end, false)]);
        assert!(w.app.project != before, "no change to {label}");
        // Only this track's changed output, or one MPE patch followed
        // by the engine slot's three routing settings.
        assert_eq!(queued(&w), if label == "Ch" { 1 } else { 4 });
        assert_eq!(w.app.edits.undo_len(), history + 1);
        w.step(modified_key(Key::Z, Modifiers::COMMAND));
        assert!(w.app.project == before, "one undo did not restore {label}");
    }
}

#[test]
fn takes_gap_jump_from_mixer_hands_keys_back_to_the_arrangement() {
    let mut w = Window::new(1280., 800.);
    let track = w.app.project.tracks[0].id;
    let clip = w
        .app
        .project
        .add_audio_clip(track, "Gaps", "demo.wav", 0, 3840)
        .unwrap();
    w.app
        .project
        .audio_clip_mut(track, clip)
        .unwrap()
        .recording_gaps = vec![(0.25, 0.375)];
    w.view(true);
    w.app.studio.show_takes();
    w.settle();
    assert!(w.app.reliability.open);
    assert_eq!(w.app.focus.editor, EditorFocus::Mixer);
    w.click_at(w.find("Jump to").center());
    w.settle();
    assert!(!w.app.reliability.open, "the jump shows the gap");
    assert_eq!(w.app.selected_clip, Some(crate::SelectedClip::Audio(clip)));
    assert_eq!(w.app.focus.editor, EditorFocus::Timeline);
    w.step(key_stroke(Key::ArrowDown));
    assert_ne!(w.app.selected_track_id, Some(track));
}

fn open_layouts_menu(w: &mut Window) {
    w.click_at(w.find("View").center());
    w.settle();
    w.click_at(w.find("Layouts").center());
    w.settle();
}

#[test]
fn saved_layout_restore_selects_the_visible_editor() {
    let mut w = Window::new(1280., 800.);
    w.view(true);
    w.app.studio.layout_name = "Mix test".into();
    open_layouts_menu(&mut w);
    w.click_at(w.find("Save").center());
    w.settle();
    assert!(w.app.studio.library.layouts.contains_key("Mix test"));
    w.step(key_stroke(Key::Escape));
    w.view(false);
    assert_eq!(w.app.focus.editor, EditorFocus::Timeline);
    open_layouts_menu(&mut w);
    w.click_at(w.find("Mix test").center());
    assert_eq!(w.app.bottom_tab, BottomTab::Mixer);
    assert_eq!(w.app.focus.editor, EditorFocus::Mixer);
}

#[test]
fn mixer_loudness_slider_arrows_do_not_navigate_the_mixer() {
    let mut w = Window::new(1280., 800.);
    w.view(true);
    let loudness = w
        .nodes
        .iter()
        .find(|(text, role, _)| text == "Loudness" && *role == Role::ComboBox)
        .expect("Loudness menu")
        .2;
    w.click_at(loudness.center());
    w.settle();
    let mut out = w.ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(w.screen),
            time: Some(w.time),
            ..Default::default()
        },
        |ui| eframe::App::ui(&mut w.app, ui, &mut w.frame),
    );
    out.textures_delta.clear();
    let nodes = out.platform_output.accesskit_update.unwrap().nodes;
    let (id, _) = nodes
        .iter()
        .find(|(_, node)| node.role() == Role::Slider && node.label() == Some("Target LUFS"))
        .expect("Target LUFS");
    w.step(vec![egui::Event::AccessKitActionRequest(
        egui::accesskit::ActionRequest {
            target_tree: egui::accesskit::TreeId::ROOT,
            target_node: *id,
            action: egui::accesskit::Action::Focus,
            data: None,
        },
    )]);
    w.step(vec![]);
    assert_eq!(
        w.ctx.memory(|m| m.focused()).map(|f| f.accesskit_id()),
        Some(*id)
    );
    let before = (w.app.selected_track_id, w.app.selected_clip);
    w.step(key_stroke(Key::ArrowRight));
    assert_eq!(before, (w.app.selected_track_id, w.app.selected_clip));
    w.step(key_stroke(Key::ArrowDown));
    assert_eq!(before, (w.app.selected_track_id, w.app.selected_clip));
}

/// A window with one audio clip, selected in the arrangement.
fn window_with_audio_clip() -> (Window, u64, u64) {
    let mut w = Window::new(1280., 800.);
    w.app.project = crate::empty_project();
    let track = w.app.project.add_track("Vocal").unwrap();
    let clip = w
        .app
        .project
        .add_audio_clip(track, "Take", "vocal.wav", 0, 3840)
        .unwrap();
    w.app.selected_track_id = Some(track);
    w.app.selected_clip = Some(crate::SelectedClip::Audio(clip));
    w.app.focus.editor = EditorFocus::Timeline;
    w.view(false);
    w.app.selected_clip = Some(crate::SelectedClip::Audio(clip));
    w.settle();
    (w, track, clip)
}

#[test]
fn clip_shortcuts_keep_working_on_an_opened_audio_clip() {
    let (mut w, track, clip) = window_with_audio_clip();
    let clips = |w: &Window| w.app.project.track(track).unwrap().audio_clips.len();
    w.step(key_stroke(Key::Enter));
    w.settle();
    assert_eq!(w.app.bottom_tab, BottomTab::PianoRoll);
    assert_eq!(
        w.app.selected_clip,
        Some(crate::SelectedClip::Audio(clip)),
        "the audio editor is open on the clip"
    );
    w.step(modified_key(Key::D, Modifiers::COMMAND));
    w.settle();
    assert_eq!(clips(&w), 2, "Duplicate");
    w.step(key_stroke(Key::Delete));
    w.settle();
    assert_eq!(clips(&w), 1, "Delete");
    assert!(w.app.project.audio_clip(track, clip).is_some());
}

#[test]
fn a_song_that_opens_on_an_audio_clip_takes_clip_shortcuts_at_once() {
    let (mut w, track, _) = window_with_audio_clip();
    // What loading a project with a selected clip leaves behind.
    w.app.focus.editor = EditorFocus::PianoRoll;
    w.settle();
    assert!(w.app.command_enabled(crate::CommandId::Delete, &w.ctx));
    w.step(key_stroke(Key::Delete));
    w.settle();
    assert!(w.app.project.track(track).unwrap().audio_clips.is_empty());
}

#[test]
fn audio_editor_delete_removes_linked_microphones_in_one_edit() {
    let (mut w, track, clip) = window_with_audio_clip();
    let room = w.app.project.add_track("Room").unwrap();
    let other = w
        .app
        .project
        .add_audio_clip(room, "Room", "room.wav", 0, 3840)
        .unwrap();
    for id in [track, room] {
        w.app.project.track_mut(id).unwrap().edit_group = 1;
    }
    assert_eq!(
        w.app
            .project
            .linked_audio_members(track, clip)
            .unwrap()
            .len(),
        2
    );
    w.step(key_stroke(Key::Enter));
    w.settle();
    let del = w.find("Delete").center();
    w.click_at(del);
    w.settle();
    assert!(
        w.app.project.audio_clip(track, clip).is_none(),
        "button didn't delete lead"
    );
    assert!(
        w.app.project.audio_clip(room, other).is_none(),
        "linked room clip was left behind"
    );
    w.step(modified_key(Key::Z, Modifiers::COMMAND));
    w.settle();
    assert!(w.app.project.audio_clip(track, clip).is_some());
    assert!(w.app.project.audio_clip(room, other).is_some());
}

#[test]
fn f11_switches_full_screen_even_over_the_first_audio_setup() {
    let mut w = Window::new(1280., 800.);
    let switched = |w: &mut Window| {
        w.step(key_stroke(Key::F11));
        w.window_commands
            .contains(&egui::ViewportCommand::Fullscreen(true))
    };
    assert!(switched(&mut w));
    w.app.layout.show_audio_settings = true;
    w.settle();
    assert!(switched(&mut w));
    // A rebound letter must still be text while someone types.
    w.app.layout.show_audio_settings = false;
    w.settle();
    w.step(modified_key(Key::K, Modifiers::COMMAND));
    w.settle();
    assert!(!switched(&mut w));
}
