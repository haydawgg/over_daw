use std::sync::atomic::Ordering;

use daw_engine::{
    list_available_hosts, list_input_devices, list_midi_input_ports, list_output_devices,
};
use eframe::egui;

use crate::DawApp;

impl DawApp {
    pub(crate) fn draw_audio_settings(&mut self, ctx: &egui::Context, ui_time: f64) {
        if !self.show_audio_settings {
            return;
        }
        let mut open = self.show_audio_settings;
        // Opens under its toolbar button (top right), clear of the menu, transport, and
        // inspector; it can still be dragged anywhere.
        let content = ctx.content_rect();
        egui::Window::new("Audio & MIDI Settings")
            .open(&mut open)
            .pivot(egui::Align2::RIGHT_TOP)
            .default_pos(egui::pos2(content.right() - 12.0, content.top() + 40.0))
            .collapsible(false)
            .default_width(390.0)
            .show(ctx, |ui| {
                ui.label(crate::theme::heading("Audio output"));
                if self.available_hosts.len() > 1 {
                    let mut picked = self.selected_host_id;
                    ui.horizontal(|ui| {
                        crate::theme::caption_fixed(ui, "Backend");
                        egui::ComboBox::from_id_salt("Backend")
                            .width(260.0)
                            .selected_text(picked.map_or("System default", |id| id.name()))
                            .show_ui(ui, |ui| {
                                for host in &self.available_hosts {
                                    ui.selectable_value(&mut picked, Some(host.id), host.name);
                                }
                            });
                    });
                    if picked != self.selected_host_id {
                        self.start_audio_device(picked, None);
                    }
                }

                let mut picked_device = self.selected_device.clone();
                ui.horizontal(|ui| {
                    crate::theme::caption_fixed(ui, "Output");
                    egui::ComboBox::from_id_salt("Output device")
                        .width(260.0)
                        .selected_text(picked_device.as_deref().unwrap_or("System default"))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut picked_device, None, "System default");
                            for device in &self.available_devices {
                                ui.selectable_value(&mut picked_device, Some(device.name.clone()), &device.name);
                            }
                        });
                });
                if picked_device != self.selected_device {
                    self.start_audio_device(self.selected_host_id, picked_device.as_deref());
                }

                ui.horizontal(|ui| {
                    if ui.add(crate::theme::Button::new("Refresh").small().tooltip("Look for new audio and MIDI devices")).clicked() {
                        self.available_hosts = list_available_hosts();
                        self.available_devices = list_output_devices(self.selected_host_id).unwrap_or_default();
                        self.recording.available_inputs = list_input_devices(self.selected_host_id).unwrap_or_default();
                        match list_midi_input_ports() {
                            Ok(ports) => { self.midi.available_ports = ports; self.midi.error = None; }
                            Err(err) => self.midi.error = Some(err.to_string()),
                        }
                    }
                    if ui.add(crate::theme::Button::new("Reconnect").small().tooltip("Restart the audio output")).clicked() {
                        let device = self.selected_device.clone();
                        self.start_audio_device(self.selected_host_id, device.as_deref());
                    }
                    if ui.add(crate::theme::Button::new("Release All Notes").small().tooltip("Silence stuck notes (Esc)")).clicked() {
                        self.panic_all_notes();
                    }
                });
                if let Some(err) = &self.audio_error {
                    ui.colored_label(ui.visuals().error_fg_color, err);
                }
                if let Some(host) = &self.audio_host {
                    ui.label(format!("{} Hz · {} channels · {}", host.sample_rate, host.channels, host.host_id.name()));
                }

                ui.separator();
                ui.label(crate::theme::heading("Audio input"));
                if !self.recording.inputs_listed {
                    let host_id = self.audio_host.as_ref().map(|host| host.host_id).or(self.selected_host_id);
                    self.recording.available_inputs = list_input_devices(host_id).unwrap_or_default();
                    self.recording.inputs_listed = true;
                }
                let mut picked_input = self.recording.input_device.clone();
                // Switching devices mid-take would splice two streams into one file.
                let recording_audio = self.is_recording_audio();
                ui.horizontal(|ui| {
                    crate::theme::caption_fixed(ui, "Input");
                    ui.add_enabled_ui(!recording_audio, |ui| {
                    egui::ComboBox::from_id_salt("Input device")
                        .width(260.0)
                        .selected_text(picked_input.as_deref().unwrap_or("System default"))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut picked_input, None, "System default");
                            for device in &self.recording.available_inputs {
                                ui.selectable_value(&mut picked_input, Some(device.name.clone()), &device.name);
                            }
                        });
                    })
                    .response
                    .on_disabled_hover_text("Stop recording to change the input");
                });
                if picked_input != self.recording.input_device {
                    self.recording.input_device = picked_input;
                    // Reopens on the new device next frame if anything still needs it.
                    self.close_live_input();
                }
                ui.horizontal(|ui| {
                    crate::theme::caption_fixed(ui, "Latency");
                    ui.add(
                        egui::Slider::new(&mut self.recording.offset_ms, -100.0..=200.0)
                            .suffix(" ms")
                            .fixed_decimals(0),
                    )
                    .on_hover_text(
                        "Moves recorded audio earlier by this much to cancel the interface's round-trip delay. \
                         Record the metronome through a mic and raise this until the take lines up with the grid.",
                    );
                });
                ui.horizontal(|ui| {
                    let testing = self.recording.input_testing;
                    if ui
                        .add(
                            crate::theme::Button::new(if testing { "Stop Test" } else { "Test Input" })
                                .small()
                                .toggled(testing, crate::theme::role::ONLINE, crate::theme::OnStyle::Tint)
                                .tooltip("Open the input and show its level in the status bar"),
                        )
                        .clicked()
                    {
                        self.recording.input_testing = !testing;
                    }
                    if let Some(input) = &self.recording.live_input {
                        ui.weak(format!("{} · {} Hz", input.device_name, input.sample_rate));
                    }
                });

                ui.separator();
                ui.label(crate::theme::heading("MIDI input"));
                let mut picked_midi = self.midi.selected_port.clone();
                ui.horizontal(|ui| {
                    crate::theme::caption_fixed(ui, "Port");
                    egui::ComboBox::from_id_salt("Input port")
                        .width(260.0)
                        .selected_text(picked_midi.as_deref().unwrap_or("None"))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut picked_midi, None, "None");
                            for port in &self.midi.available_ports {
                                ui.selectable_value(&mut picked_midi, Some(port.clone()), port);
                            }
                        });
                });
                if picked_midi != self.midi.selected_port {
                    self.panic_all_notes();
                    self.midi.selected_port = picked_midi;
                    self.midi.error = None;
                    if let Some(host) = &mut self.midi.host {
                        if let Some(port) = &self.midi.selected_port {
                            if let Err(err) = host.connect(port) {
                                self.midi.error = Some(err.to_string());
                                self.midi.selected_port = None;
                            }
                        } else {
                            host.disconnect();
                        }
                    }
                }
                if let Some(err) = &self.midi.error {
                    ui.colored_label(ui.visuals().error_fg_color, err);
                }
                if self.midi.last_activity_time.is_some_and(|t| ui_time - t < 0.5) {
                    ui.label("MIDI activity");
                }

                ui.separator();
                ui.collapsing("Engine Diagnostics", |ui| {
                    let errors = self.audio_host.as_ref().map_or(0, |host| host.error_count.load(Ordering::Relaxed));
                    let leaks = self.latest_telemetry.map_or(0, |snapshot| snapshot.leaked_garbage_count);
                    ui.monospace(format!("Output errors     {errors}\nRetired snapshots {}\nDropped snapshots {leaks}", self.retired_garbage_count));
                });
            });
        self.show_audio_settings = open;
        if !open {
            self.recording.input_testing = false;
        }
    }
}
