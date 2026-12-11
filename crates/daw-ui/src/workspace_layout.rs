//! Workspace layout presets (F2–F5, Feature 5): one-key arrangements of
//! inspector / sample browser / keyboard visibility, bottom tab, and
//! arrangement height.

use eframe::egui;

use crate::{BottomTab, DawApp, EditorFocus, theme};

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
            Self::Arrange => "Arrange",
            Self::Edit => "Edit",
            Self::Mix => "Mix",
            Self::Focus => "Focus",
        }
    }

    #[must_use]
    pub(crate) const fn shortcut(self) -> &'static str {
        match self {
            Self::Arrange => "F2",
            Self::Edit => "F3",
            Self::Mix => "F4",
            Self::Focus => "F5",
        }
    }
}

impl DawApp {
    pub(crate) fn current_workspace_preset(&self) -> WorkspacePreset {
        if !self.show_synth_panel
            && !self.samples.open
            && self.bottom_tab == BottomTab::PianoRoll
            && self.arrange_height.is_none()
        {
            return WorkspacePreset::Focus;
        }
        match self.bottom_tab {
            BottomTab::Mixer => WorkspacePreset::Mix,
            BottomTab::PianoRoll if !self.show_synth_panel => WorkspacePreset::Edit,
            _ => WorkspacePreset::Arrange,
        }
    }

    pub(crate) fn apply_workspace_preset(
        &mut self,
        preset: WorkspacePreset,
        content_height: f32,
        ui_time: f64,
    ) {
        let usable = (content_height - 120.0).max(320.0);
        match preset {
            WorkspacePreset::Arrange => {
                self.show_synth_panel = true;
                self.bottom_tab = BottomTab::PianoRoll;
                self.arrange_height = Some((usable * 0.62).max(220.0));
                self.editor_focus = EditorFocus::Timeline;
            }
            WorkspacePreset::Edit => {
                self.show_synth_panel = false;
                self.bottom_tab = BottomTab::PianoRoll;
                self.arrange_height = Some((usable * 0.28).max(150.0));
                self.editor_focus = EditorFocus::PianoRoll;
            }
            WorkspacePreset::Mix => {
                self.show_synth_panel = false;
                self.bottom_tab = BottomTab::Mixer;
                self.arrange_height = Some((usable * 0.22).max(140.0));
                self.editor_focus = EditorFocus::Mixer;
            }
            WorkspacePreset::Focus => {
                self.show_synth_panel = false;
                self.set_sample_browser_open(false);
                self.show_keyboard_panel = false;
                self.bottom_tab = BottomTab::PianoRoll;
                self.arrange_height = None;
            }
        }
        self.save_settings();
        self.set_status(
            format!("Workspace: {} ({})", preset.label(), preset.shortcut()),
            false,
            ui_time,
        );
    }

    pub(crate) fn handle_workspace_hotkeys(
        &mut self,
        ctx: &egui::Context,
        content_height: f32,
        ui_time: f64,
    ) {
        if !crate::editor_shortcuts_allowed(ctx)
            || ctx.text_edit_focused()
            || self.files.blocks_editor_keys()
            || self.show_audio_settings
            || self.audio_to_midi.open
        {
            return;
        }
        // F2 is the timeline's rename key while the Timeline owns shortcuts;
        // workspace Arrange takes it only when focus is elsewhere.
        let timeline_focused = self.editor_focus == EditorFocus::Timeline;
        let chosen = ctx.input_mut(|i| {
            if !timeline_focused && i.consume_key(egui::Modifiers::NONE, egui::Key::F2) {
                Some(WorkspacePreset::Arrange)
            } else if i.consume_key(egui::Modifiers::NONE, egui::Key::F3) {
                Some(WorkspacePreset::Edit)
            } else if i.consume_key(egui::Modifiers::NONE, egui::Key::F4) {
                Some(WorkspacePreset::Mix)
            } else if i.consume_key(egui::Modifiers::NONE, egui::Key::F5) {
                Some(WorkspacePreset::Focus)
            } else {
                None
            }
        });
        if let Some(preset) = chosen {
            self.apply_workspace_preset(preset, content_height, ui_time);
        }
    }

    pub(crate) fn draw_workspace_switcher(
        &mut self,
        ui: &mut egui::Ui,
        content_height: f32,
        ui_time: f64,
    ) {
        let mut active = self.current_workspace_preset();
        let before = active;
        let options = WorkspacePreset::ALL.map(|preset| (preset, preset.label()));
        let tips = [
            "Arrange view (F2): Inspector + large Timeline",
            "Edit view (F3): Tall Piano Roll / Audio Editor",
            "Mix view (F4): Full-height Mixer",
            "Focus view (F5): Hide sidebars for distraction-free writing",
        ];
        if theme::segmented_with_tips(
            ui,
            "workspace_preset_switcher",
            &mut active,
            &options,
            &tips,
            theme::Size::Small,
        ) && active != before
        {
            self.apply_workspace_preset(active, content_height, ui_time);
        }
    }
}
