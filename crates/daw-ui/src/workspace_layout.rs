//! Workspace layout presets (F2–F5, Feature 5): one-key arrangements of
//! inspector / sample browser / keyboard visibility, bottom tab, and
//! arrangement height.

use eframe::egui;

use crate::{BottomTab, CommandId, DawApp, EditorFocus, theme};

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
    pub(crate) fn current_workspace_preset(&self) -> WorkspacePreset {
        if !self.layout.show_synth_panel
            && !self.samples.open
            && self.bottom_tab == BottomTab::PianoRoll
            && self.layout.arrange_height.is_none()
        {
            return WorkspacePreset::Focus;
        }
        match self.bottom_tab {
            BottomTab::Mixer => WorkspacePreset::Mix,
            BottomTab::PianoRoll if !self.layout.show_synth_panel => WorkspacePreset::Edit,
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
        self.set_status(format!("Workspace: {}", preset.label()), false, ui_time);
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
        // F2 is the timeline's rename key while the Timeline owns shortcuts;
        // workspace Arrange takes it only when focus is elsewhere.
        let timeline_focused = self.focus.editor == EditorFocus::Timeline;
        let map = crate::shortcuts::Keymap::get(ctx);
        let shared = map.keys(CommandId::Rename) == map.keys(CommandId::WorkspaceArrange);
        WorkspacePreset::ALL.into_iter().find(|&preset| {
            !(shared && timeline_focused && preset == WorkspacePreset::Arrange)
                && preset.command().consume(ctx)
        })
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
        let tips = WorkspacePreset::ALL.map(|preset| {
            let description = match preset {
                WorkspacePreset::Arrange => "Inspector + large Timeline",
                WorkspacePreset::Edit => "Tall Piano Roll / Audio Editor",
                WorkspacePreset::Mix => "Full-height Mixer",
                WorkspacePreset::Focus => "Hide sidebars for distraction-free writing",
            };
            format!(
                "{} · {description}",
                preset
                    .command()
                    .hint(ui.ctx(), &format!("{} view", preset.label()))
            )
        });
        let tips = tips.each_ref().map(String::as_str);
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
