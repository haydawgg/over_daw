//! Multi-track Mixer view with vertical channel strips, volume faders with 0 dB unity mark,
//! pan sliders, click-free Mute/Solo toggles, per-track low-pass filter, master delay,
//! and stereo peak meters with peak hold and persistent clipping indicators.

use std::collections::HashMap;

use daw_core::{Command, Project, TelemetrySnapshot};
use eframe::egui;

const PEAK_HOLD_SECS: f32 = 1.2;
const CLIP_THRESHOLD: f32 = 0.999;

/// Commands and undo-tracking signals returned by [`MixerView::ui`].
#[derive(Debug, Default)]
pub struct MixerOutput {
    pub commands: Vec<Command>,
    pub gesture_active: bool,
    pub discrete_edited: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct StereoMeterState {
    peak_l: f32,
    peak_r: f32,
    hold_l: f32,
    hold_r: f32,
    hold_timer_l: f32,
    hold_timer_r: f32,
    clipped: bool,
}

impl StereoMeterState {
    fn decay(&mut self, dt_secs: f32) {
        let peak_decay = (-dt_secs / 0.12).exp();
        self.peak_l *= peak_decay;
        self.peak_r *= peak_decay;

        let hold_decay = (-dt_secs / 0.45).exp();
        if self.hold_timer_l > 0.0 {
            self.hold_timer_l = (self.hold_timer_l - dt_secs).max(0.0);
        } else {
            self.hold_l = (self.hold_l * hold_decay).max(self.peak_l);
        }
        if self.hold_timer_r > 0.0 {
            self.hold_timer_r = (self.hold_timer_r - dt_secs).max(0.0);
        } else {
            self.hold_r = (self.hold_r * hold_decay).max(self.peak_r);
        }
    }

    fn push(&mut self, left: f32, right: f32) {
        if left >= self.peak_l {
            self.peak_l = left;
        }
        if right >= self.peak_r {
            self.peak_r = right;
        }
        if left >= self.hold_l {
            self.hold_l = left;
            self.hold_timer_l = PEAK_HOLD_SECS;
        }
        if right >= self.hold_r {
            self.hold_r = right;
            self.hold_timer_r = PEAK_HOLD_SECS;
        }
        if left >= CLIP_THRESHOLD || right >= CLIP_THRESHOLD {
            self.clipped = true;
        }
    }
}

/// Interactive multi-track Mixer + Master bus UI state.
#[derive(Default)]
pub struct MixerView {
    track_meters: HashMap<u64, StereoMeterState>,
    master_meter: StereoMeterState,
    show_fx_in_compact: bool,
}

fn track_continuous_undo(
    resp: &egui::Response,
    gesture_active: &mut bool,
    discrete_edited: &mut bool,
) {
    if resp.drag_started() || resp.dragged() || resp.is_pointer_button_down_on() {
        *gesture_active = true;
    } else if resp.double_clicked() || resp.changed() {
        *discrete_edited = true;
    }
}

impl MixerView {
    /// Updates decayed per-track and master stereo peak meters, peak hold, and clip latches.
    pub fn update_track_meters(&mut self, telemetry: &TelemetrySnapshot, dt_secs: f32) {
        for meter in self.track_meters.values_mut() {
            meter.decay(dt_secs);
        }
        for slot in &telemetry.track_peaks {
            if slot.track_id == 0 {
                continue;
            }
            self.track_meters
                .entry(slot.track_id)
                .or_default()
                .push(slot.peak_left, slot.peak_right);
        }
        self.master_meter.decay(dt_secs);
        self.master_meter
            .push(telemetry.peak_left, telemetry.peak_right);
    }

    /// Renders scrollable track strips on the left and a pinned Master strip on the right.
    ///
    /// Returns engine commands and undo signals emitted by fader, pan, mute/solo, filter, and master delay edits.
    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        project: &mut Project,
        selected_track_id: &mut Option<u64>,
        master_peak_left: f32,
        master_peak_right: f32,
        compact: bool,
    ) -> MixerOutput {
        let mut out = MixerOutput::default();
        self.master_meter.push(master_peak_left, master_peak_right);

        let show_fx = !compact || self.show_fx_in_compact;
        let any_clipped =
            self.master_meter.clipped || self.track_meters.values().any(|m| m.clipped);

        if compact || any_clipped {
            ui.horizontal(|ui| {
                if compact {
                    ui.toggle_value(&mut self.show_fx_in_compact, "FX Details");
                }
                if any_clipped && ui.button("Clear Clip Indicators").clicked() {
                    self.master_meter.clipped = false;
                    for meter in self.track_meters.values_mut() {
                        meter.clipped = false;
                    }
                }
            });
            ui.add_space(4.0);
        }

        let master_strip_w = if compact { 156.0_f32 } else { 184.0_f32 };
        let strip_h = ui.available_height().max(210.0);
        let fader_overhead = if show_fx { 205.0 } else { 142.0 };
        let fader_h = (strip_h - fader_overhead).clamp(64.0, 170.0);

        ui.horizontal_top(|ui| {
            let tracks_avail_w = (ui.available_width() - master_strip_w - 16.0).max(150.0);

            ui.allocate_ui_with_layout(
                egui::vec2(tracks_avail_w, strip_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    egui::ScrollArea::both()
                        .id_salt("mixer_tracks_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.horizontal_top(|ui| {
                                for track in &mut project.tracks {
                                    let selected = *selected_track_id == Some(track.id);
                                    let accent = crate::track_accent_color(track.id);
                                    let meter = self.track_meters.entry(track.id).or_default();

                                    egui::Frame::new()
                                        .fill(if selected {
                                            egui::Color32::from_rgb(33, 40, 52)
                                        } else {
                                            egui::Color32::from_rgb(24, 28, 36)
                                        })
                                        .stroke(egui::Stroke::new(
                                            1.0,
                                            if selected {
                                                accent
                                            } else {
                                                egui::Color32::from_rgb(44, 50, 62)
                                            },
                                        ))
                                        .corner_radius(4.0)
                                        .inner_margin(egui::Margin::symmetric(8, 6))
                                        .show(ui, |ui| {
                                            ui.vertical(|ui| {
                                                let strip_w = if compact { 126.0 } else { 138.0 };
                                                ui.set_width(strip_w);
                                                ui.set_max_width(strip_w);
                                                ui.spacing_mut().slider_width = 62.0;
                                                ui.set_min_height((strip_h - 18.0).max(190.0));

                                                // Track identity accent strip.
                                                let (bar_rect, _) = ui.allocate_exact_size(
                                                    egui::vec2(strip_w - 4.0, 4.0),
                                                    egui::Sense::hover(),
                                                );
                                                ui.painter().rect_filled(bar_rect, 2.0, accent);
                                                ui.add_space(3.0);

                                                // Track selector header.
                                                let header = egui::Button::new(
                                                    egui::RichText::new(&track.name)
                                                        .strong()
                                                        .color(if selected {
                                                            egui::Color32::from_rgb(132, 226, 255)
                                                        } else {
                                                            egui::Color32::from_rgb(218, 226, 238)
                                                        }),
                                                )
                                                .fill(egui::Color32::from_rgb(38, 44, 56));
                                                if ui
                                                    .add_sized([strip_w - 6.0, 22.0], header)
                                                    .clicked()
                                                {
                                                    *selected_track_id = Some(track.id);
                                                }

                                                ui.add_space(3.0);

                                                // Pan slider (double-click resets to Center).
                                                ui.horizontal(|ui| {
                                                    let pan_resp = ui.add(
                                                        egui::Slider::new(
                                                            &mut track.pan,
                                                            -1.0..=1.0,
                                                        )
                                                        .show_value(false),
                                                    );
                                                    if pan_resp.double_clicked() {
                                                        track.pan = 0.0;
                                                        out.commands.push(Command::SetTrackPan {
                                                            track_id: track.id,
                                                            pan: 0.0,
                                                        });
                                                    } else if pan_resp.changed() {
                                                        out.commands.push(Command::SetTrackPan {
                                                            track_id: track.id,
                                                            pan: track.pan,
                                                        });
                                                    }
                                                    track_continuous_undo(
                                                        &pan_resp,
                                                        &mut out.gesture_active,
                                                        &mut out.discrete_edited,
                                                    );
                                                    ui.label(
                                                        egui::RichText::new(format_pan(track.pan))
                                                            .small()
                                                            .monospace()
                                                            .color(egui::Color32::from_rgb(
                                                                168, 180, 198,
                                                            )),
                                                    );
                                                });

                                                // Mute / Solo row.
                                                let btn_w = ((strip_w - 14.0) * 0.5).max(46.0);
                                                ui.horizontal(|ui| {
                                                    let m_btn = egui::Button::new(
                                                        egui::RichText::new("M")
                                                            .small()
                                                            .strong()
                                                            .color(if track.muted {
                                                                egui::Color32::from_rgb(20, 22, 26)
                                                            } else {
                                                                egui::Color32::LIGHT_GRAY
                                                            }),
                                                    )
                                                    .fill(if track.muted {
                                                        egui::Color32::from_rgb(235, 110, 90)
                                                    } else {
                                                        egui::Color32::from_rgb(46, 52, 64)
                                                    });
                                                    if ui.add_sized([btn_w, 22.0], m_btn).clicked()
                                                    {
                                                        track.muted = !track.muted;
                                                        out.commands.push(Command::SetTrackMute {
                                                            track_id: track.id,
                                                            muted: track.muted,
                                                        });
                                                        out.discrete_edited = true;
                                                    }

                                                    let s_btn = egui::Button::new(
                                                        egui::RichText::new("S")
                                                            .small()
                                                            .strong()
                                                            .color(if track.solo {
                                                                egui::Color32::from_rgb(20, 22, 26)
                                                            } else {
                                                                egui::Color32::LIGHT_GRAY
                                                            }),
                                                    )
                                                    .fill(if track.solo {
                                                        egui::Color32::from_rgb(250, 198, 76)
                                                    } else {
                                                        egui::Color32::from_rgb(46, 52, 64)
                                                    });
                                                    if ui.add_sized([btn_w, 22.0], s_btn).clicked()
                                                    {
                                                        track.solo = !track.solo;
                                                        out.commands.push(Command::SetTrackSolo {
                                                            track_id: track.id,
                                                            solo: track.solo,
                                                        });
                                                        out.discrete_edited = true;
                                                    }
                                                });

                                                ui.add_space(4.0);

                                                // Volume fader with 0 dB unity mark + Vertical stereo meter with peak hold & clip latch.
                                                ui.horizontal(|ui| {
                                                    ui.add_space(6.0);
                                                    ui.style_mut().spacing.slider_width = fader_h;
                                                    let vol_resp = ui.add(
                                                        egui::Slider::new(
                                                            &mut track.volume,
                                                            0.0..=1.25,
                                                        )
                                                        .vertical()
                                                        .show_value(false),
                                                    );
                                                    paint_unity_mark(ui, vol_resp.rect);
                                                    if vol_resp.double_clicked() {
                                                        track.volume = 1.0;
                                                        out.commands.push(
                                                            Command::SetTrackVolume {
                                                                track_id: track.id,
                                                                volume: 1.0,
                                                            },
                                                        );
                                                    } else if vol_resp.changed() {
                                                        out.commands.push(
                                                            Command::SetTrackVolume {
                                                                track_id: track.id,
                                                                volume: track.volume,
                                                            },
                                                        );
                                                    }
                                                    track_continuous_undo(
                                                        &vol_resp,
                                                        &mut out.gesture_active,
                                                        &mut out.discrete_edited,
                                                    );

                                                    ui.add_space(18.0);
                                                    draw_vertical_stereo_meter(
                                                        ui,
                                                        meter,
                                                        egui::vec2(26.0, fader_h),
                                                    );
                                                });

                                                ui.label(
                                                    egui::RichText::new(format_gain_db(
                                                        track.volume,
                                                    ))
                                                    .small()
                                                    .monospace()
                                                    .color(egui::Color32::from_rgb(168, 180, 198)),
                                                );

                                                if show_fx {
                                                    ui.separator();
                                                    let mut filter_changed = false;
                                                    let lpf_toggle = ui
                                                        .checkbox(&mut track.filter.enabled, "LPF");
                                                    if lpf_toggle.changed() {
                                                        filter_changed = true;
                                                        out.discrete_edited = true;
                                                    }
                                                    let cutoff_resp = ui.add_enabled(
                                                        track.filter.enabled,
                                                        egui::Slider::new(
                                                            &mut track.filter.cutoff_hz,
                                                            40.0..=18_000.0,
                                                        )
                                                        .logarithmic(true)
                                                        .fixed_decimals(0)
                                                        .text("Hz"),
                                                    );
                                                    filter_changed |= cutoff_resp.changed();
                                                    track_continuous_undo(
                                                        &cutoff_resp,
                                                        &mut out.gesture_active,
                                                        &mut out.discrete_edited,
                                                    );
                                                    let res_resp = ui.add_enabled(
                                                        track.filter.enabled,
                                                        egui::Slider::new(
                                                            &mut track.filter.resonance,
                                                            0.0..=0.9,
                                                        )
                                                        .fixed_decimals(2)
                                                        .text("Res"),
                                                    );
                                                    filter_changed |= res_resp.changed();
                                                    track_continuous_undo(
                                                        &res_resp,
                                                        &mut out.gesture_active,
                                                        &mut out.discrete_edited,
                                                    );
                                                    if filter_changed {
                                                        out.commands.push(
                                                            Command::SetTrackFilter {
                                                                track_id: track.id,
                                                                filter: track.filter,
                                                            },
                                                        );
                                                    }
                                                }
                                            });
                                        });
                                }
                            });
                        });
                },
            );

            ui.separator();

            // Pinned Master Bus Strip (right).
            egui::Frame::new()
                .fill(egui::Color32::from_rgb(26, 31, 40))
                .stroke(egui::Stroke::new(
                    1.0,
                    egui::Color32::from_rgb(76, 118, 162),
                ))
                .corner_radius(4.0)
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(master_strip_w - 22.0);
                        ui.set_max_width(master_strip_w - 22.0);
                        ui.spacing_mut().slider_width = 66.0;
                        ui.set_min_height((strip_h - 14.0).max(190.0));
                        egui::ScrollArea::vertical()
                            .id_salt("mixer_master_scroll")
                            .max_height((strip_h - 24.0).max(170.0))
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.strong("Master Bus");
                                let pk = self.master_meter.peak_l.max(self.master_meter.peak_r);
                                ui.label(
                                    egui::RichText::new(format!("{} dBFS", format_peak_db(pk)))
                                        .small()
                                        .monospace()
                                        .color(if self.master_meter.clipped {
                                            egui::Color32::from_rgb(245, 96, 96)
                                        } else {
                                            egui::Color32::from_rgb(132, 226, 255)
                                        }),
                                );

                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.add_space(12.0);
                                    ui.style_mut().spacing.slider_width = fader_h;
                                    let mv_resp = ui.add(
                                        egui::Slider::new(&mut project.master_volume, 0.0..=1.25)
                                            .vertical()
                                            .show_value(false),
                                    );
                                    paint_unity_mark(ui, mv_resp.rect);
                                    if mv_resp.double_clicked() {
                                        project.master_volume = 1.0;
                                        out.commands.push(Command::SetMasterVolume(1.0));
                                    } else if mv_resp.changed() {
                                        out.commands
                                            .push(Command::SetMasterVolume(project.master_volume));
                                    }
                                    track_continuous_undo(
                                        &mv_resp,
                                        &mut out.gesture_active,
                                        &mut out.discrete_edited,
                                    );

                                    ui.add_space(20.0);
                                    draw_vertical_stereo_meter(
                                        ui,
                                        &mut self.master_meter,
                                        egui::vec2(28.0, fader_h),
                                    );
                                });

                                ui.label(
                                    egui::RichText::new(format_gain_db(project.master_volume))
                                        .small()
                                        .monospace()
                                        .color(egui::Color32::from_rgb(175, 190, 210)),
                                );

                                if show_fx {
                                    ui.separator();

                                    // Master Stereo Delay.
                                    let mut delay_changed = false;
                                    let delay_toggle = ui.checkbox(
                                        &mut project.master_delay.enabled,
                                        "Master Delay",
                                    );
                                    if delay_toggle.changed() {
                                        delay_changed = true;
                                        out.discrete_edited = true;
                                    }
                                    let time_resp = ui.add_enabled(
                                        project.master_delay.enabled,
                                        egui::Slider::new(
                                            &mut project.master_delay.time_ms,
                                            10.0..=1_500.0,
                                        )
                                        .fixed_decimals(0)
                                        .text("ms"),
                                    );
                                    delay_changed |= time_resp.changed();
                                    track_continuous_undo(
                                        &time_resp,
                                        &mut out.gesture_active,
                                        &mut out.discrete_edited,
                                    );
                                    let fb_resp = ui.add_enabled(
                                        project.master_delay.enabled,
                                        egui::Slider::new(
                                            &mut project.master_delay.feedback,
                                            0.0..=0.9,
                                        )
                                        .fixed_decimals(2)
                                        .text("Fb"),
                                    );
                                    delay_changed |= fb_resp.changed();
                                    track_continuous_undo(
                                        &fb_resp,
                                        &mut out.gesture_active,
                                        &mut out.discrete_edited,
                                    );
                                    let mix_resp = ui.add_enabled(
                                        project.master_delay.enabled,
                                        egui::Slider::new(&mut project.master_delay.mix, 0.0..=1.0)
                                            .fixed_decimals(2)
                                            .text("Mix"),
                                    );
                                    delay_changed |= mix_resp.changed();
                                    track_continuous_undo(
                                        &mix_resp,
                                        &mut out.gesture_active,
                                        &mut out.discrete_edited,
                                    );
                                    if delay_changed {
                                        out.commands
                                            .push(Command::SetMasterDelay(project.master_delay));
                                    }
                                }
                            });
                    });
                });
        });

        out
    }
}

/// Paints a 0 dB unity tick mark at `gain = 1.0` (`80%` height of the `0.0..=1.25` fader range).
fn paint_unity_mark(ui: &egui::Ui, fader_rect: egui::Rect) {
    let unity_frac = 1.0_f32 / 1.25_f32;
    let y = fader_rect.bottom() - fader_rect.height() * unity_frac;
    let painter = ui.painter();
    painter.line_segment(
        [
            egui::pos2(fader_rect.right() + 1.0, y),
            egui::pos2(fader_rect.right() + 6.0, y),
        ],
        egui::Stroke::new(1.5, egui::Color32::from_rgb(176, 198, 224)),
    );
    painter.text(
        egui::pos2(fader_rect.right() + 7.0, y),
        egui::Align2::LEFT_CENTER,
        "0",
        egui::FontId::monospace(9.0),
        egui::Color32::from_rgb(150, 170, 196),
    );
}

fn draw_vertical_stereo_meter(ui: &mut egui::Ui, meter: &mut StereoMeterState, size: egui::Vec2) {
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if resp.clicked() && meter.clipped {
        meter.clipped = false;
    }
    if meter.clipped {
        resp.on_hover_text("Clipping detected — click meter to reset");
    }

    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 3.0, egui::Color32::from_rgb(16, 20, 26));

    // Top persistent clipping indicator bar.
    let clip_h = 8.0_f32;
    let clip_rect = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 2.0, rect.top() + 2.0),
        egui::pos2(rect.right() - 2.0, rect.top() + 2.0 + clip_h),
    );
    painter.rect_filled(
        clip_rect,
        1.5,
        if meter.clipped {
            egui::Color32::from_rgb(238, 62, 62)
        } else {
            egui::Color32::from_rgb(32, 37, 46)
        },
    );
    if meter.clipped {
        painter.text(
            clip_rect.center(),
            egui::Align2::CENTER_CENTER,
            "CLIP",
            egui::FontId::monospace(7.5),
            egui::Color32::WHITE,
        );
    }

    let meter_top = clip_rect.bottom() + 2.0;
    let col_w = ((rect.width() - 6.0) * 0.5).max(4.0);
    for (idx, (amp, hold)) in [(meter.peak_l, meter.hold_l), (meter.peak_r, meter.hold_r)]
        .into_iter()
        .enumerate()
    {
        let x0 = rect.left() + 2.0 + (idx as f32) * (col_w + 2.0);
        let col_rect = egui::Rect::from_min_max(
            egui::pos2(x0, meter_top),
            egui::pos2(x0 + col_w, rect.bottom() - 2.0),
        );
        if !col_rect.is_positive() {
            continue;
        }
        painter.rect_filled(col_rect, 1.5, egui::Color32::from_rgb(28, 33, 42));

        let amp_to_norm = |a: f32| {
            let db = if a > 1e-5 { 20.0 * a.log10() } else { -60.0 };
            ((db + 60.0) / 60.0).clamp(0.0, 1.0)
        };
        let norm = amp_to_norm(amp);
        if norm > 0.0 {
            let fill_h = col_rect.height() * norm;
            let fill_rect = egui::Rect::from_min_max(
                egui::pos2(col_rect.left(), col_rect.bottom() - fill_h),
                col_rect.max,
            );
            let color = if amp >= 0.97 {
                egui::Color32::from_rgb(235, 78, 78)
            } else if amp >= 0.7 {
                egui::Color32::from_rgb(245, 188, 66)
            } else {
                egui::Color32::from_rgb(88, 212, 130)
            };
            painter.rect_filled(fill_rect, 1.5, color);
        }

        // Peak-hold horizontal tick.
        let hold_norm = amp_to_norm(hold);
        if hold_norm > 0.01 {
            let hold_y = (col_rect.bottom() - col_rect.height() * hold_norm)
                .clamp(col_rect.top() + 1.0, col_rect.bottom() - 1.0);
            let hold_color = if hold >= 0.97 {
                egui::Color32::from_rgb(255, 110, 110)
            } else {
                egui::Color32::from_rgb(220, 238, 255)
            };
            painter.line_segment(
                [
                    egui::pos2(col_rect.left(), hold_y),
                    egui::pos2(col_rect.right(), hold_y),
                ],
                egui::Stroke::new(1.5, hold_color),
            );
        }
    }
}

fn format_pan(pan: f32) -> String {
    let pct = (pan.clamp(-1.0, 1.0) * 100.0).round() as i32;
    if pct.abs() <= 1 {
        "C".to_owned()
    } else if pct < 0 {
        format!("L{}", -pct)
    } else {
        format!("R{pct}")
    }
}

fn format_gain_db(gain: f32) -> String {
    if gain <= 1e-4 {
        "-inf dB".to_owned()
    } else {
        format!("{:+.1} dB", 20.0 * gain.log10())
    }
}

fn format_peak_db(amp: f32) -> String {
    if amp <= 1e-5 {
        "-96.0".to_owned()
    } else {
        format!("{:>5.1}", 20.0 * amp.log10())
    }
}
