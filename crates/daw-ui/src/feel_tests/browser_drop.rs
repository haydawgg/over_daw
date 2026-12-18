//! Plug-ins and track templates dragged from the browser onto arrangement
//! track headers, mixer strips and "+ Add Track", driven through the window.

use super::*;
use crate::sample_browser::{BrowserTab, PluginDragPayload};

fn press(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    }
}

fn drag(w: &mut Window, from: egui::Pos2, to: egui::Pos2) {
    w.step(vec![egui::Event::PointerMoved(from)]);
    w.step(vec![press(from, true)]);
    w.step(vec![egui::Event::PointerMoved(from + egui::vec2(6., 4.))]);
    w.step(vec![egui::Event::PointerMoved(from + (to - from) * 0.5)]);
    w.step(vec![egui::Event::PointerMoved(to)]);
    w.step(vec![press(to, false)]);
    w.settle();
}

fn node(w: &Window, label: &str, role: Role) -> egui::Rect {
    w.nodes
        .iter()
        .find(|(text, r, _)| *r == role && text == label)
        .unwrap_or_else(|| panic!("no {label:?} {role:?}"))
        .2
}

fn with_browser(tab: BrowserTab) -> Window {
    let mut w = Window::new(1600., 900.);
    w.app.set_sample_browser_open(true);
    w.app.samples.tab = tab;
    w.settle();
    w
}

fn header(w: &Window, track: u64) -> egui::Rect {
    w.app
        .timeline
        .header_drop_rects
        .iter()
        .find(|(id, _)| *id == track)
        .expect("header drawn")
        .1
}

#[test]
fn an_effect_dropped_on_a_track_header_lands_on_that_track() {
    let mut w = with_browser(BrowserTab::Effects);
    // Not the selected track: the drop goes where the pointer is.
    let target = w.app.project.tracks[1].id;
    assert_ne!(w.app.selected_track_id, Some(target));
    let before = w.app.project.track(target).unwrap().clap_effects.len();
    let others: Vec<usize> = w
        .app
        .project
        .tracks
        .iter()
        .filter(|t| t.id != target)
        .map(|t| t.clap_effects.len())
        .collect();
    let history = w.app.undo.history.undo_len();
    let eq = node(&w, "OverDAW EQ", Role::Button);
    let to = header(&w, target).center();
    drag(&mut w, eq.center(), to);

    let effects = &w.app.project.track(target).unwrap().clap_effects;
    assert_eq!(effects.len(), before + 1);
    assert_eq!(effects.last().unwrap().plugin_id, "org.overdaw.eq");
    let after: Vec<usize> = w
        .app
        .project
        .tracks
        .iter()
        .filter(|t| t.id != target)
        .map(|t| t.clap_effects.len())
        .collect();
    assert_eq!(after, others, "no other track changed");
    assert_eq!(w.app.selected_track_id, Some(target));
    assert_eq!(w.app.undo.history.undo_len(), history + 1, "one undo step");
    assert!(egui::DragAndDrop::payload::<PluginDragPayload>(&w.ctx).is_none());
}

#[test]
fn an_instrument_dropped_on_add_track_makes_a_new_track() {
    let mut w = with_browser(BrowserTab::Instruments);
    let count = w.app.project.tracks.len();
    let title = node(&w, "OverDAW FM Keys", Role::Label);
    let add = w
        .app
        .timeline
        .add_track_drop_rect
        .expect("+ Add Track drawn");
    drag(&mut w, title.center(), add.center());
    assert_eq!(w.app.project.tracks.len(), count + 1);
    let new = w.app.project.tracks.last().unwrap();
    assert_eq!(
        new.clap_instrument.as_ref().map(|c| c.plugin_id.as_str()),
        Some("org.overdaw.fm-keys")
    );
    assert_eq!(w.app.selected_track_id, Some(new.id));
}

#[test]
fn an_instrument_dropped_on_a_header_replaces_that_tracks_instrument() {
    let mut w = with_browser(BrowserTab::Instruments);
    let target = w
        .app
        .project
        .tracks
        .iter()
        .skip(1)
        .find(|t| t.accepts_clips())
        .unwrap()
        .id;
    let title = node(&w, "OverDAW FM Keys", Role::Label);
    let to = header(&w, target).center();
    drag(&mut w, title.center(), to);
    assert_eq!(
        w.app
            .project
            .track(target)
            .unwrap()
            .clap_instrument
            .as_ref()
            .map(|c| c.plugin_id.as_str()),
        Some("org.overdaw.fm-keys")
    );
}

#[test]
fn an_effect_dropped_on_mixer_strips_reaches_the_track_or_master() {
    let mut w = with_browser(BrowserTab::Effects);
    w.view(true);
    let target = w.app.project.tracks[1].id;
    let strip = |w: &Window, id: u64| {
        w.app
            .mixer
            .strip_drop_rects
            .iter()
            .find(|(s, _)| *s == id)
            .unwrap_or_else(|| panic!("strip {id} not in {:?}", w.app.mixer.strip_drop_rects))
            .1
    };
    let before = w.app.project.track(target).unwrap().clap_effects.len();
    let eq = node(&w, "OverDAW EQ", Role::Button);
    let to = strip(&w, target).center();
    drag(&mut w, eq.center(), to);
    assert_eq!(
        w.app.project.track(target).unwrap().clap_effects.len(),
        before + 1
    );

    assert_eq!(
        w.app.bottom_tab,
        BottomTab::Mixer,
        "the drop keeps the Mixer up"
    );

    let master = w.app.project.master_effects.len();
    let eq = node(&w, "OverDAW EQ", Role::Button);
    let to = strip(&w, daw_core::MASTER_BUS_ID).center();
    drag(&mut w, eq.center(), to);
    assert_eq!(w.app.project.master_effects.len(), master + 1);
}

#[test]
fn a_template_dropped_on_a_header_adds_its_track_below_in_one_undo_step() {
    let mut w = with_browser(BrowserTab::Templates);
    let dir = tempfile::tempdir().unwrap();
    let mut template = w
        .app
        .project
        .track_template(w.app.project.tracks[0].id)
        .unwrap();
    template.track.name = "Dropped Pad".into();
    crate::track_templates::save_template(dir.path(), &template).unwrap();
    w.app.timeline.track_templates = crate::track_templates::list_templates(dir.path());
    w.settle();
    let target = w.app.project.tracks[1].id;
    let count = w.app.project.tracks.len();
    let history = w.app.undo.history.undo_len();
    let name = w.app.timeline.track_templates[0].name.clone();
    let button = node(&w, &name, Role::Button);
    let to = header(&w, target).center();
    drag(&mut w, button.center(), to);

    assert_eq!(w.app.project.tracks.len(), count + 1);
    assert_eq!(
        w.app.project.tracks[2].name, "Dropped Pad",
        "right below the target"
    );
    assert_eq!(w.app.undo.history.undo_len(), history + 1);
    w.step(vec![egui::Event::Key {
        key: egui::Key::Z,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::COMMAND,
    }]);
    w.settle();
    assert_eq!(w.app.project.tracks.len(), count);
}
