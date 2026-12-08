//! Track controls, built-in synthesis, and plug-in rack layout.

use daw_core::{Command, Waveform};
use eframe::egui;

use crate::{
    DawApp, color_swatches, mixer, recording::set_track_armed, theme, track_accent_color,
    track_slider_undo,
};

impl DawApp {
    pub(super) fn show_track_inspector(
        &mut self,
        ui: &mut egui::Ui,
        ui_time: f64,
        compact: bool,
        gesture_active: &mut bool,
        discrete_edited: &mut bool,
    ) {
        if self.show_compact_inspector && compact {
            let ctx = ui.ctx();
            let mut open = true;
            egui::Window::new("Track Inspector")
                .open(&mut open)
                .collapsible(false)
                .default_width(245.0)
                .max_height((ctx.input(|i| i.content_rect().height()) - 110.0).max(180.0))
                .show(ctx, |ui| {
                    self.draw_track_inspector(ui, ui_time, gesture_active, discrete_edited);
                });
            self.show_compact_inspector = open;
        } else if !compact {
            let mut open = self.show_synth_panel;
            let shown = egui::Panel::left("synth_panel")
                .default_size(self.inspector_width)
                .min_size(240.0)
                .max_size(420.0)
                .frame(
                    egui::Frame::side_top_panel(ui.style())
                        .inner_margin(egui::Margin::symmetric(10, 8)),
                )
                .show_collapsible(ui, &mut open, |ui| {
                    self.draw_track_inspector(ui, ui_time, gesture_active, discrete_edited);
                });
            // Remember the width the user drags to (not the open/close animation).
            if open
                && self.show_synth_panel
                && let Some(shown) = shown
            {
                let width = shown.response.rect.width().round();
                if (240.0..=420.0).contains(&width) {
                    self.inspector_width = width;
                }
            }
            self.show_synth_panel = open;
        }
    }

    fn draw_track_inspector(
        &mut self,
        ui: &mut egui::Ui,
        ui_time: f64,
        gesture_active: &mut bool,
        discrete_edited: &mut bool,
    ) {
        if let Some(track) = self.active_track_id().and_then(|id| self.project.track(id))
            && track.is_frozen()
        {
            ui.label(theme::heading(&track.name));
            ui.label("Unfreeze this track to edit its clips, mix, and plug-ins.");
            let id = track.id;
            if ui.button("Unfreeze Track").clicked() {
                *discrete_edited |= self.request_track_render(
                    crate::track_render::TrackRenderAction::Unfreeze(id),
                    ui_time,
                );
            }
            return;
        }
        egui::ScrollArea::vertical()
            .id_salt("synth_panel_scroll")
            .show(ui, |ui| {
                let mut pending_cmds = Vec::new();
                let mut synth_gesture = false;
                let mut synth_discrete = false;
                let mut arm_request: Option<(u64, bool)> = None;

                let inspector_returns: Vec<(u64, String)> =
                    self.project.tracks.iter().filter(|t| t.is_return()).map(|t| (t.id, t.name.clone())).collect();
                if let Some(track) = self.active_track_mut() {
                    let tid = track.id;
                    theme::card(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (dot, dot_resp) = ui.allocate_exact_size(egui::vec2(14.0, 18.0), egui::Sense::click());
                        let dot_resp = dot_resp.on_hover_text("Track color: click to change");
                        dot_resp.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, "Track color")
                        });
                        ui.painter().circle_filled(
                            dot.center(),
                            if dot_resp.hovered() { 6.0 } else { 5.0 },
                            track_accent_color(track),
                        );
                        egui::Popup::menu(&dot_resp).show(|ui| {
                            if let Some(color) = color_swatches(ui, track.color) {
                                track.color = Some(color);
                                synth_discrete = true;
                                ui.close();
                            }
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if track.is_return() {
                                theme::badge(ui, "RET", theme::role::MONITOR);
                            } else {
                                theme::badge(ui, "INST", theme::role::ACCENT);
                            }
                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                let rename_resp = ui.add(
                                    egui::TextEdit::singleline(&mut track.name)
                                        .id_salt(("inspector_track_name", tid))
                                        .font(egui::FontId::new(15.0, theme::semibold()))
                                        .frame(egui::Frame::NONE)
                                        .desired_width(ui.available_width()),
                                ).on_hover_text("Click the track name to rename it");
                                if rename_resp.has_focus() {
                                    synth_gesture = true;
                                }
                                if rename_resp.lost_focus() {
                                    let trimmed = track.name.trim().to_owned();
                                    track.name = if trimmed.is_empty() {
                                        format!("Track {tid}")
                                    } else {
                                        trimmed
                                    };
                                }
                            });
                        });
                    });
                    if track.is_return() {
                        ui.weak("Return track: other tracks feed it through their sends, and its insert effects process the mix.");
                    } else {
                    ui.horizontal_wrapped(|ui| {
                        use theme::{Button, Icon, OnStyle, role};
                        if ui
                            .add(
                                Button::new("Arm")
                                    .with_icon(Icon::Record)
                                    .small()
                                    .pill()
                                    .toggled(track.armed, role::RECORD, OnStyle::Solid)
                                    .tooltip("Record MIDI onto this track (R in the track header)"),
                            )
                            .clicked()
                        {
                            arm_request = Some((tid, !track.armed));
                            synth_discrete = true;
                        }
                        if ui
                            .add(
                                Button::new("MIDI Monitor")
                                    .small()
                                    .pill()
                                    .toggled(track.monitor_input, role::MONITOR, OnStyle::Tint)
                                    .tooltip("MIDI Monitor: hear live MIDI input through this track (In in the track header)"),
                            )
                            .clicked()
                        {
                            track.monitor_input = !track.monitor_input;
                            synth_discrete = true;
                        }
                    });
                    }
                    ui.add_space(4.0);

                    // Volume and pan, the same as the mixer strip, without leaving Arrange.
                    let vol_auto = track.volume_automation.is_active();
                    ui.horizontal(|ui| {
                        theme::caption_fixed(ui, if vol_auto { "Vol (Auto)" } else { "Volume" });
                        let value_w = 64.0;
                        ui.spacing_mut().slider_width =
                            (ui.available_width() - value_w - 2.0 * ui.spacing().item_spacing.x).max(48.0);
                        let mut position = mixer::gain_to_fader(track.volume);
                        let slider = mixer::volume_slider(ui, &mut position, false)
                            .on_hover_text(if vol_auto {
                                "Volume is automated (Read) — switch the track's Volume lane to Off to control it here"
                            } else {
                                "Track volume · double-click for 0 dB"
                            });
                        let mut changed = false;
                        if slider.double_clicked() {
                            track.volume = 1.0;
                            changed = true;
                        } else if slider.changed() {
                            track.volume = mixer::fader_to_gain(position);
                            changed = true;
                        }
                        track_slider_undo(&slider, &mut synth_gesture, &mut synth_discrete);
                        let mut db = mixer::gain_to_db(track.volume);
                        let value = ui
                            .add_sized(
                                [value_w, ui.spacing().interact_size.y],
                                mixer::db_drag_value(&mut db),
                            )
                            .on_hover_text(if vol_auto {
                                "Volume is automated (Read) — drag or type a fallback dB level"
                            } else {
                                "Drag or type a level in dB (\"-inf\" for silence)"
                            });
                        if vol_auto {
                            ui.painter().rect_stroke(
                                value.rect,
                                2.0,
                                egui::Stroke::new(1.0, egui::Color32::from_rgb(255, 196, 96)),
                                egui::StrokeKind::Outside,
                            );
                        }
                        if value.changed() {
                            track.volume = mixer::db_to_gain(db);
                            changed = true;
                        }
                        track_slider_undo(&value, &mut synth_gesture, &mut synth_discrete);
                        if changed {
                            pending_cmds.push(Command::SetTrackVolume {
                                track_id: tid,
                                volume: track.volume,
                            });
                        }
                    });
                    let pan_auto = track.pan_automation.is_active();
                    ui.horizontal(|ui| {
                        theme::caption_fixed(ui, if pan_auto { "Pan (Auto)" } else { "Pan" });
                        let value_w = 64.0;
                        ui.spacing_mut().slider_width =
                            (ui.available_width() - value_w - 2.0 * ui.spacing().item_spacing.x).max(48.0);
                        let slider = mixer::pan_slider(ui, &mut track.pan)
                            .on_hover_text(if pan_auto {
                                "Pan is automated (Read) — switch the track's Pan lane to Off to control it here"
                            } else {
                                "Track pan · double-click to center"
                            });
                        let mut changed = slider.changed();
                        if slider.double_clicked() {
                            track.pan = 0.0;
                            changed = true;
                        }
                        track_slider_undo(&slider, &mut synth_gesture, &mut synth_discrete);
                        let mut percent = track.pan * 100.0;
                        let value = ui
                            .add_sized(
                                [value_w, ui.spacing().interact_size.y],
                                mixer::pan_drag_value(&mut percent),
                            )
                            .on_hover_text(if pan_auto {
                                "Pan is automated (Read) — drag or type L40, C, R25 for the fallback value"
                            } else {
                                "Drag or type: L40, C, R25"
                            });
                        if pan_auto {
                            ui.painter().rect_stroke(
                                value.rect,
                                2.0,
                                egui::Stroke::new(1.0, egui::Color32::from_rgb(120, 214, 255)),
                                egui::StrokeKind::Outside,
                            );
                        }
                        if value.changed() {
                            track.pan = (percent / 100.0).clamp(-1.0, 1.0);
                            changed = true;
                        }
                        track_slider_undo(&value, &mut synth_gesture, &mut synth_discrete);
                        if changed {
                            pending_cmds.push(Command::SetTrackPan {
                                track_id: tid,
                                pan: track.pan,
                            });
                        }
                    });
                    ui.add_space(6.0);
                    });
                    ui.add_space(2.0);

                    let clap_instrument = track
                        .clap_instrument
                        .as_ref()
                        .map(|cfg| if cfg.plugin_name.is_empty() { cfg.plugin_id.clone() } else { cfg.plugin_name.clone() });
                    let header = match &clap_instrument {
                        Some(name) => format!("Built-in Synth (bypassed by {name})"),
                        None => "Built-in Synth".to_owned(),
                    };
                    if !track.is_return() {
                    theme::card(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(theme::micro_heading("Instrument"));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let label = clap_instrument.clone().unwrap_or_else(|| "Built-in Synth".to_owned());
                            ui.label(
                                egui::RichText::new(label)
                                    .small()
                                    .color(theme::palette::TEXT_MUTED),
                            );
                        });
                    });
                    if clap_instrument.is_some() {
                        ui.weak("The CLAP instrument below plays this track; these settings return if you remove it.");
                        // Still editable, but visibly inactive.
                        ui.multiply_opacity(0.45);
                    }
                    ui.horizontal(|ui| {
                        theme::caption_fixed(ui, "Wave");
                        let mut wave = track.patch.waveform;
                        if theme::segmented(
                            ui,
                            "waveform",
                            &mut wave,
                            &[
                                (Waveform::Sine, Waveform::Sine.label()),
                                (Waveform::Saw, Waveform::Saw.label()),
                                (Waveform::Square, Waveform::Square.label()),
                            ],
                            theme::Size::Small,
                        ) {
                            track.patch.waveform = wave;
                            pending_cmds.push(Command::SetTrackWaveform {
                                track_id: tid,
                                waveform: wave,
                            });
                            synth_discrete = true;
                        }
                    });

                    let gain_resp = theme::param(ui, "Level", &mut track.patch.gain, 0.0..=1.0, theme::Unit::Percent, false);
                    if gain_resp.changed() {
                        pending_cmds.push(Command::SetTrackGain {
                            track_id: tid,
                            gain: track.patch.gain,
                        });
                    }
                    track_slider_undo(&gain_resp, &mut synth_gesture, &mut synth_discrete);

                    ui.add_space(4.0);
                    let mut adsr_dirty = false;
                    let atk_resp = theme::param(ui, "Attack", &mut track.patch.adsr.attack_secs, 0.002..=1.0, theme::Unit::Seconds, true);
                    adsr_dirty |= atk_resp.changed();
                    track_slider_undo(&atk_resp, &mut synth_gesture, &mut synth_discrete);

                    let dec_resp = theme::param(ui, "Decay", &mut track.patch.adsr.decay_secs, 0.005..=2.0, theme::Unit::Seconds, true);
                    adsr_dirty |= dec_resp.changed();
                    track_slider_undo(&dec_resp, &mut synth_gesture, &mut synth_discrete);

                    let sus_resp = theme::param(ui, "Sustain", &mut track.patch.adsr.sustain_level, 0.0..=1.0, theme::Unit::Percent, false);
                    adsr_dirty |= sus_resp.changed();
                    track_slider_undo(&sus_resp, &mut synth_gesture, &mut synth_discrete);

                    let rel_resp = theme::param(ui, "Release", &mut track.patch.adsr.release_secs, 0.005..=2.5, theme::Unit::Seconds, true);
                    adsr_dirty |= rel_resp.changed();
                    track_slider_undo(&rel_resp, &mut synth_gesture, &mut synth_discrete);

                    if adsr_dirty {
                        pending_cmds.push(Command::SetTrackAdsr {
                            track_id: tid,
                            adsr: track.patch.adsr,
                        });
                    }
                    });
                    ui.add_space(2.0);
                    }

                    ui.separator();
                    let mut filter_dirty = false;
                    theme::card(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(theme::micro_heading("Filter"));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let mut enabled = track.filter.enabled;
                            let label = if enabled { "On" } else { "Off" };
                            if ui
                                .add(
                                    theme::Switch::new(&mut enabled)
                                        .text(label)
                                        .tooltip("Low-pass filter on this track"),
                                )
                                .changed()
                            {
                                track.filter.enabled = enabled;
                                filter_dirty = true;
                                synth_discrete = true;
                            }
                        });
                    });
                    if !track.filter.enabled {
                        ui.label(
                            egui::RichText::new("Bypassed. Settings are kept and apply when you turn it on.")
                                .size(11.0)
                                .color(theme::palette::TEXT_FAINT),
                        );
                    }
                    let cutoff_resp = theme::param(ui, "Cutoff", &mut track.filter.cutoff_hz, 40.0..=18_000.0, theme::Unit::Hertz, true);
                    filter_dirty |= cutoff_resp.changed();
                    track_slider_undo(&cutoff_resp, &mut synth_gesture, &mut synth_discrete);
                    let res_resp = theme::param(ui, "Resonance", &mut track.filter.resonance, 0.0..=0.9, theme::Unit::Percent, false);
                    filter_dirty |= res_resp.changed();
                    track_slider_undo(&res_resp, &mut synth_gesture, &mut synth_discrete);

                    if filter_dirty {
                        pending_cmds.push(Command::SetTrackFilter {
                            track_id: tid,
                            filter: track.filter,
                        });
                    }
                    });
                    if !track.is_return() && !inspector_returns.is_empty() {
                        theme::card(ui, |ui| {
                        ui.label(theme::micro_heading("Sends"));
                        let mut routing_changed = false;
                        for (return_id, return_name) in &inspector_returns {
                            ui.horizontal(|ui| {
                                theme::caption_fixed(ui, return_name);
                                let value_w = 64.0;
                                ui.spacing_mut().slider_width =
                                    (ui.available_width() - value_w - 2.0 * ui.spacing().item_spacing.x).max(48.0);
                                let mut level = track.send_level(*return_id);
                                let resp = ui
                                    .add(
                                        egui::Slider::new(&mut level, 0.0..=1.0)
                                            .custom_formatter(|v, _| theme::format_unit(v, theme::Unit::Percent))
                                            .custom_parser(|t| theme::parse_unit(t, theme::Unit::Percent)),
                                    )
                                    .on_hover_text(format!("Post-fader send to “{return_name}” · double-click for none"));
                                if resp.double_clicked() {
                                    level = 0.0;
                                }
                                if resp.changed() || resp.double_clicked() {
                                    track.set_send(*return_id, level);
                                    routing_changed = true;
                                }
                                track_slider_undo(&resp, &mut synth_gesture, &mut synth_discrete);
                            });
                        }
                        if routing_changed {
                            let (is_return, sends) = track.routing();
                            pending_cmds.push(Command::SetTrackRouting { track_id: tid, is_return, sends });
                        }
                        });
                        ui.add_space(2.0);
                    }

                } else {
                    ui.label("No tracks available.");
                }
                if let Some((track_id, armed)) = arm_request {
                    set_track_armed(&mut self.project, track_id, armed);
                }

                // Master volume and output live in the transport bar (every view) and
                // the mixer; the inspector stays scoped to the selected track.

                for cmd in pending_cmds {
                    self.send_command(cmd);
                }

                theme::card(ui, |ui| {
                    if self.draw_clap_rack_section(ui, ui_time) {
                        synth_discrete = true;
                    }
                });

                *gesture_active |= synth_gesture;
                *discrete_edited |= synth_discrete;
            });
    }
}
