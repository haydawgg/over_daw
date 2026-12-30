//! Sound Field and Cue Desk, placed where people already work: Sound Field is
//! the Mixer's "Field" mode beside the precise faders, and Cue Desk docks
//! beside the arrangement's Sections lane. Both use the one transport and the
//! one Undo history. Only presentation, a selected source and transient cue
//! IDs live here; the project owns the actual mix and song form.
mod clash;
mod desk;
mod field;
#[cfg(test)]
mod tests;
use crate::{BottomTab, Command, DawApp, EditorFocus, FrameEdits, theme};
use eframe::egui;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum View {
    /// The Mixer in Field mode.
    Field,
    /// The Cue panel beside the arrangement.
    Desk,
}

#[derive(Default)]
pub(super) struct LiveViews {
    score: desk::ScoreDial,
    perform_return: Option<crate::app_state::Panes>,
    pad_page: usize,
    browsing_pads: bool,
    field_selection: Option<u64>,
    serial: u64,
    clash: clash::ClashMeter,
    /// Pointing at a source solos it, in the engine only.
    solo_on_hover: bool,
    /// The source under the pointer this frame, and since when.
    hovered: Option<(u64, f64)>,
    /// Sound Field was drawn this frame.
    field_drawn: bool,
    /// What the engine is soloing for the pointer.
    hover_soloed: Option<u64>,
    pending: Option<Cue>,
    holding: bool,
    notice: String,
    /// Whether the Cue panel was open last frame, to clear cues on close.
    cue_was_open: bool,
    /// Perform owns digits across the workspace. A docked desk needs hover.
    cue_keys: bool,
}

struct Cue {
    marker: u64,
    start: u64,
    end: u64,
    token: u64,
}

use theme::{palette::text_muted as muted, role::accent as highlight};

fn eyebrow(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    ui.label(
        egui::RichText::new(text)
            .monospace()
            .size(12.0)
            .color(color),
    );
}

impl DawApp {
    /// Shows Sound Field (the Mixer's Field mode) or the Cue panel.
    pub(super) fn open_live_view(&mut self, view: View) {
        match view {
            View::Field => {
                self.bottom_tab = BottomTab::Mixer;
                self.focus.editor = EditorFocus::Mixer;
                self.mixer.field_mode = true;
                if self
                    .selected_track_id
                    .is_none_or(|id| self.project.track(id).is_none())
                {
                    self.selected_track_id = self.project.tracks.first().map(|t| t.id);
                }
            }
            View::Desk => {
                self.reveal_timeline();
                self.timeline.cue_panel_open = true;
            }
        }
    }

    pub(super) fn clear_live_cues(&mut self) {
        if self.live_views.pending.take().is_some() {
            self.send_command(Command::CancelSection);
        }
        if std::mem::take(&mut self.live_views.holding) {
            self.send_command(Command::HoldSection(None));
        }
        self.live_views.notice.clear();
    }

    /// After the frame is drawn: runs the band meters only while Sound Field
    /// shows, and hands solo back the moment the pointer leaves a source.
    /// The project's own solo buttons are never touched.
    pub(super) fn sync_sound_field(&mut self, now: f64) {
        let shown = std::mem::take(&mut self.live_views.field_drawn);
        if let Some(channels) = &self.audio.engine {
            channels.telemetry.set_field_bands_wanted(shown);
        }
        let hovered = self.live_views.hovered.filter(|_| shown);
        self.live_views.hovered = hovered;
        let wanted = hovered
            .filter(|(id, since)| {
                self.live_views.solo_on_hover
                    // Not for a pointer that only passes over.
                    && now - since >= 0.12
                    && self.recording.session.is_none()
                    && self.project.track(*id).is_some()
            })
            .map(|(id, _)| id);
        if wanted == self.live_views.hover_soloed {
            return;
        }
        self.live_views.hover_soloed = wanted;
        let commands: Vec<_> = (self.project.tracks.iter())
            .filter(|t| !t.is_return() && !t.is_vca())
            .map(|t| Command::SetTrackSolo {
                track_id: t.id,
                solo: wanted.map_or(t.solo, |id| id == t.id),
            })
            .collect();
        for command in commands {
            self.send_command(command);
        }
    }

    /// A new or reopened project: no cue, hold or source carries over.
    pub(super) fn reset_live_views(&mut self) {
        self.clear_live_cues();
        self.live_views.score = Default::default();
        self.live_views.perform_return = None;
        self.live_views.browsing_pads = false;
        self.live_views.pad_page = 0;
        self.live_views.field_selection = None;
    }

    /// The Perform view is showing: the Cue Desk over a full-height arrangement.
    pub(super) fn performing(&self) -> bool {
        self.layout.wide_nav
            && self.bottom_tab != BottomTab::Mixer
            && !self.desk.open
            && self.timeline.cue_panel_open
            && self.layout.panes == crate::app_state::Panes::Timeline
    }

    pub(super) fn enter_perform(&mut self) {
        let previous = self.layout.panes;
        self.set_sample_browser_open(false);
        self.timeline.cue_panel_open = true;
        self.display_panes(crate::app_state::Panes::Timeline);
        self.live_views.perform_return = Some(previous);
    }

    pub(super) fn leave_perform(&mut self) -> bool {
        if let Some(panes) = self.live_views.perform_return.take()
            && self.layout.panes == crate::app_state::Panes::Timeline
        {
            self.timeline.cue_panel_open = false;
            self.display_panes(panes);
            return true;
        }
        false
    }

    /// Closing the Cue panel cancels its pending cue and hold, so nothing
    /// launches from a panel that is no longer on screen.
    pub(super) fn sync_cue_panel(&mut self) {
        let open = self.timeline.cue_panel_open;
        if self.live_views.cue_was_open && !open {
            self.clear_live_cues();
            self.leave_perform();
        }
        if !open || self.layout.panes != crate::app_state::Panes::Timeline {
            self.live_views.browsing_pads = false;
            self.live_views.pad_page = 0;
            self.live_views.perform_return = None;
        }
        self.live_views.cue_was_open = open;
    }

    /// The Cue Desk bar docked above the arrangement and its Sections lane.
    pub(super) fn draw_cue_panel(&mut self, ui: &mut egui::Ui) {
        self.live_views.cue_keys = (self.layout.panes == crate::app_state::Panes::Timeline
            || ui.rect_contains_pointer(ui.max_rect()))
            && crate::modal_focus::shortcuts_allowed(ui.ctx());
        egui::Frame::new()
            .fill(theme::palette::bg1())
            .stroke(egui::Stroke::new(1.0, theme::palette::strip_border()))
            .corner_radius(crate::theme::radius::SM)
            .inner_margin(egui::Margin::symmetric(8, 6))
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                self.cue_desk(ui);
            });
    }

    /// The Mixer's Field mode: the stereo field in place of the strips.
    pub(super) fn draw_mixer_field(
        &mut self,
        ui: &mut egui::Ui,
        time: f64,
        edits: &mut FrameEdits,
    ) {
        egui::ScrollArea::vertical()
            .id_salt("mixer_field_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| self.sound_field(ui, time, edits));
    }
}
