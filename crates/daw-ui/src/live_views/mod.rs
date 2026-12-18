//! Performance views on the open document. Only presentation, a selected source
//! and transient cue IDs live here; the project owns the actual mix and score.
mod desk;
mod field;
#[cfg(test)]
mod tests;
use crate::{Command, CommandId, DawApp, FrameEdits, modal_focus::Modal, theme};
use eframe::egui;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum View {
    Field,
    Desk,
}

#[derive(Default)]
pub(super) struct LiveViews {
    pub(super) view: Option<View>,
    pub(super) source: Option<u64>,
    score: desk::ScoreDial,
    serial: u64,
    pending: Option<Cue>,
    holding: bool,
    notice: String,
}

struct Cue {
    marker: u64,
    start: u64,
    end: u64,
    token: u64,
}

use theme::palette::{CUE_ACCENT as DESK, FIELD_ACCENT as FIELD, TEXT_MUTED as MUTED};

fn eyebrow(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    ui.label(egui::RichText::new(text).monospace().size(12.).color(color));
}

impl DawApp {
    pub(super) fn open_live_view(&mut self, view: View) {
        if self.live_views.view != Some(view) {
            self.clear_live_cues();
        }
        self.live_views.view = Some(view);
        if self
            .live_views
            .source
            .is_none_or(|id| self.project.track(id).is_none())
        {
            self.live_views.source = self
                .active_track_id()
                .or_else(|| self.project.tracks.first().map(|t| t.id));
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

    pub(super) fn close_live_view(&mut self) {
        self.clear_live_cues();
        self.live_views.view = None;
        self.live_views.score = Default::default();
    }

    pub(super) fn draw_live_views(
        &mut self,
        ctx: &egui::Context,
        time: f64,
        edits: &mut FrameEdits,
    ) {
        let Some(view) = self.live_views.view else {
            return;
        };
        let size = ctx.content_rect().size();
        let width = (size.x - 44.).clamp(160., 890.);
        let height = (size.y - 64.).clamp(110., 535.);
        let response = egui::Modal::new(egui::Id::unique("overdaw_live_views"))
            .frame(theme::dialog_frame())
            .show(ctx, |ui| {
                ui.set_width(width);
                // A Modal's default area is only 400 points high. Give the scroll
                // viewport the actual review surface; otherwise a large desktop still
                // clips the level, Undo and Hold controls halfway through the panel.
                ui.set_height(height);
                ui.horizontal_wrapped(|ui| {
                    for (target, label) in [
                        (View::Field, "02  Sound Field"),
                        (View::Desk, "03  Cue Desk"),
                    ] {
                        if ui.selectable_label(view == target, label).clicked() {
                            self.open_live_view(target);
                        }
                    }
                    if ui.button("Back to DAW").clicked() {
                        ui.close();
                    }
                });
                ui.separator();
                ui.add_space(4.);
                egui::ScrollArea::vertical()
                    .id_salt(("live_surface", view == View::Field))
                    .max_height(ui.available_height())
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.live_views.view.unwrap_or(view) {
                        View::Field => self.sound_field(ui, time, edits),
                        View::Desk => self.cue_desk(ui, time),
                    });
            });
        if self.focus.modal_should_close(&response, Modal::LiveViews)
            || response.response.should_close()
        {
            self.close_live_view();
        }
    }

    fn live_transport(&mut self, ui: &mut egui::Ui, time: f64) {
        let playing = self.transport.playing_target(&self.project.transport);
        let unlocked = !self.recording.timing_locked()
            && self.audio.engine.is_some()
            && self.playback_over_budget.is_none();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    unlocked,
                    egui::Button::new(if playing { "Pause" } else { "Play" }),
                )
                .clicked()
            {
                if playing {
                    self.clear_live_cues();
                }
                self.run_command(CommandId::Play, ui.ctx(), time);
            }
            if ui
                .add_enabled(unlocked, egui::Button::new("Stop & rewind"))
                .clicked()
            {
                self.clear_live_cues();
                self.run_command(CommandId::Stop, ui.ctx(), time);
            }
            if self.recording.timing_locked() {
                ui.label("Transport locked for this take");
            } else if self.audio.engine.is_none() {
                ui.label("No audio output · set up a device to play");
            }
        });
    }
}
