//! Transport bar UI: Play/Stop, BPM slider, loop toggle & range, click-to-seek strip,
//! and live bar/beat/tick playhead readout bound directly to `Project::transport`.

use crate::engine_commands::EngineCommands;
use daw_core::{
    Command, MAX_BPM, MIN_BPM, TelemetrySnapshot, TimeSignature, TransportState,
    tick_to_musical_position,
};
use eframe::egui;

/// Recording display & control options passed into [`TransportBar::ui`].
pub struct TransportRecordUi<'a> {
    pub recording: bool,
    pub count_in_label: Option<&'a str>,
    pub count_in_bars: &'a mut u8,
    pub metronome_enabled: &'a mut bool,
    pub metronome_gain: &'a mut f32,
}

/// Action and undo-tracking signals returned by [`TransportBar::ui`].
#[derive(Debug, Default, Clone, Copy)]
pub struct TransportOutput {
    pub panic_requested: bool,
    pub gesture_active: bool,
    pub discrete_edited: bool,
    pub overview_tick: Option<u64>,
    pub stopped: bool,
    pub record_toggled: bool,
    pub open_audio_settings: bool,
    pub metronome_changed: bool,
}

/// Transient UI state for the DAW transport bar (canonical settings live in `TransportState`).
pub struct TransportBar {
    pub playhead_sample: u64,
    pub playhead_tick: u64,
    pub sample_rate: u32,
    pending_seek_generation: u64,
    requested_playing: Option<bool>,
    last_seek_tick: Option<u64>,
    /// Recent tap-tempo presses (`ui` time, seconds).
    taps: Vec<f64>,
}

impl Default for TransportBar {
    fn default() -> Self {
        Self {
            playhead_sample: 0,
            playhead_tick: 0,
            sample_rate: 48_000,
            pending_seek_generation: 0,
            requested_playing: None,
            last_seek_tick: None,
            taps: Vec::new(),
        }
    }
}

/// Meters offered in the time-signature menu.
const TIME_SIGNATURES: [(u8, u8); 8] = [
    (2, 4),
    (3, 4),
    (4, 4),
    (5, 4),
    (6, 8),
    (7, 8),
    (9, 8),
    (12, 8),
];

/// Tempo from tap times: the average of the last (up to) four intervals, or `None`
/// until there are two taps.
pub(crate) fn tap_tempo(taps: &[f64]) -> Option<f64> {
    let recent = &taps[taps.len().saturating_sub(5)..];
    if recent.len() < 2 {
        return None;
    }
    let span = recent[recent.len() - 1] - recent[0];
    let interval = span / (recent.len() - 1) as f64;
    (interval > 0.0).then(|| (60.0 / interval).clamp(MIN_BPM, MAX_BPM))
}

impl TransportBar {
    /// Updates engine-owned runtime playhead fields from atomic telemetry.
    ///
    /// Uses the engine's acknowledged playback state and ignores stale positions during seeks.
    pub fn sync_from_telemetry(
        &mut self,
        telemetry: &TelemetrySnapshot,
        transport: &mut TransportState,
    ) {
        self.sample_rate = telemetry.sample_rate.max(1);
        if telemetry.applied_seek_generation >= self.pending_seek_generation {
            self.playhead_sample = telemetry.playhead_sample;
            self.playhead_tick = telemetry.playhead_tick;
            transport.playhead_tick = telemetry.playhead_tick;
            transport.playing = telemetry.playing;
            self.requested_playing = None;
        }
    }

    /// Resets transient seek generation tracking when restarting the audio stream.
    pub fn reset_stream_state(&mut self, sample_rate: u32) {
        self.sample_rate = sample_rate.max(1);
        self.playhead_sample = 0;
        self.playhead_tick = 0;
        self.pending_seek_generation = 0;
        self.requested_playing = None;
        self.last_seek_tick = None;
    }

    /// Emits a generation-tagged `Command::SeekTick` and immediately updates UI playhead state.
    pub fn issue_seek_tick(
        &mut self,
        tick: u64,
        transport: &mut TransportState,
        cmd_tx: Option<&mut EngineCommands>,
    ) {
        self.playhead_tick = tick;
        transport.playhead_tick = tick;
        if let Some(tx) = cmd_tx {
            self.pending_seek_generation = self.pending_seek_generation.saturating_add(1);
            tx.send(Command::SeekTick {
                tick,
                generation: self.pending_seek_generation,
            });
        }
    }

    /// Toggles Play/Pause and dispatches the command to the audio engine.
    pub fn toggle_play(
        &mut self,
        transport: &mut TransportState,
        cmd_tx: Option<&mut EngineCommands>,
    ) {
        if let Some(tx) = cmd_tx {
            let playing = !self.requested_playing.unwrap_or(transport.playing);
            self.requested_playing = Some(playing);
            self.pending_seek_generation = self.pending_seek_generation.saturating_add(1);
            tx.send(Command::SetPlayingAcknowledged {
                playing,
                generation: self.pending_seek_generation,
            });
        }
    }

    /// Stops playback and rewinds the playhead to loop start (or 0) with a monotonic generation.
    pub fn stop_and_rewind(
        &mut self,
        transport: &mut TransportState,
        cmd_tx: Option<&mut EngineCommands>,
    ) {
        let target_tick = if transport.loop_region.enabled {
            transport.loop_region.start_tick
        } else {
            0
        };
        self.playhead_tick = target_tick;
        transport.playhead_tick = target_tick;
        if let Some(tx) = cmd_tx {
            self.requested_playing = Some(false);
            self.pending_seek_generation = self.pending_seek_generation.saturating_add(1);
            tx.send(Command::StopAndRewind {
                generation: self.pending_seek_generation,
            });
        } else {
            transport.playing = false;
        }
    }

    /// Renders transport controls and live playhead readout bound directly to `transport`.
    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        transport: &mut TransportState,
        total_display_bars: u32,
        viewport: Option<(u64, u64)>,
        record: TransportRecordUi<'_>,
        mut cmd_tx: Option<&mut EngineCommands>,
    ) -> TransportOutput {
        let mut out = TransportOutput::default();
        let sig = transport.time_signature;
        let ticks_per_bar = sig.ticks_per_bar().max(1);
        let max_bars = total_display_bars.max(4);
        let recording = record.recording || record.count_in_label.is_some();

        ui.horizontal_wrapped(|ui| {
            let play_label = match self.requested_playing {
                Some(true) => "Starting…",
                Some(false) => "Pausing…",
                None if transport.playing => "Pause",
                None => "Play",
            };
            let play_btn = egui::Button::new(egui::RichText::new(play_label).strong().color(
                if transport.playing {
                    egui::Color32::from_rgb(20, 24, 28)
                } else {
                    egui::Color32::WHITE
                },
            ))
            .fill(if transport.playing {
                egui::Color32::from_rgb(94, 214, 134)
            } else {
                egui::Color32::from_rgb(56, 70, 86)
            });

            if ui
                .add_enabled(
                    cmd_tx.is_some() && !recording,
                    play_btn.min_size(egui::vec2(68.0, 28.0)),
                )
                .on_disabled_hover_text("Select an audio output in Audio & MIDI Settings")
                .clicked()
            {
                self.toggle_play(transport, cmd_tx.as_deref_mut());
            }

            if cmd_tx.is_none()
                && ui
                    .add_sized([124.0, 28.0], egui::Button::new("Set Up Audio…"))
                    .on_hover_text("Choose an audio output device to enable playback")
                    .clicked()
            {
                out.open_audio_settings = true;
            }

            if ui
                .add_sized([54.0, 28.0], egui::Button::new("Stop"))
                .clicked()
            {
                out.stopped = true;
            }

            let rec_label = record.count_in_label.unwrap_or(if record.recording {
                "● Stop Rec"
            } else {
                "● Rec"
            });
            let rec_fill = if record.recording {
                egui::Color32::from_rgb(220, 56, 56)
            } else if record.count_in_label.is_some() {
                egui::Color32::from_rgb(224, 156, 48)
            } else {
                egui::Color32::from_rgb(76, 42, 46)
            };
            let rec_btn = egui::Button::new(
                egui::RichText::new(rec_label)
                    .strong()
                    .color(egui::Color32::WHITE),
            )
            .fill(rec_fill);
            if ui
                .add_enabled(cmd_tx.is_some(), rec_btn.min_size(egui::vec2(64.0, 28.0)))
                .on_hover_text("Record MIDI onto the armed track")
                .on_disabled_hover_text("Select an audio output before recording")
                .clicked()
            {
                out.record_toggled = true;
            }

            let count_in_text = match *record.count_in_bars {
                0 => "No Count-in",
                1 => "1 Bar Count-in",
                _ => "2 Bar Count-in",
            };
            egui::ComboBox::from_id_salt("transport_count_in")
                .selected_text(count_in_text)
                .width(96.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(record.count_in_bars, 0, "No Count-in");
                    ui.selectable_value(record.count_in_bars, 1, "1 Bar Count-in");
                    ui.selectable_value(record.count_in_bars, 2, "2 Bar Count-in");
                });

            let click_on = *record.metronome_enabled;
            let click_btn = egui::Button::new(egui::RichText::new("Click").color(if click_on {
                egui::Color32::from_rgb(20, 24, 28)
            } else {
                egui::Color32::LIGHT_GRAY
            }))
            .fill(if click_on {
                egui::Color32::from_rgb(250, 194, 72)
            } else {
                egui::Color32::from_rgb(48, 54, 64)
            });
            let click_resp = ui
                .add(click_btn.min_size(egui::vec2(52.0, 28.0)))
                .on_hover_text(
                    "Metronome during playback and recording (count-in always clicks).\nRight-click for level.",
                );
            if click_resp.clicked() {
                *record.metronome_enabled = !*record.metronome_enabled;
                out.metronome_changed = true;
            }
            click_resp.context_menu(|ui| {
                let mut percent = *record.metronome_gain * 100.0;
                if ui
                    .add(
                        egui::Slider::new(&mut percent, 0.0..=100.0)
                            .suffix("%")
                            .fixed_decimals(0)
                            .text("Click level"),
                    )
                    .changed()
                {
                    *record.metronome_gain = percent / 100.0;
                    out.metronome_changed = true;
                }
            });

            if ui
                .add_sized([54.0, 28.0], egui::Button::new("Panic"))
                .on_hover_text("Release all active voices (Esc)")
                .clicked()
            {
                out.panic_requested = true;
            }

            ui.separator();

            // Live Bar:Beat:Tick readout derived directly from `self.playhead_tick`.
            let pos = tick_to_musical_position(self.playhead_tick, sig);
            egui::Frame::new()
                .fill(egui::Color32::from_rgb(22, 26, 33))
                .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(55, 65, 81)))
                .corner_radius(4.0)
                .inner_margin(egui::Margin::symmetric(10, 4))
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(format!("{pos}"))
                            .monospace()
                            .size(16.0)
                            .strong()
                            .color(egui::Color32::from_rgb(132, 226, 255)),
                    );
                });

            ui.separator();

            // Tempo: drag or type, or tap.
            let bpm_resp = ui
                .add(
                    egui::DragValue::new(&mut transport.bpm)
                        .range(MIN_BPM..=MAX_BPM)
                        .speed(0.2)
                        .fixed_decimals(1)
                        .suffix(" BPM"),
                )
                .on_hover_text("Drag or click to type a tempo");
            if bpm_resp.changed()
                && let Some(tx) = cmd_tx.as_deref_mut()
            {
                tx.send(Command::SetBpm(transport.bpm));
            }
            if bpm_resp.dragged() {
                out.gesture_active = true;
            } else if bpm_resp.changed() {
                out.discrete_edited = true;
            }
            let now = ui.input(|i| i.time);
            if ui
                .add(egui::Button::new("Tap").min_size(egui::vec2(36.0, 26.0)))
                .on_hover_text("Tap in time (2+ taps) to set the tempo")
                .clicked()
            {
                if self.taps.last().is_some_and(|&last| now - last > 2.0) {
                    self.taps.clear();
                }
                self.taps.push(now);
                if self.taps.len() > 8 {
                    self.taps.remove(0);
                }
                if let Some(bpm) = tap_tempo(&self.taps) {
                    transport.bpm = (bpm * 10.0).round() / 10.0;
                    if let Some(tx) = cmd_tx.as_deref_mut() {
                        tx.send(Command::SetBpm(transport.bpm));
                    }
                    out.discrete_edited = true;
                }
            }

            // Time signature.
            let current = transport.time_signature;
            let mut chosen = None;
            egui::ComboBox::from_id_salt("transport_time_signature")
                .selected_text(format!("{}/{}", current.numerator, current.denominator))
                .width(52.0)
                .show_ui(ui, |ui| {
                    for (numerator, denominator) in TIME_SIGNATURES {
                        let signature = TimeSignature {
                            numerator,
                            denominator,
                        };
                        if ui
                            .selectable_label(signature == current, format!("{numerator}/{denominator}"))
                            .clicked()
                            && signature != current
                        {
                            chosen = Some(signature);
                        }
                    }
                })
                .response
                .on_hover_text("Time signature");
            if let Some(signature) = chosen {
                transport.time_signature = signature;
                if let Some(tx) = cmd_tx.as_deref_mut() {
                    tx.send(Command::SetTimeSignature(signature));
                }
                out.discrete_edited = true;
            }

            ui.separator();

            // Loop toggle and dynamic bar range selector.
            let loop_btn = egui::Button::new(egui::RichText::new("Loop").color(
                if transport.loop_region.enabled {
                    egui::Color32::from_rgb(20, 24, 28)
                } else {
                    egui::Color32::LIGHT_GRAY
                },
            ))
            .fill(if transport.loop_region.enabled {
                egui::Color32::from_rgb(250, 194, 72)
            } else {
                egui::Color32::from_rgb(48, 54, 64)
            });

            if ui
                .add_enabled(!recording, loop_btn.min_size(egui::vec2(58.0, 26.0)))
                .clicked()
            {
                transport.loop_region.enabled = !transport.loop_region.enabled;
                if let Some(tx) = cmd_tx.as_deref_mut() {
                    tx.send(Command::SetLoopEnabled(transport.loop_region.enabled));
                }
                out.discrete_edited = true;
            }

            let mut start_bar =
                ((transport.loop_region.start_tick / ticks_per_bar) as u32 + 1).clamp(1, max_bars);
            let mut end_bar = (transport.loop_region.end_tick.div_ceil(ticks_per_bar) as u32)
                .clamp(start_bar, max_bars);

            let mut loop_range_changed = false;
            ui.label("Bars");
            let start_resp = ui.add(
                egui::DragValue::new(&mut start_bar)
                    .range(1..=max_bars)
                    .speed(0.1),
            );
            loop_range_changed |= start_resp.changed();
            ui.label("..");
            let end_resp = ui.add(
                egui::DragValue::new(&mut end_bar)
                    .range(1..=max_bars)
                    .speed(0.1),
            );
            loop_range_changed |= end_resp.changed();

            if start_resp.dragged()
                || start_resp.is_pointer_button_down_on()
                || end_resp.dragged()
                || end_resp.is_pointer_button_down_on()
            {
                out.gesture_active = true;
            } else if loop_range_changed {
                out.discrete_edited = true;
            }

            if loop_range_changed {
                if end_bar < start_bar {
                    end_bar = start_bar;
                }
                let start_tick = u64::from(start_bar - 1) * ticks_per_bar;
                let end_tick = u64::from(end_bar) * ticks_per_bar;
                transport.loop_region.start_tick = start_tick;
                transport.loop_region.end_tick = end_tick;
                if let Some(tx) = cmd_tx.as_deref_mut() {
                    tx.send(Command::SetLoopRange {
                        start_tick,
                        end_tick,
                    });
                }
            }
        });

        // Interactive bar progress & click-to-seek strip.
        ui.add_space(4.0);
        out.overview_tick = self.draw_bar_progress(
            ui,
            transport,
            max_bars,
            viewport,
            if recording || out.stopped {
                None
            } else {
                cmd_tx
            },
        );
        out
    }

    fn draw_bar_progress(
        &mut self,
        ui: &mut egui::Ui,
        transport: &mut TransportState,
        total_display_bars: u32,
        viewport: Option<(u64, u64)>,
        cmd_tx: Option<&mut EngineCommands>,
    ) -> Option<u64> {
        let sig = transport.time_signature;
        let ticks_per_bar = sig.ticks_per_bar().max(1);
        let total_ticks = u64::from(total_display_bars.max(4)) * ticks_per_bar;
        let desired_size = egui::vec2(ui.available_width().max(120.0), 18.0);
        let (rect, resp) = ui.allocate_exact_size(desired_size, egui::Sense::click_and_drag());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Song overview"));
        let mut navigate_to = None;

        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }

        if (resp.clicked() || resp.dragged())
            && let Some(pointer_pos) = resp.interact_pointer_pos()
            && crate::editor_shortcuts_allowed(ui.ctx())
        {
            let frac = ((pointer_pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
            let seek_tick = (f64::from(frac) * (total_ticks as f64)).round() as u64;
            if resp.clicked() || resp.drag_started() || self.last_seek_tick != Some(seek_tick) {
                self.last_seek_tick = Some(seek_tick);
                navigate_to = Some(seek_tick);
                // A plain click seeks. Dragging the overview pans the arranger.
                if resp.clicked() {
                    self.issue_seek_tick(seek_tick, transport, cmd_tx);
                }
            }
        } else if !resp.dragged() {
            self.last_seek_tick = None;
        }

        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 3.0, egui::Color32::from_rgb(24, 28, 35));

        let total_f = total_ticks as f32;

        // Loop region highlight.
        if transport.loop_region.enabled && transport.loop_region.is_valid() {
            let start_frac = (transport.loop_region.start_tick.min(total_ticks) as f32) / total_f;
            let end_frac = (transport.loop_region.end_tick.min(total_ticks) as f32) / total_f;
            let loop_rect = egui::Rect::from_min_max(
                egui::pos2(rect.left() + rect.width() * start_frac, rect.top()),
                egui::pos2(rect.left() + rect.width() * end_frac, rect.bottom()),
            );
            painter.rect_filled(
                loop_rect,
                2.0,
                egui::Color32::from_rgba_unmultiplied(250, 194, 72, 36),
            );
            painter.rect_stroke(
                loop_rect,
                2.0,
                egui::Stroke::new(
                    1.0,
                    egui::Color32::from_rgba_unmultiplied(250, 194, 72, 140),
                ),
                egui::StrokeKind::Inside,
            );
        }

        // Beat & bar grid ticks across the full project extent.
        let beats_per_bar = u64::from(sig.numerator.max(1));
        let total_beats = u64::from(total_display_bars.max(4)) * beats_per_bar;
        let min_label_spacing = 56.0;
        let label_count = (rect.width() / min_label_spacing).max(1.0) as u64;
        let bar_step = u64::from(total_display_bars)
            .div_ceil(label_count)
            .max(1)
            .next_power_of_two();
        let beat_step = if rect.width() / total_beats as f32 >= 8.0 {
            1
        } else {
            beats_per_bar * bar_step
        };
        for beat in (0..=total_beats).step_by(beat_step as usize) {
            let x = rect.left() + rect.width() * (beat as f32 / total_beats as f32);
            let is_bar = beat.is_multiple_of(beats_per_bar);
            let color = if is_bar {
                egui::Color32::from_rgb(95, 110, 130)
            } else {
                egui::Color32::from_rgb(46, 54, 68)
            };
            painter.line_segment(
                [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
                egui::Stroke::new(if is_bar { 1.5 } else { 1.0 }, color),
            );
            if is_bar && beat < total_beats && (beat / beats_per_bar).is_multiple_of(bar_step) {
                let bar_num = beat / beats_per_bar + 1;
                painter.text(
                    egui::pos2(x + 4.0, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    format!("Bar {bar_num}"),
                    egui::FontId::proportional(10.0),
                    egui::Color32::from_rgb(170, 182, 198),
                );
            }
        }

        // Playhead needle: only wrap when loop is enabled; clamp past end otherwise.
        let (needle_tick, past_end) = if transport.loop_region.enabled {
            (self.playhead_tick % total_ticks.max(1), false)
        } else {
            (
                self.playhead_tick.min(total_ticks),
                self.playhead_tick > total_ticks,
            )
        };
        let playhead_x = rect.left() + rect.width() * ((needle_tick as f32) / total_f);
        if let Some((start, end)) = viewport {
            let x =
                |tick: u64| rect.left() + rect.width() * (tick.min(total_ticks) as f32 / total_f);
            let visible = egui::Rect::from_min_max(
                egui::pos2(x(start), rect.top()),
                egui::pos2(x(end).max(x(start) + 1.0).min(rect.right()), rect.bottom()),
            );
            if visible.is_positive() {
                painter.rect_stroke(
                    visible,
                    2.0,
                    egui::Stroke::new(1.0, egui::Color32::from_rgb(136, 178, 205)),
                    egui::StrokeKind::Inside,
                );
            }
        }
        let needle_color = if past_end {
            egui::Color32::from_rgb(250, 194, 72)
        } else {
            egui::Color32::from_rgb(110, 232, 255)
        };
        painter.line_segment(
            [
                egui::pos2(playhead_x, rect.top()),
                egui::pos2(playhead_x, rect.bottom()),
            ],
            egui::Stroke::new(2.0, needle_color),
        );
        navigate_to
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tap_tempo_averages_recent_intervals() {
        assert_eq!(tap_tempo(&[1.0]), None);
        assert_eq!(tap_tempo(&[1.0, 1.5]), Some(120.0));
        // Uses the last five taps (four intervals) only.
        let taps = [0.0, 3.0, 3.5, 4.0, 4.5, 5.0];
        assert_eq!(tap_tempo(&taps), Some(120.0));
        assert_eq!(tap_tempo(&[0.0, 10.0]), Some(MIN_BPM));
    }
}
