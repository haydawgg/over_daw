//! Route keyboard input once, before the panels draw. Dialogs own their data and
//! lifetime. Only the editor selection and transient egui focus survive a pass.
use eframe::egui::{self, Context, Key, Modifiers};

use crate::{CommandId, DawApp};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum EditorFocus {
    Timeline,
    Mixer,
    #[default]
    PianoRoll,
    /// The Devices strip under the clip editor: neither editor owns the
    /// editing keys, so Delete or arrows on a device card never edit the
    /// clip or the arrangement behind it.
    Devices,
}

impl EditorFocus {
    pub fn owns_shortcuts(self, target: Self, ctx: &Context, item_focused: bool) -> bool {
        self == target && editors_enabled(ctx) && (item_focused || !ctx.text_edit_focused())
    }
}

pub(crate) struct FocusManager {
    pub editor: EditorFocus,
    popup_last_pass: bool,
    text_last_pass: bool,
}

fn fresh_escape(ctx: &Context) -> bool {
    ctx.input(|i| {
        i.events.iter().any(|event| {
            matches!(
                event,
                egui::Event::Key {
                    key: Key::Escape,
                    pressed: true,
                    repeat: false,
                    ..
                }
            )
        })
    })
}

impl FocusManager {
    /// Leave backdrop clicks and programmatic closes to egui. Escape belongs
    /// to the top modal only after its nested popup or field has yielded.
    /// Some dialogs use their fields as part of their keyboard interface.
    pub fn modal_should_close(&self, modal: &egui::ModalResponse<()>, owner: Modal) -> bool {
        let ctx = &modal.response.ctx;
        if self.popup_last_pass
            || popup_open(ctx)
            || (!matches!(owner, Modal::Palette | Modal::GoToBar | Modal::Submix)
                && self.text_last_pass)
            || pass_focus(ctx).modal != Some(owner)
            || !ctx.input(|i| i.focused)
            || !fresh_escape(ctx)
        {
            return modal.backdrop_response.clicked() || modal.response.should_close();
        }
        modal.should_close()
    }

    pub fn new(editor: EditorFocus) -> Self {
        Self {
            editor,
            popup_last_pass: false,
            text_last_pass: false,
        }
    }

    pub fn end_pass(&mut self, ctx: &Context) {
        self.popup_last_pass = ctx.any_popup_open();
        // egui clears text focus on Escape before the next App::ui call.
        self.text_last_pass = ctx.text_edit_focused();
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Escape {
    ExitLearn,
    CancelRecording,
    ReleaseNotes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Window {
    Inspector,
    Tempo,
    RecordingTempo,
    Reliability,
    Settings,
    Plugin,
    Shortcuts,
    Guide,
    Appearance,
    Ideas,
    SongLab,
    Export,
    CoProducer,
    MissingMedia,
}

impl Window {
    pub(crate) fn id(self) -> egui::Id {
        match self {
            Self::CoProducer => egui::Id::unique("Co-Producer MCP"),
            Self::Inspector => egui::Id::unique("Track Inspector"),
            Self::Tempo => egui::Id::unique("arrangement_tempo_change"),
            Self::RecordingTempo => egui::Id::unique("Tempo from Recording"),
            Self::Reliability => egui::Id::unique("Session reliability"),
            Self::Settings => egui::Id::unique("Audio & MIDI Settings"),
            Self::Plugin => egui::Id::NULL.with("clap_plugin_editor_window"),
            Self::Shortcuts => egui::Id::unique("Keyboard Shortcuts"),
            Self::Guide => egui::Id::unique("Quick Guide"),
            Self::Appearance => egui::Id::unique("Appearance"),
            Self::SongLab => egui::Id::unique("Song Lab"),
            Self::Ideas => egui::Id::unique("Idea History"),
            Self::Export => egui::Id::unique("Export Audio"),
            Self::MissingMedia => egui::Id::unique("Missing Media"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Modal {
    Files,
    AudioImport,
    YouTubeImport,
    Palette,
    GoToBar,
    Submix,
    Start,
}

/// A snapshot, never a second set of open/closed flags. Native pickers and
/// egui modals sit above floating windows. The plug-in editor owns Escape
/// but still allows transport shortcuts while auditioning a sound.
struct ModalStack {
    foreground: Option<Modal>,
    windows: [(Window, bool); 14],
}

impl ModalStack {
    fn read(app: &DawApp, ctx: &Context) -> Self {
        Self {
            foreground: if app.files.modal_open() || app.recording.confirm_discard {
                Some(Modal::Files)
            } else if app.audio_to_midi.open {
                Some(Modal::AudioImport)
            } else if app.youtube_import_open() {
                Some(Modal::YouTubeImport)
            } else if app.palette.is_open() {
                Some(Modal::Palette)
            } else if app.go_to_bar.is_some() {
                Some(Modal::GoToBar)
            } else if app.submix_prompt.is_some() {
                Some(Modal::Submix)
            } else if app.start_screen_visible() {
                Some(Modal::Start)
            } else {
                None
            },
            windows: [
                (
                    Window::Inspector,
                    app.layout.show_compact_inspector && compact(ctx),
                ),
                (
                    Window::Tempo,
                    // The tempo lane rides the arrangement, which Devices
                    // shows as well as the clip editor; only Mixer hides it.
                    app.bottom_tab != crate::BottomTab::Mixer && app.timeline.tempo_lane.editing(),
                ),
                (Window::Reliability, app.reliability.open),
                (Window::Settings, app.layout.show_audio_settings),
                (Window::RecordingTempo, app.recording_tempo.open),
                (Window::Plugin, app.clap.editor_slot.is_some()),
                (Window::Shortcuts, app.layout.show_shortcuts),
                (Window::Guide, app.layout.show_guide),
                (Window::Appearance, app.layout.show_appearance),
                (Window::SongLab, app.lab.open),
                (Window::Ideas, app.ideas.open),
                (Window::CoProducer, app.coproducer.visible()),
                (Window::Export, app.files.export.open),
                (Window::MissingMedia, app.files.show_missing_media),
            ],
        }
    }

    fn blocks_editors(&self) -> bool {
        self.foreground.is_some()
            || self
                .windows
                .iter()
                // The inspector is a modeless panel at every zoom, Idea
                // History stays open while you play, and themes are judged
                // with the song moving. Keep them in the stack for Escape,
                // not as a transport lock.
                .any(|&(w, open)| {
                    open && !matches!(
                        w,
                        Window::Plugin
                            | Window::Inspector
                            | Window::RecordingTempo
                            | Window::CoProducer
                            | Window::SongLab
                            | Window::Ideas
                            | Window::Appearance
                    )
                })
    }

    fn top_window(&self, ctx: &Context) -> Option<Window> {
        let mut top = None;
        let mut highest = None;
        for (window, open) in self.windows {
            if open {
                let id = window.id();
                let rank = ctx.memory(|m| m.layer_ids().position(|layer| layer.id == id));
                // Before the first paint, fall back to window draw order.
                if rank >= highest {
                    top = Some(window);
                    highest = rank;
                }
            }
        }
        top
    }
}

pub(crate) fn compact(ctx: &Context) -> bool {
    let rect = ctx.content_rect();
    rect.width() < 1000.0 || rect.height() < 620.0
}

// Child widgets only have a Ui. Publish the pass's decision to them, keeping
// the gate closed even when a dialog dismisses itself during this pass.
#[derive(Clone, Copy, Default)]
struct PassFocus {
    blocked: bool,
    modal: Option<Modal>,
    window: Option<Window>,
}

fn pass_focus(ctx: &Context) -> PassFocus {
    ctx.data(|data| data.get_temp(gate_id()).unwrap_or_default())
}

pub(crate) fn window_owns_keys(ctx: &Context, window: Window) -> bool {
    pass_focus(ctx).window == Some(window) && !popup_open(ctx)
}

fn gate_id() -> egui::Id {
    egui::Id::NULL.with("editor keyboard capture")
}

pub(crate) fn block_editors(ctx: &Context) {
    ctx.data_mut(|data| data.get_temp_mut_or_default::<PassFocus>(gate_id()).blocked = true);
}

fn popup_open(ctx: &Context) -> bool {
    ctx.any_popup_open() || egui::Popup::is_any_open(ctx)
}

pub(crate) fn editors_enabled(ctx: &Context) -> bool {
    ctx.input(|i| i.focused) && !popup_open(ctx) && !pass_focus(ctx).blocked
}

pub(crate) fn shortcuts_allowed(ctx: &Context) -> bool {
    editors_enabled(ctx) && !ctx.text_edit_focused()
}

/// Whether a foreground modal or blocking floating window currently owns the
/// UI (used to keep OS drag-and-drop behind open dialogs).
pub(crate) fn modal_surface_open(app: &DawApp, ctx: &Context) -> bool {
    ModalStack::read(app, ctx).blocks_editors()
}

impl DawApp {
    /// A toolbar action may open another surface after the initial key dispatch.
    pub(super) fn capture_new_dialogs(&self, ctx: &Context) {
        if ModalStack::read(self, ctx).blocks_editors() {
            block_editors(ctx);
        }
    }

    pub(super) fn route_keyboard(&mut self, ctx: &Context, time: f64) -> Option<Escape> {
        self.shortcuts.install(ctx);
        let stack = ModalStack::read(self, ctx);
        let popup = popup_open(ctx) || self.focus.popup_last_pass;
        // A held Escape must not work its way down the stack into a take.
        let escape = fresh_escape(ctx);
        let editing = ctx.text_edit_focused() || (escape && self.focus.text_last_pass);
        let blocked = stack.blocks_editors() || popup || editing;
        let focused = ctx.input(|i| i.focused);
        let window = if focused && !popup && stack.foreground.is_none() {
            stack.top_window(ctx)
        } else {
            None
        };
        let mut pass = PassFocus {
            blocked,
            modal: stack.foreground,
            window,
        };
        let active = focused && !popup && !editing;
        if window == Some(Window::Shortcuts) && self.capture_shortcut(ctx) {
            ctx.data_mut(|d| d.insert_temp(gate_id(), pass));
            return None;
        }
        // It changes the window, not the song, so it works over dialogs too:
        // OverDAW starts full screen, with the audio setup in front.
        if focused && !editing && CommandId::FullScreen.consume(ctx) {
            self.run_command(CommandId::FullScreen, ctx, time);
        }
        if active && stack.foreground.is_none() {
            if !blocked
                && let Some(id) = [CommandId::FindCommand, CommandId::GoToBar]
                    .into_iter()
                    .find(|id| id.consume(ctx) && self.command_enabled(*id, ctx))
            {
                self.run_command(id, ctx, time);
                pass = PassFocus {
                    blocked: true,
                    modal: ModalStack::read(self, ctx).foreground,
                    window: None,
                };
            } else if (!blocked || window == Some(Window::Shortcuts))
                && CommandId::Shortcuts.consume(ctx)
            {
                self.run_command(CommandId::Shortcuts, ctx, time);
                pass.blocked = true;
                pass.window = None;
            }
        }
        ctx.data_mut(|data| data.insert_temp(gate_id(), pass));
        if pass.modal == Some(Modal::Palette) {
            self.draw_command_palette(ctx, time);
            return None;
        }
        if pass.modal == Some(Modal::GoToBar) {
            self.draw_go_to_bar(ctx);
            return None;
        }
        if pass.modal == Some(Modal::Submix) {
            self.draw_submix(ctx, time);
            return None;
        }
        // egui modals handle their own dismissal and backdrop clicks.
        if !active
            || !escape
            || pass.modal.is_some()
            || (pass.blocked && pass.window.is_none())
            || self.doc.title_draft.is_some()
            || self.timeline.is_renaming()
            || self.mixer.is_renaming()
        {
            return None;
        }
        match pass.window {
            Some(Window::Reliability) => self.reliability.open = false,
            Some(Window::Settings) => self.layout.show_audio_settings = false,
            Some(Window::RecordingTempo) => self.recording_tempo.open = false,
            Some(Window::Shortcuts) => self.layout.show_shortcuts = false,
            Some(Window::CoProducer) => self.coproducer.toggle_panel(),
            Some(Window::Guide) => self.layout.show_guide = false,
            Some(Window::Appearance) => self.layout.show_appearance = false,
            Some(Window::SongLab) => self.lab.open = false,
            Some(Window::Ideas) => self.toggle_ideas(),
            Some(Window::Tempo) => self.timeline.tempo_lane.cancel_editor(),
            Some(Window::Plugin) => self.clap.editor_slot = None,
            Some(Window::Inspector) => self.layout.show_compact_inspector = false,
            Some(Window::MissingMedia) => self.files.show_missing_media = false,
            // A render in progress is stopped with its own button only.
            Some(Window::Export) => return None,
            None if self.cancel_desk_gesture() => {}
            None if self.samples.open
                && self.samples.has_focus
                && self.samples.preview_active() =>
            {
                self.stop_sample_preview()
            }
            None if self.timeline.cancel_punch_drag() => {}
            None if self.timeline.clear_range_selection() => {}
            None if self.midi_learn.mode => return Some(Escape::ExitLearn),
            None if self.recording.session.is_some() => return Some(Escape::CancelRecording),
            None => return Some(Escape::ReleaseNotes),
        }
        ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BottomTab, FilePicker, ProjectAction, workspace_layout::WorkspacePreset};

    fn context() -> Context {
        let ctx = Context::default();
        crate::theme::install(&ctx);
        ctx
    }

    fn key(key: Key, modifiers: Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    fn stroke(k: Key, mods: Modifiers) -> Vec<egui::Event> {
        let mut up = key(k, mods);
        if let egui::Event::Key { pressed, .. } = &mut up {
            *pressed = false;
        }
        vec![egui::Event::ModifiersChanged(mods), key(k, mods), up]
    }

    fn input(events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280., 800.),
            )),
            events,
            ..Default::default()
        }
    }

    fn pass(ctx: &Context, raw: egui::RawInput, draw: impl FnMut(&mut egui::Ui)) {
        ctx.run_ui(raw, draw).textures_delta.clear();
    }

    fn run(app: &mut DawApp, ctx: &Context, events: Vec<egui::Event>) {
        pass(ctx, input(events), |ui| {
            app.handle_keyboard_input(ui.ctx(), 0.);
            app.focus.end_pass(ui.ctx());
        });
    }

    #[test]
    fn hidden_timeline_routes_track_shortcuts_once_in_expanded_steps() {
        for tab in [BottomTab::PianoRoll] {
            for (key, modifiers) in [
                (Key::T, Modifiers::COMMAND),
                (Key::D, Modifiers::COMMAND.plus(Modifiers::SHIFT)),
            ] {
                let ctx = context();
                let mut app = DawApp::new();
                app.new_pattern();
                app.bottom_tab = tab;
                let before = app.project.tracks.len();
                let mut raw = input(stroke(key, modifiers));
                raw.screen_rect = Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900., 600.),
                ));
                pass(&ctx, raw, |ui| {
                    assert!(!app.timeline_visible(compact(ui.ctx())));
                    app.handle_keyboard_input(ui.ctx(), 0.);
                });
                assert_eq!(app.project.tracks.len(), before + 1);
                let selected = app.project.track(app.selected_track_id.unwrap()).unwrap();
                assert_eq!(
                    selected.clips.iter().any(|c| c.pattern.is_some()),
                    key == Key::D
                );
                app.perform_undo(0.);
                assert_eq!(app.project.tracks.len(), before);
            }
        }
    }

    #[test]
    fn timeline_edits_are_disabled_while_steps_hide_the_arrangement() {
        let ctx = context();
        let mut app = DawApp::new();
        app.new_pattern();
        app.focus.editor = EditorFocus::Timeline;
        let mut raw = input(vec![]);
        raw.screen_rect = Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(900., 600.),
        ));
        pass(&ctx, raw, |ui| {
            assert!(!app.command_enabled(CommandId::DeleteTrack, ui.ctx()));
            app.run_command(CommandId::DeleteTrack, ui.ctx(), 0.);
            assert!(app.palette.edit.is_none());
        });
        pass(&ctx, input(vec![]), |ui| {
            assert!(app.command_enabled(CommandId::DeleteTrack, ui.ctx()));
            app.run_command(CommandId::DeleteTrack, ui.ctx(), 0.);
            assert_eq!(
                app.palette.edit,
                Some((EditorFocus::Timeline, CommandId::DeleteTrack))
            );
        });
    }

    #[test]
    fn track_commands_stay_available_while_the_piano_roll_has_focus() {
        let ctx = context();
        let mut app = DawApp::new();
        app.selected_track_id = Some(app.project.tracks[0].id);
        app.focus.editor = EditorFocus::PianoRoll;
        pass(&ctx, input(vec![]), |ui| {
            assert!(app.command_enabled(CommandId::RenameTrack, ui.ctx()));
            assert!(app.command_enabled(CommandId::SaveTrackTemplate, ui.ctx()));
            app.run_command(CommandId::RenameTrack, ui.ctx(), 0.);
            assert_eq!(
                app.palette.edit,
                Some((EditorFocus::Timeline, CommandId::RenameTrack)),
                "track commands go to the arrangement, not the focused editor"
            );
        });
    }

    #[test]
    fn modal_shortcut_matrix_blocks_both_editors_transport_and_workspace() {
        let mut app = DawApp::new();
        let ctx = context();
        app.keys.computer_keyboard_enabled = true;
        app.focus.editor = EditorFocus::PianoRoll;
        app.project.transport.playing = true;
        let project = app.project.clone();
        let octave = app.keys.base_octave;
        let mut events = vec![
            egui::Event::Copy,
            egui::Event::Cut,
            egui::Event::Paste("test".into()),
        ];
        for (mods, keys) in [
            (
                Modifiers::NONE,
                &[
                    Key::Space,
                    Key::F1,
                    Key::F2,
                    Key::F3,
                    Key::F4,
                    Key::F5,
                    Key::F6,
                    Key::Delete,
                    Key::Backspace,
                    Key::Enter,
                    Key::M,
                    Key::Q,
                    Key::Num0,
                    Key::Num1,
                    Key::Num2,
                    Key::Num3,
                    Key::ArrowUp,
                    Key::ArrowDown,
                    Key::ArrowLeft,
                    Key::ArrowRight,
                    Key::Z,
                    Key::X,
                    Key::A,
                ][..],
            ),
            (
                Modifiers::COMMAND,
                &[
                    Key::Z,
                    Key::Y,
                    Key::S,
                    Key::K,
                    Key::M,
                    Key::T,
                    Key::A,
                    Key::D,
                    Key::L,
                    Key::E,
                    Key::J,
                    Key::U,
                    Key::ArrowLeft,
                    Key::ArrowRight,
                ],
            ),
            (Modifiers::SHIFT, &[Key::Tab]),
            (Modifiers::COMMAND | Modifiers::SHIFT, &[Key::D, Key::Z]),
            (Modifiers::ALT, &[Key::ArrowLeft, Key::ArrowRight]),
        ] {
            events.extend(keys.iter().map(|&k| key(k, mods)));
        }
        for surface in [
            "settings",
            "reliability",
            "import",
            "export",
            "missing",
            "guard",
            "picker",
        ] {
            app.layout.show_audio_settings = surface == "settings";
            app.reliability.open = surface == "reliability";
            app.audio_to_midi.open = surface == "import";
            app.files.export.open = surface == "export";
            app.files.show_missing_media = surface == "missing";
            app.files.pending_action = (surface == "guard").then_some(ProjectAction::New);
            app.files.picker = (surface == "picker").then_some(FilePicker::OpenProject);
            let mut raw = input(events.clone());
            raw.screen_rect = Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800., 550.),
            ));
            pass(&ctx, raw, |ui| {
                app.handle_keyboard_input(ui.ctx(), 0.);
                assert_eq!(app.workspace_hotkey(ui.ctx()), None, "{surface}");
                for editor in [EditorFocus::Timeline, EditorFocus::PianoRoll] {
                    assert!(!editor.owns_shortcuts(editor, ui.ctx(), true), "{surface}");
                }
            });
            assert!(
                !app.layout.show_shortcuts && !app.palette.is_open(),
                "{surface}"
            );
            assert!(
                !app.midi_learn.mode && app.keys.qwerty_held.is_empty(),
                "{surface}"
            );
            assert_eq!(app.keys.base_octave, octave);
            assert_eq!(app.bottom_tab, BottomTab::PianoRoll);
            assert_eq!(app.project, project, "{surface}");
        }
    }

    #[test]
    fn transport_keys_toggle_metronome_and_loop() {
        let mut app = DawApp::new();
        let ctx = context();
        let metronome = app.metronome.enabled;
        let looping = app.project.transport.loop_region.enabled;
        pass(
            &ctx,
            input(vec![
                key(Key::C, Modifiers::NONE),
                key(Key::Slash, Modifiers::NONE),
            ]),
            |ui| app.handle_keyboard_input(ui.ctx(), 0.),
        );
        assert_ne!(app.metronome.enabled, metronome);
        assert_ne!(app.project.transport.loop_region.enabled, looping);
        // The loop change is one undoable edit.
        app.perform_undo(0.);
        assert_eq!(app.project.transport.loop_region.enabled, looping);
    }

    #[test]
    fn workspace_keys_respect_timeline_rename_and_exclusive_focus() {
        let mut app = DawApp::new();
        for (k, preset) in [
            (Key::F3, WorkspacePreset::Arrange),
            (Key::F4, WorkspacePreset::Edit),
            (Key::F5, WorkspacePreset::Mix),
            (Key::F6, WorkspacePreset::Focus),
        ] {
            for editor in [
                EditorFocus::Timeline,
                EditorFocus::Mixer,
                EditorFocus::PianoRoll,
            ] {
                app.focus.editor = editor;
                let ctx = context();
                pass(&ctx, input(vec![key(k, Modifiers::NONE)]), |ui| {
                    app.handle_keyboard_input(ui.ctx(), 0.);
                    assert_eq!(app.workspace_hotkey(ui.ctx()), Some(preset));
                    assert!(!ui.input(|i| i.key_pressed(k)));
                    for target in [
                        EditorFocus::Timeline,
                        EditorFocus::Mixer,
                        EditorFocus::PianoRoll,
                    ] {
                        assert_eq!(
                            editor.owns_shortcuts(target, ui.ctx(), false),
                            editor == target
                        );
                    }
                });
            }
        }
    }

    #[test]
    fn coproducer_owns_escape_before_midi_learn() {
        let ctx = context();
        let mut app = DawApp::new();
        app.coproducer.panel_open = true;
        app.midi_learn.mode = true;
        run(&mut app, &ctx, stroke(Key::Escape, Modifiers::NONE));
        assert!(!app.coproducer.panel_open);
        assert!(app.midi_learn.mode);
    }
    #[test]
    fn clip_commands_route_to_arrangement_from_the_note_editor() {
        let ctx = context();
        let mut app = DawApp::new();
        app.project = daw_core::Project::demo_4bar();
        let track = &app.project.tracks[0];
        app.selected_track_id = Some(track.id);
        app.selected_clip = Some(crate::SelectedClip::Midi(track.clips[0].id));
        app.focus.editor = EditorFocus::PianoRoll;
        pass(&ctx, input(vec![]), |ui| {
            app.run_command(CommandId::MuteClip, ui.ctx(), 0.);
            assert_eq!(
                app.palette.edit,
                Some((EditorFocus::Timeline, CommandId::MuteClip))
            );
        });
    }
    #[test]
    fn front_window_owns_escape_even_when_it_was_drawn_first() {
        let mut app = DawApp::new();
        let ctx = context();
        app.layout.show_audio_settings = true;
        app.layout.show_shortcuts = true;
        app.midi_learn.mode = true;
        pass(&ctx, input(vec![]), |ui| {
            for window in [Window::Settings, Window::Shortcuts] {
                egui::Window::new("test")
                    .id(window.id())
                    .show(ui.ctx(), |ui| {
                        ui.label("test");
                    });
            }
        });
        // New windows are both raised on first paint. Raise Settings alone next.
        pass(&ctx, input(vec![]), |ui| {
            ui.ctx().move_to_top(egui::LayerId::new(
                egui::Order::Middle,
                Window::Settings.id(),
            ));
        });
        run(&mut app, &ctx, vec![key(Key::Escape, Modifiers::NONE)]);
        assert!(!app.layout.show_audio_settings && app.layout.show_shortcuts);
        run(&mut app, &ctx, vec![key(Key::Escape, Modifiers::NONE)]);
        assert!(
            app.layout.show_shortcuts,
            "holding Escape must not walk down the stack"
        );
        let mut release = key(Key::Escape, Modifiers::NONE);
        if let egui::Event::Key { pressed, .. } = &mut release {
            *pressed = false;
        }
        run(
            &mut app,
            &ctx,
            vec![release.clone(), key(Key::Escape, Modifiers::NONE)],
        );
        assert!(!app.layout.show_shortcuts && app.midi_learn.mode);
        run(
            &mut app,
            &ctx,
            vec![release, key(Key::Escape, Modifiers::NONE)],
        );
        assert!(!app.midi_learn.mode);
    }

    #[test]
    fn text_focus_and_focus_loss_suppress_shortcuts_and_release_held_notes() {
        let mut app = DawApp::new();
        let ctx = context();
        app.keys.computer_keyboard_enabled = true;
        run(&mut app, &ctx, vec![key(Key::A, Modifiers::NONE)]);
        assert!(app.keys.qwerty_held.contains_key(&Key::A));
        let mut raw = input(vec![key(Key::K, Modifiers::COMMAND)]);
        raw.focused = false;
        pass(&ctx, raw, |ui| app.handle_keyboard_input(ui.ctx(), 0.));
        assert!(app.keys.qwerty_held.is_empty() && !app.palette.is_open());
        pass(&ctx, input(vec![]), |ui| {
            ui.text_edit_singleline(&mut String::new()).request_focus();
            app.focus.end_pass(ui.ctx());
            assert!(app.focus.text_last_pass);
        });
        app.layout.show_audio_settings = true;
        run(&mut app, &ctx, vec![key(Key::Escape, Modifiers::NONE)]);
        assert!(app.layout.show_audio_settings);
    }

    #[test]
    fn palette_and_help_block_editors_through_the_dismissal_pass() {
        let mut app = DawApp::new();
        for (k, mods) in [(Key::K, Modifiers::COMMAND), (Key::F1, Modifiers::NONE)] {
            let ctx = context();
            run(&mut app, &ctx, vec![key(k, mods)]);
            assert!(app.palette.is_open() || app.layout.show_shortcuts);
            run(&mut app, &ctx, vec![]);
            run(
                &mut app,
                &ctx,
                vec![
                    key(Key::Escape, Modifiers::NONE),
                    key(Key::M, Modifiers::COMMAND),
                ],
            );
            assert!(!app.palette.is_open() && !app.layout.show_shortcuts);
            assert!(!app.midi_learn.mode);
            assert!(!editors_enabled(&ctx));
            run(&mut app, &ctx, vec![]);
            assert!(editors_enabled(&ctx));
        }
    }

    #[test]
    fn palette_edits_target_one_editor_and_undo_in_one_step() {
        use crate::commands::CommandId::*;
        let ctx = context();
        let mut app = DawApp::new();
        app.apply_capture_scenario(crate::capture::Scenario::Demo);
        let mut frame = eframe::Frame::_new_kittest();
        let mut draw = |app: &mut DawApp, events| {
            pass(&ctx, input(events), |ui| {
                eframe::App::ui(app, ui, &mut frame)
            });
        };
        draw(&mut app, vec![]);
        let mut choose = |app: &mut DawApp, id: CommandId| {
            app.palette.open();
            draw(app, vec![]);
            draw(app, vec![egui::Event::Text(id.spec().label.into())]);
            draw(app, stroke(Key::Enter, Modifiers::NONE));
            draw(app, vec![]);
        };
        let before = app.project.tracks[0].clips[0].notes.clone();
        assert!(!before.is_empty());
        app.focus.editor = EditorFocus::PianoRoll;
        choose(&mut app, Delete);
        assert!(app.palette.is_open());
        assert_eq!(app.project.tracks[0].clips[0].notes, before);
        choose(&mut app, SelectAll);
        assert!(!app.palette.is_open());
        choose(&mut app, Delete);
        assert!(app.project.tracks[0].clips[0].notes.is_empty());
        choose(&mut app, Undo);
        assert_eq!(app.project.tracks[0].clips[0].notes, before);
        app.focus.editor = EditorFocus::Timeline;
        choose(&mut app, Delete);
        assert!(app.project.tracks[0].clips.is_empty());
        choose(&mut app, Undo);
        assert_eq!(app.project.tracks[0].clips[0].notes, before);
        let tracks = app.project.tracks.len();
        choose(&mut app, AddTrack);
        assert_eq!(app.project.tracks.len(), tracks + 1);
        choose(&mut app, Undo);
        assert_eq!(app.project.tracks.len(), tracks);
        assert!(app.command_enabled(Redo, &ctx));
        choose(&mut app, Redo);
        app.focus.editor = EditorFocus::Timeline;
        let track = app.selected_track_id.unwrap();
        assert!(app.command_enabled(DeleteTrack, &ctx));
        choose(&mut app, DeleteTrack);
        assert!(app.project.track(track).is_none());
        choose(&mut app, Undo);
        assert!(app.project.track(track).is_some());
    }

    #[test]
    fn delete_in_the_full_workspace_edits_only_the_focused_selection() {
        let ctx = context();
        let mut app = DawApp::new();
        app.apply_capture_scenario(crate::capture::Scenario::Demo);
        let mut frame = eframe::Frame::_new_kittest();
        let mut press = |app: &mut DawApp, k: Key, mods: Modifiers| {
            let raw = input(stroke(k, mods));
            pass(&ctx, raw, |ui| eframe::App::ui(app, ui, &mut frame));
        };
        app.focus.editor = EditorFocus::PianoRoll;
        press(&mut app, Key::A, Modifiers::COMMAND);
        let before = app.project.tracks[0].clips[0].notes.len();
        assert!(before > 0);
        press(&mut app, Key::F1, Modifiers::NONE);
        assert!(app.layout.show_shortcuts);
        for editor in [EditorFocus::Timeline, EditorFocus::PianoRoll] {
            app.focus.editor = editor;
            press(&mut app, Key::Delete, Modifiers::NONE);
            assert_eq!(app.project.tracks[0].clips[0].notes.len(), before);
        }
        press(&mut app, Key::Escape, Modifiers::NONE);
        assert!(!app.layout.show_shortcuts);
        press(&mut app, Key::Delete, Modifiers::NONE);
        assert!(app.project.tracks[0].clips[0].notes.is_empty());
        press(&mut app, Key::Z, Modifiers::COMMAND);
        assert_eq!(app.project.tracks[0].clips[0].notes.len(), before);
        app.focus.editor = EditorFocus::Timeline;
        press(&mut app, Key::Backspace, Modifiers::NONE);
        assert!(app.project.tracks[0].clips.is_empty());
        press(&mut app, Key::Z, Modifiers::COMMAND);
        assert_eq!(app.project.tracks[0].clips[0].notes.len(), before);
        press(&mut app, Key::Z, Modifiers::COMMAND | Modifiers::SHIFT);
        assert!(app.project.tracks[0].clips.is_empty());
    }

    #[test]
    fn mixer_and_global_shortcuts_work_without_triggering_piano_keys() {
        let ctx = context();
        let mut app = DawApp::new();
        app.keys.computer_keyboard_enabled = true;
        app.bottom_tab = BottomTab::Mixer;
        app.focus.editor = EditorFocus::Mixer;
        let before = app.project.tracks.len();
        let octave = app.keys.base_octave;
        run(&mut app, &ctx, stroke(Key::T, Modifiers::COMMAND));
        assert_eq!(app.project.tracks.len(), before + 1);
        run(
            &mut app,
            &ctx,
            stroke(Key::D, Modifiers::COMMAND | Modifiers::SHIFT),
        );
        assert_eq!(app.project.tracks.len(), before + 2);
        run(&mut app, &ctx, stroke(Key::Z, Modifiers::COMMAND));
        assert_eq!(app.project.tracks.len(), before + 1);
        run(&mut app, &ctx, stroke(Key::Y, Modifiers::COMMAND));
        assert_eq!(app.project.tracks.len(), before + 2);
        assert_eq!(app.keys.base_octave, octave);
        assert!(app.keys.qwerty_held.is_empty());
        run(&mut app, &ctx, stroke(Key::M, Modifiers::COMMAND));
        assert!(app.midi_learn.mode);
        run(&mut app, &ctx, stroke(Key::Escape, Modifiers::NONE));
        assert!(!app.midi_learn.mode);
        app.bottom_tab = BottomTab::PianoRoll;
        run(&mut app, &ctx, stroke(Key::Tab, Modifiers::SHIFT));
        assert_eq!(app.bottom_tab, BottomTab::Devices);
        run(&mut app, &ctx, stroke(Key::Tab, Modifiers::SHIFT));
        assert_eq!(app.bottom_tab, BottomTab::PianoRoll);
        run(&mut app, &ctx, stroke(Key::S, Modifiers::COMMAND));
        assert!(matches!(
            app.files.picker,
            Some(FilePicker::SaveProject {
                before_action: false
            })
        ));
    }

    #[test]
    fn project_guard_closes_before_underlying_settings() {
        let ctx = context();
        let mut app = DawApp::new();
        app.layout.show_audio_settings = true;
        app.files.pending_action = Some(ProjectAction::New);
        let mut frame = eframe::Frame::_new_kittest();
        for events in [vec![], stroke(Key::Escape, Modifiers::NONE)] {
            pass(&ctx, input(events), |ui| {
                eframe::App::ui(&mut app, ui, &mut frame)
            });
        }
        assert!(app.files.pending_action.is_none());
        assert!(app.layout.show_audio_settings);
        pass(&ctx, input(stroke(Key::Escape, Modifiers::NONE)), |ui| {
            eframe::App::ui(&mut app, ui, &mut frame)
        });
        assert!(!app.layout.show_audio_settings);
    }
}
