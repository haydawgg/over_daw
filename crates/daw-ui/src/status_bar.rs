//! Status messages, selection summary, and audio meters.

use daw_core::TelemetrySnapshot;
use eframe::egui;

use crate::{DawApp, EditorFocus, clipboard, theme};

#[derive(Default)]
pub(super) struct StatusBar {
    /// Latest info message and when it was set.
    info: Option<(String, f64)>,
    /// The info message was an undoable edit (the status pill shows Undo).
    info_undoable: bool,
    /// Unread errors, newest last. They stay until dismissed.
    errors: Vec<String>,
    /// Contextual hover hint for this frame (cleared at frame start, set by
    /// the timeline / piano roll / mixer under the cursor).
    pub hover_hint: Option<&'static str>,
    /// Audio-callback load with peak hold and slow decay.
    dsp_load: f32,
    /// Engine overrun count most recently read, and the count the user last cleared to.
    seen_overruns: u64,
    overrun_baseline: u64,
    /// Seconds left to flash the overload warning.
    overrun_flash: f32,
}

impl StatusBar {
    pub(super) fn expire_info(&mut self, ui_time: f64) {
        self.hover_hint = None;
        if self
            .info
            .as_ref()
            .is_some_and(|(_, set_time)| ui_time - set_time > 5.0)
        {
            self.info = None;
            self.info_undoable = false;
        }
    }

    pub(super) fn reset_engine_load(&mut self) {
        self.dsp_load = 0.0;
        self.seen_overruns = 0;
        self.overrun_baseline = 0;
        self.overrun_flash = 0.0;
    }

    pub(super) fn update_engine_load(&mut self, snap: &TelemetrySnapshot, dt_secs: f32) {
        self.dsp_load = (self.dsp_load * (-dt_secs / 0.8).exp()).max(snap.dsp_load);
        self.overrun_flash = (self.overrun_flash - dt_secs).max(0.0);
        if snap.overruns > self.seen_overruns {
            self.overrun_flash = 3.0;
        }
        self.seen_overruns = snap.overruns;
    }
}

impl DawApp {
    #[cfg(test)]
    pub(crate) fn status_messages_for_test(&self) -> Vec<String> {
        self.status_bar
            .errors
            .iter()
            .cloned()
            .chain(self.status_bar.info.as_ref().map(|(msg, _)| msg.clone()))
            .collect()
    }

    pub(super) fn set_status(&mut self, msg: impl Into<String>, is_error: bool, ui_time: f64) {
        const MAX_ERRORS: usize = 5;
        let msg = msg.into();
        if is_error {
            self.status_bar.errors.retain(|existing| *existing != msg);
            self.status_bar.errors.push(msg);
            let overflow = self.status_bar.errors.len().saturating_sub(MAX_ERRORS);
            self.status_bar.errors.drain(..overflow);
        } else {
            self.status_bar.info = Some((msg, ui_time));
            self.status_bar.info_undoable = false;
        }
    }

    /// Like [`Self::set_status`] for info messages, but the status pill
    /// offers an inline Undo button for this message.
    pub(super) fn set_undoable_status(&mut self, msg: impl Into<String>, ui_time: f64) {
        self.status_bar.info = Some((msg.into(), ui_time));
        self.status_bar.info_undoable = true;
    }

    /// Status-pill state: `(message, allow_undo)`. Errors win over info
    /// and never offer Undo.
    pub(super) fn toast_state(&self) -> (Option<String>, bool) {
        if let Some(error) = self.status_bar.errors.last() {
            return (Some(error.clone()), false);
        }
        match &self.status_bar.info {
            Some((msg, _)) => (Some(msg.clone()), self.status_bar.info_undoable),
            None => (None, false),
        }
    }

    /// Clears the current info message (used after its Undo pill fires).
    pub(super) fn clear_toast(&mut self) {
        self.status_bar.info = None;
        self.status_bar.info_undoable = false;
    }

    pub(super) fn draw_status_bar(&mut self, ui: &mut egui::Ui, ui_time: f64) {
        // Status bar: messages on the left (errors stay until dismissed), audio on the right.
        egui::Panel::bottom("status_bar")
            .exact_size(24.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::palette::BG0)
                    .inner_margin(egui::Margin::symmetric(10, 0)),
            )
            .show(ui, |ui| {
                use theme::{palette, role};
                ui.horizontal_centered(|ui| {
                    // Messages live in the status bar so they never cover the editor or mixer.
                    let message = self
                        .status_bar
                        .errors
                        .last()
                        .cloned()
                        .or_else(|| self.status_bar.info.as_ref().map(|entry| entry.0.clone()));
                    if let Some(message) = message {
                        let is_error = !self.status_bar.errors.is_empty();
                        egui::Frame::new()
                            .fill(if is_error {
                                role::DANGER_CONTAINER
                            } else {
                                palette::BG2
                            })
                            .stroke(if is_error {
                                egui::Stroke::new(1.0, role::DANGER.gamma_multiply(0.5))
                            } else {
                                egui::Stroke::NONE
                            })
                            .corner_radius(egui::CornerRadius::same(9))
                            .inner_margin(egui::Margin::symmetric(8, 1))
                            .show(ui, |ui| {
                                // Reserve room for the DSP/device readout on the
                                // right so a long message truncates instead of
                                // overlapping it. Set on the frame's child ui so
                                // it cannot shrink the outer row's layout area.
                                ui.set_max_width(
                                    (ui.available_width() - 380.0).clamp(160.0, 560.0),
                                );
                                ui.spacing_mut().button_padding = egui::vec2(6.0, 0.0);
                                theme::status_dot(
                                    ui,
                                    if is_error { role::DANGER } else { role::ACCENT },
                                );
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&message).size(11.5).color(
                                            if is_error {
                                                role::ON_DANGER_CONTAINER
                                            } else {
                                                palette::TEXT_MUTED
                                            },
                                        ),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(&message);
                                // Unified pill (UX 1.4): multi-error count and
                                // the Undo affordance for undoable edits live
                                // here — the transport bar no longer duplicates
                                // the toast.
                                let error_count = self.status_bar.errors.len();
                                if error_count > 1 {
                                    theme::badge(ui, &format!("{error_count}"), role::DANGER);
                                }
                                if !is_error
                                    && self.status_bar.info_undoable
                                    && self.history.can_undo()
                                    && ui.add(theme::Button::new("Undo").small()).clicked()
                                {
                                    self.clear_toast();
                                    self.perform_undo(ui_time);
                                }
                                if message.starts_with("Exported ")
                                    && ui
                                        .add(theme::Button::new("Show in Folder").small())
                                        .clicked()
                                {
                                    self.show_export_folder(ui_time);
                                }
                                if message.contains("missing")
                                    && ui.add(theme::Button::new("Locate…").small()).clicked()
                                {
                                    self.files.show_missing_media = true;
                                }
                                // Route to Audio & MIDI Settings when there is
                                // no output, or when the input failed to open
                                // (the error text alone is a dead end).
                                if (self.audio_host.is_none()
                                    || message.starts_with("Can't open the audio input"))
                                    && ui.add(theme::Button::new("Set Up Audio").small()).clicked()
                                {
                                    self.show_audio_settings = true;
                                }
                                if ui
                                    .add(
                                        theme::Button::icon(theme::Icon::Close)
                                            .small()
                                            .kind(theme::Kind::Ghost)
                                            .accessible_label("Dismiss message")
                                            .tooltip("Dismiss message"),
                                    )
                                    .clicked()
                                    && self.status_bar.errors.pop().is_none()
                                {
                                    self.status_bar.info = None;
                                }
                            });
                    } else if let Some(hint) = self.status_bar.hover_hint {
                        ui.label(
                            egui::RichText::new(hint)
                                .size(11.0)
                                .color(palette::TEXT_FAINT),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let detail = self.audio_host.as_ref().map_or_else(
                            || "No audio output".to_owned(),
                            |host| {
                                format!(
                                    "{} · {:.1} kHz · {}",
                                    host.device_name,
                                    f64::from(host.sample_rate) / 1000.0,
                                    host.host_id.name()
                                )
                            },
                        );
                        // Fixed budget: in a right-to-left layout an unsized
                        // truncating label claims the whole row width and pushes
                        // the DSP meter left over the message pill.
                        ui.add_sized(
                            [240.0, ui.spacing().interact_size.y],
                            egui::Label::new(
                                egui::RichText::new(&detail)
                                    .size(11.0)
                                    .color(palette::TEXT_FAINT),
                            )
                            .truncate(),
                        )
                        .on_hover_text(detail);
                        theme::status_dot(
                            ui,
                            if self.audio_host.is_some() {
                                role::ONLINE
                            } else {
                                role::DANGER
                            },
                        );
                        if self.media_loader.is_loading() {
                            ui.spinner().on_hover_text("Loading audio");
                        }
                        if self.files.export.is_running() {
                            let total = self
                                .files
                                .export
                                .progress_total
                                .load(std::sync::atomic::Ordering::Relaxed);
                            if total > 0 {
                                ui.add_space(10.0);
                                let done = self
                                    .files
                                    .export
                                    .progress_done
                                    .load(std::sync::atomic::Ordering::Relaxed);
                                ui.label(
                                    egui::RichText::new(format!(
                                        "Export {:.0}%",
                                        done as f64 * 100.0 / total as f64
                                    ))
                                    .size(11.0)
                                    .color(palette::TEXT_MUTED),
                                )
                                .on_hover_text("Export in progress");
                            }
                        }
                        if self.audio_host.is_some() {
                            ui.add_space(10.0);
                            let overloads = self
                                .status_bar
                                .seen_overruns
                                .saturating_sub(self.status_bar.overrun_baseline);
                            let dsp_resp = dsp_meter(
                                ui,
                                self.status_bar.dsp_load,
                                overloads,
                                self.status_bar.overrun_flash > 0.0,
                            );
                            // Click-to-open engine diagnostics (Feature 5):
                            // latency/PDC + cache RAM, replacing the old
                            // click-to-reset-overruns behavior (now a button
                            // inside the popover).
                            egui::Popup::menu(&dsp_resp)
                                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                                .show(|ui| {
                                    ui.set_min_width(270.0);
                                    ui.label(theme::heading("Audio Engine & Latency"));
                                    ui.add_space(4.0);
                                    if let Some(host) = &self.audio_host {
                                        let snap = self.latest_telemetry.as_ref();
                                        let block = snap.map_or(0, |s| s.block_frames);
                                        let block_ms = f64::from(block) * 1000.0
                                            / f64::from(host.sample_rate.max(1));
                                        let pdc = snap.map_or(0, |s| s.output_latency_frames);
                                        let pdc_ms = f64::from(pdc) * 1000.0
                                            / f64::from(host.sample_rate.max(1));
                                        let capped = snap.is_some_and(|s| s.latency_capped);

                                        ui.monospace(format!(
                                            "Backend   {}\nRate      {} Hz ({} ch)\nBuffer    {} smp ({:.1} ms)\nPDC       {} smp ({:.1} ms){}\nDSP Peak  {:.0}% ({} overruns)",
                                            host.host_id.name(),
                                            host.sample_rate,
                                            host.channels,
                                            block,
                                            block_ms,
                                            pdc,
                                            pdc_ms,
                                            if capped { " [CAPPED]" } else { "" },
                                            self.status_bar.dsp_load * 100.0,
                                            overloads,
                                        ));
                                    }
                                    ui.separator();
                                    let used_mb =
                                        self.audio_cache.resident_bytes() as f64
                                            / (1024.0 * 1024.0);
                                    let max_mb =
                                        self.audio_cache.max_bytes() as f64 / (1024.0 * 1024.0);
                                    ui.monospace(format!(
                                        "Audio Cache  {used_mb:.1} / {max_mb:.0} MiB\nPlug-ins     {} mounted",
                                        self.clap.mounted.len()
                                    ));
                                    ui.add_space(4.0);
                                    ui.horizontal(|ui| {
                                        if ui
                                            .add(theme::Button::new("Reset Overruns").small())
                                            .clicked()
                                        {
                                            self.status_bar.overrun_baseline =
                                                self.status_bar.seen_overruns;
                                        }
                                        if ui
                                            .add(theme::Button::new("Audio Settings…").small())
                                            .clicked()
                                        {
                                            self.show_audio_settings = true;
                                            ui.close();
                                        }
                                    });
                                });
                        }
                        if self.recording.live_input.is_some() {
                            ui.add_space(10.0);
                            input_meter(ui, self.recording.input_level);
                        }
                        if let Some(summary) = self.selection_summary() {
                            ui.add_space(14.0);
                            ui.label(
                                egui::RichText::new(summary)
                                    .size(11.5)
                                    .color(palette::TEXT_MUTED),
                            );
                        }
                    });
                });
            });
    }

    /// Status-bar summary of what is selected in the focused editor.
    fn selection_summary(&self) -> Option<String> {
        let notes = match self.editor_focus {
            EditorFocus::PianoRoll => self.piano_roll.selection_summary(&self.project),
            EditorFocus::Mixer => return None,
            EditorFocus::Timeline => None,
        };
        notes.or_else(|| {
            let selection = &self.timeline.selection;
            let (start, end) = clipboard::group_span(&self.project, selection)?;
            let bar = self.project.transport.time_signature.ticks_per_bar().max(1) as f64;
            let bars = (end - start) as f64 / bar;
            let count = selection.len();
            let noun = if count == 1 { "clip" } else { "clips" };
            let length = if (bars - bars.round()).abs() < 0.01 {
                let whole = bars.round() as u64;
                format!("{whole} {}", if whole == 1 { "bar" } else { "bars" })
            } else {
                format!("{bars:.2} bars")
            };
            Some(format!("{count} {noun} · {length}"))
        })
    }
}

/// Status-bar audio input level while recording audio or testing the input.
fn input_meter(ui: &mut egui::Ui, peak: f32) {
    use theme::{palette, role};
    let (rect, response) = ui.allocate_exact_size(egui::vec2(84.0, 16.0), egui::Sense::hover());
    let db = 20.0 * peak.max(1e-6).log10();
    response.on_hover_text(format!("Audio input peak {db:.1} dBFS"));
    let painter = ui.painter();
    let y = rect.center().y;
    painter.text(
        egui::pos2(rect.left(), y),
        egui::Align2::LEFT_CENTER,
        "IN",
        egui::FontId::proportional(10.5),
        palette::TEXT_FAINT,
    );
    let bar = egui::Rect::from_min_size(
        egui::pos2(rect.left() + 18.0, y - 3.0),
        egui::vec2(62.0, 6.0),
    );
    painter.rect_filled(bar, 2.0, palette::BG3);
    // −60..0 dBFS across the bar.
    let fill = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    let color = if peak >= 0.99 {
        role::DANGER
    } else if db > -6.0 {
        role::SOLO
    } else {
        role::ONLINE
    };
    painter.rect_filled(
        egui::Rect::from_min_size(bar.min, egui::vec2(bar.width() * fill, bar.height())),
        2.0,
        color,
    );
}

/// Status-bar audio engine load: a small bar with the percentage, plus an overload count.
/// Clicking clears the count.
fn dsp_meter(ui: &mut egui::Ui, load: f32, overloads: u64, flash: bool) -> egui::Response {
    use theme::{palette, role};
    let width = if overloads > 0 { 116.0 } else { 84.0 };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 16.0), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Button,
            true,
            format!(
                "Audio engine load {:.0} percent, {overloads} overloads",
                load * 100.0
            ),
        )
    });
    let painter = ui.painter();
    let y = rect.center().y;
    painter.text(
        egui::pos2(rect.left(), y),
        egui::Align2::LEFT_CENTER,
        "DSP",
        egui::FontId::proportional(10.5),
        palette::TEXT_FAINT,
    );
    let bar = egui::Rect::from_min_size(
        egui::pos2(rect.left() + 26.0, y - 3.0),
        egui::vec2(28.0, 6.0),
    );
    painter.rect_filled(bar, 2.0, palette::BG3);
    let color = if load >= 0.9 {
        role::DANGER
    } else if load >= 0.7 {
        role::SOLO
    } else {
        role::ONLINE
    };
    painter.rect_filled(
        egui::Rect::from_min_size(
            bar.min,
            egui::vec2(bar.width() * load.clamp(0.0, 1.0), bar.height()),
        ),
        2.0,
        color,
    );
    painter.text(
        egui::pos2(bar.right() + 5.0, y),
        egui::Align2::LEFT_CENTER,
        format!("{:.0}%", (load * 100.0).min(999.0)),
        egui::FontId::monospace(10.5),
        palette::TEXT_MUTED,
    );
    if overloads > 0 {
        let warn = if flash { role::DANGER } else { role::SOLO };
        let at = egui::pos2(rect.right() - 30.0, y);
        theme::paint_icon(painter, theme::Icon::Alert, at, 11.0, warn);
        painter.text(
            egui::pos2(at.x + 8.0, y),
            egui::Align2::LEFT_CENTER,
            overloads.min(999).to_string(),
            egui::FontId::monospace(10.5),
            warn,
        );
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response.on_hover_text(format!(
        "Audio engine load: {:.0}% of each buffer's time (recent peak).\n\
         Above 100% the buffer is late and you may hear a click or dropout.\n\
         Overloads since cleared: {overloads}. Click to clear.",
        load * 100.0
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app_with_clean_status() -> DawApp {
        let mut app = DawApp::new();
        // A headless runner can start with an audio error that takes
        // precedence over every info toast until dismissed.
        app.status_bar = StatusBar::default();
        app
    }

    #[test]
    fn device_error_takes_priority_over_undoable_info() {
        let mut app = app_with_clean_status();
        app.set_status("Audio device failed to start", true, 0.0);
        app.set_undoable_status("Deleted clip", 1.0);
        assert_eq!(
            app.toast_state(),
            (Some("Audio device failed to start".to_owned()), false)
        );
    }

    #[test]
    fn undoable_toast_offers_undo_and_perform_undo_restores() {
        let mut app = app_with_clean_status();
        let before = app.project.clone();
        let original_name = app.project.tracks[0].name.clone();
        app.project.tracks[0].name = "Changed".to_owned();
        assert!(app.commit_edit(&before, crate::edit::Sync::NONE));
        app.set_undoable_status("Deleted clip", 1.0);
        let (message, allow_undo) = app.toast_state();
        assert_eq!(message.as_deref(), Some("Deleted clip"));
        assert!(allow_undo, "toast must allow Undo for an undoable edit");
        assert!(app.history.can_undo());

        // The transport pill's click path: clear_toast + perform_undo.
        app.clear_toast();
        app.perform_undo(2.0);
        assert_eq!(app.project.tracks[0].name, original_name);
        let (_, allow_undo_after) = app.toast_state();
        assert!(
            !allow_undo_after,
            "undo replaces the toast with a plain status"
        );
    }

    #[test]
    fn plain_status_never_allows_toast_undo() {
        let mut app = app_with_clean_status();
        app.set_status("Just so you know", false, 1.0);
        let (message, allow_undo) = app.toast_state();
        assert_eq!(message.as_deref(), Some("Just so you know"));
        assert!(!allow_undo);
    }
}
