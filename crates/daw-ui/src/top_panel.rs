use super::*;
use CommandId as Id;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Workspace {
    Arrange,
    Patterns,
    Mix,
    Perform,
}

impl DawApp {
    /// The workspace on screen.
    fn workspace(&self) -> Workspace {
        if self.bottom_tab == BottomTab::Mixer {
            Workspace::Mix
        } else if self.desk.open {
            Workspace::Patterns
        } else if self.performing() {
            Workspace::Perform
        } else {
            Workspace::Arrange
        }
    }

    fn switch_workspace(&mut self, workspace: Workspace) {
        if self.bottom_tab != BottomTab::Mixer {
            self.last_pane_tab = self.bottom_tab;
        }
        if workspace != Workspace::Perform {
            self.timeline.cue_panel_open = false;
            if self.leave_perform() && workspace == Workspace::Arrange {
                return;
            }
        }
        if workspace == Workspace::Mix {
            self.bottom_tab = BottomTab::Mixer;
            self.focus.editor = EditorFocus::Mixer;
            return;
        }
        if workspace == Workspace::Patterns {
            self.set_desk_open(true);
            if !self.on_desk_board() {
                self.desk_show_board(self.desk.board.unwrap_or(crate::pattern_desk::Board::Rack));
            }
            return;
        }
        self.set_desk_open(false);
        if workspace == Workspace::Perform {
            self.enter_perform();
        } else {
            self.reveal_timeline();
            self.restore_arrange_panes();
        }
    }

    fn command_item(&mut self, ui: &mut egui::Ui, id: Id, time: f64) {
        let ctx = ui.ctx().clone();
        let button = id.button(&ctx);
        if ui
            .add_enabled(self.command_enabled(id, &ctx), button)
            .clicked()
        {
            self.run_command(id, &ctx, time);
            if !matches!(id, Id::ZoomIn | Id::ZoomOut | Id::ActualSize) {
                ui.close();
            }
        }
    }

    fn command_toggle(&mut self, ui: &mut egui::Ui, id: Id, mut checked: bool, time: f64) {
        if ui
            .add_enabled(
                self.command_enabled(id, ui.ctx()),
                crate::theme::Check::new(
                    &mut checked,
                    (
                        id.menu_label(),
                        egui::Atom::grow(),
                        egui::RichText::new(id.shortcut(ui.ctx())).weak(),
                    ),
                ),
            )
            .changed()
        {
            self.run_command(id, ui.ctx(), time);
        }
    }

    pub(super) fn draw_top_panel(
        &mut self,
        ui: &mut egui::Ui,
        ui_time: f64,
        compact: bool,
        total_display_bars: u32,
        edits: &mut FrameEdits,
    ) {
        let ctx = ui.ctx().clone();
        egui::Panel::top("transport_panel")
            .frame(
                egui::Frame::side_top_panel(ui.style())
                    .inner_margin(egui::Margin {
                        left: 12,
                        right: 12,
                        top: 6,
                        bottom: 4,
                    }),
            )
            .show(ui, |ui| {
                egui::MenuBar::new().ui(ui, |ui| {
                    // Keep recovery and navigation on screen even at 200% zoom.
                    // Collapse the *menus*, not the view switch or audio status.
                    let width = ui.max_rect().width();
                    let quick_learn = width >= 560.0;
                    let mut menus = |ui: &mut egui::Ui| {
                    ui.menu_button("File", |ui| {
                        ui.set_min_width(220.0);
                        self.command_item(ui, Id::NewProject, ui_time);
                        self.command_item(ui, Id::OpenProject, ui_time);
                        let recent = ui.add_enabled_ui(!self.doc.recent.is_empty(), |ui| {
                            ui.menu_button("Open Recent", |ui| self.recent_projects_menu(ui))
                                .inner
                                .flatten()
                        });
                        match recent.inner {
                            Some(RecentChoice::Open(path)) => {
                                ui.close();
                                self.request_project_action(ProjectAction::Open(path), ui_time);
                                self.edits.rebase_frame(&self.project);
                            }
                            Some(RecentChoice::Clear) => {
                                ui.close();
                                self.run_command(Id::ClearRecent, &ctx, ui_time);
                            }
                            None => {}
                        }
                        self.command_item(ui, Id::StartScreen, ui_time);
                        self.command_item(ui, Id::OpenDemo, ui_time);
                        ui.separator();
                        for id in [Id::Save, Id::SaveAs, Id::CollectMedia] {
                            self.command_item(ui, id, ui_time);
                        }
                        ui.separator();
                        for id in [
                            Id::ImportMidi,
                            Id::ImportAudio,
                            #[cfg(feature = "youtube")]
                            Id::ImportYouTube,
                            Id::AudioToMidi,
                            Id::ExportMidi,
                            Id::ExportAudio,
                            Id::ExportStems,
                        ] {
                            self.command_item(ui, id, ui_time);
                        }
                        ui.separator();
                        self.command_item(ui, Id::MissingMedia, ui_time);
                        self.command_item(ui, Id::AudioSettings, ui_time);
                        ui.separator();
                        self.command_item(ui, Id::Quit, ui_time);
                    });
                    ui.menu_button("Edit", |ui| {
                        ui.set_min_width(220.0);
                        for id in [Id::Undo, Id::Redo] {
                            self.command_item(ui, id, ui_time);
                        }
                        let history_jump = ui
                            .menu_button("History", |ui| self.history_menu(ui))
                            .inner
                            .flatten();
                        if let Some(steps) = history_jump {
                            ui.close();
                            self.jump_history(steps, ui_time);
                            self.edits.rebase_frame(&self.project);
                        }
                        ui.separator();
                        // These act on whichever editor has focus, like their keys.
                        for id in [Id::Cut, Id::Copy, Id::Paste, Id::Duplicate, Id::Delete, Id::SelectAll] {
                            self.command_item(ui, id, ui_time);
                        }
                        ui.separator();
                        for id in [
                            Id::DuplicateLinked,
                            Id::LinkClips,
                            Id::MakeIndependent,
                        ] {
                            self.command_item(ui, id, ui_time);
                        }
                        ui.separator();
                        for id in [Id::Split, Id::Join, Id::Rename] {
                            self.command_item(ui, id, ui_time);
                        }
                        ui.separator();
                        self.command_item(ui, Id::FindCommand, ui_time);
                    });
                    ui.menu_button("View", |ui| {
                        ui.set_min_width(240.0);
                        let ctx = ui.ctx().clone();
                        if ui.button("Song Lab · Prototype").clicked() {
                            self.lab.open = true;
                            ui.close();
                        }
                        // The four workspaces, in the header's order.
                        let current = self.workspace();
                        for (workspace, id, label) in [
                            (Workspace::Arrange, Some(Id::Arrangement), ""),
                            (Workspace::Patterns, None, "Patterns"),
                            (Workspace::Mix, Some(Id::Mixer), ""),
                            (Workspace::Perform, None, "Perform"),
                        ] {
                            let button = id.map_or_else(|| egui::Button::new(label), |id| id.button(&ctx));
                            let enabled = match id {
                                Some(id) => self.command_enabled(id, &ctx),
                                // Perform fills a wide window; smaller ones open
                                // the Cue Desk from the Sections lane instead.
                                None => workspace != Workspace::Perform || self.layout.wide_nav,
                            };
                            if ui
                                .add_enabled(enabled, button.selected(current == workspace))
                                .on_disabled_hover_text("Widen the window to use Perform. Cue in the Sections lane works at any size.")
                                .clicked()
                            {
                                match id {
                                    Some(id) => self.run_command(id, &ctx, ui_time),
                                    None => self.switch_workspace(workspace),
                                }
                                ui.close();
                            }
                        }
                        ui.separator();
                        // Panels to show or hide.
                        let inspector_open = *self.inspector_open_mut(compact);
                        self.command_toggle(ui, Id::Inspector, inspector_open, ui_time);
                        self.command_toggle(ui, Id::SampleBrowser, self.samples.open, ui_time);
                        self.command_toggle(ui, Id::KeyboardPanel, self.layout.show_keyboard_panel, ui_time);
                        self.command_toggle(ui, Id::DevicesUnderEditor, self.layout.devices_under, ui_time);
                        self.command_toggle(ui, Id::Overview, self.transport.show_overview, ui_time);
                        ui.menu_button("Co-Producer", |ui| {
                            ui.set_min_width(200.0);
                            if ui.selectable_label(self.coproducer.visible(), "Co-Producer panel").clicked() {
                                self.coproducer.toggle_panel();
                                ui.close();
                            }
                            for (arrange, label) in [(false, "Clip ideas"), (true, "Arrangement ideas")] {
                                let active = self.coproducer.ideas_open && self.coproducer.arrangement_open == arrange;
                                if ui.selectable_label(active, label).clicked() {
                                    self.coproducer.ideas_open = !active;
                                    self.coproducer.arrangement_open = arrange;
                                    if !active {
                                        self.coproducer.panel_open = false;
                                    }
                                    ui.close();
                                }
                            }
                        });
                        ui.separator();
                        self.folders_menu(ui);
                        ui.menu_button("Layouts", |ui| {
                            ui.set_min_width(200.0);
                            for id in [Id::WorkspaceArrange, Id::WorkspaceEdit, Id::WorkspaceMix, Id::WorkspaceFocus] {
                                self.command_item(ui, id, ui_time);
                            }
                            ui.separator();
                            ui.label(theme::micro_heading("Saved layouts"));
                            self.saved_layouts_menu(ui);
                        });
                        ui.separator();
                        // How everything looks.
                        self.command_item(ui, Id::Appearance, ui_time);
                        let zoom = ctx.zoom_factor();
                        ui.menu_button(format!("Interface Size: {:.0}%", zoom * 100.0), |ui| {
                            ui.set_min_width(200.0);
                            for id in [Id::ZoomIn, Id::ZoomOut, Id::ActualSize] {
                                self.command_item(ui, id, ui_time);
                            }
                        });
                        self.command_toggle(ui, Id::ClockTime, self.transport.show_clock, ui_time);
                        self.command_toggle(ui, Id::ReduceMotion, self.layout.reduce_motion, ui_time);
                        self.command_toggle(ui, Id::Tips, !self.layout.tips_dismissed, ui_time);
                        let full = crate::commands::is_full_screen(&ctx);
                        self.command_toggle(ui, Id::FullScreen, full, ui_time);
                    });
                    ui.menu_button("Track", |ui| {
                        ui.set_min_width(220.0);
                        for id in [Id::AddTrack, Id::AddAudioTrack, Id::DrumTrack] {
                            self.command_item(ui, id, ui_time);
                        }
                        ui.separator();
                        for id in [Id::MuteTrack, Id::SoloTrack, Id::ArmTrack] {
                            self.command_item(ui, id, ui_time);
                        }
                        let follows = self.recording.arm_follows;
                        self.command_toggle(ui, Id::ArmFollows, follows, ui_time);
                        ui.separator();
                        for id in [Id::DuplicateTrack, Id::RenameTrack, Id::DeleteTrack] {
                            self.command_item(ui, id, ui_time);
                        }
                        ui.separator();
                        for id in [Id::MoveTrackUp, Id::MoveTrackDown] {
                            self.command_item(ui, id, ui_time);
                        }
                        ui.separator();
                        for id in [Id::ReverbReturn, Id::DelayReturn, Id::GroupBus, Id::AddVca] {
                            self.command_item(ui, id, ui_time);
                        }
                        ui.separator();
                        for id in [Id::Freeze, Id::Bounce, Id::BounceInPlace, Id::SaveTrackTemplate] {
                            self.command_item(ui, id, ui_time);
                        }
                    });
                    ui.menu_button("Clip", |ui| {
                        ui.set_min_width(220.0);
                        for id in [Id::CreateClip, Id::NewPattern, Id::ConvertPattern] {
                            self.command_item(ui, id, ui_time);
                        }
                        ui.separator();
                        for id in [Id::EditClip, Id::LoopClip, Id::RepeatToLoopEnd, Id::MuteClip, Id::Quantize] {
                            self.command_item(ui, id, ui_time);
                        }
                        ui.separator();
                        for id in [
                            Id::ReverseAudio,
                            Id::NormalizeAudio,
                            Id::StripSilence,
                            Id::ConsolidateClip,
                            Id::RecordingTempo,
                        ] {
                            self.command_item(ui, id, ui_time);
                        }
                        ui.separator();
                        for id in [Id::TranscribeClip, Id::TranscribeDrums, Id::SplitIntoStems] {
                            self.command_item(ui, id, ui_time);
                        }
                    });
                    ui.menu_button("Transport", |ui| {
                        ui.set_min_width(220.0);
                        for id in [
                            Id::Play,
                            Id::Stop,
                            Id::Record,
                            Id::Capture,
                            Id::IdeaHistory,
                        ] {
                            self.command_item(ui, id, ui_time);
                        }
                        ui.separator();
                        self.command_toggle(ui, Id::Metronome, self.metronome.enabled, ui_time);
                        self.command_toggle(
                            ui,
                            Id::ToggleLoop,
                            self.project.transport.loop_region.enabled,
                            ui_time,
                        );
                        self.command_item(ui, Id::LoopSelection, ui_time);
                        self.command_item(ui, Id::LoopPattern, ui_time);
                        self.command_item(ui, Id::MakeVariation, ui_time);
                        ui.menu_button("Auto Punch", |ui| {
                            self.command_toggle(
                                ui,
                                Id::TogglePunch,
                                crate::punch::active(self.project.transport.punch_region),
                                ui_time,
                            );
                            for id in [Id::PunchSelection, Id::PunchInPlayhead, Id::PunchOutPlayhead] {
                                self.command_item(ui, id, ui_time);
                            }
                            if self.recording.timing_locked() {
                                ui.weak(crate::punch::LOCKED);
                            }
                        });
                        ui.menu_button("Automation", |ui| {
                            transport::automation_settings(
                                ui,
                                &mut self.timeline.auto_write_mode,
                                &mut self.timeline.touch_return_ms,
                                &mut self.timeline.auto_follow,
                            );
                        });
                        self.command_toggle(ui, Id::MidiLearn, self.midi_learn.mode, ui_time);
                        ui.separator();
                        for id in [Id::GoToBar, Id::AddMarker, Id::PreviousMarker, Id::NextMarker] {
                            self.command_item(ui, id, ui_time);
                        }
                        ui.separator();
                        // A/B reference monitoring is a playback setting, so it
                        // lives here rather than as its own top-level menu.
                        self.reference_controls(ui);
                        self.command_item(ui, Id::ReleaseNotes, ui_time);
                    });
                    ui.menu_button("Help", |ui| {
                        ui.set_min_width(220.0);
                        self.command_item(ui, Id::Guide, ui_time);
                        self.command_item(ui, Id::FindCommand, ui_time);
                        self.command_item(ui, Id::Shortcuts, ui_time);
                        self.command_item(ui, Id::Reliability, ui_time);
                        if self.layout.tips_dismissed {
                            self.command_item(ui, Id::Tips, ui_time);
                        }
                    });
                    };
                    if width < 890.0 {
                        ui.menu_button("Menu", menus);
                    } else {
                        menus(ui);
                    }
                    let micro = width < 456.;
                    if micro {
                        ui.spacing_mut().item_spacing.x = 3.;
                    } else {
                        ui.add_space(8.0);
                        theme::divider_v(ui, 16.0);
                        ui.add_space(4.0);
                    }

                    let tiny = width < 1000.;
                    if !tiny {
                    // Quick undo/redo with live step names, matching the editor shortcuts.
                    let undo_tip = self
                        .edits
                        .undo_labels(&self.project)
                        .last()
                        .map(|label| Id::Undo.hint(&ctx,&format!("Undo: {label}")))
                        .unwrap_or_else(|| {
                            Id::Undo.hint(&ctx,"Nothing to undo")
                        });
                    if ui
                        .add_enabled(
                            self.command_enabled(Id::Undo, &ctx),
                            theme::Button::icon(theme::Icon::Undo)
                                .kind(theme::Kind::Ghost)
                                .tooltip(undo_tip),
                        )
                        .clicked()
                    {
                        self.run_command(Id::Undo, &ctx, ui_time);
                    }
                    let redo_tip = self
                        .edits
                        .redo_labels(&self.project)
                        .first()
                        .map(|label| {
                            Id::Redo.hint(&ctx,&format!("Redo: {label}"))
                        })
                        .unwrap_or_else(|| {
                            Id::Redo.hint(&ctx,"Nothing to redo")
                        });
                    if ui
                        .add_enabled(
                            self.command_enabled(Id::Redo, &ctx),
                            theme::Button::icon(theme::Icon::Redo)
                                .kind(theme::Kind::Ghost)
                                .tooltip(redo_tip),
                        )
                        .clicked()
                    {
                        self.run_command(Id::Redo, &ctx, ui_time);
                    }

                    ui.add_space(6.0);
                    }

                    if let Some(draft) = &mut self.doc.title_draft {
                        let edit = ui.add(
                            egui::TextEdit::singleline(draft)
                                .desired_width(if micro { 42.0 } else if !quick_learn { 60.0 } else if tiny { 78.0 } else { 140.0 })
                                .font(theme::typography::body_medium()),
                        );
                        if !edit.has_focus() && !edit.lost_focus() {
                            edit.request_focus();
                        }
                        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            self.doc.title_draft = None;
                        } else if edit.lost_focus() || ui.input(|i| i.key_pressed(egui::Key::Enter))
                        {
                            let name = draft.trim();
                            if !name.is_empty() && self.project.name != name {
                                self.project.name = name.to_owned();
                                edits.discrete = true;
                            }
                            self.doc.title_draft = None;
                        }
                    } else {
                        // 1280 px (a common laptop width) has room for a 15-character name such
                        // as "OverDAW Starter" before the centered view switch.
                        let max_chars = if micro { 4 } else if !quick_learn { 5 } else if tiny { 8 } else if compact || width < 1240.0 { 12 } else if width < 1300.0 { 15 } else { 22 };
                        let title: String = if self.project.name.chars().count() > max_chars {
                            let short: String =
                                self.project.name.chars().take(max_chars - 2).collect();
                            format!("{short}…")
                        } else {
                            self.project.name.clone()
                        };
                        let save_state = if self.edits.is_dirty() {
                            "Unsaved changes"
                        } else if self.doc.path.is_some() {
                            "All changes saved"
                        } else {
                            "Not saved yet"
                        };
                        if ui
                            .add(
                                theme::Button::new(title)
                                    .kind(theme::Kind::Ghost)
                                    .tooltip(format!(
                                        "{} · {save_state} · click to rename",
                                        self.project.name
                                    )),
                            )
                            .clicked()
                        {
                            self.doc.title_draft = Some(self.project.name.clone());
                        }
                    }
                    // The dot keeps its room when the song is saved, so the first
                    // edit does not push the view switch aside.
                    let dot_size = egui::vec2(10.0, 20.0);
                    if !self.edits.is_dirty() {
                        ui.allocate_space(dot_size);
                    } else {
                        let save_tip = Id::Save.hint(&ctx, "Unsaved changes — click to save");
                        let (dot_rect, dot) =
                            ui.allocate_exact_size(dot_size, egui::Sense::click());
                        dot.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, "Unsaved changes")
                        });
                        let radius = if dot.hovered() { 4.0 } else { 3.0 };
                        ui.painter()
                            .circle_filled(dot_rect.center(), radius, theme::role::SOLO);
                        if dot
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(save_tip)
                            .clicked()
                        {
                            self.run_command(Id::Save, &ctx, ui_time);
                        }
                    }

                    // The one primary navigation control: which view fills the main
                    // area. Centered on the window when it fits between the left and
                    // right groups, else midway between them.
                    let narrow = ui.max_rect().width() < 1180.0;
                    let row = ui.max_rect();
                    let left_end = ui.cursor().left();
                    // Keep the four workspaces at 1080p / 150% zoom. Search
                    // yields its label first, then the panel icons give way.
                    let wide_nav = width >= 1152.;
                    self.layout.wide_nav = wide_nav;
                    // MIDI Learn needs room the row has to spare only in a wide window.
                    // Elsewhere the panel icons and search step aside while it is on.
                    let learning = quick_learn && self.midi_learn.mode;
                    let tight_learn = learning && row.width() < 1400.;
                    let learn_label = if tight_learn { "Learn" } else { "MIDI Learn" };
                    let view_labels: &[&str] = if wide_nav {
                        &["Arrange", "Patterns", "Mixer", "Perform"]
                    } else {
                        &["Arrange", "Mixer"]
                    };
                    let view_size = if micro { theme::Size::Small } else { theme::Size::Medium };
                    let view_w = theme::segmented_width(ui, view_labels, view_size);
                    let show_panel_icons = row.width() > 1180. && !tight_learn;
                    // Right group: status/actions, panel toggles, then search. Widths
                    // follow the window only, so the view switch never shifts when the
                    // project name changes length.
                    let quick_export = width >= 620.0;
                    let quick_ai = width >= 1080.0;
                    let full_ai = width >= 1760.0;
                    let actions_w = if !quick_learn { 116. } else if !quick_export { 182. } else if narrow { 255. } else { 300. };
                    // The sample browser is the main way to bring sounds in, so it
                    // carries a word, not just an icon, whenever the row has room.
                    let label_browser = row.width() >= 1400.0;
                    let actions_w = actions_w + if full_ai { 120. } else if quick_ai { 54. } else { 0. };
                    let actions_w = actions_w + if learning {
                        theme::Button::new(learn_label).width(ui) + ui.spacing().item_spacing.x
                    } else {
                        0.
                    };
                    let icons_w = match (show_panel_icons, label_browser) {
                        (false, _) => 0.,
                        (true, false) => 116.,
                        (true, true) => 176.,
                    };
                    // Expand search only when both sides still leave the view switch centered.
                    let search_room = (row.width() - view_w) * 0.5 - actions_w - icons_w - 24.;
                    let search_w = if search_room >= 220.0 {
                        220.0
                    } else if search_room >= 150.0 {
                        search_room.floor()
                    } else if row.width() >= 1120.0 && !tight_learn {
                        24.0
                    } else {
                        0.0
                    };
                    let right_start = row.right() - actions_w - icons_w - search_w - 12.0;
                    let ideal = row.center().x - view_w / 2.0;
                    let view_left = if ideal >= left_end + 12.0 && ideal + view_w <= right_start - 12.0 {
                        ideal
                    } else {
                        ((left_end + right_start - view_w) / 2.0).max(left_end + 8.0)
                    };
                    ui.add_space((view_left - left_end).max(8.0));
                    use Workspace::*;
                    let mut view = match self.workspace() {
                        // The two-way switch shows Patterns as part of Arrange.
                        Patterns if !wide_nav => Arrange,
                        view => view,
                    };
                    let arrange_tip = Id::Arrangement.hint(&ctx, "Arrangement and clip editor");
                    let mix_tip = Id::Mixer.hint(&ctx, "Mixing console");
                    let options: &[(Workspace, &str)] = if wide_nav {
                        &[
                            (Arrange, "Arrange"),
                            (Patterns, "Patterns"),
                            (Mix, "Mixer"),
                            (Perform, "Perform"),
                        ]
                    } else {
                        &[(Arrange, "Arrange"), (Mix, "Mixer")]
                    };
                    let tips: &[&str] = if wide_nav {
                        &[
                            &arrange_tip,
                            "Build beats in the Rack and lay them out in the Playlist",
                            &mix_tip,
                            "Cue Desk · Launch and hold sections",
                        ]
                    } else {
                        &[&arrange_tip, &mix_tip]
                    };
                    if theme::segmented_with_tips(
                        ui,
                        "workspace_view",
                        &mut view,
                        options,
                        tips,
                        view_size,
                    ) {
                        if !wide_nav && view == Arrange && self.desk.open {
                            self.run_command(Id::Arrangement, &ctx, ui_time);
                        } else {
                            self.switch_workspace(view);
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        use theme::{Button, Icon, Kind, OnStyle, role};
                        let online = self.audio.host.is_some();
                        let audio_label = match (online, narrow) {
                            (true, _) if self.audio.requested_output.safe_mode => "Safe mode",
                            (true, false) => "Audio & MIDI",
                            (true, true) => "Audio",
                            (false, false) => "Audio Offline",
                            (false, true) => "Set up audio",
                        };
                        if ui
                            .add(
                                Button::new(audio_label)
                                    .leading_dot(if online { role::ONLINE } else { role::DANGER })
                                    .toggled(self.layout.show_audio_settings, role::accent(), OnStyle::Tint)
                                    .tooltip("Audio output and MIDI input settings"),
                            )
                            .clicked()
                        {
                            self.layout.show_audio_settings = !self.layout.show_audio_settings;
                        }
                        // Only while it is on: it takes over every click, so the way
                        // out has to be in sight. Transport > MIDI Learn starts it.
                        if learning && ui
                            .add(
                                Button::new(learn_label)
                                    .toggled(self.midi_learn.mode, role::AUTO_PARAM, OnStyle::Tint)
                                    .tooltip(Id::MidiLearn.hint(&ctx, "MIDI Learn: click a highlighted control, then move a hardware knob or key")),
                            )
                            .clicked()
                        {
                            self.run_command(Id::MidiLearn, &ctx, ui_time);
                        }
                        if quick_ai && ui
                            .add(
                                Button::new(if full_ai { "Co-Producer" } else { "AI" })
                                    .leading_dot(self.coproducer.activity_color(ui_time, self.doc.generation))
                                    .toggled(self.coproducer.visible(), role::accent(), OnStyle::Tint)
                                    .tooltip("Co-Producer · Try local ideas, review edits or connect an AI client"),
                            )
                            .clicked()
                        {
                            self.coproducer.toggle_panel();
                        }
                        if quick_export && ui
                            .add(
                                Button::new("Export")
                                    .toggled(self.files.export.open, role::accent(), OnStyle::Tint)
                                    .acts()
                                    .tooltip("Render the song to an audio file"),
                            )
                            .clicked()
                        {
                            self.files.export.open = !self.files.export.open;
                        }
                        if show_panel_icons {
                            ui.add_space(4.0);
                            theme::divider_v(ui, 16.0);
                            ui.add_space(4.0);
                            if ui
                                .add(
                                    Button::icon(Icon::Piano)
                                        .kind(Kind::Ghost)
                                        .toggled(self.layout.show_keyboard_panel, role::accent(), OnStyle::Tint)
                                        .accessible_label("Keyboard Panel")
                                        .tooltip(Id::KeyboardPanel.hint(&ctx, "Show or hide the on-screen keyboard")),
                                )
                                .clicked()
                            {
                                self.run_command(Id::KeyboardPanel, &ctx, ui_time);
                            }
                            if ui
                                .add(
                                    if label_browser {
                                        Button::new("Browser").with_icon(Icon::Music)
                                    } else {
                                        Button::icon(Icon::Music)
                                    }
                                        .kind(Kind::Ghost)
                                        .toggled(self.samples.open, role::accent(), OnStyle::Tint)
                                        .accessible_label("Browser")
                                        .tooltip(Id::SampleBrowser.hint(&ctx, "Show or hide the Browser: samples, instruments, effects and templates")),
                                )
                                .clicked()
                            {
                                self.run_command(Id::SampleBrowser, &ctx, ui_time);
                            }
                            let inspector = *self.inspector_open_mut(compact);
                            if ui
                                .add(
                                    Button::icon(Icon::Sliders)
                                        .kind(Kind::Ghost)
                                        .toggled(inspector, role::accent(), OnStyle::Tint)
                                        .accessible_label("Track Inspector")
                                        .tooltip(Id::Inspector.hint(&ctx, "Show or hide the Track Inspector")),
                                )
                                .clicked()
                            {
                                self.run_command(Id::Inspector, &ctx, ui_time);
                            }
                        }
                        if search_w > 0.0 {
                            ui.add_space(4.0);
                            if theme::search_trigger(
                                ui,
                                "Search commands…",
                                &Id::FindCommand.shortcut(&ctx),
                                search_w,
                            )
                            .on_hover_text(Id::FindCommand.hint(&ctx, "Search commands, tracks, and plug-ins"))
                            .clicked()
                            {
                                self.run_command(Id::FindCommand, &ctx, ui_time);
                            }
                        }
                    });
                });

                ui.add_space(5.0);
                let recording = self.is_recording();
                let capture_ready = self.command_enabled(Id::Capture, &ctx);
                let count_in_beats_left = self.count_in_beats_left(ui_time);
                let count_in_before = self.recording.count_in_bars;
                let pre_roll_before = self.recording.pre_roll_bars;
                let punch_locked = self.recording.timing_locked();
                let count_in_flash = self.count_in_flash(ui_time);
                let active_track = self.active_track_id();
                // The Mixer gives its height to the faders: no separate overview row.
                let in_mixer = self.bottom_tab == BottomTab::Mixer;
                self.transport.suppress_overview = in_mixer;
                self.transport.master_strip_shown = in_mixer && self.mixer.master_strip_shown();
                self.transport.sections = self.project.sections();
                let previous_tempo = self.project.tempo_map();
                let mut punch_region = self.project.transport.punch_region;
                let loop_region = self.project.transport.loop_region;
                let playhead_tick = self.transport.playhead_tick;
                let auto_write_writing = self.auto_write.writing();
                let learn_badges = [
                    daw_core::MidiLearnTarget::TransportPlay,
                    daw_core::MidiLearnTarget::TransportStop,
                    daw_core::MidiLearnTarget::TransportRecord,
                ]
                .map(|t| crate::midi_learn::mapping_badge_for(&self.project, &t));
                // The shortcut edits the same source shown in the inspector.
                // The armed set or selection may change while recording. Once
                // capture starts, show the actual recipients of this take.
                let session = self.recording.session.as_ref();
                let target_id = if let Some(session) = session {
                    Some(session.track_id)
                } else {
                    crate::recording::recording_target(&self.project, active_track).ok()
                };
                let target = target_id.and_then(|id| self.project.track(id));
                let target_map = target.and_then(|t| crate::recording::audio_map(t.input_source));
                let mut record_audio = target_map.is_some();
                let armed_count = self.project.tracks.iter()
                    .filter(|t| self.take_destination(t))
                    .count();
                let armed_track_name = match armed_count {
                    0 => None,
                    1 => target.map(|t| t.name.clone()),
                    n => Some(format!("{n} tracks")),
                };
                let cmd_tx = self.audio.engine.as_mut().map(|c| &mut c.cmd_tx);
                let transport_out = self.transport.ui(
                    ui,
                    &mut self.project.transport,
                    &previous_tempo,
                    &mut self.project.signature_points,
                    &self.project.tracks,
                    total_display_bars,
                    self.timeline.viewport_ticks,
                    TransportRecordUi {
                        recording,
                        count_in_beats_left,
                        playhead_tick,
                        auto_write_mode: &mut self.timeline.auto_write_mode,
                        auto_follow: &mut self.timeline.auto_follow,
                        touch_return_ms: &mut self.timeline.touch_return_ms,
                        auto_write_writing,
                        count_in_bars: &mut self.recording.count_in_bars,
                        pre_roll_bars: &mut self.recording.pre_roll_bars,
                        punch_region: &mut punch_region,
                        punch_locked,
                        loop_region,
                        record_audio: &mut record_audio,
                        target_id,
                        session,
                        midi_overdub: &mut self.recording.midi_overdub,
                        monitor_audio: &mut self.recording.monitor_audio,
                        metronome_enabled: &mut self.metronome.enabled,
                        metronome_gain: &mut self.metronome.gain,
                        count_in_flash,
                        armed_track_name,
                        audio_input_name: Some(
                            self.recording
                                .live_input
                                .as_ref()
                                .map(|input| input.device_name.clone())
                                .or_else(|| self.recording.input_device.clone())
                                .unwrap_or_else(|| "System default".to_owned()),
                        ),
                        audio_channel_label: Some(target_map.unwrap_or(self.recording.input_channel_map).label()),
                        capture_ready,
                        midi_learn_mode: self.midi_learn.mode,
                        midi_learn_target: self.midi_learn.target.clone(),
                        learn_badges,
                    },
                    transport::TransportMasterUi {
                        volume: &mut self.project.master_volume,
                        peak_left: self.meters.peak_left,
                        peak_right: self.meters.peak_right,
                        hold_left: self.meters.hold_left,
                        hold_right: self.meters.hold_right,
                        clipped: &mut self.meters.master_clipped,
                        loudness_short_term: self.mixer.loudness_short_term(),
                        loudness_integrated: self.mixer.loudness_integrated(),
                    },
                    cmd_tx,
                );
                if record_audio != target_map.is_some()
                    && let Some(id) = target_id
                    && let Some(track) = self.project.track_mut(id)
                {
                    track.input_source = if record_audio {
                        crate::recording::audio_source(self.recording.input_channel_map)
                    } else {
                        daw_core::TrackInputSource::Midi
                    };
                    self.sync_armed_track();
                    edits.discrete = true;
                }
                if transport_out.undo_clicked {
                    self.clear_toast();
                    self.perform_undo(ui_time);
                }
                if !self.recording.timing_locked()
                    && punch_region != self.project.transport.punch_region
                {
                    self.project.transport.punch_region = punch_region;
                    edits.discrete = true;
                }
                if previous_tempo.base_bpm() != self.project.transport.bpm {
                    let requested = std::mem::replace(
                        &mut self.project.transport.bpm,
                        previous_tempo.base_bpm(),
                    );
                    match self.project.set_tempo_map(requested, self.project.tempo_points.clone()) {
                        Ok(true) => self.edits.queue_sync(edit::Sync::TEMPO | edit::Sync::AUDIO),
                        Ok(false) => {}
                        Err(reason) => self.set_status(reason, true, ui_time),
                    }
                }
                if transport_out.open_audio_settings {
                    self.layout.show_audio_settings = true;
                }
                if transport_out.monitor_toggled {
                    // An explicit monitor toggle retries a cached input failure.
                    self.recording.input_failure = None;
                }
                if transport_out.metronome_changed {
                    self.send_metronome_params();
                }
                if transport_out.metronome_changed
                    || count_in_before != self.recording.count_in_bars
                    || pre_roll_before != self.recording.pre_roll_bars
                {
                    self.save_settings();
                }
                if transport_out.capture_clicked {
                    self.capture_retrospective_midi(ui_time);
                }
                if transport_out.play_toggled {
                    self.toggle_play_or_finish_recording(ui_time);
                }
                if transport_out.record_toggled {
                    if self.recording.session.is_some() {
                        self.finish_recording_as_edit(ui_time);
                    } else {
                        self.start_recording(ui_time);
                    }
                }
                if let Some(learn) = transport_out.learn_transport {
                    let target = match learn {
                        transport::TransportLearnTarget::Play => {
                            daw_core::MidiLearnTarget::TransportPlay
                        }
                        transport::TransportLearnTarget::Stop => {
                            daw_core::MidiLearnTarget::TransportStop
                        }
                        transport::TransportLearnTarget::Record => {
                            daw_core::MidiLearnTarget::TransportRecord
                        }
                    };
                    self.arm_midi_learn(target, ui_time);
                }
                if transport_out.stopped {
                    if self.recording.session.is_some() {
                        self.finish_recording_as_edit(ui_time);
                    }
                    self.transport.stop_and_rewind(
                        &mut self.project.transport,
                        self.audio.engine.as_mut().map(|channels| &mut channels.cmd_tx),
                    );
                }
                if let Some(tick) = transport_out.overview_tick {
                    self.timeline.scroll_to(tick);
                }
                if let Some(volume) = transport_out.master_volume_written {
                    self.auto_write.requests.push((
                        daw_core::MASTER_BUS_ID,
                        auto_write::AutoLaneKind::Volume,
                        volume,
                    ));
                }
                edits.gesture |= transport_out.gesture_active;
                edits.discrete |= transport_out.discrete_edited;
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::accesskit::Role;

    /// Runs only the header (menus, view switcher and transport) for a window size.
    struct Header {
        ctx: egui::Context,
        app: DawApp,
        screen: egui::Rect,
        nodes: Vec<(String, Role, egui::Rect)>,
    }

    impl Header {
        fn new(width: f32) -> Self {
            let ctx = egui::Context::default();
            theme::install(&ctx);
            ctx.enable_accesskit();
            let mut header = Self {
                ctx,
                app: DawApp::new(),
                screen: egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 900.0)),
                nodes: Vec::new(),
            };
            // The second pass sees settled sizes.
            header.frame(vec![]);
            header.frame(vec![]);
            header
        }

        fn frame(&mut self, events: Vec<egui::Event>) {
            let app = &mut self.app;
            let mut output = self.ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(self.screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let mut edits = FrameEdits::default();
                    app.draw_top_panel(ui, 0.0, false, 8, &mut edits);
                    app.draw_clip_ideas(ui);
                },
            );
            output.textures_delta.clear();
            self.nodes = output
                .platform_output
                .accesskit_update
                .unwrap()
                .nodes
                .into_iter()
                .filter_map(|(_, node)| {
                    let bounds = node.bounds()?;
                    Some((
                        node.label().or_else(|| node.value())?.to_owned(),
                        node.role(),
                        egui::Rect::from_min_max(
                            egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                            egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                        ),
                    ))
                })
                .collect();
        }

        fn bounds(&self, label: &str) -> egui::Rect {
            self.nodes
                .iter()
                // Menu rows read "Latch Write from the first move…": match the name.
                .find(|(text, ..)| text == label)
                .or_else(|| {
                    self.nodes
                        .iter()
                        .find(|(text, ..)| text.starts_with(&format!("{label} ")))
                })
                .unwrap_or_else(|| panic!("no {label:?} in {:?}", self.labels()))
                .2
        }

        /// Hover, press and release on separate frames, like a real click.
        fn click(&mut self, label: &str) {
            let at = self.bounds(label).center();
            let press = |pressed| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            self.frame(vec![egui::Event::PointerMoved(at)]);
            self.frame(vec![press(true)]);
            self.frame(vec![press(false)]);
            self.frame(vec![]);
        }

        fn labels(&self) -> Vec<&str> {
            self.nodes
                .iter()
                .map(|(label, ..)| label.as_str())
                .collect()
        }
    }

    #[test]
    fn header_has_one_centered_view_switcher_that_never_overlaps() {
        for width in [
            1104.0, 1180.0, 1200.0, 1210.0, 1280.0, 1340.0, 1424.0, 1600.0, 1784.0, 1920.0,
        ] {
            let header = Header::new(width);
            let mut views: Vec<_> = header
                .nodes
                .iter()
                .filter(|(_, role, _)| *role == Role::RadioButton)
                .collect();
            views.sort_by(|a, b| a.2.left().total_cmp(&b.2.left()));
            let labels: Vec<&str> = views.iter().map(|(label, ..)| label.as_str()).collect();
            // Layout presets live in View › Layouts, not in a second switcher.
            let expected: &[&str] = if width >= 1180. {
                &["Arrange", "Patterns", "Mixer", "Perform"]
            } else {
                &["Arrange", "Mixer"]
            };
            assert_eq!(labels, expected, "{width}");
            for pair in views.windows(2) {
                assert!(pair[0].2.right() <= pair[1].2.left(), "{width}: {pair:?}");
            }
            if width == 1280. {
                let search = header.bounds("Search commands…");
                assert!(search.width() < 64. && search.left() > views[3].2.right());
                assert!(views.iter().all(|v| header.screen.contains_rect(v.2)));
            }
            let switcher = views
                .iter()
                .map(|(_, _, rect)| *rect)
                .reduce(|a, b| a.union(b))
                .unwrap();
            if width >= 1600.0 {
                assert!(
                    (switcher.center().x - width / 2.0).abs() < 2.0,
                    "{width}: {switcher:?}"
                );
            }
            // Only the header row (menus, buttons) can collide with it.
            for (label, role, rect) in &header.nodes {
                if *role != Role::RadioButton && rect.center().y < switcher.bottom() {
                    assert!(
                        !rect.intersects(switcher.shrink(1.0)),
                        "{width}: {label:?} {rect:?} overlaps the view switcher {switcher:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn coproducer_clip_ideas_open_dismiss_restore_and_close_without_a_connection() {
        let mut header = Header::new(1280.);
        header.app.project = Project::from_json(include_str!(
            "../../../docs/live-views/glass-transit.overdaw.json"
        ))
        .unwrap();
        header.app.selected_track_id = Some(43);
        header.app.selected_clip = Some(SelectedClip::Midi(44));
        header.click("View");
        header.click("Co-Producer");
        header.click("Clip ideas");
        assert!(header.app.coproducer.ideas_open);
        header.frame(vec![]);
        let count = |h: &Header| {
            h.labels()
                .iter()
                .filter(|&&label| label == "Dismiss")
                .count()
        };
        assert_eq!(count(&header), 2);
        header.click("Dismiss");
        assert_eq!(count(&header), 1, "{:?}", header.labels());
        header.click("Restore dismissed ideas");
        assert_eq!(count(&header), 2);
        header.click("Close Co-Producer");
        assert!(!header.app.coproducer.ideas_open);
        assert!(!header.app.coproducer.enabled);
    }

    #[test]
    fn coproducer_arrangement_picker_switches_returns_without_editing() {
        let mut header = Header::new(1280.);
        let song = crate::demo::Starter::Song.project();
        header.app.project = song.clone();
        header.click("View");
        header.click("Co-Producer");
        header.click("Arrangement ideas");
        assert!(header.app.coproducer.arrangement_open);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !header.labels().contains(&"Try variation") {
            assert!(std::time::Instant::now() < until, "{:?}", header.labels());
            header.frame(vec![]);
        }
        header.frame(vec![]);
        header.click("Bars 17–20 · Chorus");
        assert!(!header.labels().contains(&"Bars 1–4 · Intro"));
        header.click("Bars 5–8 · Verse");
        assert!(
            header
                .labels()
                .iter()
                .any(|text| text.starts_with("Bar 7 ·")),
            "{:?}",
            header.labels()
        );
        header.click("Dismiss");
        assert!(!header.labels().contains(&"Try variation"));
        header.click("Restore dismissed phrases");
        assert!(header.labels().contains(&"Try variation"));
        assert_eq!(header.app.project, song);
        assert_eq!(header.app.edits.undo_len(), 0);
    }

    #[test]
    fn coproducer_energy_focuses_the_drop_and_browses_without_edits() {
        let mut header = Header::new(1280.);
        let song = Project::from_json(include_str!(
            "../../../docs/live-views/glass-transit.overdaw.json"
        ))
        .unwrap();
        header.app.project = song.clone();
        header.click("View");
        header.click("Co-Producer");
        header.click("Arrangement ideas");
        header.click("Energy");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !header.labels().contains(&"Compare lifts") {
            assert!(std::time::Instant::now() < until, "{:?}", header.labels());
            header.frame(vec![]);
        }
        header.frame(vec![]);
        assert!(
            header.labels().contains(&"Bar 3 · Fold"),
            "{:?}",
            header.labels()
        );
        assert!(
            header.labels().contains(&"Activity -23% from bar 2"),
            "{:?}",
            header.labels()
        );
        header.click("Next bar");
        assert!(header.labels().contains(&"Bar 4 · Rush"));
        header.click("Previous bar");
        assert!(header.labels().contains(&"Bar 3 · Fold"));
        assert_eq!(header.app.project, song);
        assert_eq!(header.app.edits.undo_len(), 0);
    }

    #[test]
    fn coproducer_transitions_follow_the_chosen_section() {
        let mut header = Header::new(1280.);
        let song = crate::demo::Starter::Song.project();
        header.app.project = song.clone();
        header.click("View");
        header.click("Co-Producer");
        header.click("Arrangement ideas");
        header.click("Transitions");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !header.labels().contains(&"Compare transitions") {
            assert!(std::time::Instant::now() < until, "{:?}", header.labels());
            header.frame(vec![]);
        }
        header.frame(vec![]);
        assert!(header.labels().contains(&"A · Drum fill"));
        header.click("Verse → Chorus · Bar 13");
        header.click("Intro → Verse · Bar 5");
        assert!(!header.labels().contains(&"A · Drum fill"));
        assert!(header.labels().contains(&"A · Build"));
        header.click("Repeats");
        assert!(header.labels().contains(&"Try variation"));
        assert_eq!(header.app.project, song);
        assert_eq!(header.app.edits.undo_len(), 0);
    }

    #[test]
    fn coproducer_is_reachable_in_the_view_menu_and_toolbar() {
        let mut compact = Header::new(960.);
        compact.click("View");
        compact.click("Co-Producer");
        compact.click("Co-Producer panel");
        assert!(compact.app.coproducer.panel_open);
        for (width, label) in [(1280., "AI"), (1920., "Co-Producer")] {
            let mut header = Header::new(width);
            header.click(label);
            assert!(header.app.coproducer.panel_open);
            assert!(!header.app.coproducer.enabled);
        }
    }

    #[test]
    fn go_to_bar_opens_from_the_transport_menu_without_seeking() {
        let mut header = Header::new(1600.);
        let before = header.app.project.clone();
        header.click("Transport");
        header.click("Go to Bar…");
        assert!(header.app.go_to_bar.is_some());
        assert_eq!(header.app.project, before);
    }

    #[test]
    fn song_overview_seeks_at_normal_widths_and_only_appears_once() {
        for width in [1280.0, 1340.0, 1600.0, 1920.0] {
            let mut header = Header::new(width);
            header.app.project.add_section(0, "Intro");
            header.frame(vec![]);
            let count = |header: &Header| {
                header
                    .labels()
                    .iter()
                    .filter(|&&label| label == "Song overview")
                    .count()
            };
            assert_eq!(count(&header), 1, "{width}");
            header.click("Song overview");
            assert_eq!(
                header.app.transport.playhead_tick,
                header.app.project.signature_map().bar_tick(4),
                "{width}"
            );
            // The master strip has the level, so a wide header is all song overview.
            let meters = |header: &Header| {
                header
                    .nodes
                    .iter()
                    .any(|(label, _, _)| label.starts_with("Master level meter"))
            };
            assert!(meters(&header));
            header.click("Mixer");
            header.frame(vec![]);
            assert_eq!(count(&header), 1, "{width} inline");
            assert_eq!(meters(&header), width < 1340.0, "{width}: room to swap");
            // Field has no master strip, so the header keeps the master.
            header.app.mixer.field_mode = true;
            header.frame(vec![]);
            assert!(meters(&header), "{width} field");
            header.app.mixer.field_mode = false;
            header.click("Arrange");
            assert_eq!(count(&header), 1);
            header.app.transport.show_overview = true;
            header.frame(vec![]);
            assert_eq!(count(&header), 1);
            header.app.bottom_tab = BottomTab::Mixer;
            header.frame(vec![]);
            assert!(count(&header) <= 1);
        }
    }

    #[test]
    fn transport_fits_at_zoom_and_across_layout_breakpoints() {
        let mut header = Header::new(480.0);
        header.app.project.name = "W".repeat(60);
        header.app.edits.mark_unsaved();
        header.app.project.tracks[0].armed = true;
        header.app.project.tracks[0].name = "Very long destination ".repeat(9);
        header.app.timeline.auto_write_mode = crate::timeline::AutoWriteMode::Touch;
        // Content width excludes the two 12-point panel margins.
        for width in [
            384, 400, 440, 479, 480, 540, 584, 633, 634, 644, 768, 833, 834, 914, 944, 960, 1024,
            1144, 1205, 1280, 1324, 1384, 1424, 1600, 1920,
        ] {
            header.screen.max = egui::pos2(width as f32, width as f32 * 9.0 / 16.0);
            header.frame(vec![]);
            header.frame(vec![]);
            let controls = [
                "Play",
                "Stop",
                "Record armed tracks",
                "Recording options:",
                "Drag or click to set the tempo",
                "Master level meter",
            ];
            let rects = controls.map(|label| header.bounds(label));
            for pair in rects.windows(2) {
                assert!(pair[0].right() <= pair[1].left(), "{width} {pair:?}");
            }
            assert!(
                header.labels().contains(&"OFFLINE"),
                "{:?}",
                header.labels()
            );
            for (label, role, rect) in &header.nodes {
                if matches!(role, Role::Button | Role::RadioButton | Role::Meter) {
                    assert!(
                        header.screen.contains_rect(*rect) && rect.bottom() <= 104.0,
                        "{width}: {label:?} {rect:?}"
                    );
                }
            }
            let mixer = header.bounds("Mixer");
            let setup = if width < 1204 {
                "Set up audio"
            } else {
                "Audio Offline"
            };
            let first_action = if width >= 644 { "Export" } else { setup };
            assert!(
                mixer.right() <= header.bounds(first_action).left(),
                "{width}: {mixer:?} {:?}",
                header.bounds(first_action)
            );
            header.app.bottom_tab = BottomTab::Mixer;
            header.frame(vec![]);
            header.frame(vec![]);
            // A wide header swaps the master for the song overview. Nothing else moves.
            let swapped = header.labels().contains(&"Song overview");
            let kept = controls.len() - usize::from(swapped);
            for (label, rect) in controls.iter().zip(rects).take(kept) {
                assert_eq!(header.bounds(label), rect, "{width}: {label}");
            }
            header.app.bottom_tab = BottomTab::PianoRoll;
        }
    }

    #[test]
    fn zoomed_transport_keeps_recovery_timing_and_clip_reset_reachable() {
        let mut header = Header::new(480.0);
        header.screen.max.y = 270.0;
        header.app.meters.master_clipped = true;
        header.frame(vec![]);
        header.click("Set up audio");
        assert!(header.app.layout.show_audio_settings);
        header.click("Master level meter");
        assert!(!header.app.meters.master_clipped);
        let was_looping = header.app.project.transport.loop_region.enabled;
        header.click("More transport controls");
        for label in ["Tap", "4/4", "Loop", "Volume", "Points follow clips"] {
            assert!(
                header.labels().contains(&label),
                "{label}: {:?}",
                header.labels()
            );
        }
        header.click("Loop");
        assert_ne!(
            header.app.project.transport.loop_region.enabled,
            was_looping
        );
        header.click("3/4");
        assert_eq!(header.app.project.transport.time_signature.numerator, 3);
    }

    #[test]
    fn pre_roll_keeps_timing_locked_and_can_be_cancelled() {
        let mut header = Header::new(480.0);
        header.screen.max.y = 270.0;
        let _engine = crate::edit::tests::attach_engine(&mut header.app);
        header.app.recording.count_in_bars = 0;
        header.app.project.transport.punch_region = daw_core::PunchRegion {
            punch_in: true,
            punch_out: false,
            start_tick: 3840,
            end_tick: 7680,
        };
        let was_looping = header.app.project.transport.loop_region.enabled;
        header.frame(vec![]);
        header.click("Record armed tracks");
        assert!(header.labels().contains(&"PRE-ROLL"));
        header.click("More transport controls");
        header.click("Loop");
        header.click("3/4");
        assert_eq!(header.app.project.transport.time_signature.numerator, 4);
        assert_eq!(
            header.app.project.transport.loop_region.enabled,
            was_looping
        );
        header.click("More transport controls");
        header.click("Cancel pre-roll");
        assert!(header.app.recording.session.is_none());
    }

    #[test]
    fn zoomed_transport_controls_real_playback_and_recording_sessions() {
        let mut header = Header::new(480.0);
        header.screen.max.y = 270.0;
        let first = header.app.project.tracks[0].id;
        let second = header.app.project.add_track("Keys").unwrap();
        header.app.selected_track_id = Some(first);
        header.app.project.track_mut(first).unwrap().armed = false;
        header.app.project.track_mut(second).unwrap().armed = true;
        let mut engine = crate::edit::tests::attach_engine(&mut header.app);
        header.frame(vec![]);
        assert!(header.labels().contains(&"Recording options: ARMED · Keys"));
        let play = header.bounds("Play");
        let record = header.bounds("Record armed tracks");
        let options = header.bounds("Recording options:");
        header.click("Play");
        engine.render_interleaved_f32(&mut [0.0; 512], 2);
        header.app.drain_engine_queues(0.01);
        header.frame(vec![]);
        assert!(header.app.project.transport.playing);
        assert_eq!(play, header.bounds("Pause"));
        assert!(
            header.labels().contains(&"PLAYING"),
            "{:?}",
            header.labels()
        );
        header.click("Pause");
        engine.render_interleaved_f32(&mut [0.0; 512], 2);
        header.app.drain_engine_queues(0.01);
        header.frame(vec![]);
        assert!(!header.app.project.transport.playing);
        assert!(header.labels().contains(&"PAUSED"));
        header.click("Stop");
        assert!(header.labels().contains(&"STOPPED"));
        header.app.recording.count_in_bars = 1;
        header.click("Record armed tracks");
        assert_eq!(record, header.bounds("Cancel count-in,"));
        assert!(header.labels().contains(&"COUNT IN"));
        header.click("Cancel count-in,");
        assert!(header.app.recording.session.is_none());
        header.app.recording.count_in_bars = 0;
        header.click("Record armed tracks");
        assert!(header.app.is_recording());
        header.app.project.track_mut(first).unwrap().armed = true;
        header.click("Mixer");
        assert!(
            header
                .labels()
                .contains(&"Recording options: RECORDING TO · Keys")
        );
        assert_eq!(record, header.bounds("Stop recording"));
        assert_eq!(options, header.bounds("Recording options:"));
        header.click("Stop");
        assert!(header.app.recording.session.is_none());
        assert!(
            header
                .labels()
                .contains(&"Recording options: ARMED · 2 tracks")
        );
    }

    #[test]
    fn menu_bar_has_track_clip_and_transport_menus() {
        let header = Header::new(1440.0);
        let labels = header.labels();
        for menu in ["File", "Edit", "View", "Track", "Clip", "Transport", "Help"] {
            assert!(labels.contains(&menu), "{menu}: {labels:?}");
        }
        // Reference monitoring moved into Transport.
        assert!(!labels.iter().any(|l| l.starts_with("Ref")), "{labels:?}");
    }

    #[test]
    fn view_switcher_selects_the_main_view() {
        let mut header = Header::new(1920.0);
        header.click("Mixer");
        assert_eq!(header.app.bottom_tab, BottomTab::Mixer);
        header.click("Arrange");
        assert_eq!(header.app.bottom_tab, BottomTab::PianoRoll);
        // Arrange returns to whichever pane was open below the tracks.
        header.app.bottom_tab = BottomTab::Devices;
        header.frame(vec![]);
        header.click("Mixer");
        header.click("Arrange");
        assert_eq!(header.app.bottom_tab, BottomTab::Devices);
    }

    #[test]
    fn mixer_view_keeps_its_own_inspector_state() {
        let mut header = Header::new(1920.0);
        let ctx = header.ctx.clone();
        assert!(*header.app.inspector_open_mut(false));
        header.click("Mixer");
        // The strips get the width by default; Arrange keeps its inspector.
        assert!(!*header.app.inspector_open_mut(false));
        header.app.run_command(Id::Inspector, &ctx, 0.0);
        assert!(header.app.layout.show_mixer_inspector);
        header.app.run_command(Id::Inspector, &ctx, 0.0);
        assert!(!header.app.layout.show_mixer_inspector);
        header.click("Arrange");
        assert!(*header.app.inspector_open_mut(false));
    }

    #[test]
    fn automation_settings_live_in_the_transport_auto_menu() {
        use crate::timeline::AutoWriteMode;
        let mut header = Header::new(1920.0);
        assert!(header.app.timeline.auto_follow);
        assert!(!header.labels().contains(&"Auto Read"));
        header.app.timeline.auto_write_mode = AutoWriteMode::Touch;
        header.frame(vec![]);
        header.click("Auto Touch");
        header.click("Latch");
        assert_eq!(header.app.timeline.auto_write_mode, AutoWriteMode::Latch);
        // The menu stays open for the follow option.
        header.click("Points follow clips");
        assert!(!header.app.timeline.auto_follow);
    }

    #[test]
    fn recording_options_change_only_the_selected_armed_track() {
        use daw_core::TrackInputSource::{AudioMono, Midi};
        let mut header = Header::new(1440.0);
        let first = header.app.project.tracks[0].id;
        let second = header.app.project.add_track("Mic").unwrap();
        header.app.project.track_mut(first).unwrap().armed = true;
        header.app.project.track_mut(second).unwrap().armed = true;
        header.app.selected_track_id = Some(second);
        header.app.recording.input_channel_map = daw_engine::InputChannelMap::Mono(1);
        header.frame(vec![]);
        header.click("Recording options:");
        header.click("Audio In");
        assert_eq!(header.app.project.track(first).unwrap().input_source, Midi);
        assert_eq!(
            header.app.project.track(second).unwrap().input_source,
            AudioMono(1)
        );
        assert!(header.labels().contains(&"Overdub"));
        header.click("Monitor input");
        assert!(header.app.recording.monitor_audio);
    }

    #[test]
    fn the_view_menu_reaches_all_four_workspaces() {
        use egui::os::OperatingSystem::{Mac, Windows};
        // Menu items end with their shortcut, which each system writes its own way.
        for os in [Windows, Mac] {
            let mut header = Header::new(1440.);
            header.ctx.set_os(os);
            for (label, command, workspace) in [
                ("Patterns", None, Workspace::Patterns),
                ("Mixer", Some(Id::Mixer), Workspace::Mix),
                ("Perform", None, Workspace::Perform),
                ("Arrangement", Some(Id::Arrangement), Workspace::Arrange),
            ] {
                header.click("View");
                let item = command.map_or_else(
                    || label.to_owned(),
                    |id| format!("{label} {}", id.shortcut(&header.ctx)),
                );
                // The header has tabs with the same names, all to the right.
                let at = header
                    .nodes
                    .iter()
                    .filter(|(text, ..)| *text == item)
                    .min_by(|a, b| a.2.left().total_cmp(&b.2.left()))
                    .unwrap_or_else(|| panic!("no {item} in {:?}", header.labels()))
                    .2
                    .center();
                for event in [
                    egui::Event::PointerMoved(at),
                    press_at(at, true),
                    press_at(at, false),
                ] {
                    header.frame(vec![event]);
                }
                header.frame(vec![]);
                assert!(header.app.workspace() == workspace, "{os:?}: {label}");
            }
        }
    }

    fn press_at(pos: egui::Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }
}
