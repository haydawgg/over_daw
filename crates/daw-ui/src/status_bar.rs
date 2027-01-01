//! Status messages, selection summary, and audio meters.

use daw_core::TelemetrySnapshot;
use eframe::egui;

use crate::{DawApp, EditorFocus, SelectedClip, clipboard, theme};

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

/// Side of the "Loading audio" spinner: inside the 24-point bar.
const LOADING_SPINNER: f32 = 14.0;

/// Width a message keeps beside its buttons in a very narrow window.
const MIN_MESSAGE: f32 = 60.0;

/// A button a status message offers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MessageAction {
    Undo,
    ShowInFolder,
    Locate,
    SetUpAudio,
    Dismiss,
}

impl MessageAction {
    fn button(self) -> theme::Button {
        match self {
            Self::Undo => theme::Button::new("Undo").small(),
            Self::ShowInFolder => theme::Button::new("Show in Folder").small(),
            Self::Locate => theme::Button::new("Locate…").small(),
            Self::SetUpAudio => theme::Button::new("Set Up Audio").small(),
            Self::Dismiss => theme::Button::icon(theme::Icon::Close)
                .small()
                .kind(theme::Kind::Ghost)
                .accessible_label("Dismiss message")
                .tooltip("Dismiss message"),
        }
    }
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

    pub(super) fn reset_overruns(&mut self) {
        self.overrun_baseline = self.seen_overruns;
        self.overrun_flash = 0.;
    }

    pub(super) fn overruns_since_reset(&self) -> u64 {
        self.seen_overruns.saturating_sub(self.overrun_baseline)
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

    /// Export messages refer to the latest completed export only. Its
    /// result replaces the previous export warning, not unrelated notices.
    pub(super) fn clear_export_gap_status(&mut self) {
        self.status_bar
            .errors
            .retain(|message| !message.starts_with("Exported with gaps:"));
    }

    /// Takes back an error that no longer holds.
    pub(super) fn withdraw_error(&mut self, msg: &str) {
        self.status_bar.errors.retain(|existing| existing != msg);
    }

    /// Like [`Self::set_status`] for info messages, but the status pill
    /// offers an inline Undo button for this message.
    pub(super) fn set_undoable_status(&mut self, msg: impl Into<String>, ui_time: f64) {
        self.status_bar.info = Some((msg.into(), ui_time));
        self.status_bar.info_undoable = true;
    }

    /// Tells the user what this frame's edits did to linked phrases, after
    /// the message of the edit itself when it has one.
    pub(super) fn report_phrase_news(&mut self, ui_time: f64) {
        let Some(news) = self.edits.take_phrase_news().message() else {
            return;
        };
        match &mut self.status_bar.info {
            Some((message, at)) if *at == ui_time => {
                message.push_str(" · ");
                message.push_str(&news);
            }
            _ => self.set_undoable_status(news, ui_time),
        }
    }

    /// Status-pill state: `(message, allow_undo)`. Errors win over info
    /// and never offer Undo.
    #[cfg(test)]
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
                    .fill(theme::palette::bg0())
                    .inner_margin(egui::Margin::symmetric(10, 0)),
            )
            .show(ui, |ui| {
                use theme::{palette, role};
                // A soloed track is named here, in the status bar's fixed row, so the
                // reason for silence is always on screen and showing it never moves
                // the button that caused it.
                let solo_label = solo_summary(&self.project);
                let collecting = self.collect_progress();
                let reserve = if solo_label.is_some() { 150.0 } else { 0.0 }
                    + if collecting.is_some() { 150.0 } else { 0.0 };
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
                        let is_warning = is_error && message.starts_with("Exported with gaps:");
                        let warning = ui.visuals().warn_fg_color;
                        egui::Frame::new()
                            .fill(if is_warning {
                                palette::bg2()
                            } else if is_error {
                                role::DANGER_CONTAINER
                            } else {
                                palette::bg2()
                            })
                            .stroke(if is_warning {
                                egui::Stroke::new(1.0, warning.gamma_multiply(0.5))
                            } else if is_error {
                                egui::Stroke::new(1.0, role::DANGER.gamma_multiply(0.5))
                            } else {
                                egui::Stroke::NONE
                            })
                            .corner_radius(crate::theme::radius::MD)
                            .inner_margin(egui::Margin::symmetric(8, 1))
                            .show(ui, |ui| {
                                ui.spacing_mut().button_padding = egui::vec2(6.0, 0.0);
                                let actions = self.message_actions(ui.ctx(), &message, is_error);
                                // Unified pill (UX 1.4): multi-error count and
                                // the Undo affordance for undoable edits live
                                // here — the transport bar no longer duplicates
                                // the toast.
                                let error_count = self.status_bar.errors.len();
                                let count = (error_count > 1).then(|| error_count.to_string());
                                // The message gives way to its own buttons.
                                let gap = ui.spacing().item_spacing.x;
                                let tail = actions
                                    .iter()
                                    .map(|action| action.button().width(ui) + gap)
                                    .chain(count.iter().map(|c| theme::badge_width(ui, c) + gap))
                                    .sum::<f32>();
                                // Reserve room for the DSP/device readout on the
                                // right so a long message truncates instead of
                                // overlapping it. Set on the frame's child ui so
                                // it cannot shrink the outer row's layout area.
                                let room = ui.available_width();
                                ui.set_max_width(
                                    (room - 380.0 - reserve)
                                        .clamp(160.0, 560.0)
                                        .max(tail + MIN_MESSAGE)
                                        .min(room),
                                );
                                theme::status_dot(
                                    ui,
                                    if is_warning {
                                        warning
                                    } else if is_error {
                                        role::DANGER
                                    } else {
                                        role::accent()
                                    },
                                );
                                let text_width = (ui.available_width() - tail).max(0.0);
                                ui.scope(|ui| {
                                    ui.set_max_width(text_width);
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(&message).size(12.0).color(
                                                if is_warning {
                                                    warning
                                                } else if is_error {
                                                    role::ON_DANGER_CONTAINER
                                                } else {
                                                    palette::text_muted()
                                                },
                                            ),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(&message);
                                });
                                if let Some(count) = &count {
                                    theme::badge(ui, count, role::DANGER);
                                }
                                for action in actions {
                                    if ui.add(action.button()).clicked() {
                                        self.run_message_action(action, ui_time);
                                    }
                                }
                            });
                    } else if let Some(hint) = self.status_bar.hover_hint {
                        ui.label(
                            egui::RichText::new(hint)
                                .size(12.0)
                                .color(palette::text_faint()),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // At high zoom reserve the remaining space for controls,
                        // not device text that would paint over Dismiss and Undo.
                        if ui.available_width() > 280.0 + reserve {
                            self.draw_output_detail(ui);
                        }
                        if self.media_loader.is_loading() {
                            // The default size is as tall as the bar itself.
                            let spinner = ui
                                .add(egui::Spinner::new().size(LOADING_SPINNER))
                                .on_hover_text("Loading audio");
                            spinner.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::Role::ProgressIndicator,
                                    true,
                                    "Loading audio",
                                )
                            });
                        }
                        if let Some(progress) = collecting {
                            ui.add_space(10.0);
                            let label = format!("Collecting {:.0}%", progress * 100.0);
                            if ui
                                .add(
                                    theme::Button::new(label)
                                        .small()
                                        .pill()
                                        .with_icon(theme::Icon::Close)
                                        .accessible_label("Cancel Collect All")
                                        .tooltip(
                                            "Copying media into the song's folder. \
                                             Click to cancel",
                                        ),
                                )
                                .clicked()
                            {
                                self.cancel_collecting();
                            }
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
                                    .size(12.0)
                                    .color(palette::text_muted()),
                                )
                                .on_hover_text("Export in progress");
                            }
                        }
                        if self.audio.host.is_some() {
                            ui.add_space(10.0);
                            let overloads = self.status_bar.overruns_since_reset();
                            let dsp_resp = dsp_meter(
                                ui,
                                self.status_bar.dsp_load,
                                overloads,
                                self.status_bar.overrun_flash > 0.0,
                            );
                            if dsp_resp.clicked() {
                                self.reliability.open = true;
                            }
                        } else if ui
                            .add(
                                theme::Button::new("Offline")
                                    .small()
                                    .tooltip("Open session reliability"),
                            )
                            .clicked()
                        {
                            self.reliability.open = true;
                        }
                        let solo_shown = ui.ctx().animate_bool_with_time(
                            egui::Id::unique("status_solo_shown"),
                            solo_label.is_some(),
                            crate::motion::duration(ui.ctx(), 0.16),
                        );
                        if let Some((label, accessible)) = &solo_label {
                            ui.add_space(10.0);
                            let clear = ui
                                .scope(|ui| {
                                    ui.multiply_opacity(solo_shown.max(0.05));
                                    ui.add(
                                        theme::Button::new(label.as_str())
                                            .small()
                                            .pill()
                                            .toggled(true, role::SOLO, theme::OnStyle::Tint)
                                            .with_icon(theme::Icon::Close)
                                            .accessible_label(accessible.as_str())
                                            .tooltip("Clear Solo: every track plays again"),
                                    )
                                })
                                .inner;
                            if clear.clicked() {
                                self.run_command(crate::CommandId::ClearSolo, ui.ctx(), ui_time);
                            }
                        }
                        if self.recording.live_input.is_some() {
                            ui.add_space(10.0);
                            input_meter(ui, self.recording.input_level);
                        }
                        if ui.available_width() > 200.
                            && let Some(summary) = self.selection_summary()
                        {
                            ui.add_space(14.0);
                            ui.label(
                                egui::RichText::new(summary)
                                    .size(12.0)
                                    .color(palette::text_muted()),
                            );
                        }
                    });
                });
            });
    }

    /// The buttons a status message offers, in order. Dismiss is always last.
    fn message_actions(
        &self,
        ctx: &egui::Context,
        message: &str,
        is_error: bool,
    ) -> Vec<MessageAction> {
        // Route to Audio & MIDI Settings when there is no output, or when
        // the input failed to open (the error text alone is a dead end).
        // The same setup action is always in the header.
        let set_up_audio = ctx.content_rect().width() >= 560.
            && (self.audio.host.is_none() || message.starts_with("Can't open the audio input"));
        [
            (
                MessageAction::Undo,
                !is_error && self.status_bar.info_undoable && self.edits.can_undo(),
            ),
            (
                MessageAction::ShowInFolder,
                message.starts_with("Exported "),
            ),
            (MessageAction::Locate, message.contains("missing")),
            (MessageAction::SetUpAudio, set_up_audio),
            (MessageAction::Dismiss, true),
        ]
        .into_iter()
        .filter_map(|(action, offered)| offered.then_some(action))
        .collect()
    }

    fn run_message_action(&mut self, action: MessageAction, ui_time: f64) {
        match action {
            MessageAction::Undo => {
                self.clear_toast();
                self.perform_undo(ui_time);
            }
            MessageAction::ShowInFolder => self.show_export_folder(ui_time),
            MessageAction::Locate => self.files.show_missing_media = true,
            MessageAction::SetUpAudio => self.layout.show_audio_settings = true,
            MessageAction::Dismiss => {
                if self.status_bar.errors.pop().is_none() {
                    self.status_bar.info = None;
                }
            }
        }
    }

    fn draw_output_detail(&self, ui: &mut egui::Ui) {
        use theme::{palette, role};
        let detail = self.audio.host.as_ref().map_or_else(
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
        // Bounded budget: in a right-to-left layout an unsized
        // truncating label claims the whole row width and pushes
        // the DSP meter left over the message pill. Fit the text
        // when the row has room (a maximized window) and fall
        // back to 240 pt on narrow ones.
        let text_width = ui
            .painter()
            .layout_no_wrap(
                detail.clone(),
                egui::FontId::proportional(12.0),
                palette::text_faint(),
            )
            .size()
            .x
            + 2.0;
        let budget = (ui.available_width() - 280.0).max(240.0);
        ui.add_sized(
            [
                text_width.clamp(120.0, budget),
                ui.spacing().interact_size.y,
            ],
            egui::Label::new(
                egui::RichText::new(&detail)
                    .size(12.0)
                    .color(palette::text_faint()),
            )
            .truncate(),
        )
        .on_hover_text(detail);
        theme::status_dot(
            ui,
            if self.audio.host.is_some() {
                role::ONLINE
            } else {
                role::DANGER
            },
        );
    }

    /// Status-bar summary of what is selected in the focused editor, and how
    /// many clips an edit to it changes.
    fn selection_summary(&self) -> Option<String> {
        let copies = match self.selected_clip {
            Some(SelectedClip::Midi(id)) if self.focus.editor != EditorFocus::Mixer => {
                self.project.linked_copies(id).len()
            }
            _ => 0,
        };
        let summary = self.selected_items();
        if copies == 0 {
            return summary;
        }
        let phrase = format!("linked phrase, {copies} copies");
        Some(summary.map_or(phrase.clone(), |summary| format!("{summary} · {phrase}")))
    }

    fn selected_items(&self) -> Option<String> {
        let notes = match self.focus.editor {
            EditorFocus::PianoRoll => self.piano_roll.selection_summary(&self.project),
            EditorFocus::Mixer => return None,
            EditorFocus::Devices => None,
            EditorFocus::Timeline => None,
        };
        notes.or_else(|| {
            let selection = &self.timeline.selection;
            let (start, end) = clipboard::group_span(&self.project, selection)?;
            let meter = self.project.signature_map();
            let bars = meter.bars_at(end) - meter.bars_at(start);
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

/// "Solo · Bass" (shortened to fit) and its spoken Clear Solo label, when any
/// non-return track is soloed.
fn solo_summary(project: &daw_core::Project) -> Option<(String, String)> {
    let mut solos = project.tracks.iter().filter(|t| t.solo && !t.is_return());
    let first = solos.next()?;
    Some(match solos.count() {
        0 => {
            let name: String = if first.name.chars().count() > 14 {
                first.name.chars().take(13).chain(['…']).collect()
            } else {
                first.name.clone()
            };
            (
                format!("Solo · {name}"),
                format!("Clear solo on {}", first.name),
            )
        }
        n => (
            format!("Solo · {} tracks", n + 1),
            format!("Clear solo on {} tracks", n + 1),
        ),
    })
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
        palette::text_faint(),
    );
    let bar = egui::Rect::from_min_size(
        egui::pos2(rect.left() + 18.0, y - 3.0),
        egui::vec2(62.0, 6.0),
    );
    painter.rect_filled(bar, 2.0, palette::bg3());
    // The same dB taper as the mixer's faders and meters.
    let fill = crate::mixer::level_position(db);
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
/// Clicking opens the session reliability window.
fn dsp_meter(ui: &mut egui::Ui, load: f32, overloads: u64, flash: bool) -> egui::Response {
    use theme::{palette, role};
    let font = egui::FontId::monospace(10.5);
    let load_text = format!("{:.0}%", (load * 100.).min(999.));
    let count = overloads.min(999).to_string();
    // Reserve a full three digits, keeping the control stationary as load varies.
    let width_of = |text: &str| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font.clone(), palette::text_muted())
            .size()
            .x
    };
    let load_width = width_of("999%").max(width_of(&load_text));
    let width = 59.
        + load_width
        + if overloads > 0 {
            22. + width_of("999")
        } else {
            0.
        };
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
        palette::text_faint(),
    );
    let bar = egui::Rect::from_min_size(
        egui::pos2(rect.left() + 26.0, y - 3.0),
        egui::vec2(28.0, 6.0),
    );
    painter.rect_filled(bar, 2.0, palette::bg3());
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
        load_text,
        egui::FontId::monospace(10.5),
        palette::text_muted(),
    );
    if overloads > 0 {
        let warn = if flash { role::DANGER } else { role::SOLO };
        let at = egui::pos2(bar.right() + 5. + load_width + 11., y);
        theme::paint_icon(painter, theme::Icon::Alert, at, 11.0, warn);
        painter.text(
            egui::pos2(at.x + 8.0, y),
            egui::Align2::LEFT_CENTER,
            count,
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
         Overloads since cleared: {overloads}. Click for session reliability.",
        load * 100.0
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overload_icon_fits_between_three_digit_readouts() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut frame = ctx.run_ui(Default::default(), |ui| {
            dsp_meter(ui, 9.99, 999, true);
        });
        frame.textures_delta.clear();
        let bounds = |text: &str| {
            frame
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == text => {
                        Some(t.visual_bounding_rect())
                    }
                    _ => None,
                })
                .unwrap()
        };
        assert!(bounds("999").left() - bounds("999%").right() >= 11.);
    }

    #[test]
    fn device_error_takes_priority_over_undoable_info() {
        let mut app = DawApp::new();
        app.set_status("Audio device failed to start", true, 0.0);
        app.set_undoable_status("Deleted clip", 1.0);
        assert_eq!(
            app.toast_state(),
            (Some("Audio device failed to start".to_owned()), false)
        );
    }

    #[test]
    fn undoable_toast_offers_undo_and_perform_undo_restores() {
        let mut app = DawApp::new();
        let before = app.project.clone();
        let original_name = app.project.tracks[0].name.clone();
        app.project.tracks[0].name = "Changed".to_owned();
        assert!(app.commit_edit(&before, crate::edit::Sync::NONE));
        app.set_undoable_status("Deleted clip", 1.0);
        let (message, allow_undo) = app.toast_state();
        assert_eq!(message.as_deref(), Some("Deleted clip"));
        assert!(allow_undo, "toast must allow Undo for an undoable edit");
        assert!(app.edits.can_undo());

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
        let mut app = DawApp::new();
        app.set_status("Just so you know", false, 1.0);
        let (message, allow_undo) = app.toast_state();
        assert_eq!(message.as_deref(), Some("Just so you know"));
        assert!(!allow_undo);
    }
}
