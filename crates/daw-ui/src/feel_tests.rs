//! Whole-window checks that controls stay under the pointer: repeated clicks land on
//! the same control, and switching views never moves the transport or slides the
//! console sideways.

mod arrangement_range;
mod band;
mod browser_drop;
mod devices_under;
mod keyboard_focus;
mod level_box;
mod linked_phrases;
mod live_views;
mod pattern_desk;
mod plugin_learn;
mod plugin_picker;
mod polish;
mod sample_library;
mod section_move;
mod short_window;
mod studio;
mod submix;
mod take_compare;
mod take_lanes;
mod take_versions;
mod vca_mixer;

use eframe::egui;
use egui::accesskit::Role;

use crate::demo::Starter;
use crate::{BottomTab, DawApp, theme};

struct Window {
    ctx: egui::Context,
    app: DawApp,
    frame: eframe::Frame,
    screen: egui::Rect,
    time: f64,
    focused_label: Option<String>,
    nodes: Vec<(String, Role, egui::Rect)>,
    /// What the last frame asked of the real window, e.g. full screen.
    window_commands: Vec<egui::ViewportCommand>,
}

impl Window {
    fn new(width: f32, height: f32) -> Self {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.enable_accesskit();
        let mut app = DawApp::new();
        app.project = Starter::Song.project();
        app.selected_track_id = app.project.tracks.first().map(|t| t.id);
        let mut window = Self {
            frame: eframe::Frame::_new_kittest(),
            ctx,
            app,
            screen: egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height)),
            time: 0.0,
            focused_label: None,
            nodes: Vec::new(),
            window_commands: Vec::new(),
        };
        for _ in 0..4 {
            window.step(vec![]);
        }
        window
    }

    /// One 60 Hz frame.
    fn step(&mut self, events: Vec<egui::Event>) {
        self.time += 1.0 / 60.0;
        let app = &mut self.app;
        let frame = &mut self.frame;
        let mut output = self.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(self.screen),
                time: Some(self.time),
                events,
                ..Default::default()
            },
            |ui| eframe::App::ui(app, ui, frame),
        );
        output.textures_delta.clear();
        self.window_commands = output
            .viewport_output
            .remove(&egui::ViewportId::ROOT)
            .map(|viewport| viewport.commands)
            .unwrap_or_default();
        self.focused_label = output
            .platform_output
            .accesskit_update
            .as_ref()
            .and_then(|update| {
                update
                    .nodes
                    .iter()
                    .find(|(id, _)| *id == update.focus)?
                    .1
                    .label()
                    .map(str::to_owned)
            });
        self.nodes = output
            .platform_output
            .accesskit_update
            .map(|update| update.nodes)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(_, node)| {
                let b = node.bounds()?;
                Some((
                    node.label().or_else(|| node.value())?.to_owned(),
                    node.role(),
                    egui::Rect::from_min_max(
                        egui::pos2(b.x0 as f32, b.y0 as f32),
                        egui::pos2(b.x1 as f32, b.y1 as f32),
                    ),
                ))
            })
            .collect();
    }

    fn settle(&mut self) {
        for _ in 0..40 {
            self.step(vec![]);
        }
    }

    /// The leftmost (then topmost) button labelled `label`, or `label` plus a hint.
    fn find(&self, label: &str) -> egui::Rect {
        self.nodes
            .iter()
            .filter(|(text, role, _)| {
                *role == Role::Button && (text == label || text.starts_with(&format!("{label} ")))
            })
            .min_by(|a, b| {
                a.2.left()
                    .total_cmp(&b.2.left())
                    .then(a.2.top().total_cmp(&b.2.top()))
            })
            .unwrap_or_else(|| {
                panic!(
                    "no {label:?} button in {:?}",
                    self.nodes.iter().map(|n| (&n.0, n.1)).collect::<Vec<_>>()
                )
            })
            .2
    }

    /// The first track's Solo button: "S" in the Mixer, its tooltip in Arrange.
    fn solo(&self) -> egui::Rect {
        if self.app.bottom_tab == BottomTab::Mixer {
            self.find("S")
        } else {
            self.find("Solo ·")
        }
    }

    /// Hover, press and release at one spot on separate frames, like a real click.
    fn click_at(&mut self, at: egui::Pos2) {
        let press = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        self.step(vec![egui::Event::PointerMoved(at)]);
        self.step(vec![press(true)]);
        self.step(vec![press(false)]);
    }

    /// One choice of a segmented control.
    fn segment(&self, name: &str) -> egui::Rect {
        self.nodes
            .iter()
            .find(|(text, role, _)| *role == Role::RadioButton && text == name)
            .unwrap_or_else(|| panic!("missing {name}"))
            .2
    }

    fn choose_segment(&mut self, name: &str) {
        let rect = self.segment(name);
        assert!(self.screen.contains_rect(rect), "{name} {rect:?}");
        self.click_at(rect.center());
        self.settle();
    }

    fn view(&mut self, mixer: bool) {
        let at = self
            .nodes
            .iter()
            .find(|(text, role, _)| {
                *role == Role::RadioButton && text == if mixer { "Mixer" } else { "Arrange" }
            })
            .expect("view switcher")
            .2
            .center();
        self.click_at(at);
    }

    fn soloed(&self) -> Vec<String> {
        let project = &self.app.project;
        project
            .tracks
            .iter()
            .filter(|t| t.solo)
            .map(|t| t.name.clone())
            .collect()
    }
}

#[test]
fn a_second_solo_click_in_place_unsolos_in_both_views() {
    // CR-129: soloing used to insert a bar above the views, moving S out from under
    // the pointer so the second click hit something else.
    for (width, height) in [(1280.0, 720.0), (1340.0, 880.0), (1920.0, 1080.0)] {
        for mixer in [false, true] {
            let mut window = Window::new(width, height);
            if mixer {
                window.view(true);
                window.settle();
            }
            let pans: Vec<f32> = window.app.project.tracks.iter().map(|t| t.pan).collect();
            let at = window.solo().center();
            window.click_at(at);
            window.settle();
            assert_eq!(
                window.soloed().len(),
                1,
                "{width}x{height} mixer={mixer}: first click solos"
            );
            assert_eq!(
                window.solo().center(),
                at,
                "{width}x{height} mixer={mixer}: S stays put"
            );
            window.click_at(at);
            window.settle();
            assert!(
                window.soloed().is_empty(),
                "{width}x{height} mixer={mixer}: second click in place unsolos, got {:?}",
                window.soloed()
            );
            let after: Vec<f32> = window.app.project.tracks.iter().map(|t| t.pan).collect();
            assert_eq!(pans, after, "pan untouched");
            assert!(
                !window.ctx.egui_wants_keyboard_input(),
                "no text field took focus"
            );
        }
    }
}

#[test]
fn a_long_status_message_never_runs_its_buttons_together() {
    let long = "Exported /home/someone/Music/A very long album name/01 - A very long song title \
                that goes on.wav with 2 files missing";
    for (width, zoom) in [(1920.0, 1.0), (1280.0, 1.0), (960.0, 1.0), (960.0, 1.5)] {
        let mut window = Window::new(width / zoom, 720.0 / zoom);
        for errors in [0, 1, 3] {
            window.app.status_bar = Default::default();
            for index in 0..errors {
                window
                    .app
                    .set_status(format!("{long} ({index})"), true, window.time);
            }
            if errors == 0 {
                window.app.set_status(long, false, window.time);
            }
            window.step(vec![]);
            window.step(vec![]);
            let row = [
                "Show in Folder",
                "Locate…",
                "Set Up Audio",
                "Dismiss message",
            ]
            .map(|label| {
                let bottom = window
                    .nodes
                    .iter()
                    .filter(|(text, role, _)| *role == Role::Button && text == label)
                    .max_by(|a, b| a.2.top().total_cmp(&b.2.top()));
                (label, bottom.map(|node| node.2))
            });
            let row: Vec<_> = row
                .into_iter()
                .filter_map(|(label, rect)| Some((label, rect?)))
                .filter(|(_, rect)| rect.top() > window.screen.bottom() - 30.0)
                .collect();
            let case = format!("{width} wide at {zoom}x, {errors} errors");
            assert!(row.len() >= 3, "{case}: {row:?}");
            for pair in row.windows(2) {
                assert!(
                    pair[0].1.right() <= pair[1].1.left(),
                    "{case}: {} covers {} ({pair:?})",
                    pair[1].0,
                    pair[0].0
                );
            }
            let offline = window.nodes.iter().find(|(text, role, rect)| {
                *role == Role::Button
                    && text.starts_with("Offline")
                    && rect.top() > window.screen.bottom() - 30.0
            });
            if let Some((_, _, rect)) = offline {
                let last = row.last().unwrap().1;
                assert!(last.right() <= rect.left(), "{case}: runs into Offline");
            }
        }
    }
}

#[test]
fn switching_views_keeps_transport_targets_still() {
    // CR-130: hiding the inline overview in the Mixer used to change the compact
    // breakpoint and move Play, Stop and Record.
    for (width, height) in [(1280.0, 720.0), (1340.0, 880.0), (1920.0, 1080.0)] {
        let mut window = Window::new(width, height);
        let arrange: Vec<_> = ["Play", "Stop", "Record"].map(|b| window.find(b)).into();
        window.view(true);
        let first_frame: Vec<_> = ["Play", "Stop", "Record"].map(|b| window.find(b)).into();
        window.settle();
        let mixer: Vec<_> = ["Play", "Stop", "Record"].map(|b| window.find(b)).into();
        assert_eq!(
            arrange, first_frame,
            "{width}: moved on the switching frame"
        );
        assert_eq!(arrange, mixer, "{width}: moved in the Mixer");
    }
}

#[test]
fn arriving_in_the_mixer_shows_strips_in_place_without_sliding() {
    // CR-130: the Arrange inspector used to slide shut over ~100 ms on every switch,
    // dragging the Mixer's strips sideways under the pointer.
    for (width, height) in [(1280.0, 720.0), (1340.0, 880.0), (1920.0, 1080.0)] {
        let mut window = Window::new(width, height);
        assert!(
            window.app.layout.show_synth_panel,
            "Arrange starts with its inspector"
        );
        window.view(true);
        assert_eq!(window.app.bottom_tab, BottomTab::Mixer);
        window.step(vec![]);
        let first = window.solo();
        window.settle();
        assert_eq!(first, window.solo(), "{width}: first Solo button slid");
        // And back: the Arrange inspector is shown at once too.
        window.view(false);
        window.step(vec![]);
        let first = window.solo();
        window.settle();
        assert_eq!(first, window.solo(), "{width}: Arrange Solo button slid");
    }
}

fn key_stroke(key: egui::Key) -> Vec<egui::Event> {
    [true, false]
        .map(|pressed| egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        })
        .to_vec()
}

fn unavailable_audio_setup() -> Window {
    let mut w = Window::new(480., 270.);
    w.app.audio.setup_complete = false;
    // Fail before any system audio or MIDI call, even on a machine with a
    // working device. This also exercises a long backend error.
    w.app.audio.requested_output.backend = Some("Disconnected audio interface".into());
    w.app.layout.show_audio_settings = true;
    w.settle();
    w
}

#[test]
fn offline_setup_keeps_recovery_actions_visible_at_high_zoom() {
    let mut window = unavailable_audio_setup();
    let before = window.app.current_settings();
    // 960x540 at 200% and 250%, including a resize back down from desktop.
    for (w, h) in [(480., 270.), (1280., 800.), (384., 216.), (320., 180.)] {
        window.screen.set_width(w);
        window.screen.set_height(h);
        window.settle();
        let mut previous_right = 0.;
        for action in ["Reconnect", "Work offline", "Cancel", "Continue"] {
            let rect = window.find(action);
            assert!(
                window.screen.contains_rect(rect) && rect.left() >= previous_right,
                "{action} at {w}×{h}: {rect:?}"
            );
            previous_right = rect.right();
        }
    }
    let cancel = window.find("Cancel");
    window.click_at(cancel.center());
    assert!(!window.app.layout.show_audio_settings);
    assert_eq!(window.app.current_settings(), before);
}

#[test]
fn offline_setup_keeps_keyboard_focus_after_failed_continue() {
    let mut window = unavailable_audio_setup();
    let before = window.app.current_settings();
    assert_eq!(window.focused_label.as_deref(), Some("Continue"));
    window.step(key_stroke(egui::Key::Enter));
    window.step(vec![]);
    assert!(window.app.layout.show_audio_settings);
    assert!(!window.app.audio.setup_complete);
    assert!(window.app.audio.host.is_none());
    for action in ["Cancel", "Work offline", "Reconnect"] {
        window.step(key_stroke(egui::Key::Tab));
        window.step(vec![]);
        assert_eq!(window.focused_label.as_deref(), Some(action));
    }
    window.step(key_stroke(egui::Key::Escape));
    assert!(!window.app.layout.show_audio_settings);
    assert_eq!(before, window.app.current_settings());
}

#[test]
fn offline_setup_can_stage_system_output_without_restarting_audio() {
    let mut window = unavailable_audio_setup();
    let before = window.app.current_settings();
    let reset = window.find("Use system output");
    assert!(window.screen.contains_rect(reset));
    window.click_at(reset.center());
    window.settle();
    assert!(window.app.layout.show_audio_settings);
    assert!(window.app.audio.host.is_none());
    assert_eq!(window.app.current_settings(), before);
    assert!(
        !window
            .nodes
            .iter()
            .any(|(name, _, _)| name == "Use system output")
    );
    window.click_at(window.find("Cancel").center());
    assert_eq!(window.app.current_settings(), before);
}

#[test]
fn palette_keeps_the_keyboard_target_visible_after_resize_and_runs_it_once() {
    let mut window = Window::new(1280., 800.);
    let original = window.app.project.tracks.len();
    window.app.palette.open();
    window.settle();
    for _ in 0..crate::CommandId::ALL.len() {
        if window
            .nodes
            .iter()
            .any(|(name, _, _)| name == "Run Add Track")
        {
            break;
        }
        window.step(key_stroke(egui::Key::ArrowDown));
    }
    let shortcut = crate::CommandId::AddTrack.shortcut(&window.ctx);
    for (w, h) in [(480., 270.), (320., 180.)] {
        window.screen.set_width(w);
        window.screen.set_height(h);
        window.settle();
        let row = window.find(&format!("Add Track ({shortcut})"));
        let run = window.find("Run Add Track");
        assert!(
            window.screen.contains_rect(row) && window.screen.contains_rect(run),
            "{w}×{h}: {row:?}, {run:?}"
        );
        assert!(row.bottom() <= run.top());
    }
    window.step(key_stroke(egui::Key::Enter));
    window.step(vec![]);
    assert!(!window.app.palette.is_open());
    assert_eq!(window.app.project.tracks.len(), original + 1);
}

#[test]
fn palette_keyboard_filters_and_pointer_run_target_the_same_track() {
    let mut window = Window::new(480., 270.);
    let target = &window.app.project.tracks[1];
    let (id, name) = (target.id, target.name.clone());
    window.app.palette.open();
    window.settle();
    window.step(key_stroke(egui::Key::Tab)); // Commands
    window.step(key_stroke(egui::Key::Tab)); // Tracks
    window.step(key_stroke(egui::Key::ArrowDown));
    window.settle();
    assert!(
        window
            .screen
            .contains_rect(window.find(&format!("Track: {name}")))
    );
    let run = window.find(&format!("Run Track: {name}"));
    window.click_at(run.center());
    assert!(!window.app.palette.is_open());
    assert_eq!(window.app.selected_track_id, Some(id));
}

#[test]
fn palette_wont_promote_delete_track_when_delete_selection_is_blocked() {
    let mut window = Window::new(480., 270.);
    window.app.focus.editor = crate::EditorFocus::Timeline;
    window.app.selected_clip = None;
    window.app.bottom_tab = BottomTab::Devices;
    let original = window.app.project.tracks.len();
    window.app.palette.open();
    window.settle();
    window.step(vec![egui::Event::Text("delete".into())]);
    window.settle();
    window.find("Delete Selection: Select a clip in Arrange");
    window.find("Delete Track");
    window.step(key_stroke(egui::Key::Enter));
    assert!(window.app.palette.is_open());
    assert_eq!(window.app.project.tracks.len(), original);
}

#[test]
fn palette_recovers_from_an_empty_search_and_finds_a_shortcut() {
    let mut window = Window::new(480., 270.);
    window.app.palette.open();
    window.settle();
    window.step(vec![egui::Event::Text("xyzzy-no-result".into())]);
    window.settle();
    let reset = window.find("Reset search");
    window.click_at(reset.center());
    window.settle();
    let shortcut = crate::CommandId::AddTrack.shortcut(&window.ctx);
    window.step(vec![egui::Event::Text(shortcut.clone())]);
    window.settle();
    let add = window.find(&format!("Add Track ({shortcut})"));
    window.find("Run Add Track");
    let original = window.app.project.tracks.len();
    window.click_at(add.center());
    assert!(!window.app.palette.is_open());
    assert_eq!(window.app.project.tracks.len(), original + 1);
}

#[test]
fn opening_a_clip_from_devices_shows_the_clip_editor() {
    let mut window = Window::new(1440.0, 900.0);
    let (track, clip) = window
        .app
        .project
        .tracks
        .iter()
        .find_map(|t| t.clips.first().map(|c| (t.id, c.id)))
        .expect("the starter has a MIDI clip");
    window.app.selected_track_id = Some(track);
    window.app.selected_clip = Some(crate::SelectedClip::Midi(clip));
    window.app.bottom_tab = BottomTab::Devices;
    window.app.focus.editor = crate::EditorFocus::Timeline;
    window.settle();
    assert_eq!(window.app.bottom_tab, BottomTab::Devices);

    window.step(key_stroke(egui::Key::Enter));
    window.settle();
    assert_eq!(window.app.bottom_tab, BottomTab::PianoRoll);
    assert_eq!(window.app.focus.editor, crate::EditorFocus::PianoRoll);
}

#[test]
fn a_command_that_opens_the_piano_roll_from_the_mixer_keeps_its_focus() {
    let mut window = Window::new(1440.0, 900.0);
    window.view(true);
    window.settle();
    assert_eq!(window.app.bottom_tab, BottomTab::Mixer);

    // F4 (Layout: Editing) runs before the editor panel draws.
    window.step(key_stroke(egui::Key::F4));
    window.settle();
    assert_eq!(window.app.bottom_tab, BottomTab::PianoRoll);
    assert_eq!(
        window.app.focus.editor,
        crate::EditorFocus::PianoRoll,
        "the tab-change reset must not override the focus the command chose"
    );

    // A plain tab change still lands on the arrangement.
    window.view(true);
    window.settle();
    window.view(false);
    window.settle();
    assert_eq!(window.app.focus.editor, crate::EditorFocus::Timeline);
}

#[test]
fn clicking_use_setup_starts_an_empty_song_and_first_save_cannot_reuse_the_source_path() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("Beat.overdaw.json");
    let new_path = dir.path().join("Next.overdaw.json");
    Starter::Beat.project().save_to_file(&source).unwrap();
    let bytes = std::fs::read(&source).unwrap();
    let mut window = Window::new(960., 540.);
    window.app.doc.path = Some(source.clone());
    window.app.midi_learn.mode = true;
    window.app.midi_learn.target = Some(daw_core::MidiLearnTarget::TransportRecord);
    window.app.doc.recent = vec![source.clone()];
    window.app.layout.show_start = true;
    window.settle();
    let setup = window.find(&format!("Use setup from {}", source.display()));
    assert!(window.screen.contains_rect(setup));
    window.click_at(setup.center());
    window.settle();

    let app = &mut window.app;
    assert!(!app.layout.show_start);
    assert!(app.doc.path.is_none() && !app.edits.is_dirty());
    assert_eq!(app.project.name, "Untitled");
    assert!(!app.midi_learn.mode && app.midi_learn.target.is_none());
    assert_eq!(app.project.transport.bpm, 92.);
    assert_eq!(app.project.tracks[0].name, "Drums");
    assert!(
        app.project
            .tracks
            .iter()
            .all(|t| t.clips.is_empty() && t.audio_clips.is_empty())
    );
    assert!(app.selected_clip.is_none() && !app.edits.can_undo());

    app.save_project_or_pick(false, 1.);
    assert!(matches!(
        app.files.picker.take(),
        Some(crate::project_files::FilePicker::SaveProject {
            before_action: false
        })
    ));
    // A colliding path without overwrite consent must leave both files alone.
    app.save_project_as(source.clone(), false, false, 1.5);
    app.poll_pending_save(true, 1.6);
    assert!(app.doc.path.is_none());
    assert_eq!(std::fs::read(&source).unwrap(), bytes);
    app.save_project_as(new_path.clone(), false, false, 2.);
    app.poll_pending_save(true, 3.);
    assert_eq!(app.doc.path.as_ref(), Some(&new_path));
    assert_eq!(
        daw_core::Project::load_from_file(&new_path).unwrap().name,
        "Untitled"
    );
    assert_eq!(std::fs::read(&source).unwrap(), bytes);
}

#[test]
fn browse_for_setup_is_available_even_without_recent_projects() {
    let mut window = Window::new(960., 540.);
    window.app.doc.recent.clear();
    window.app.layout.show_start = true;
    window.settle();
    let browse = window.find("Use another project’s setup…");
    assert!(window.screen.contains_rect(browse));
}

#[test]
fn zoomed_start_keeps_open_and_recent_reachable_without_moving_targets() {
    // 960 x 540 minimum viewport at 100%, 125%, 150% and 200% interface scale.
    for (w, h) in [(960., 540.), (768., 432.), (640., 360.), (480., 270.)] {
        let mut window = Window::new(w, h);
        window.app.layout.show_start = true;
        window.app.edits.mark_unsaved();
        let path = std::path::PathBuf::from("Sessions/B/Lanterns.overdaw.json");
        window.app.doc.recent = vec![path.clone(), "Sessions/A/Lanterns.overdaw.json".into()];
        window.settle();
        let open = window.find("Open…");
        assert!(window.screen.contains_rect(open));
        if w < 900. {
            let recent = window
                .nodes
                .iter()
                .find(|(text, role, _)| *role == Role::RadioButton && text == "Recent")
                .expect("Recent tab")
                .2;
            assert!(window.screen.contains_rect(recent));
            window.click_at(recent.center());
            window.settle();
            assert_eq!(open, window.find("Open…"), "{w}: Open moved");
        }
        let row = window.find("Open Lanterns · Sessions/B/Lanterns.overdaw.json");
        assert!(window.screen.contains_rect(row));
        assert!(row.width() >= 250.0);
        // Clicking the folder line, not the title, still opens the right file
        // and must never bypass the unsaved-work guard.
        window.click_at(row.right_bottom() - egui::vec2(24.0, 12.0));
        assert!(!window.app.layout.show_start);
        assert!(
            matches!(&window.app.files.pending_action, Some(crate::project_files::ProjectAction::Open(p)) if p == &path)
        );
    }
}

#[test]
fn recent_projects_can_be_opened_by_keyboard_at_high_zoom() {
    let mut window = Window::new(480.0, 270.0);
    window.app.layout.show_start = true;
    window.app.edits.mark_unsaved();
    window.app.doc.recent = (1..=6)
        .map(|n| format!("Take{n}.overdaw.json").into())
        .collect();
    window.settle();
    for label in ["Recent", "Open Take6 · Take6.overdaw.json"] {
        let mut reached = false;
        for _ in 0..16 {
            window.step(key_stroke(egui::Key::Tab));
            window.step(vec![]);
            if window.focused_label.as_deref() == Some(label) {
                reached = true;
                break;
            }
        }
        assert!(reached, "Tab did not reach {label}");
        window.settle();
        if label.starts_with("Open") {
            assert!(
                window.screen.contains_rect(window.find(label)),
                "Tab must scroll the bottom row into view"
            );
        }
        window.step(key_stroke(egui::Key::Enter));
        window.step(vec![]);
    }
    assert!(matches!(&window.app.files.pending_action,
        Some(crate::project_files::ProjectAction::Open(p)) if p == std::path::Path::new("Take6.overdaw.json")));
}

fn master_window() -> Window {
    let mut window = Window::new(1280., 800.);
    window.app.bottom_tab = BottomTab::Devices;
    window.app.selected_track_id = Some(daw_core::MASTER_BUS_ID);
    window.settle();
    window
}

#[test]
fn master_palette_automation_targets_the_bus_and_undo_restores_it() {
    let mut window = master_window();
    let original_tracks = window.app.project.tracks.clone();
    window.app.timeline.master_auto_lanes.clear();
    let mut keys = key_stroke(egui::Key::K);
    for event in &mut keys {
        if let egui::Event::Key { modifiers, .. } = event {
            *modifiers = egui::Modifiers::COMMAND;
        }
    }
    window.step(keys);
    window.settle();
    window.step(vec![egui::Event::Text("Toggle Volume Automation".into())]);
    window.settle();
    window.find("Run Toggle Volume Automation · Master");
    window.step(key_stroke(egui::Key::Enter));
    window.settle();
    assert!(!window.app.palette.is_open());
    assert!(window.app.project.master_volume_automation.enabled);
    assert!(window.app.timeline.show_master_automation);
    assert_eq!(
        window.app.timeline.master_auto_lanes,
        [crate::timeline::AutoParam::Volume]
    );
    assert_eq!(window.app.project.tracks, original_tracks);
    window.app.perform_undo(window.time);
    assert!(!window.app.project.master_volume_automation.enabled);
    assert!(!window.app.edits.can_undo());
}

#[test]
fn master_inspector_switches_to_an_explicit_track_before_track_edits() {
    let mut window = master_window();
    let label = "Master volume automation: Off";
    window.click_at(window.find(label).center());
    window.settle();
    assert!(window.app.project.master_volume_automation.enabled);
    assert!(!window.app.project.tracks[0].volume_automation.enabled);
    window.click_at(window.find("Choose a track").center());
    window.settle();
    window.find("Run Track: Keys");
    window.step(key_stroke(egui::Key::ArrowDown));
    window.step(key_stroke(egui::Key::Enter));
    window.settle();
    let app = &mut window.app;
    assert_eq!(app.active_track_id(), Some(app.project.tracks[1].id));
    app.run_command(crate::CommandId::VolumeAutomation, &window.ctx, window.time);
    assert!(app.project.tracks[1].volume_automation.enabled);
    assert!(!app.project.tracks[0].volume_automation.enabled);
    assert!(app.project.master_volume_automation.enabled);
}

#[test]
fn master_wont_bounce_the_first_track_but_track_views_still_can() {
    let mut window = master_window();
    window.app.palette.open();
    window.settle();
    window.step(vec![egui::Event::Text("Bounce Track in Place".into())]);
    window.settle();
    window.find("Bounce Track in Place: Master selected · Choose a track");
    window.step(key_stroke(egui::Key::Enter));
    assert!(window.app.palette.is_open());
    assert!(window.app.track_render.is_none());
    let app = &mut window.app;
    app.selected_track_id = Some(app.project.tracks[0].id);
    for tab in [BottomTab::PianoRoll, BottomTab::Devices, BottomTab::Mixer] {
        app.bottom_tab = tab;
        assert!(app.command_enabled(crate::CommandId::BounceInPlace, &window.ctx));
    }
}

#[test]
fn master_palette_inserts_an_effect_on_the_bus_only() {
    let mut window = master_window();
    let original_tracks = window.app.project.tracks.clone();
    window.app.palette.open();
    window.settle();
    window.step(vec![egui::Event::Text(
        "Insert effect: OverDAW Reverb".into(),
    )]);
    window.settle();
    window.find("Run Insert effect: OverDAW Reverb · Master");
    window.step(key_stroke(egui::Key::Enter));
    window.settle();
    assert_eq!(window.app.project.master_effects.len(), 1);
    assert_eq!(
        window.app.project.master_effects[0].plugin_id,
        daw_core::BUILTIN_REVERB_ID
    );
    assert_eq!(window.app.project.tracks, original_tracks);
    window.app.perform_undo(window.time);
    assert!(window.app.project.master_effects.is_empty());
}

fn modified_key(k: egui::Key, m: egui::Modifiers) -> Vec<egui::Event> {
    [true, false]
        .map(|pressed| egui::Event::Key {
            key: k,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: m,
        })
        .to_vec()
}
fn invoke_palette(w: &mut Window, cmd: &str) {
    w.step(modified_key(egui::Key::K, egui::Modifiers::COMMAND));
    w.step(vec![]);
    assert!(w.app.palette.is_open());
    w.step(vec![egui::Event::Text(cmd.to_string())]);
    w.step(vec![]);
    w.step(key_stroke(egui::Key::Enter));
    w.step(vec![]);
    assert!(!w.app.palette.is_open());
}

#[test]
fn escape_closes_compact_inspector_and_returns_keyboard_control() {
    let mut w = Window::new(960., 540.);
    invoke_palette(&mut w, "Toggle Track Inspector");
    w.settle();
    assert!(w.app.layout.show_compact_inspector);
    w.step(key_stroke(egui::Key::Escape));
    w.step(vec![]);
    assert!(!w.app.layout.show_compact_inspector);
    w.step(modified_key(egui::Key::K, egui::Modifiers::COMMAND));
    w.step(vec![]);
    assert!(w.app.palette.is_open());
}

#[test]
fn shift_tab_moves_widget_focus_not_the_editor() {
    let mut w = Window::new(1280., 720.);
    for _ in 0..2 {
        w.step(key_stroke(egui::Key::Tab));
        w.step(vec![]);
    }
    let previous = w.focused_label.clone();
    w.step(key_stroke(egui::Key::Tab));
    w.step(vec![]);
    assert_ne!(w.focused_label, previous);
    let tab = w.app.bottom_tab;
    w.step(modified_key(egui::Key::Tab, egui::Modifiers::SHIFT));
    w.step(vec![]);
    assert_eq!(w.focused_label, previous);
    assert_eq!(w.app.bottom_tab, tab);
}

#[test]
fn mixer_add_fx_reveals_the_selected_strips_rack() {
    for (width, height) in [(1920., 1080.), (960., 540.)] {
        let mut w = Window::new(width, height);
        w.view(true);
        w.settle();
        w.app.layout.inspector_tab = crate::track_inspector::InspectorTab::Sends;
        let label = if width > 1000. { "+ FX" } else { "FX:" };
        w.click_at(w.find(label).center());
        w.settle();
        if width > 1000. {
            w.click_at(w.find("Browse in Inspector…").center());
            w.settle();
        }
        assert!(w.app.layout.show_mixer_inspector || w.app.layout.show_compact_inspector);
        assert_eq!(
            w.app.layout.inspector_tab,
            crate::track_inspector::InspectorTab::Fx
        );
        assert_eq!(w.app.selected_track_id, Some(w.app.project.tracks[0].id));
        assert!(w.app.clap.focus_add_insert.is_none());
        assert!(w.screen.intersects(w.find("Add Insert Effect…")));
    }
}

#[test]
fn go_to_bar_seeks_offscreen_without_changing_the_edit_or_loop() {
    let mut w = Window::new(1280., 800.);
    w.app.timeline.pixels_per_beat = 120.;
    w.app.keys.computer_keyboard_enabled = true;
    w.settle();
    let tick = 12 * 3840 + 2 * 960 + 240;
    assert!(w.app.timeline.viewport_ticks.unwrap().1 < tick);
    let mut engine = crate::edit::tests::attach_engine(&mut w.app);
    let mut expected = w.app.project.clone();
    let selected = (w.app.selected_track_id, w.app.selected_clip);
    let mut keys = key_stroke(egui::Key::G);
    for event in &mut keys {
        if let egui::Event::Key { modifiers, .. } = event {
            *modifiers = egui::Modifiers::COMMAND;
        }
    }
    w.step(keys);
    w.step(vec![egui::Event::Text("13:3:240".into())]);
    assert_eq!(w.app.project, expected, "typing only previews the jump");
    w.step(key_stroke(egui::Key::Enter));
    w.settle();
    assert_eq!(w.app.transport.playhead_tick, tick);
    engine.render_interleaved_f32(&mut [0.; 256], 2);
    let snap = w
        .app
        .audio
        .engine
        .as_ref()
        .unwrap()
        .telemetry
        .read_and_reset_peaks();
    assert_eq!(snap.playhead_tick, tick);
    assert_eq!(snap.applied_seek_generation, 1);
    let (start, end) = w.app.timeline.viewport_ticks.unwrap();
    assert!(
        (start..end).contains(&tick),
        "{tick} outside {start}..{end}"
    );
    expected.transport.playhead_tick = tick;
    assert_eq!(w.app.project, expected);
    assert_eq!(selected, (w.app.selected_track_id, w.app.selected_clip));
    assert!(!w.app.edits.can_undo());
    assert!(w.app.keys.qwerty_held.is_empty());
}

#[test]
fn go_to_bar_validates_cancels_and_runs_by_pointer_at_high_zoom() {
    let mut w = Window::new(384., 216.);
    let before = w.app.project.clone();
    w.app.palette.open();
    w.settle();
    w.step(vec![egui::Event::Text("seek".into())]);
    w.step(key_stroke(egui::Key::Enter));
    w.settle();
    assert!(!w.app.palette.is_open());
    assert!(w.app.go_to_bar.is_some());
    w.step(vec![egui::Event::Text("2.9".into())]);
    assert!(
        w.nodes
            .iter()
            .any(|(label, ..)| label == "Bar 2 has beats 1–4")
    );
    w.step(key_stroke(egui::Key::Enter));
    assert!(w.app.go_to_bar.is_some());
    assert_eq!(w.app.project, before);
    w.step(key_stroke(egui::Key::Backspace));
    w.step(vec![egui::Event::Text("3".into())]);
    w.step(key_stroke(egui::Key::Escape));
    assert!(w.app.go_to_bar.is_none());
    assert_eq!(w.app.project, before);

    w.app.run_command(crate::CommandId::GoToBar, &w.ctx, w.time);
    w.settle();
    w.step(vec![egui::Event::Text("2.3".into())]);
    w.settle();
    assert!(
        w.nodes
            .iter()
            .any(|(label, ..)| label == "02:3:000  ·  00:03.000  ·  4/4")
    );
    let go = w.find("Go · Enter");
    assert!(w.screen.contains_rect(go) && w.screen.contains_rect(w.find("Cancel")));
    w.click_at(go.center());
    assert!(w.app.go_to_bar.is_none());
    assert_eq!(w.app.transport.playhead_tick, 3840 + 2 * 960);
}

mod keyboard_layout;

#[test]
fn template_insertion_is_one_undoable_unsaved_edit_from_either_view() {
    for from_library in [true, false] {
        let mut w = Window::new(1280., 800.);
        let dir = tempfile::tempdir().unwrap();
        let mut template = w
            .app
            .project
            .track_template(w.app.project.tracks[0].id)
            .unwrap();
        template.track.name = "Regression Pad".into();
        crate::track_templates::save_template(dir.path(), &template).unwrap();
        std::fs::write(
            dir.path().join("Bad Template.overdaw-track.json"),
            "not JSON",
        )
        .unwrap();
        let fixtures = crate::track_templates::list_templates(dir.path());
        w.app.timeline.track_templates = fixtures.clone();
        w.app.samples.open = from_library;
        if from_library {
            w.app.samples.tab = crate::sample_browser::BrowserTab::Templates;
        }
        w.app
            .edits
            .mark_saved(w.app.project.clone(), &w.app.project);
        w.app.update_dirty_state();
        w.settle();
        let count = w.app.project.tracks.len();
        let history = w.app.edits.undo_len();

        let click_template = |w: &mut Window, name: &str| {
            if !from_library {
                let heading = w.find("Arrangement").center();
                let add = w
                    .nodes
                    .iter()
                    .filter(|(s, role, _)| s == "Add" && *role == Role::Button)
                    .min_by(|a, b| {
                        (a.2.center().y - heading.y)
                            .abs()
                            .total_cmp(&(b.2.center().y - heading.y).abs())
                    })
                    .expect("arrangement add")
                    .2;
                w.click_at(add.center());
                // Add refreshes from the user's template folder. Supply only the temporary fixtures.
                w.app.timeline.track_templates = fixtures.clone();
                w.settle();
                let submenu = w
                    .nodes
                    .iter()
                    .find(|(s, _, _)| s.starts_with("Track from Template"))
                    .expect("template submenu")
                    .2;
                w.step(vec![egui::Event::PointerMoved(submenu.center())]);
                w.settle();
            }
            let button = w.find(name).center();
            w.click_at(button);
            w.settle();
            if !from_library {
                w.step(key_stroke(egui::Key::Escape));
                w.settle();
            }
        };

        click_template(&mut w, "Bad Template");
        assert_eq!(w.app.project.tracks.len(), count);
        assert!(!w.app.edits.is_dirty());
        assert_eq!(w.app.edits.undo_len(), history);

        click_template(&mut w, "Regression Pad");
        assert_eq!(w.app.project.tracks.len(), count + 1);
        assert!(
            w.app.edits.is_dirty(),
            "adding a template must trip the unsaved-changes guard"
        );
        assert_eq!(w.app.edits.undo_len(), history + 1);
        w.step(modified_key(egui::Key::N, egui::Modifiers::COMMAND));
        w.settle();
        assert!(matches!(
            w.app.files.pending_action,
            Some(crate::ProjectAction::New)
        ));
        w.click_at(w.find("Cancel").center());
        w.settle();
        w.step(modified_key(egui::Key::Z, egui::Modifiers::COMMAND));
        assert_eq!(w.app.project.tracks.len(), count);
        assert!(!w.app.edits.is_dirty(), "undo returns to the saved song");
        w.step(modified_key(
            egui::Key::Z,
            egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
        ));
        assert_eq!(w.app.project.tracks.len(), count + 1);
        assert!(w.app.edits.is_dirty());
    }
}

#[test]
fn slider_secondary_drag_and_shift_press_do_not_jump_to_pointer() {
    for vertical in [false, true] {
        for (button, modifiers) in [
            (egui::PointerButton::Secondary, egui::Modifiers::NONE),
            (egui::PointerButton::Primary, egui::Modifiers::SHIFT),
            (egui::PointerButton::Primary, egui::Modifiers::NONE),
        ] {
            let ctx = egui::Context::default();
            let mut value = 0.25;
            let mut frame = |events| {
                let mut rect = egui::Rect::NOTHING;
                ctx.run_ui(
                    egui::RawInput {
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        let slider = theme::Slider::new(&mut value, 0.0..=1.0).width(180.);
                        rect = ui
                            .add(if vertical { slider.vertical() } else { slider })
                            .rect;
                    },
                )
                .textures_delta
                .clear();
                (rect, value)
            };
            let pos = frame(vec![egui::Event::ModifiersChanged(modifiers)])
                .0
                .center();
            frame(vec![egui::Event::PointerMoved(pos)]);
            let pressed = frame(vec![egui::Event::PointerButton {
                pos,
                button,
                pressed: true,
                modifiers,
            }])
            .1;
            let moved = frame(vec![egui::Event::PointerMoved(
                pos + if vertical {
                    egui::vec2(0., -12.)
                } else {
                    egui::vec2(12., 0.)
                },
            )])
            .1;
            if button == egui::PointerButton::Secondary {
                assert_eq!((pressed, moved), (0.25, 0.25));
            } else if modifiers.shift {
                assert_eq!(pressed, 0.25);
                assert!((0.25..0.30).contains(&moved) && moved > pressed);
            } else {
                assert!((pressed - 0.5).abs() < 0.01 && moved > pressed);
            }
        }
    }
}

#[test]
fn play_button_rechecks_the_playback_budget_after_repair() {
    let mut window = Window::new(1280., 800.);
    let _engine = crate::edit::tests::attach_engine(&mut window.app);
    window.app.playback_over_budget = Some("previously over budget".into());
    window.click_at(window.find("Play").center());
    assert!(window.app.playback_over_budget.is_none());
    assert!(
        window
            .app
            .transport
            .playing_target(&window.app.project.transport)
    );
}

#[test]
fn transcription_setup_footer_fits_a_compact_window() {
    let mut window = Window::new(960., 540.);
    window.app.audio_to_midi.open = true;
    window.settle();
    let analyze = window.find("Analyze");
    assert!(window.screen.contains_rect(analyze), "{analyze:?}");
}

#[test]
fn mixer_strip_adds_an_effect_without_leaving_the_mixer() {
    let mut w = Window::new(1920., 1080.);
    w.view(true);
    w.settle();
    let before = w.app.project.tracks[0].clap_effects.len();
    let undo = w.app.edits.undo_len();
    w.click_at(w.find("+ FX").center());
    w.settle();
    w.click_at(w.find("OverDAW Delay").center());
    w.settle();
    let effects = &w.app.project.tracks[0].clap_effects;
    assert_eq!(effects.len(), before + 1);
    assert_eq!(effects[before].plugin_id, daw_core::BUILTIN_DELAY_ID);
    assert_eq!(w.app.edits.undo_len(), undo + 1);
    assert!(!w.app.layout.show_mixer_inspector);
}

#[test]
fn arming_follows_the_selection_without_an_undo_step_or_unsaved_change() {
    let mut w = Window::new(1280., 800.);
    w.settle();
    let first = w.app.project.tracks[0].id;
    let second = w.app.project.tracks[1].id;
    crate::recording::set_track_armed_exclusive(&mut w.app.project, first, true);
    let saved = w.app.project.clone();
    w.app.edits.reset(&saved, false);
    let armed = |w: &Window| {
        w.app
            .project
            .tracks
            .iter()
            .filter(|t| t.armed)
            .map(|t| t.id)
            .collect::<Vec<_>>()
    };

    w.app.selected_track_id = Some(second);
    w.app.selected_clip = None;
    w.settle();
    assert_eq!(armed(&w), [second]);
    w.app.update_dirty_state();
    assert!(!w.app.edits.is_dirty());
    assert_eq!(w.app.edits.undo_len(), 0);

    // A deliberate multi-track setup is left alone, and so is everything
    // once the option is off.
    crate::recording::set_track_armed(&mut w.app.project, first, true);
    w.app.selected_track_id = Some(first);
    w.settle();
    assert_eq!(armed(&w).len(), 2);
    crate::recording::set_track_armed(&mut w.app.project, second, false);
    w.app.recording.arm_follows = false;
    w.app.selected_track_id = Some(second);
    w.settle();
    assert_eq!(armed(&w), [first]);
}

#[test]
fn quantize_from_the_clip_menu_reaches_the_piano_roll_in_tracks_and_split() {
    use crate::app_state::Panes;
    use crate::commands::CommandId::Quantize;
    for panes in [Panes::Split, Panes::Timeline] {
        let mut w = Window::new(1600., 900.);
        w.app.project = crate::Project::from_json(include_str!(
            "../../../docs/live-views/glass-transit.overdaw.json"
        ))
        .unwrap();
        let track = w.app.project.tracks[0].id;
        let clip = w.app.project.tracks[0].clips[0].id;
        w.app.selected_track_id = Some(track);
        w.app.selected_clip = Some(crate::SelectedClip::Midi(clip));
        w.app.project.clip_mut(track, clip).unwrap().notes[0].start_tick = 70;
        w.settle();
        if panes == Panes::Timeline {
            w.choose_segment("Tracks");
        }
        assert_eq!(w.app.layout.panes, panes);
        let undo = w.app.edits.undo_len();
        assert!(w.app.command_enabled(Quantize, &w.ctx));
        let menu = w
            .nodes
            .iter()
            .find(|n| n.0 == "Clip" && n.2.top() < 40.)
            .unwrap()
            .2;
        w.click_at(menu.center());
        w.settle();
        w.click_at(w.find("Quantize Notes").center());
        w.settle();
        assert_eq!(
            w.app.project.clip(track, clip).unwrap().notes[0].start_tick,
            0
        );
        assert_eq!(w.app.edits.undo_len(), undo + 1);
        assert!(w.app.perform_undo(w.time));
        assert_eq!(
            w.app.project.clip(track, clip).unwrap().notes[0].start_tick,
            70
        );
    }
}

#[test]
fn split_restores_the_arrangement_after_step_editor_expansion() {
    for (width, compact) in [(1920., false), (960., true)] {
        let mut w = Window::new(width, 720.);
        w.app.new_drum_track();
        w.settle();
        let target = w.app.pattern_target().unwrap();
        if !compact {
            assert!(w.app.timeline_visible(compact));
            w.click_at(w.find("Expand").center());
            w.settle();
        }
        assert!(!w.app.timeline_visible(compact));
        w.choose_segment("Split");
        assert!(w.app.timeline_visible(compact));
        w.choose_segment("Editor");
        assert!(!w.app.timeline_visible(compact));
        w.click_at(w.find("Show arrangement").center());
        w.settle();
        assert!(w.app.timeline_visible(compact));
        assert_eq!(w.app.pattern_target(), Some(target));
    }
}

#[test]
fn song_lab_opens_from_view_and_prints_two_parts() {
    let mut w = Window::new(1280., 720.);
    let count = w.app.project.tracks.len();
    w.click_at(w.find("View").center());
    w.settle();
    w.click_at(w.find("Song Lab").center());
    w.settle();
    assert!(w.app.lab.open);
    w.click_at(w.find("Print bass + keys").center());
    w.settle();
    assert_eq!(w.app.project.tracks.len(), count + 2);
    assert!(w.app.project.song_lab.harmony.is_some());
}
