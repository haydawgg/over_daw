//! Workspace layout presets (F3–F6, Feature 5): one-key arrangements of
//! inspector / sample browser / keyboard visibility, bottom tab, and
//! arrangement height.

use eframe::egui;

use crate::{BottomTab, CommandId, DawApp, EditorFocus, RecentChoice, app_settings, theme};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkspacePreset {
    Arrange,
    Edit,
    Mix,
    Focus,
}

impl WorkspacePreset {
    pub(crate) const ALL: [Self; 4] = [Self::Arrange, Self::Edit, Self::Mix, Self::Focus];

    #[must_use]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Arrange => "Tracking",
            Self::Edit => "Editing",
            Self::Mix => "Mixing",
            Self::Focus => "Focus",
        }
    }

    #[must_use]
    pub(crate) const fn command(self) -> CommandId {
        match self {
            Self::Arrange => CommandId::WorkspaceArrange,
            Self::Edit => CommandId::WorkspaceEdit,
            Self::Mix => CommandId::WorkspaceMix,
            Self::Focus => CommandId::WorkspaceFocus,
        }
    }
}

impl DawApp {
    pub(crate) fn apply_workspace_preset(
        &mut self,
        preset: WorkspacePreset,
        content_height: f32,
        ui_time: f64,
    ) {
        self.layout.panes = Default::default();
        let usable = (content_height - 120.0).max(320.0);
        match preset {
            WorkspacePreset::Arrange => {
                self.layout.show_synth_panel = true;
                self.bottom_tab = BottomTab::PianoRoll;
                self.layout.arrange_height = Some((usable * 0.62).max(220.0));
                self.focus.editor = EditorFocus::Timeline;
            }
            WorkspacePreset::Edit => {
                self.layout.show_synth_panel = false;
                self.bottom_tab = BottomTab::PianoRoll;
                self.layout.arrange_height = Some((usable * 0.28).max(150.0));
                self.focus.editor = EditorFocus::PianoRoll;
            }
            WorkspacePreset::Mix => {
                self.layout.show_synth_panel = false;
                self.bottom_tab = BottomTab::Mixer;
                self.layout.arrange_height = Some((usable * 0.22).max(140.0));
                self.focus.editor = EditorFocus::Mixer;
            }
            WorkspacePreset::Focus => {
                self.layout.show_synth_panel = false;
                self.set_sample_browser_open(false);
                self.layout.show_keyboard_panel = false;
                self.bottom_tab = BottomTab::PianoRoll;
                self.layout.arrange_height = None;
            }
        }
        self.save_settings();
        self.set_status(format!("Layout: {}", preset.label()), false, ui_time);
    }

    pub(crate) fn handle_workspace_hotkeys(
        &mut self,
        ctx: &egui::Context,
        content_height: f32,
        ui_time: f64,
    ) {
        if let Some(preset) = self.workspace_hotkey(ctx) {
            self.apply_workspace_preset(preset, content_height, ui_time);
        }
    }

    pub(super) fn workspace_hotkey(&self, ctx: &egui::Context) -> Option<WorkspacePreset> {
        if !crate::modal_focus::shortcuts_allowed(ctx) {
            return None;
        }
        WorkspacePreset::ALL
            .into_iter()
            .find(|&preset| preset.command().consume(ctx))
    }
}

impl DawApp {
    pub(crate) fn current_settings(&self) -> app_settings::AppSettings {
        app_settings::AppSettings {
            studio: self.saved_library(),
            shortcuts: self.shortcuts.preferences.clone(),
            metronome_enabled: self.metronome.enabled,
            metronome_gain: self.metronome.gain,
            count_in_bars: self.recording.count_in_bars,
            pre_roll_bars: self.recording.pre_roll_bars,
            tips_dismissed: self.layout.tips_dismissed,
            ui_zoom: self.layout.ui_zoom,
            recent_projects: self.doc.recent.clone(),
            inspector_open: self.layout.show_synth_panel,
            inspector_width: self.layout.inspector_width,
            keyboard_open: self.layout.show_keyboard_panel,
            mixer_tab: self.bottom_tab == BottomTab::Mixer,
            mixer_strip_size: self.mixer.strip_size,
            arrange_panes: self.layout.arrange_panes,
            producer_width: self.layout.producer_width,
            midi_overdub: self.recording.midi_overdub,
            arm_follows_selection: self.recording.arm_follows,
            midi_input_ports: self.midi.enabled_ports.clone(),
            midi_output_ports: self.midi_out.enabled_ports.clone(),
            input_device: self.recording.input_device.clone(),
            input_channels: self.recording.input_channel_map,
            audio_setup_complete: self.audio.setup_complete,
            output_backend: self.audio.requested_output.backend.clone(),
            output_device: self.audio.requested_output.device.clone(),
            audio_safe_mode: self.audio.requested_output.safe_mode,
            output_sample_rate: self.audio.requested_output.rate,
            output_buffer_size: self.audio.requested_output.buffer,
            record_offset_ms: self.recording.offset_ms,
            calibrated_path: self.recording.calibrated_path.clone(),
            sample_folders: self.samples.folders.clone(),
            starter_sounds_added: true,
            sample_browser_open: self.samples.open,
            favorite_samples: self.samples.favorites.clone(),
            coproducer_enabled: self.coproducer.enabled,
            coproducer_follow_ai: self.coproducer.follow_ai,
            coproducer_read_only: self.coproducer.read_only,
            coproducer_propose_only: self.coproducer.propose_only,
            reduce_motion: self.layout.reduce_motion,
            appearance: self.layout.appearance,
            devices_under_editor: self.layout.devices_under,
            devices_under_height: self.layout.devices_under_height,
            favorite_plugins: self.samples.favorite_plugins.clone(),
            recent_plugins: self.samples.recent_plugins.clone(),
            presets: self.samples.preset_settings.clone(),
            show_start_screen: self.layout.start_at_launch,
        }
    }

    pub(crate) fn save_settings(&mut self) {
        let settings = self.current_settings();
        let result = settings.save();
        // Remember what was attempted so a failing disk doesn't retry every frame.
        self.layout.persisted_settings = settings;
        if let Err(err) = result {
            self.set_status(
                format!("Could not save settings: {err}"),
                true,
                self.last_ui_time,
            );
        }
    }

    /// Re-applies the saved zoom, panels, and tab, and turns on layout autosave.
    pub(crate) fn restore_layout(&mut self, ctx: &egui::Context) {
        let saved = self.layout.persisted_settings.clone();
        ctx.set_zoom_factor(saved.ui_zoom);
        self.layout.ui_zoom = saved.ui_zoom;
        self.layout.reduce_motion = saved.reduce_motion;
        crate::theme::set_reduced_motion(ctx, saved.reduce_motion);
        self.set_appearance(ctx, saved.appearance);
        self.layout.show_synth_panel = saved.inspector_open;
        self.layout.show_keyboard_panel = saved.keyboard_open;
        self.layout.inspector_width = saved.inspector_width;
        self.mixer.strip_size = saved.mixer_strip_size;
        self.layout.producer_width = saved.producer_width;
        self.layout.arrange_panes = saved.arrange_panes;
        self.restore_arrange_panes();
        if saved.mixer_tab {
            self.bottom_tab = BottomTab::Mixer;
            self.focus.editor = EditorFocus::Mixer;
        }
        self.layout.restored = true;
    }

    /// File > Open Recent: newest first; missing files are shown but can't be opened.
    pub(crate) fn recent_projects_menu(&self, ui: &mut egui::Ui) -> Option<RecentChoice> {
        ui.set_min_width(260.0);
        let mut choice = None;
        for path in &self.doc.recent {
            let name = path.file_stem().map_or_else(
                || path.display().to_string(),
                |stem| stem.to_string_lossy().into_owned(),
            );
            let exists = path.exists();
            let response = ui
                .add_enabled(exists, egui::Button::new(name))
                .on_hover_text(path.display().to_string())
                .on_disabled_hover_text(format!("Missing: {}", path.display()));
            if response.clicked() {
                choice = Some(RecentChoice::Open(path.clone()));
            }
        }
        ui.separator();
        if ui.button(CommandId::ClearRecent.menu_label()).clicked() {
            choice = Some(RecentChoice::Clear);
        }
        choice
    }

    /// A slim, dismissible strip of tips for new users.
    pub(crate) fn draw_tip_strip(&mut self, ui: &mut egui::Ui) {
        if self.layout.tips_dismissed {
            return;
        }
        let (text, binding) = TIPS[self.layout.tip_index % TIPS.len()];
        let tip = match binding {
            Some(id) if id.shortcut(ui.ctx()).is_empty() => TIPS[0].0.to_owned(),
            Some(id) => text.replace("{}", &id.shortcut(ui.ctx())),
            None => text.to_owned(),
        };
        egui::Frame::new()
            .fill(theme::palette::bg2())
            .stroke(egui::Stroke::new(
                1.0,
                theme::role::accent().gamma_multiply(0.35),
            ))
            .corner_radius(crate::theme::radius::SM)
            .inner_margin(egui::Margin::symmetric(10, 4))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Tip")
                            .size(12.0)
                            .strong()
                            .color(theme::role::accent()),
                    );
                    ui.label(
                        egui::RichText::new(tip)
                            .size(12.0)
                            .color(theme::palette::text()),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(
                                theme::Button::icon(theme::Icon::Close)
                                    .small()
                                    .kind(theme::Kind::Ghost)
                                    .tooltip("Hide tips (Help ▸ Tips Strip brings them back)"),
                            )
                            .clicked()
                        {
                            self.layout.tips_dismissed = true;
                            self.save_settings();
                        }
                        if ui
                            .add(
                                theme::Button::new(
                                    CommandId::Shortcuts.hint(ui.ctx(), "All shortcuts"),
                                )
                                .small()
                                .kind(theme::Kind::Ghost),
                            )
                            .clicked()
                        {
                            self.layout.show_shortcuts = true;
                        }
                        if ui
                            .add(
                                theme::Button::new(format!(
                                    "Next tip ({}/{})",
                                    self.layout.tip_index % TIPS.len() + 1,
                                    TIPS.len()
                                ))
                                .small()
                                .kind(theme::Kind::Ghost),
                            )
                            .clicked()
                        {
                            self.layout.tip_index = (self.layout.tip_index + 1) % TIPS.len();
                        }
                    });
                });
            });
        ui.add_space(4.0);
    }
}

/// First-run tips, shown one at a time above the editors.
pub(crate) const TIPS: &[(&str, Option<CommandId>)] = &[
    (
        "Double-click an empty lane to add a MIDI clip, or drop audio files onto a track.",
        None,
    ),
    (
        "Press {} to play or stop. Shift+drag on either ruler draws a loop.",
        Some(CommandId::Play),
    ),
    (
        "Double-click a clip's name strip, or press {}, to rename it.",
        Some(CommandId::Rename),
    ),
    (
        "Alt-click S to solo just one track. Alt-click M unmutes everything.",
        None,
    ),
    (
        "Right-click a track for color, duplicate, and move. Drag a header to reorder.",
        None,
    ),
    (
        "Type into any value: 8 ms, 2.5 kHz, -6 dB, or L30 all work.",
        None,
    ),
    (
        "Turn on Computer Keys to play notes with A W S E D… and use the octave controls to change range.",
        None,
    ),
    (
        "Click the position readout to switch between bars and minutes:seconds.",
        None,
    ),
    (
        "Press {} to search every command by name.",
        Some(CommandId::FindCommand),
    ),
];
