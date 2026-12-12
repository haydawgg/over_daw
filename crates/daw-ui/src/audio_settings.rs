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
        // Escape closes the settings window (it owns Escape while open, so the
        // recording-cancel route in `handle_keyboard_input` yields to it) —
        // unless a popup/dropdown or text field owns Escape this frame.
        if crate::modal_focus::escape_closes_dialog(self, ctx) {
            open = false;
        }
        crate::modal_focus::claim_modal_keyboard(ctx);
        // Opens under its toolbar button (top right), clear of the menu, transport, and
        // inspector; it can still be dragged anywhere.
        let content = ctx.content_rect();
        egui::Window::new("Audio & MIDI Settings")
            .open(&mut open)
            .pivot(egui::Align2::RIGHT_TOP)
            .default_pos(egui::pos2(content.right() - 12.0, content.top() + 40.0))
            .collapsible(false)
            .default_width(390.0)
            .max_height((content.height() - 70.0).max(300.0))
            .show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .max_height((content.height() - 160.0).max(180.0))
                .show(ui, |ui| {
                ui.label(crate::theme::heading("Audio output"));
                if self.available_hosts.len() > 1 {
                    let mut picked = self.selected_host_id;
                    ui.horizontal(|ui| {
                        crate::theme::caption_fixed(ui, "Backend");
                        crate::theme::Dropdown::new(
                            "Backend",
                            picked.map_or("System default", |id| id.name()),
                        )
                        .width(260.0)
                        .show(ui, |ui| {
                            for host in &self.available_hosts {
                                if ui
                                    .selectable_value(&mut picked, Some(host.id), host.name)
                                    .clicked()
                                {
                                    ui.close();
                                }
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
                    crate::theme::Dropdown::new(
                        "Output device",
                        picked_device.as_deref().unwrap_or("System default"),
                    )
                    .width(260.0)
                    .show(ui, |ui| {
                        if ui
                            .selectable_value(&mut picked_device, None, "System default")
                            .clicked()
                        {
                            ui.close();
                        }
                        for device in &self.available_devices {
                            if ui
                                .selectable_value(&mut picked_device, Some(device.name.clone()), &device.name)
                                .clicked()
                            {
                                ui.close();
                            }
                        }
                    });
                });
                if picked_device != self.selected_device {
                    self.start_audio_device(self.selected_host_id, picked_device.as_deref());
                }

                // Cached per (host, device): enumerating CPAL capabilities
                // every frame the window is open is wasteful.
                let caps = match &self.caps_cache {
                    Some((host_id, device, caps))
                        if *host_id == self.selected_host_id
                            && *device == self.selected_device =>
                    {
                        caps.clone()
                    }
                    _ => {
                        let caps = daw_engine::query_output_capabilities(
                            self.selected_host_id,
                            self.selected_device.as_deref(),
                        );
                        self.caps_cache = Some((
                            self.selected_host_id,
                            self.selected_device.clone(),
                            caps.clone(),
                        ));
                        caps
                    }
                };
                let mut picked_rate = self.output_sample_rate;
                ui.horizontal(|ui| {
                    crate::theme::caption_fixed(ui, "Sample rate");
                    crate::theme::Dropdown::new(
                        "Output sample rate",
                        picked_rate
                            .map_or_else(|| "Device default".to_owned(), |rate| format!("{rate} Hz")),
                    )
                    .width(260.0)
                    .show(ui, |ui| {
                        if ui
                            .selectable_value(&mut picked_rate, None, "Device default")
                            .clicked()
                        {
                            ui.close();
                        }
                        for rate in &caps.supported_rates {
                            if ui
                                .selectable_value(&mut picked_rate, Some(*rate), format!("{rate} Hz"))
                                .clicked()
                            {
                                ui.close();
                            }
                        }
                    });
                });
                if picked_rate != self.output_sample_rate {
                    self.output_sample_rate = picked_rate;
                    self.save_settings();
                    let device = self.selected_device.clone();
                    self.start_audio_device(self.selected_host_id, device.as_deref());
                }
                let effective_rate = self
                    .audio_host
                    .as_ref()
                    .map_or(picked_rate.unwrap_or(48_000), |host| host.sample_rate);
                let buffer_label = |frames: u32| {
                    format!(
                        "{frames} samples ({:.1} ms)",
                        frames as f32 * 1000.0 / effective_rate as f32
                    )
                };
                let mut picked_buffer = self.output_buffer_size;
                ui.horizontal(|ui| {
                    crate::theme::caption_fixed(ui, "Buffer size");
                    crate::theme::Dropdown::new(
                        "Output buffer size",
                        picked_buffer.map_or_else(
                            || "Driver default".to_owned(),
                            buffer_label,
                        ),
                    )
                    .width(260.0)
                    .show(ui, |ui| {
                        if ui
                            .selectable_value(&mut picked_buffer, None, "Driver default")
                            .clicked()
                        {
                            ui.close();
                        }
                        for frames in [64_u32, 128, 256, 512, 1024, 2048] {
                            if caps.min_buffer_size.is_some_and(|min| frames < min)
                                || caps.max_buffer_size.is_some_and(|max| frames > max)
                            {
                                continue;
                            }
                            if ui
                                .selectable_value(
                                    &mut picked_buffer,
                                    Some(frames),
                                    buffer_label(frames),
                                )
                                .clicked()
                            {
                                ui.close();
                            }
                        }
                    });
                });
                if picked_buffer != self.output_buffer_size {
                    self.output_buffer_size = picked_buffer;
                    self.save_settings();
                    let device = self.selected_device.clone();
                    self.start_audio_device(self.selected_host_id, device.as_deref());
                }

                ui.horizontal(|ui| {
                    if ui.add(crate::theme::Button::new("Refresh").small().tooltip("Look for new audio and MIDI devices")).clicked() {
                        self.caps_cache = None;
                        self.available_hosts = list_available_hosts();
                        self.available_devices = list_output_devices(self.selected_host_id).unwrap_or_default();
                        self.recording.available_inputs = list_input_devices(self.selected_host_id).unwrap_or_default();
                        match list_midi_input_ports() {
                            Ok(ports) => { self.midi.available_ports = ports; self.midi.error = None; }
                            Err(err) => self.midi.error = Some(err.to_string()),
                        }
                        if let Ok(ports) = daw_engine::list_midi_output_ports() {
                            self.available_midi_output_ports = ports;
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
                if let Some(note) = &self.audio_backend_note {
                    ui.label(
                        egui::RichText::new(note.as_str())
                            .size(12.0)
                            .color(crate::theme::palette::TEXT_MUTED),
                    );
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
                    crate::theme::Dropdown::new(
                        "Input device",
                        picked_input.as_deref().unwrap_or("System default"),
                    )
                    .width(260.0)
                    .show(ui, |ui| {
                        if ui
                            .selectable_value(&mut picked_input, None, "System default")
                            .clicked()
                        {
                            ui.close();
                        }
                        for device in &self.recording.available_inputs {
                            if ui
                                .selectable_value(&mut picked_input, Some(device.name.clone()), &device.name)
                                .clicked()
                            {
                                ui.close();
                            }
                        }
                    });
                    })
                    .response
                    .on_disabled_hover_text("Stop recording to change the input");
                });
                if picked_input != self.recording.input_device {
                    self.recording.input_device = picked_input;
                    // A cached failure belongs to the previous device.
                    self.recording.input_failure = None;
                    // Reopens on the new device next frame if anything still needs it.
                    self.close_live_input();
                    self.save_settings();
                }
                // Channels of the chosen device (the default device's real
                // count when none is picked explicitly).
                let device_channels = self
                    .recording
                    .available_inputs
                    .iter()
                    .find(|device| match &self.recording.input_device {
                        Some(name) => device.name == *name,
                        None => device.is_default,
                    })
                    .map(|device| device.channels)
                    .unwrap_or_else(|| {
                        self.recording
                            .live_input
                            .as_ref()
                            .map_or(2_u16, |input| input.channels)
                    })
                    .max(1);
                let mut picked_map = self.recording.input_channel_map;
                ui.horizontal(|ui| {
                    crate::theme::caption_fixed(ui, "Channels");
                    ui.add_enabled_ui(!recording_audio, |ui| {
                        crate::theme::Dropdown::new("Input channels", picked_map.label())
                            .width(260.0)
                            .show(ui, |ui| {
                                for channel in (0..device_channels).step_by(2) {
                                    if channel + 1 < device_channels
                                        && ui
                                            .selectable_value(
                                                &mut picked_map,
                                                daw_engine::InputChannelMap::StereoPair(channel),
                                                daw_engine::InputChannelMap::StereoPair(channel)
                                                    .label(),
                                            )
                                            .clicked()
                                    {
                                        ui.close();
                                    }
                                }
                                for channel in 0..device_channels {
                                    if ui
                                        .selectable_value(
                                            &mut picked_map,
                                            daw_engine::InputChannelMap::Mono(channel),
                                            daw_engine::InputChannelMap::Mono(channel).label(),
                                        )
                                        .clicked()
                                    {
                                        ui.close();
                                    }
                                }
                            });
                    })
                    .response
                    .on_disabled_hover_text("Stop recording to change the input channels");
                });
                if picked_map != self.recording.input_channel_map {
                    self.recording.input_channel_map = picked_map;
                    // Live-switchable: the capture callback reads the map atomically.
                    if let Some(input) = &self.recording.live_input {
                        input.set_channel_map(picked_map);
                    }
                    self.save_settings();
                }
                ui.horizontal(|ui| {
                    crate::theme::caption_fixed(ui, "Latency");
                    let tip = "Moves recorded audio earlier by this much to cancel the interface's round-trip delay. \
                         Record the metronome through a mic and raise this until the take lines up with the grid.";
                    let slider_resp = ui
                        .add(
                            crate::theme::Slider::new(&mut self.recording.offset_ms, -100.0..=200.0)
                                .reset(0.0)
                                .width(170.0)
                                .label("Audio latency"),
                        )
                        .on_hover_text(tip);
                    let offset_box = crate::theme::value_box_sized(
                        ui,
                        egui::vec2(crate::theme::VALUE_WIDTH, ui.spacing().interact_size.y),
                        egui::DragValue::new(&mut self.recording.offset_ms)
                            .range(-100.0..=200.0)
                            .speed(0.5)
                            .suffix(" ms")
                            .fixed_decimals(0),
                    )
                    .on_hover_text(tip);
                    if slider_resp.drag_stopped()
                        || offset_box.drag_stopped()
                        || offset_box.lost_focus()
                    {
                        self.save_settings();
                    }
                });
                ui.horizontal(|ui| {
                    let testing = self.recording.input_testing;
                    if ui
                        .add(
                            crate::theme::Button::new(if testing { "Stop Test" } else { "Test Input" })
                                .with_icon(crate::theme::Icon::Mic)
                                .small()
                                .toggled(testing, crate::theme::role::ONLINE, crate::theme::OnStyle::Tint)
                                .tooltip("Open the input and show its level in the status bar"),
                        )
                        .clicked()
                    {
                        self.recording.input_testing = !testing;
                        if self.recording.input_testing {
                            // An explicit re-test retries a cached open failure.
                            self.recording.input_failure = None;
                        }
                    }
                    if let Some(input) = &self.recording.live_input {
                        ui.weak(format!("{} · {} Hz", input.device_name, input.sample_rate));
                    }
                });

                ui.separator();
                ui.label(crate::theme::heading("MIDI input"));
                if self.audio_host.is_none() {
                    ui.weak("MIDI input needs an active audio output — choose one under Audio output above.");
                }
                crate::theme::caption_fixed(ui, "MIDI inputs");
                let input_ports = self.midi.available_ports.clone();
                if input_ports.is_empty() {
                    ui.weak("No MIDI input ports found.");
                }
                for port in input_ports {
                    let mut enabled = self.midi.enabled_ports.iter().any(|name| name == &port);
                    if ui.checkbox(&mut enabled, &port).changed() {
                        self.panic_all_notes();
                        self.midi.set_port_enabled(&port, enabled);
                        self.save_settings();
                        self.sync_armed_track();
                    }
                }
                crate::theme::caption_fixed(ui, "MIDI outputs");
                let output_ports = self.available_midi_output_ports.clone();
                if output_ports.is_empty() {
                    ui.weak("No MIDI output ports found.");
                }
                for port in output_ports {
                    let mut enabled = self.enabled_midi_output_ports.iter().any(|name| name == &port);
                    if ui.checkbox(&mut enabled, &port).changed() {
                        if enabled {
                            self.enabled_midi_output_ports.push(port.clone());
                            if let Some(output) = &mut self.midi_output
                                && let Err(err) = output.connect_port(&port)
                            {
                                self.set_status(err.to_string(), true, ui_time);
                            }
                        } else {
                            self.enabled_midi_output_ports.retain(|name| name != &port);
                            if let Some(output) = &mut self.midi_output {
                                output.disconnect_port(&port);
                            }
                        }
                        self.save_settings();
                    }
                }
                if let Some(err) = &self.midi.error {
                    ui.colored_label(ui.visuals().error_fg_color, err);
                }
                if self.midi.last_activity_time.is_some_and(|t| ui_time - t < 0.5) {
                    ui.label("MIDI activity");
                }
                if self.midi_learn_mode {
                    ui.separator();
                    crate::theme::caption_fixed(ui, "MIDI Learn");
                    match &self.midi_learn_target {
                        Some(target) => {
                            ui.label(format!(
                                "Waiting for hardware input → {}",
                                crate::midi_learn::midi_target_label_in_project(
                                    &self.project, target,
                                )
                            ));
                        }
                        None => {
                            ui.weak("Pick a target below, then move a hardware knob or play a note.");
                        }
                    }
                    let mut targets = vec![
                        daw_core::MidiLearnTarget::MasterVolume,
                        daw_core::MidiLearnTarget::TransportPlay,
                        daw_core::MidiLearnTarget::TransportStop,
                        daw_core::MidiLearnTarget::TransportRecord,
                    ];
                    if let Some(track_id) = self.selected_track_id {
                        targets.extend([
                            daw_core::MidiLearnTarget::TrackVolume { track_id },
                            daw_core::MidiLearnTarget::TrackPan { track_id },
                            daw_core::MidiLearnTarget::TrackMute { track_id },
                            daw_core::MidiLearnTarget::TrackSolo { track_id },
                        ]);
                        if let Some(track) = self.project.track(track_id) {
                            for send in &track.sends {
                                targets.push(daw_core::MidiLearnTarget::TrackSend {
                                    track_id,
                                    return_id: send.return_id,
                                });
                            }
                            for (index, modulator) in track.modulators.iter().enumerate() {
                                if matches!(
                                    modulator.source,
                                    daw_core::ModSource::Macro { .. }
                                ) {
                                    targets.push(daw_core::MidiLearnTarget::TrackMacro {
                                        track_id,
                                        mod_index: u8::try_from(index).unwrap_or(0),
                                    });
                                }
                            }
                        }
                    }
                    ui.horizontal_wrapped(|ui| {
                        for target in targets {
                            if ui
                                .add(crate::theme::Button::new(format!(
                                    "Learn {}",
                                    crate::midi_learn::midi_target_label_in_project(
                                        &self.project, &target,
                                    )
                                ))
                                .small())
                                .clicked()
                            {
                                self.arm_midi_learn(target, ui_time);
                            }
                        }
                    });
                }
                let mappings = self.project.midi_mappings.clone();
                if !mappings.is_empty() {
                    ui.collapsing(
                        format!("MIDI Mappings ({})", mappings.len()),
                        |ui| {
                            let mut delete: Option<usize> = None;
                            for (index, mapping) in mappings.iter().enumerate() {
                                ui.horizontal_wrapped(|ui| {
                                    let source = match mapping.source.kind {
                                        daw_core::MidiLearnSourceKind::Cc(cc) => {
                                            format!("Ch {} CC {cc}", mapping.source.channel + 1)
                                        }
                                        daw_core::MidiLearnSourceKind::Note(note) => {
                                            format!("Ch {} Note {note}", mapping.source.channel + 1)
                                        }
                                    };
                                    ui.monospace(source);
                                    ui.label("→");
                                    ui.label(crate::midi_learn::midi_target_label_in_project(
                                        &self.project,
                                        &mapping.target,
                                    ));
                                    let mut min = mapping.min;
                                    let mut max = mapping.max;
                                    let range_changed = ui
                                        .add(
                                            egui::DragValue::new(&mut min)
                                                .range(0.0..=1.0)
                                                .speed(0.01)
                                                .prefix("Min "),
                                        )
                                        .changed()
                                        || ui
                                            .add(
                                                egui::DragValue::new(&mut max)
                                                    .range(0.0..=1.0)
                                                    .speed(0.01)
                                                    .prefix("Max "),
                                            )
                                            .changed();
                                    if range_changed {
                                        let before = self.project.clone();
                                        if let Some(stored) =
                                            self.project.midi_mappings.get_mut(index)
                                        {
                                            stored.min = min.min(max);
                                            stored.max = max.max(min);
                                        }
                                        self.commit_edit(&before, crate::edit::Sync::NONE);
                                    }
                                    let mut invert = mapping.invert;
                                    if ui.checkbox(&mut invert, "Invert").changed() {
                                        let before = self.project.clone();
                                        if let Some(stored) =
                                            self.project.midi_mappings.get_mut(index)
                                        {
                                            stored.invert = invert;
                                        }
                                        self.commit_edit(&before, crate::edit::Sync::NONE);
                                    }
                                    if ui
                                        .add(crate::theme::Button::new("Delete").small())
                                        .clicked()
                                    {
                                        delete = Some(index);
                                    }
                                });
                            }
                            if let Some(index) = delete {
                                let before = self.project.clone();
                                if index < self.project.midi_mappings.len() {
                                    self.project.midi_mappings.remove(index);
                                    self.commit_edit(&before, crate::edit::Sync::NONE);
                                    self.sync_consumed_midi_ccs();
                                }
                            }
                        },
                    );
                }

                ui.separator();
                ui.collapsing("Engine Diagnostics", |ui| {
                    let errors = self.audio_host.as_ref().map_or(0, |host| host.error_count.load(Ordering::Relaxed));
                    let leaks = self.latest_telemetry.map_or(0, |snapshot| snapshot.leaked_garbage_count);
                    ui.monospace(format!("Output errors     {errors}\nRetired snapshots {}\nDropped snapshots {leaks}", self.retired_garbage_count));
                    if let Some(detail) = self
                        .audio_host
                        .as_ref()
                        .and_then(|host| host.last_stream_error())
                    {
                        ui.label(format!("Last stream error: {detail}"));
                    }
                    if errors > 0
                        && ui
                            .add(crate::theme::Button::new("Reconnect output device").small())
                            .clicked()
                    {
                        let host_id = self.selected_host_id;
                        let device = self.selected_device.clone();
                        self.start_audio_device(host_id, device.as_deref());
                    }
                });
                });
            });
        self.show_audio_settings = open;
        if !open {
            self.recording.input_testing = false;
        }
    }
}
