//! The Devices strip under the clip editor, the inspector's link to it, and
//! plug-ins starred, recalled or dragged in from the library.

use super::*;
use crate::{CommandId, EditorFocus, SelectedClip};
use egui::{Key, Modifiers};

fn press(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

/// The demo song with its first clip open in the piano roll.
fn editing_demo(width: f32, height: f32) -> Window {
    let mut w = Window::new(width, height);
    w.app.project = crate::demo::starter_demo();
    let track = w.app.project.tracks[0].id;
    let clip = w.app.project.tracks[0].clips[0].id;
    w.app.selected_track_id = Some(track);
    w.app.selected_clip = Some(SelectedClip::Midi(clip));
    w.app.bottom_tab = BottomTab::PianoRoll;
    w.app.focus.editor = EditorFocus::PianoRoll;
    w.settle();
    w
}

fn with_strip(width: f32, height: f32) -> Window {
    let mut w = editing_demo(width, height);
    let ctx = w.ctx.clone();
    w.app.run_command(CommandId::DevicesUnderEditor, &ctx, 0.);
    w.settle();
    w
}

fn node(w: &Window, label: &str, role: Role) -> egui::Rect {
    w.nodes
        .iter()
        .find(|(text, r, _)| *r == role && text == label)
        .unwrap_or_else(|| panic!("no {label:?} {role:?} in {:?}", w.nodes))
        .2
}

/// Where the widget with egui keyboard focus drew last frame.
fn focused_rect(w: &Window) -> Option<egui::Rect> {
    let id = w.ctx.memory(|m| m.focused())?;
    w.ctx.read_response(id).map(|r| r.rect)
}

fn has_text(w: &Window, label: &str) -> bool {
    w.nodes.iter().any(|(text, _, _)| text == label)
}

fn drag(w: &mut Window, from: egui::Pos2, to: egui::Pos2) {
    w.step(vec![egui::Event::PointerMoved(from)]);
    w.step(vec![press(from, true)]);
    w.step(vec![egui::Event::PointerMoved(from + egui::vec2(6., 4.))]);
    let mid = from + (to - from) * 0.5;
    w.step(vec![egui::Event::PointerMoved(mid)]);
    w.step(vec![egui::Event::PointerMoved(to)]);
    w.step(vec![press(to, false)]);
    w.settle();
}

fn first_pitches(w: &Window) -> Vec<u8> {
    w.app.project.tracks[0].clips[0]
        .notes
        .iter()
        .map(|n| n.pitch)
        .collect()
}

#[test]
fn strip_sits_under_the_piano_roll_and_resizes_at_both_sizes() {
    for (width, height) in [(1600., 900.), (1280., 720.)] {
        let mut w = with_strip(width, height);
        let strip = w.app.device_chain.strip_rect.expect("strip shown");
        assert!(w.screen.contains_rect(strip), "{width}: {strip:?}");
        assert!(
            has_text(&w, "Devices · Lead Synth"),
            "{width}: strip heading"
        );
        assert!(
            has_text(&w, "4-Bar Synth Groove"),
            "{width}: clip editor stays"
        );
        let divider = node(&w, "Resize Devices strip", Role::Splitter);
        assert!(
            divider.bottom() <= strip.top() + 0.5,
            "{divider:?} {strip:?}"
        );

        // Dragging the divider down hands rows to the editor and saves the
        // strip's new height; a double-click restores the default.
        let before = strip.height();
        let from = divider.center();
        w.step(vec![egui::Event::PointerMoved(from)]);
        w.step(vec![press(from, true)]);
        for dy in [10., 20., 30.] {
            w.step(vec![egui::Event::PointerMoved(from + egui::vec2(0., dy))]);
        }
        w.step(vec![press(from + egui::vec2(0., 30.), false)]);
        w.settle();
        let shrunk = w.app.device_chain.strip_rect.unwrap().height();
        assert!(
            (shrunk - (before - 30.)).abs() < 1.,
            "{width}: {before} -> {shrunk}"
        );
        assert_eq!(w.app.current_settings().devices_under_height, shrunk);
        let divider = node(&w, "Resize Devices strip", Role::Splitter);
        w.step(vec![egui::Event::PointerMoved(divider.center())]);
        for _ in 0..2 {
            w.step(vec![press(divider.center(), true)]);
            w.step(vec![press(divider.center(), false)]);
        }
        w.settle();
        assert_eq!(
            w.app.layout.devices_under_height,
            crate::app_settings::DEVICES_UNDER_DEFAULT_HEIGHT
        );

        // The pane-row toggle hides it again; the setting follows.
        w.click_at(w.find("Devices below").center());
        w.settle();
        assert!(w.app.device_chain.strip_rect.is_none());
        assert!(!w.app.current_settings().devices_under_editor);
        assert_eq!(w.app.bottom_tab, BottomTab::PianoRoll);
    }
}

#[test]
fn view_command_from_the_devices_tab_returns_to_the_clip_editor() {
    let mut w = editing_demo(1280., 800.);
    w.app.bottom_tab = BottomTab::Devices;
    w.settle();
    let ctx = w.ctx.clone();
    w.app.run_command(CommandId::DevicesUnderEditor, &ctx, 0.);
    w.settle();
    assert_eq!(w.app.bottom_tab, BottomTab::PianoRoll);
    assert!(w.app.device_chain.strip_rect.is_some());
    assert!(w.app.current_settings().devices_under_editor);
}

#[test]
fn strip_edits_are_one_undo_step_each() {
    let mut w = with_strip(1600., 900.);
    let track = w.app.project.tracks[0].id;
    let filter = w.app.project.tracks[0].filter.enabled;
    let history = w.app.edits.undo_len();
    w.click_at(w.find("Low-pass").center());
    w.settle();
    assert_ne!(w.app.project.track(track).unwrap().filter.enabled, filter);
    assert_eq!(w.app.edits.undo_len(), history + 1);
    w.step(modified_key(Key::Z, Modifiers::COMMAND));
    w.settle();
    assert_eq!(w.app.project.track(track).unwrap().filter.enabled, filter);
}

#[test]
fn keys_follow_the_pane_that_has_focus() {
    let mut w = with_strip(1600., 900.);
    let notes = w.app.project.tracks[0].clips[0].notes.len();
    assert!(notes > 0);
    // Select every note, then nudge them from the piano roll.
    w.step(modified_key(Key::A, Modifiers::COMMAND));
    let start = first_pitches(&w);
    w.step(key_stroke(Key::ArrowUp));
    let up: Vec<u8> = start.iter().map(|p| p + 1).collect();
    assert_eq!(first_pitches(&w), up, "piano roll owns the arrows");

    // Clicking the strip gives it the keys: Delete and arrows leave the
    // notes and the clip alone.
    let heading = node(&w, "Devices · Lead Synth", Role::Label);
    w.click_at(heading.center());
    assert_eq!(w.app.focus.editor, EditorFocus::Devices);
    w.step(key_stroke(Key::ArrowUp));
    w.step(key_stroke(Key::Delete));
    w.settle();
    assert_eq!(first_pitches(&w), up, "arrows on the strip moved notes");
    assert_eq!(w.app.project.tracks[0].clips[0].notes.len(), notes);
    assert_eq!(
        w.app.project.tracks[0].clips.len(),
        1,
        "Delete hit the clip"
    );

    // Shift+Tab hands the keys back to the piano roll, and again to the strip.
    w.step(modified_key(Key::Tab, Modifiers::SHIFT));
    assert_eq!(w.app.focus.editor, EditorFocus::PianoRoll);
    assert_eq!(w.app.bottom_tab, BottomTab::PianoRoll, "no tab swap");
    w.step(key_stroke(Key::ArrowDown));
    assert_eq!(first_pitches(&w), start);
    w.step(modified_key(Key::Tab, Modifiers::SHIFT));
    w.step(vec![]);
    w.step(vec![]);
    assert_eq!(w.app.focus.editor, EditorFocus::Devices);
    let heading = node(&w, "Devices · Lead Synth", Role::Label);
    assert_eq!(
        focused_rect(&w),
        Some(heading),
        "the strip heading takes focus"
    );

    // Tab walks on into the device cards without leaving the strip.
    w.step(key_stroke(Key::Tab));
    w.step(vec![]);
    let card = focused_rect(&w).expect("a device-card control");
    assert_ne!(card, heading);
    assert!(
        w.app
            .device_chain
            .strip_rect
            .unwrap()
            .contains(card.center())
    );
    assert_eq!(w.app.focus.editor, EditorFocus::Devices);

    // A click back in the piano roll takes the keys back.
    let grid = w.app.device_chain.strip_rect.unwrap().center_top() - egui::vec2(0., 60.);
    w.click_at(grid);
    assert_eq!(w.app.focus.editor, EditorFocus::PianoRoll);

    // Hiding the strip never strands focus on it.
    let heading = node(&w, "Devices · Lead Synth", Role::Label);
    w.click_at(heading.center());
    w.click_at(w.find("Devices below").center());
    assert_eq!(w.app.focus.editor, EditorFocus::PianoRoll);
}

#[test]
fn shift_tab_still_swaps_tabs_without_the_strip() {
    let mut w = editing_demo(1280., 800.);
    w.step(modified_key(Key::Tab, Modifiers::SHIFT));
    assert_eq!(w.app.bottom_tab, BottomTab::Devices);
}

#[test]
fn inspector_links_its_instrument_and_fx_tabs_to_devices() {
    for (tab, clip) in [
        (crate::track_inspector::InspectorTab::Instrument, true),
        (crate::track_inspector::InspectorTab::Fx, false),
    ] {
        let mut w = editing_demo(1600., 900.);
        if !clip {
            w.app.selected_clip = None;
        }
        w.app.layout.inspector_tab = tab;
        w.settle();
        w.click_at(w.find("Show in Devices").center());
        w.settle();
        if clip {
            // Editing a clip: the strip opens beneath it.
            assert_eq!(w.app.bottom_tab, BottomTab::PianoRoll);
            assert!(w.app.device_chain.strip_rect.is_some());
        } else {
            assert_eq!(w.app.bottom_tab, BottomTab::Devices);
            assert!(!w.app.layout.devices_under);
        }
    }
    let mut w = editing_demo(1600., 900.);
    w.app.layout.inspector_tab = crate::track_inspector::InspectorTab::Track;
    w.settle();
    assert!(!has_text(&w, "Show in Devices"));
}

#[test]
fn starred_and_recent_plugins_lead_the_library() {
    let mut w = with_strip(1600., 900.);
    w.app.set_sample_browser_open(true);
    w.app.samples.tab = crate::sample_browser::BrowserTab::Instruments;
    w.settle();
    assert!(!has_text(&w, "FAVORITES") && !has_text(&w, "Favorites"));
    w.click_at(node(&w, "Favorite OverDAW FM Keys", Role::Button).center());
    w.settle();
    assert_eq!(w.app.samples.favorite_plugins, vec!["org.overdaw.fm-keys"]);
    assert!(has_text(&w, "Unfavorite OverDAW FM Keys"));
    assert_eq!(
        w.app.current_settings().favorite_plugins,
        vec!["org.overdaw.fm-keys"]
    );

    // Listed once, and one line until its name is clicked.
    let names = |w: &Window| {
        w.nodes
            .iter()
            .filter(|(text, role, _)| *role == Role::Button && text == "OverDAW FM Keys")
            .count()
    };
    assert_eq!(names(&w), 1);
    assert!(!has_text(&w, "Replace"));
    w.click_at(node(&w, "OverDAW FM Keys", Role::Button).center());
    w.settle();

    // Loading puts it at the top of Recent.
    let replace = w
        .nodes
        .iter()
        .filter(|(text, role, _)| *role == Role::Button && text == "Replace")
        .map(|n| n.2)
        .min_by(|a, b| a.top().total_cmp(&b.top()))
        .expect("Replace button");
    w.click_at(replace.center());
    w.settle();
    assert_eq!(
        w.app.samples.recent_plugins.first().map(String::as_str),
        Some("org.overdaw.fm-keys")
    );
    assert_eq!(
        w.app.current_settings().recent_plugins,
        w.app.samples.recent_plugins
    );
    // Loading from the browser keeps the clip editor and its strip.
    assert_eq!(w.app.bottom_tab, BottomTab::PianoRoll);
}

#[test]
fn dragging_a_plugin_onto_the_strip_adds_it_in_one_undo_step() {
    let mut w = with_strip(1600., 900.);
    w.app.set_sample_browser_open(true);
    w.app.samples.tab = crate::sample_browser::BrowserTab::Effects;
    w.settle();
    let track = w.app.project.tracks[0].id;
    let before = w.app.project.track(track).unwrap().clap_effects.len();
    let history = w.app.edits.undo_len();
    let eq = w
        .nodes
        .iter()
        .find(|(text, role, _)| *role == Role::Button && text == "OverDAW EQ")
        .expect("EQ in the library")
        .2;
    let strip = w.app.device_chain.strip_rect.unwrap();
    drag(&mut w, eq.center(), strip.center());
    let effects = &w.app.project.track(track).unwrap().clap_effects;
    assert_eq!(effects.len(), before + 1);
    assert_eq!(effects.last().unwrap().plugin_id, "org.overdaw.eq");
    assert_eq!(w.app.edits.undo_len(), history + 1);
    assert_eq!(
        w.app.samples.recent_plugins.first().map(String::as_str),
        Some("org.overdaw.eq")
    );
    assert!(
        egui::DragAndDrop::payload::<crate::sample_browser::PluginDragPayload>(&w.ctx).is_none()
    );
    w.step(modified_key(Key::Z, Modifiers::COMMAND));
    w.settle();
    assert_eq!(
        w.app.project.track(track).unwrap().clap_effects.len(),
        before
    );

    // Released anywhere else, the drag does nothing.
    let eq = w
        .nodes
        .iter()
        .find(|(text, role, _)| *role == Role::Button && text == "OverDAW EQ")
        .unwrap()
        .2;
    drag(&mut w, eq.center(), egui::pos2(400., 300.));
    assert_eq!(
        w.app.project.track(track).unwrap().clap_effects.len(),
        before
    );
}

#[test]
fn dragging_an_instrument_preset_replaces_the_instrument() {
    let mut w = with_strip(1600., 900.);
    w.app.set_sample_browser_open(true);
    w.app.samples.tab = crate::sample_browser::BrowserTab::Instruments;
    w.settle();
    let title = node(&w, "OverDAW FM Keys", Role::Button);
    let strip = w.app.device_chain.strip_rect.unwrap();
    drag(&mut w, title.center(), strip.center());
    let instrument = w.app.project.tracks[0].clap_instrument.as_ref();
    assert_eq!(
        instrument.map(|cfg| cfg.plugin_id.as_str()),
        Some("org.overdaw.fm-keys")
    );
}

#[test]
fn inspector_reveals_hidden_devices_from_tracks_only() {
    use crate::track_inspector::InspectorTab;
    for tab in [InspectorTab::Instrument, InspectorTab::Fx] {
        let mut w = editing_demo(1600., 900.);
        w.app.layout.inspector_tab = tab;
        w.choose_segment("Tracks");
        assert!(w.app.device_chain.strip_rect.is_none());
        w.click_at(w.find("Show in Devices").center());
        w.settle();
        let strip = w.app.device_chain.strip_rect.expect("device strip visible");
        assert!(w.screen.contains_rect(strip));
        assert!(has_text(&w, "Devices · Lead Synth"));
        assert!(has_text(&w, "4-Bar Synth Groove"));
    }
}

/// 1080p at 150% with the Library docked once gave Devices half of a short
/// pane, which pushed the velocity lane out of the clip editor.
#[test]
fn a_short_pane_keeps_notes_and_velocity_above_the_strip() {
    let mut w = with_strip(1280., 672.);
    w.app.samples.open = true;
    w.settle();
    let divider = node(&w, "Resize Devices strip", Role::Splitter);
    let strip = w.app.device_chain.strip_rect.expect("strip shown");
    let (grid, _) = w.app.piano_roll.last_viewport.expect("note grid");
    // The lane sits 4 to 8 points under the grid and is at least 20 tall.
    assert!(grid.height() >= 48., "{grid:?}");
    assert!(
        grid.bottom() + 28. <= divider.top() + 0.5,
        "{grid:?} {divider:?}"
    );
    assert!(strip.height() >= 80., "{strip:?}");
}
