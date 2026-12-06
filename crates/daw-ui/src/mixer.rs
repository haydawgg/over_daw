//! Multi-track Mixer view with vertical channel strips, volume faders, pan knobs/sliders,
//! click-free Mute/Solo toggles, per-track low-pass filter, master delay, and stereo peak meters.

use std::collections::HashMap;

use daw_core::{Command, Project, TelemetrySnapshot};
use eframe::egui;

/// Commands and undo-tracking signals returned by [`MixerView::ui`].
#[derive(Debug, Default)]
pub struct MixerOutput {
    pub commands: Vec<Command>,
    pub gesture_active: bool,
    pub discrete_edited: bool,
}

/// Interactive multi-track Mixer + Master bus UI state.
#[derive(Default)]
pub struct MixerView {
    track_peaks: HashMap<u64, (f32, f32)>,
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
    /// Updates decayed per-track stereo peak meters from the latest atomic telemetry snapshot.
    pub fn update_track_meters(&mut self, telemetry: &TelemetrySnapshot, dt_secs: f32) {
        let decay = (-dt_secs / 0.12).exp();
        for (l, r) in self.track_peaks.values_mut() {
            *l *= decay;
            *r *= decay;
        }
        for slot in &telemetry.track_peaks {
            if slot.track_id == 0 {
                continue;
            }
            let entry = self.track_peaks.entry(slot.track_id).or_insert((0.0, 0.0));
            entry.0 = entry.0.max(slot.peak_left);
            entry.1 = entry.1.max(slot.peak_right);
        }
    }

    /// Renders scrollable track strips on the left and a pinned Master strip on the right.
    ///
    /// Returns engine commands and undo signals emitted by fader, pan, mute/solo, filter, and master delay edits.
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        project: &mut Project,
        selected_track_id: &mut Option<u64>,
        master_peak_left: f32,
        master_peak_right: f32,
    ) -> MixerOutput {
        let mut out = MixerOutput::default();
        let master_strip_w = 184.0_f32;
        let strip_h = ui.available_height().max(230.0);

        ui.horizontal_top(|ui| {
            let tracks_avail_w = (ui.available_width() - master_strip_w - 16.0).max(160.0);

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
                                    let (pk_l, pk_r) = self
                                        .track_peaks
                                        .get(&track.id)
                                        .copied()
                                        .unwrap_or((0.0, 0.0));

                                    egui::Frame::new()
                                        .fill(if selected {
                                            egui::Color32::from_rgb(33, 40, 52)
                                        } else {
                                            egui::Color32::from_rgb(24, 28, 36)
                                        })
                                        .stroke(egui::Stroke::new(
                                            1.0,
                                            if selected {
                                                egui::Color32::from_rgb(96, 168, 224)
                                            } else {
                                                egui::Color32::from_rgb(44, 50, 62)
                                            },
                                        ))
                                        .corner_radius(4.0)
                                        .inner_margin(egui::Margin::symmetric(8, 8))
                                        .show(ui, |ui| {
                                            ui.vertical(|ui| {
                                                ui.set_width(138.0);
                                                ui.set_max_width(138.0);
                                                ui.spacing_mut().slider_width = 65.0;
                                                ui.set_min_height((strip_h - 24.0).max(200.0));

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
                                                if ui.add_sized([124.0, 22.0], header).clicked() {
                                                    *selected_track_id = Some(track.id);
                                                }

                                                ui.add_space(4.0);

                                                // Pan slider (double-click resets to Center).
                                                let pan_resp = ui.add(
                                                    egui::Slider::new(&mut track.pan, -1.0..=1.0)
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
                                                ui.vertical_centered(|ui| {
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
                                                    if ui.add_sized([54.0, 22.0], m_btn).clicked() {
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
                                                    if ui.add_sized([54.0, 22.0], s_btn).clicked() {
                                                        track.solo = !track.solo;
                                                        out.commands.push(Command::SetTrackSolo {
                                                            track_id: track.id,
                                                            solo: track.solo,
                                                        });
                                                        out.discrete_edited = true;
                                                    }
                                                });

                                                ui.add_space(4.0);

                                                // Volume fader + Vertical stereo meter side-by-side.
                                                let fader_h = (strip_h - 200.0).clamp(55.0, 160.0);
                                                ui.horizontal(|ui| {
                                                    ui.add_space(16.0);
                                                    ui.style_mut().spacing.slider_width = fader_h;
                                                    let vol_resp = ui.add(
                                                        egui::Slider::new(
                                                            &mut track.volume,
                                                            0.0..=1.25,
                                                        )
                                                        .vertical()
                                                        .show_value(false),
                                                    );
                                                    if vol_resp.double_clicked() {
                                                        track.volume = 0.8;
                                                        out.commands.push(
                                                            Command::SetTrackVolume {
                                                                track_id: track.id,
                                                                volume: 0.8,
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

                                                    ui.add_space(12.0);
                                                    draw_vertical_stereo_meter(
                                                        ui,
                                                        pk_l,
                                                        pk_r,
                                                        egui::vec2(24.0, fader_h),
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

                                                ui.separator();
                                                // Compact Low-Pass Filter section.
                                                let mut filter_changed = false;
                                                let lpf_toggle =
                                                    ui.checkbox(&mut track.filter.enabled, "LPF");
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
                                                    out.commands.push(Command::SetTrackFilter {
                                                        track_id: track.id,
                                                        filter: track.filter,
                                                    });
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
                .inner_margin(egui::Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(master_strip_w - 22.0);
                        ui.set_max_width(master_strip_w - 22.0);
                        ui.spacing_mut().slider_width = 72.0;
                        ui.set_min_height((strip_h - 18.0).max(200.0));
                        egui::ScrollArea::vertical()
                            .id_salt("mixer_master_scroll")
                            .max_height((strip_h - 34.0).max(180.0))
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.strong("Master Bus");
                                let pk = master_peak_left.max(master_peak_right);
                                ui.label(
                                    egui::RichText::new(format!("{} dBFS", format_peak_db(pk)))
                                        .small()
                                        .monospace()
                                        .color(egui::Color32::from_rgb(132, 226, 255)),
                                );

                                ui.add_space(4.0);
                                let fader_h = (strip_h - 200.0).clamp(55.0, 160.0);
                                ui.horizontal(|ui| {
                                    ui.add_space(28.0);
                                    ui.style_mut().spacing.slider_width = fader_h;
                                    let mv_resp = ui.add(
                                        egui::Slider::new(&mut project.master_volume, 0.0..=1.25)
                                            .vertical()
                                            .show_value(false),
                                    );
                                    if mv_resp.double_clicked() {
                                        project.master_volume = 0.8;
                                        out.commands.push(Command::SetMasterVolume(0.8));
                                    } else if mv_resp.changed() {
                                        out.commands
                                            .push(Command::SetMasterVolume(project.master_volume));
                                    }
                                    track_continuous_undo(
                                        &mv_resp,
                                        &mut out.gesture_active,
                                        &mut out.discrete_edited,
                                    );

                                    ui.add_space(16.0);
                                    draw_vertical_stereo_meter(
                                        ui,
                                        master_peak_left,
                                        master_peak_right,
                                        egui::vec2(28.0, fader_h),
                                    );
                                });

                                ui.label(
                                    egui::RichText::new(format_gain_db(project.master_volume))
                                        .small()
                                        .monospace()
                                        .color(egui::Color32::from_rgb(175, 190, 210)),
                                );

                                ui.separator();

                                // Master Stereo Delay.
                                let mut delay_changed = false;
                                let delay_toggle =
                                    ui.checkbox(&mut project.master_delay.enabled, "Master Delay");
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
                            });
                    });
                });
        });

        out
    }
}

fn draw_vertical_stereo_meter(
    ui: &mut egui::Ui,
    peak_left: f32,
    peak_right: f32,
    size: egui::Vec2,
) {
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 3.0, egui::Color32::from_rgb(16, 20, 26));

    let col_w = ((rect.width() - 6.0) * 0.5).max(4.0);
    for (idx, amp) in [peak_left, peak_right].into_iter().enumerate() {
        let x0 = rect.left() + 2.0 + (idx as f32) * (col_w + 2.0);
        let col_rect = egui::Rect::from_min_max(
            egui::pos2(x0, rect.top() + 2.0),
            egui::pos2(x0 + col_w, rect.bottom() - 2.0),
        );
        painter.rect_filled(col_rect, 1.5, egui::Color32::from_rgb(28, 33, 42));

        let db = if amp > 1e-5 {
            20.0 * amp.log10()
        } else {
            -60.0
        };
        let norm = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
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
