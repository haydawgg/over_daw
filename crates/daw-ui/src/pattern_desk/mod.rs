//! An optional pattern-first shell on top of the *same* document and engine.
//! There is no alternate song format, shadow pattern store, or second transport.
mod bank;
mod gesture;
mod placement;
mod playlist;
mod rack;
#[cfg(test)]
mod tests;

use super::*;
use egui::{RichText, Ui};
use theme::pattern_desk::{BRASS, CORAL, edge, ink, mint, paper, slate, soft};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Board {
    Rack,
    Playlist,
}

#[derive(Default)]
pub(super) struct Desk {
    pub(super) open: bool,
    pub(super) board: Option<Board>,
    previous: Option<(BottomTab, EditorFocus)>,
    // Editor state only; references never survive replacement of the project.
    last_clips: std::collections::HashMap<u64, SelectedClip>,
    target_bar: Option<u64>,
    tool: gesture::Tool,
    gesture: Option<gesture::Gesture>,
    first_bar: u64,
    page: u8,
    chain_slot: u8,
    show_channels: bool,
    pads: rack::PadNames,
    /// The voice the velocity lane shows, chosen by clicking its name or a step.
    lane: u8,
    /// Accent Press in progress: the last step and velocity the stroke set.
    press: Option<(u8, u8)>,
    /// Where the velocity lane and its step columns were drawn (test pointers).
    #[cfg(test)]
    lane_plot: Option<(egui::Rect, Vec<egui::Rangef>)>,
}
impl Desk {
    /// Remove deleted clips before Undo/new edits can reuse their IDs.
    pub(super) fn retain_live_clips(&mut self, project: &Project) {
        self.last_clips
            .retain(|tid, clip| clip.bounds(project, *tid).is_some());
    }

    pub(super) fn reset_document(&mut self) {
        self.last_clips.clear();
        self.pads = Default::default();
        self.gesture = None;
        self.tool = Default::default();
        self.target_bar = None;
        self.first_bar = 0;
        self.page = 0;
        self.chain_slot = 0;
        self.lane = 0;
        self.press = None;
    }
}
/// Copies keep their source name. Name the bar, or the exact position for an off-grid start.
fn source_label(name: &str, at: daw_core::MusicalPosition) -> String {
    if at.beat == 1 && at.tick == 0 {
        format!("{name}  ·  bar {}", at.bar)
    } else {
        format!("{name}  ·  {at}")
    }
}
fn caption(ui: &mut Ui, text: impl Into<String>) {
    ui.label(RichText::new(text).size(12.0).color(soft()));
}
fn heading(ui: &mut Ui, text: &str) {
    ui.label(theme::heading(text));
}
fn chip(ui: &mut Ui, label: &str, selected: bool, hint: &str) -> egui::Response {
    ui.add(
        theme::Button::new(label)
            .toggled(selected, theme::role::accent(), theme::OnStyle::Tint)
            .tooltip(hint),
    )
}
/// Where the Pattern Desk's switcher can take you.
#[derive(Clone, Copy, PartialEq)]
enum DeskView {
    Rack,
    Playlist,
    Clip,
    Mixer,
}
fn region() -> egui::Frame {
    egui::Frame::new()
        .fill(ink())
        .corner_radius(theme::radius::SM)
        .inner_margin(9)
}

impl DawApp {
    pub(crate) fn cancel_desk_gesture(&mut self) -> bool {
        self.desk.gesture.take().is_some()
    }

    pub(super) fn on_desk_board(&self) -> bool {
        self.desk.open
            && self.desk.board.is_some()
            && self.bottom_tab == BottomTab::PianoRoll
            && !self.recording.timing_locked()
    }
    pub(super) fn set_desk_open(&mut self, open: bool) {
        if open == self.desk.open {
            return;
        }
        self.layout.panes = Default::default();
        self.desk.gesture = None;
        self.desk.open = open;
        if open {
            self.desk.previous = Some((self.bottom_tab, self.focus.editor));
            self.desk_show_board(Board::Rack);
        } else if let Some((tab, focus)) = self.desk.previous.take() {
            self.bottom_tab = tab;
            self.focus.editor = focus;
        }
    }
    pub(super) fn desk_show_board(&mut self, board: Board) {
        if let Some((track_id, pitch)) = self.piano_roll.cancel_active_drag() {
            self.send_command(Command::NoteOff { track_id, pitch });
        }
        self.bottom_tab = BottomTab::PianoRoll;
        self.focus.editor = EditorFocus::Timeline;
        self.desk.gesture = None;
        self.desk.tool = gesture::Tool::Select;
        self.desk.board = Some(board);
    }
    pub(super) fn desk_native(&mut self, tab: BottomTab) {
        self.desk.gesture = None;
        self.desk.board = None;
        self.layout.panes = Default::default();
        self.bottom_tab = tab;
        self.focus.editor = match tab {
            BottomTab::Mixer => EditorFocus::Mixer,
            BottomTab::Devices => EditorFocus::Devices,
            BottomTab::PianoRoll => EditorFocus::PianoRoll,
        };
    }
    pub(super) fn route_desk_command(&mut self, id: CommandId) {
        use CommandId::*;
        match id {
            Arrangement => self.desk_show_board(Board::Playlist),
            OpenPiano | ShowDevices | ToggleDevices | Mixer | Inspector | WorkspaceArrange
            | WorkspaceFocus | WorkspaceEdit | WorkspaceMix | CreateClip => {
                self.desk.board = None;
            }
            NewPattern | DrumTrack => self.desk_show_board(Board::Rack),
            _ => {}
        }
    }
    fn pattern_span(&self) -> Option<(u64, u64)> {
        let (start, len) = self
            .selected_clip?
            .bounds(&self.project, self.selected_track_id?)?;
        (len > 0).then_some((start, start.checked_add(len)?))
    }

    pub(super) fn can_loop_pattern(&self) -> bool {
        self.desk_edit_lock().is_none()
            && self.pattern_span().is_some()
            && self.playback_over_budget.is_none()
    }

    fn pattern_playing(&self) -> bool {
        let transport = &self.project.transport;
        let region = transport.loop_region;
        self.transport.playing_target(transport)
            && region.enabled
            && self.pattern_span() == Some((region.start_tick, region.end_tick))
    }

    pub(super) fn loop_pattern(&mut self, ctx: &egui::Context, time: f64) {
        let Some((start, end)) = self.pattern_span() else {
            return;
        };
        if !self.can_loop_pattern() || self.playback_blocked_over_budget() {
            return;
        }
        if self.pattern_playing() {
            self.run_command(CommandId::ToggleLoop, ctx, time);
            return;
        }
        self.edit(edit::Sync::NONE, |app| {
            let region = &mut app.project.transport.loop_region;
            region.enabled = true;
            region.start_tick = start;
            region.end_tick = end;
        });
        if !self.edits.last_edit_rejected() {
            self.sync_loop_to_engine();
            self.desk_listen(ctx, time);
        }
    }

    fn pattern_actions(&mut self, ui: &mut Ui, time: f64) {
        if ui
            .add_enabled(
                self.can_make_variation(),
                theme::Button::new("Make Variation"),
            )
            .on_hover_text(CommandId::MakeVariation.hint(
                ui.ctx(),
                "Edit an independent copy at the chosen bar or after this clip",
            ))
            .clicked()
        {
            self.run_command(CommandId::MakeVariation, ui.ctx(), time);
        }
        let active = self.pattern_playing();
        if ui
            .add_enabled(
                self.can_loop_pattern(),
                theme::Button::new("Loop Pattern").toggled(
                    active,
                    theme::role::LOOP,
                    theme::OnStyle::Tint,
                ),
            )
            .on_hover_text(if active {
                "Disable looping and keep playing"
            } else {
                "Play this clip’s range with the full mix"
            })
            .clicked()
        {
            self.run_command(CommandId::LoopPattern, ui.ctx(), time);
        }
    }

    // The transport is shared. Listening here plays the song at the selected clip;
    // it never secretly solos a channel or substitutes an unsaved audio graph.
    pub(super) fn desk_listen(&mut self, ctx: &egui::Context, time: f64) {
        if self.desk_edit_lock().is_some() || self.playback_blocked_over_budget() {
            return;
        }
        let Some((start, _)) = self
            .selected_track_id
            .zip(self.selected_clip)
            .and_then(|(tid, c)| c.bounds(&self.project, tid))
        else {
            return;
        };
        self.transport.issue_seek_tick(
            start,
            &mut self.project.transport,
            self.audio.engine.as_mut().map(|ch| &mut ch.cmd_tx),
        );
        if !self.transport.playing_target(&self.project.transport) {
            self.run_command(CommandId::Play, ctx, time);
        }
    }

    // Stock command bindings (including user overrides) always win.
    pub(super) fn desk_keys(&mut self, ctx: &egui::Context) {
        if !self.desk.open || !modal_focus::shortcuts_allowed(ctx) {
            return;
        }
        let map = shortcuts::Keymap::get(ctx);
        for (index, key) in [
            egui::Key::Num1,
            egui::Key::Num2,
            egui::Key::Num3,
            egui::Key::Num4,
        ]
        .into_iter()
        .enumerate()
        {
            let modifiers = egui::Modifiers::ALT;
            if ctx.input(|i| i.events.iter().any(|event| matches!(event,egui::Event::Key {key:pressed,pressed:true,repeat:false,modifiers:mods,..} if *pressed==key && *mods==modifiers)))
                && !CommandId::ALL
                    .iter()
                    .any(|&id| map.matches(id, key, modifiers))
                && ctx.input_mut(|i| i.consume_key(modifiers, key))
            {
                match index {
                    0 => self.desk_show_board(Board::Rack),
                    1 => self.desk_show_board(Board::Playlist),
                    2 => self.desk_native(BottomTab::PianoRoll),
                    _ => self.desk_native(BottomTab::Mixer),
                }
                break;
            }
        }
    }
    fn desk_wide(ui: &Ui) -> bool {
        ui.available_width() >= 800. && ui.ctx().input(|i| i.content_rect().height() >= 520.)
    }
    pub(super) fn desk_nav(&mut self, ui: &mut Ui) {
        let bank_toggle = self.on_desk_board() && !Self::desk_wide(ui);
        egui::Frame::new()
            .fill(ink())
            .inner_margin(7)
            .corner_radius(theme::radius::SM)
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.;
                    ui.label(theme::micro_heading("Patterns"));
                    ui.add_space(4.);
                    let mut views = vec![
                        (DeskView::Rack, "Rack"),
                        (DeskView::Playlist, "Playlist"),
                        (DeskView::Clip, "Clip Editor"),
                    ];
                    // The header's own switch and Browser button cover these from the
                    // widths where it shows all four views.
                    let header_has_views = self.layout.wide_nav;
                    let header_has_browser = ui.ctx().content_rect().width() >= 1200.;
                    if !header_has_views {
                        views.push((DeskView::Mixer, "Mixer"));
                    }
                    let mut view = match (self.on_desk_board(), self.bottom_tab) {
                        (true, _) if self.desk.board == Some(Board::Rack) => DeskView::Rack,
                        (true, _) => DeskView::Playlist,
                        (false, BottomTab::Mixer) => DeskView::Mixer,
                        (false, _) => DeskView::Clip,
                    };
                    if theme::tabs(
                        ui,
                        "desk_view",
                        &mut view,
                        &views,
                        &[
                            "Build a beat step by step (Alt+1)",
                            "Lay independent phrases out by bar (Alt+2)",
                            "Open the selected clip's native piano roll, step editor, or audio editor (Alt+3)",
                            "Open the live mixer and routing (Alt+4)",
                        ],
                        theme::Size::Medium,
                    ) {
                        match view {
                            DeskView::Rack => self.desk_show_board(Board::Rack),
                            DeskView::Playlist => self.desk_show_board(Board::Playlist),
                            DeskView::Clip => self.desk_native(BottomTab::PianoRoll),
                            DeskView::Mixer => self.desk_native(BottomTab::Mixer),
                        }
                    }
                    if !header_has_browser && chip(
                        ui,
                        "Browser",
                        self.samples.open,
                        "Show or hide the Browser: samples, instruments, effects and templates",
                    )
                    .clicked()
                    {
                        self.run_command(CommandId::SampleBrowser, ui.ctx(), self.last_ui_time);
                    }
                    if chip(
                        ui,
                        "Record into Timeline",
                        false,
                        "Switch to the classic timeline with the record track armed and selected",
                    )
                    .clicked()
                    {
                        self.record_into_timeline(self.last_ui_time);
                    }
                    if bank_toggle
                        && chip(
                            ui,
                            "Channels",
                            self.desk.show_channels,
                            "Show or hide the project channel and clip bank",
                        )
                        .clicked()
                    {
                        self.desk.show_channels = !self.desk.show_channels;
                    }
                    if !header_has_views && chip(
                        ui,
                        "Classic View",
                        false,
                        "Return to the standard workspace; your song stays open",
                    )
                    .clicked()
                    {
                        self.set_desk_open(false);
                    }
                    self.draw_target_chips(ui, 0.);
                });
            });
        ui.add_space(5.);
    }
    pub(super) fn draw_pattern_board(&mut self, ui: &mut Ui, time: f64, edits: &mut FrameEdits) {
        // The native editor and commands such as New Pattern can also select
        // clips. Remember the selection before processing any board widgets.
        self.desk_remember_selection();
        let w = ui.available_width();
        if Self::desk_wide(ui) {
            let height = ui.available_height();
            ui.horizontal_top(|ui| {
                let bank_w = (w * 0.23).clamp(190., 245.);
                ui.allocate_ui_with_layout(
                    egui::vec2(bank_w, height),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_max_width(bank_w);
                        self.desk_bank(ui, time);
                    },
                );
                let content_w = ui.available_width();
                ui.allocate_ui_with_layout(
                    egui::vec2(content_w, height),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_max_width(content_w);
                        self.desk_page(ui, time, edits);
                    },
                );
            });
        } else {
            egui::ScrollArea::vertical()
                .id_salt("desk_compact")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if self.desk.show_channels {
                        self.desk_bank(ui, time);
                    }
                    self.desk_page(ui, time, edits);
                });
        }
    }
    fn desk_page(&mut self, ui: &mut Ui, time: f64, edits: &mut FrameEdits) {
        match self.desk.board {
            Some(Board::Rack) => self.desk_rack(ui, time, edits),
            Some(Board::Playlist) => self.desk_playlist(ui, time),
            None => {}
        }
    }
    fn desk_remember_selection(&mut self) {
        if let Some((tid, clip)) = self.selected_track_id.zip(self.selected_clip)
            && clip.bounds(&self.project, tid).is_some()
        {
            self.desk.last_clips.insert(tid, clip);
        }
    }

    /// An explicit bank/playlist clip wins. Selecting just a channel returns to
    /// its last live clip; first visits and removed clips use the normal default.
    pub(super) fn desk_select(&mut self, tid: u64, requested: Option<SelectedClip>) {
        if !self.project.track(tid).is_some_and(Track::accepts_clips) {
            return;
        }
        self.desk_remember_selection();
        let selected = requested
            .filter(|clip| clip.bounds(&self.project, tid).is_some())
            .or_else(|| {
                self.desk
                    .last_clips
                    .get(&tid)
                    .copied()
                    .filter(|clip| clip.bounds(&self.project, tid).is_some())
            })
            .or_else(|| first_selected_clip(&self.project, Some(tid)));
        if let Some(clip) = selected {
            self.desk.last_clips.insert(tid, clip);
        } else {
            self.desk.last_clips.remove(&tid);
        }
        self.timeline.clear_range_selection();
        self.timeline.selection.clear();
        if let Some(clip) = selected {
            self.timeline.selection.push((tid, clip));
        }
        self.selected_track_id = Some(tid);
        self.selected_clip = selected;
        self.desk.target_bar = None;
        self.desk.page = 0;
        self.desk.chain_slot = 0;
    }
    /// The recording-first path out of the desk: back to the classic
    /// timeline with the record track armed and selected, ready for Record.
    pub(crate) fn record_into_timeline(&mut self, time: f64) {
        self.set_desk_open(false);
        let armed = self.project.tracks.iter().find(|t| t.armed).map(|t| t.id);
        let target = armed.or_else(|| {
            self.selected_track_id.filter(|&id| {
                self.project
                    .track(id)
                    .is_some_and(|t| t.accepts_clips() && !t.is_frozen())
            })
        });
        let Some(id) = target else {
            self.reveal_timeline();
            self.set_status(
                "Select a track, then arm it (●) to record into the timeline",
                true,
                time,
            );
            return;
        };
        if armed.is_none() {
            crate::recording::set_track_armed(&mut self.project, id, true);
            self.sync_armed_track();
        }
        self.selected_track_id = Some(id);
        self.selected_clip = None;
        self.timeline.selection.clear();
        self.reveal_timeline();
        let name = self
            .project
            .track(id)
            .map(|t| t.name.clone())
            .unwrap_or_default();
        self.set_status(
            format!("Recording to {name}: press Record (R) to start"),
            false,
            time,
        );
    }
    /// Points the rack's velocity lane at `lane` (capture scenarios).
    pub(crate) fn desk_show_velocity(&mut self, lane: u8) {
        self.desk.lane = lane.min(15);
    }
    fn desk_edit_lock(&self) -> Option<&'static str> {
        if self.recording.timing_locked() {
            Some("Finish recording and let the take finalize first.")
        } else if self.edits.dragging() {
            Some("Finish the current drag first.")
        } else {
            None
        }
    }
}
