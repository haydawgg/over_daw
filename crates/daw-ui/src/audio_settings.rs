//! Device choices are private to the settings window until Apply succeeds.
//! Live tests have a separate lifetime and never start a recording.
use crate::{
    DawApp,
    app_settings::AppSettings,
    theme::{self, palette, role},
};
use daw_engine::{
    AudioHostInfo, AudioInput, HostId, InputChannelMap, OutputDeviceInfo, list_available_hosts,
    list_input_devices, list_midi_input_ports, list_output_devices,
};
use eframe::egui;
use std::sync::{Arc, atomic::Ordering};

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Output {
    pub backend: Option<String>,
    pub device: Option<String>,
    pub rate: Option<u32>,
    pub buffer: Option<u32>,
    pub safe_mode: bool,
}

impl Output {
    pub fn from_settings(settings: &AppSettings) -> Self {
        Self {
            backend: settings.output_backend.clone(),
            device: settings.output_device.clone(),
            rate: settings.output_sample_rate,
            buffer: settings.output_buffer_size,
            safe_mode: settings.audio_safe_mode,
        }
    }

    pub fn host(&self, hosts: &[AudioHostInfo]) -> Result<Option<HostId>, String> {
        self.backend
            .as_ref()
            .map(|name| {
                hosts
                    .iter()
                    .find(|h| h.name == name)
                    .map(|h| h.id)
                    .ok_or_else(|| {
                        format!(
                            "The {name} backend is unavailable. Choose another backend or refresh."
                        )
                    })
            })
            .transpose()
    }
}

#[derive(Clone, PartialEq)]
struct Choices {
    output: Output,
    input: Option<String>,
    map: InputChannelMap,
    offset_ms: f32,
    midi_in: Vec<String>,
    midi_out: Vec<String>,
}

impl Choices {
    fn current(app: &DawApp) -> Self {
        Self {
            output: app.requested_output.clone(),
            input: app.recording.input_device.clone(),
            map: app.recording.input_channel_map,
            offset_ms: app.recording.offset_ms,
            midi_in: app.midi.enabled_ports.clone(),
            midi_out: app.enabled_midi_output_ports.clone(),
        }
    }
}

pub(super) struct Draft {
    choices: Choices,
    outputs: Vec<OutputDeviceInfo>,
    inputs: Vec<OutputDeviceInfo>,
    midi_tab: bool,
    message: Option<String>,
    test: Option<AudioInput>,
    input_peak: f32,
    output_peak: f32,
    tone_until: Option<f64>,
}

impl Draft {
    fn new(app: &DawApp) -> Self {
        Self {
            choices: Choices::current(app),
            outputs: app.available_devices.clone(),
            inputs: app.recording.available_inputs.clone(),
            midi_tab: app.midi_learn_mode,
            message: None,
            test: None,
            input_peak: 0.,
            output_peak: 0.,
            tone_until: None,
        }
    }

    fn rescan(&mut self, app: &mut DawApp) {
        self.stop_tests(app);
        self.message = None;
        self.outputs.clear();
        self.inputs.clear();
        app.caps_cache = None;
        match self.choices.output.host(&app.available_hosts) {
            Ok(id) => {
                match list_output_devices(id) {
                    Ok(devices) => self.outputs = devices,
                    Err(e) => self.message = Some(e.to_string()),
                }
                self.inputs = list_input_devices(id).unwrap_or_default();
            }
            Err(e) => self.message = Some(e),
        }
    }

    fn refresh(&mut self, app: &mut DawApp) {
        app.available_hosts = list_available_hosts();
        self.rescan(app);
        match list_midi_input_ports() {
            Ok(ports) => {
                app.midi.available_ports = ports;
                app.midi.error = None;
            }
            Err(e) => app.midi.error = Some(e.to_string()),
        }
        if let Ok(ports) = daw_engine::list_midi_output_ports() {
            app.available_midi_output_ports = ports;
        }
    }

    fn stop_tests(&mut self, app: &mut DawApp) {
        self.stop_tone(app);
        self.test = None;
        app.recording.input_testing = false;
        self.input_peak = 0.;
    }

    fn stop_tone(&mut self, app: &mut DawApp) {
        if self.tone_until.take().is_some() {
            app.send_command(daw_core::Command::PreviewAudio(None));
            app.send_command(daw_core::Command::SetPreviewGain(app.samples.preview_gain));
        }
    }

    fn output_test(&mut self, app: &mut DawApp, now: f64) {
        if self.tone_until.is_some() {
            self.stop_tone(app);
        } else if let Some(rate) = app.audio_host.as_ref().map(|h| h.sample_rate) {
            app.stop_sample_preview();
            app.send_command(daw_core::Command::SetPreviewGain(0.5));
            app.send_command(daw_core::Command::PreviewAudio(Some(Arc::new(test_tone(
                rate,
            )))));
            self.tone_until = Some(now + 1.);
        }
    }

    fn input_test(&mut self, app: &mut DawApp) {
        if self.test.take().is_some() || app.recording.input_testing {
            app.recording.input_testing = false;
            return;
        }
        self.message = None;
        let choice = &self.choices;
        if choice.output.backend == app.requested_output.backend
            && choice.input == app.recording.input_device
            && choice.map == app.recording.input_channel_map
            && app.recording.live_input.is_some()
        {
            app.recording.input_testing = true;
            return;
        }
        let opened = choice.output.host(&app.available_hosts).and_then(|id| {
            AudioInput::start(id, choice.input.as_deref(), choice.map).map_err(|e| e.to_string())
        });
        match opened {
            Ok(input) => {
                self.test = Some(input);
                self.input_peak = 0.;
            }
            Err(err) => self.message = Some(format!("Input test failed. {err}")),
        }
    }
}

fn test_tone(rate: u32) -> daw_core::DecodedAudio {
    // One second of 440 Hz at a low level with a 15 ms ramp at each end.
    let frames = rate as usize;
    let samples: Vec<_> = (0..frames)
        .map(|i| {
            let ramp = (i.min(frames - 1 - i) as f32 / (0.015 * rate as f32)).min(1.);
            let phase = std::f32::consts::TAU * 440. * i as f32 / rate as f32;
            0.16 * ramp * phase.sin()
        })
        .collect();
    daw_core::DecodedAudio::from_channels(rate, samples.clone(), samples, vec![])
}

impl DawApp {
    fn apply_ports(&mut self, inputs: &[String], outputs: &[String]) -> Result<(), String> {
        if self.midi.enabled_ports == inputs && self.enabled_midi_output_ports == outputs {
            return Ok(());
        }
        self.panic_all_notes();
        for port in self.midi.enabled_ports.clone() {
            if !inputs.contains(&port) {
                self.midi.set_port_enabled(&port, false);
            }
        }
        for port in inputs {
            if !self.midi.enabled_ports.contains(port) {
                self.midi.error = None;
                self.midi.set_port_enabled(port, true);
                if let Some(err) = self.midi.error.clone() {
                    self.midi.set_port_enabled(port, false);
                    return Err(err);
                }
            }
        }
        for port in self.enabled_midi_output_ports.clone() {
            if !outputs.contains(&port) {
                if let Some(host) = &mut self.midi_output {
                    host.disconnect_port(&port);
                }
                self.enabled_midi_output_ports.retain(|n| *n != port);
            }
        }
        for port in outputs {
            if !self.enabled_midi_output_ports.contains(port) {
                if let Some(host) = &mut self.midi_output {
                    host.connect_port(port).map_err(|e| e.to_string())?;
                }
                self.enabled_midi_output_ports.push(port.clone());
            }
        }
        self.sync_armed_track();
        Ok(())
    }

    fn apply_audio_choices(&mut self, draft: &mut Draft, reconnect: bool) -> Result<(), String> {
        if self.recording.session.is_some() || self.recording.is_finalizing() {
            return Err("Finish recording before changing devices.".into());
        }
        let new = &draft.choices;
        let old = Choices::current(self);
        let restart = reconnect || self.audio_host.is_none() || old.output != new.output;
        new.output.host(&self.available_hosts)?;
        if new.input != old.input
            && let Some(name) = &new.input
            && !draft.inputs.iter().any(|device| device.name == *name)
        {
            return Err(format!(
                "Input “{name}” is unavailable. Refresh the device list."
            ));
        }
        if restart
            && let Some(name) = &new.output.device
            && !draft.outputs.iter().any(|device| device.name == *name)
        {
            return Err(format!(
                "Output “{name}” is unavailable. Refresh the device list."
            ));
        }
        draft.stop_tests(self);
        let new = &draft.choices;
        // A failed output restart already restores the last effective stream.
        // Undo any preceding port changes too, before settings can autosave.
        let result = self
            .apply_ports(&new.midi_in, &new.midi_out)
            .and_then(|()| {
                if restart {
                    self.start_audio_device(new.output.clone())
                } else {
                    Ok(())
                }
            });
        if let Err(reason) = result {
            let restored = self.apply_ports(&old.midi_in, &old.midi_out);
            self.midi.enabled_ports = old.midi_in;
            self.enabled_midi_output_ports = old.midi_out;
            self.sync_armed_track();
            return Err(match restored {
                Ok(()) => reason,
                Err(e) => format!("{reason}. Could not reconnect previous MIDI ports. {e}"),
            });
        }
        if old.input != new.input {
            self.close_live_input();
            self.recording.input_device = new.input.clone();
            self.recording.input_failure = None;
        }
        self.recording.input_channel_map = new.map;
        if let Some(input) = &self.recording.live_input {
            input.set_channel_map(new.map);
        }
        self.recording.offset_ms = new.offset_ms;
        self.audio_setup_complete = true;
        draft.choices = Choices::current(self);
        Ok(())
    }

    pub(crate) fn draw_audio_settings(&mut self, ctx: &egui::Context, now: f64) {
        let mut open = self.show_audio_settings;
        if !open && self.audio_draft.is_none() {
            return;
        }
        let mut d = self.audio_draft.take().unwrap_or_else(|| {
            let mut draft = Draft::new(self);
            if !self.recording.inputs_listed || self.audio_host.is_none() {
                draft.rescan(self);
            }
            draft
        });
        let first = !self.audio_setup_complete;
        let size = ctx.content_rect().size();
        let mut close = false;
        if d.tone_until.is_some_and(|end| now >= end) {
            d.stop_tone(self);
        }
        if open {
            let width = (size.x - 55.).clamp(320., 750.);
            let height = (size.y - 42.).clamp(260., 535.);
            let locked = self.recording.session.is_some() || self.recording.is_finalizing();
            let mut apply = false;
            let mut reconnect = false;
            egui::Window::new(if first {
                "Set up audio"
            } else {
                "Audio & MIDI Settings"
            })
            .id(crate::modal_focus::Window::Settings.id())
            .open(&mut open)
            .default_pos(ctx.content_rect().center() - egui::vec2(width, height) * 0.5)
            .fixed_size(egui::vec2(width, height))
            .collapsible(false)
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(&mut d.midi_tab, false, "Audio");
                    if ui.selectable_value(&mut d.midi_tab, true, "MIDI").changed() {
                        d.stop_tests(self);
                    }
                    ui.separator();
                    if ui.button("Refresh").clicked() {
                        d.refresh(self);
                    }
                    if ui.button("Release all notes").clicked() {
                        self.panic_all_notes();
                    }
                    let clean = d.choices == Choices::current(self);
                    if ui
                        .add_enabled(clean, egui::Button::new("Diagnostics"))
                        .clicked()
                    {
                        self.reliability.open = true;
                        close = true;
                    }
                });
                ui.separator();
                let scroll_height = (ui.available_height() - 48.).max(100.);
                egui::ScrollArea::vertical()
                    .id_salt(("device_options", d.midi_tab))
                    .max_height(scroll_height)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if d.midi_tab {
                            self.midi_choices(ui, &mut d, now);
                        } else {
                            if first {
                                ui.weak(
                                    "Choose your devices, apply changes, then test the output.",
                                );
                            }
                            self.live_output(ui, &mut d, now, locked);
                            ui.add_space(4.);
                            if ui.available_width() >= 620. {
                                ui.columns(2, |columns| {
                                    self.output_choices(&mut columns[0], &mut d);
                                    self.input_choices(&mut columns[1], &mut d, locked);
                                });
                            } else {
                                self.output_choices(ui, &mut d);
                                self.input_choices(ui, &mut d, locked);
                            }
                        }
                        if let Some(note) = &self.audio_backend_note {
                            ui.weak(note);
                        }
                        if let Some(error) = d.message.as_ref().or(self.audio_error.as_ref()) {
                            ui.colored_label(role::SOLO, error);
                        }
                    });
                ui.separator();
                let changed = d.choices != Choices::current(self);
                ui.horizontal_wrapped(|ui| {
                    let can_apply = !locked && (first || changed || self.audio_host.is_none());
                    if ui
                        .add_enabled(can_apply, theme::Button::primary("Apply"))
                        .clicked()
                    {
                        apply = true;
                    }
                    let label = if changed || first { "Cancel" } else { "Done" };
                    if ui.button(label).clicked() {
                        close = true;
                    }
                    let reconnect_button = egui::Button::new("Reconnect");
                    if ui
                        .add_enabled(!locked && !changed, reconnect_button)
                        .on_hover_text("Restart the applied audio output")
                        .clicked()
                    {
                        reconnect = true;
                    }
                    if locked {
                        ui.weak("Finish recording to apply changes");
                    } else if changed {
                        ui.colored_label(role::SOLO, "Pending changes");
                    } else if self.audio_host.is_some() {
                        ui.weak("Using applied settings");
                    }
                });
            });
            if apply || reconnect {
                d.message = self.apply_audio_choices(&mut d, reconnect).err();
                if let Some(err) = &d.message {
                    self.set_status(err.clone(), true, now);
                } else {
                    self.save_settings();
                }
            }
        }
        self.show_audio_settings = open && !close;
        if self.show_audio_settings {
            self.audio_draft = Some(d);
        } else {
            d.stop_tests(self);
        }
    }

    fn live_output(&mut self, ui: &mut egui::Ui, d: &mut Draft, now: f64, locked: bool) {
        card(ui, |ui| {
            let mut test = false;
            ui.horizontal_wrapped(|ui| {
                if let Some(host) = &self.audio_host {
                    theme::badge(ui, "Active output", role::ONLINE);
                    ui.label(theme::heading(&host.device_name));
                    ui.weak(format!(
                        "{} · {} Hz · {} ch",
                        host.host_id.name(), host.sample_rate, host.channels
                    ));
                    if let Some(s) = self.latest_telemetry.filter(|s| s.block_frames > 0) {
                        let buffer_ms = 1000. * s.block_frames as f64 / host.sample_rate as f64;
                        ui.weak(format!("{} frames · {buffer_ms:.1} ms buffer", s.block_frames));
                    }
                    let delay = host.playback_delay_us.load(Ordering::Relaxed);
                    if delay > 0 {
                        ui.weak(format!("{:.1} ms output", delay as f64 / 1000.))
                            .on_hover_text("Driver estimate from the callback to playback. Input latency is separate.");
                    } else {
                        ui.weak("Output delay unavailable");
                    }
                } else {
                    theme::badge(ui, "Offline", role::SOLO);
                    ui.weak("Select an output and click Apply.");
                }
            });
            ui.horizontal(|ui| {
                test = ui
                    .add_enabled(
                        !locked && self.audio_host.is_some(),
                        egui::Button::new(if d.tone_until.is_some() {
                            "Stop tone"
                        } else {
                            "Test tone"
                        }),
                    )
                    .on_hover_text("Play one second of 440 Hz through the active output")
                    .clicked();
                let live = self
                    .channels
                    .as_ref()
                    .map_or(0., |ch| ch.telemetry.monitor_peak());
                d.output_peak = live.max(d.output_peak * 0.85);
                level(ui, d.output_peak, "Output");
            });
            if test {
                d.output_test(self, now);
            }
        });
    }

    fn output_choices(&mut self, ui: &mut egui::Ui, d: &mut Draft) {
        card(ui, |ui| {
            ui.label(theme::heading("Requested output"));
            let old = d.choices.output.backend.clone();
            let backends = self
                .available_hosts
                .iter()
                .map(|h| (Some(h.name.to_owned()), h.name.to_owned()));
            choose(
                ui,
                "Backend",
                &mut d.choices.output.backend,
                std::iter::once((None, "System default".into())).chain(backends),
                old.as_deref(),
            );
            if d.choices.output.backend != old {
                d.choices.output.device = None;
                d.rescan(self);
            }
            let output = &mut d.choices.output;
            device_picker(ui, "Output", &mut output.device, &d.outputs);
            let id = output.host(&self.available_hosts).ok().flatten();
            if !self
                .caps_cache
                .as_ref()
                .is_some_and(|(h, dev, _)| *h == id && *dev == output.device)
            {
                let caps = daw_engine::query_output_capabilities(id, output.device.as_deref());
                self.caps_cache = Some((id, output.device.clone(), caps));
            }
            let caps = &self.caps_cache.as_ref().unwrap().2;
            let rates = caps
                .supported_rates
                .iter()
                .map(|r| (Some(*r), format!("{r} Hz")));
            let rate = output.rate.map(|r| format!("{r} Hz"));
            choose(
                ui,
                "Rate",
                &mut output.rate,
                std::iter::once((None, "Device default".into())).chain(rates),
                rate.as_deref(),
            );
            let sizes = [64, 128, 256, 512, 1024, 2048]
                .into_iter()
                .filter(|n| {
                    caps.min_buffer_size.is_none_or(|min| *n >= min)
                        && caps.max_buffer_size.is_none_or(|max| *n <= max)
                })
                .map(|n| (Some(n), format!("{n} frames")));
            let buffer = output.buffer.map(|n| format!("{n} frames"));
            choose(
                ui,
                "Buffer",
                &mut output.buffer,
                std::iter::once((None, "Driver default".into())).chain(sizes),
                buffer.as_deref(),
            );
            ui.checkbox(&mut output.safe_mode, "Safe mode");
            ui.weak("Skip third-party plug-ins during live playback.");
        });
    }

    fn input_choices(&mut self, ui: &mut egui::Ui, d: &mut Draft, locked: bool) {
        card(ui, |ui| {
            ui.label(theme::heading("Recording input"));
            let old = d.choices.input.clone();
            let old_map = d.choices.map;
            device_picker(ui, "Input", &mut d.choices.input, &d.inputs);
            let selected = d.inputs.iter().find(|device| {
                d.choices
                    .input
                    .as_ref()
                    .map_or(device.is_default, |name| *name == device.name)
            });
            let missing = selected.is_none();
            let count = selected
                .map_or(2, |device| device.channels)
                .clamp(1, daw_engine::MAX_CAPTURE_CHANNELS as u16);
            if old != d.choices.input {
                d.choices.map = if count == 1 {
                    InputChannelMap::Mono(0)
                } else {
                    InputChannelMap::default()
                };
                d.test = None;
                self.recording.input_testing = false;
            }
            let maps = (0..count.saturating_sub(1))
                .step_by(2)
                .map(InputChannelMap::StereoPair)
                .chain((0..count).map(InputChannelMap::Mono))
                .map(|map| (map, map.label()));
            let label = d.choices.map.label();
            choose(ui, "Channels", &mut d.choices.map, maps, Some(&label));
            if old_map != d.choices.map {
                if let Some(test) = &d.test {
                    test.set_channel_map(d.choices.map);
                }
                self.recording.input_testing = false;
            }
            ui.horizontal(|ui| {
                ui.weak("Offset");
                ui.add(
                    egui::Slider::new(&mut d.choices.offset_ms, -100.0..=200.0)
                        .fixed_decimals(1)
                        .suffix(" ms"),
                )
                    .on_hover_text("Positive values move recorded audio earlier to compensate for round-trip delay.");
            });
            ui.horizontal(|ui| {
                let testing = d.test.is_some() || self.recording.input_testing;
                if ui
                    .add_enabled(
                        !locked,
                        egui::Button::new(if testing { "Stop test" } else { "Test input" }),
                    )
                    .clicked()
                {
                    d.input_test(self);
                }
                if let Some(test) = &mut d.test {
                    test.discard();
                    d.input_peak = test.take_peak().max(d.input_peak * 0.85);
                } else {
                    d.input_peak = self.recording.input_level;
                }
                level(ui, d.input_peak, "Input");
            });
            if let Some(input) = d.test.as_ref().or(self.recording.live_input.as_ref()) {
                ui.weak(format!("{} · {} Hz", input.device_name, input.sample_rate));
            } else if let Some(name) = &d.choices.input
                && missing
            {
                ui.colored_label(
                    role::SOLO,
                    format!("“{name}” is unavailable. Choose a replacement."),
                );
            } else {
                ui.weak("Test input opens the microphone without recording.");
            }
        });
    }

    fn midi_choices(&mut self, ui: &mut egui::Ui, d: &mut Draft, ui_time: f64) {
        if self.audio_host.is_none() {
            ui.weak("MIDI ports need an active audio output.");
        }
        ui.columns(2, |cols| {
            ports(
                &mut cols[0],
                "MIDI inputs",
                &self.midi.available_ports,
                &mut d.choices.midi_in,
            );
            ports(
                &mut cols[1],
                "MIDI outputs",
                &self.available_midi_output_ports,
                &mut d.choices.midi_out,
            );
        });
        if let Some(err) = &self.midi.error {
            ui.colored_label(role::SOLO, err);
        }
        if self
            .midi
            .last_activity_time
            .is_some_and(|t| ui_time - t < 0.5)
        {
            ui.label("MIDI activity");
        }
        if self.midi_learn_mode || !self.project.midi_mappings.is_empty() {
            ui.weak("Project mapping edits apply immediately and support Undo.");
        }
        if self.midi_learn_mode {
            ui.separator();
            crate::theme::caption_fixed(ui, "MIDI Learn");
            match &self.midi_learn_target {
                Some(target) => {
                    ui.label(format!(
                        "Waiting for hardware input → {}",
                        crate::midi_learn::midi_target_label_in_project(&self.project, target,)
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
                        if matches!(modulator.source, daw_core::ModSource::Macro { .. }) {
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
                        .add(
                            crate::theme::Button::new(format!(
                                "Learn {}",
                                crate::midi_learn::midi_target_label_in_project(
                                    &self.project,
                                    &target,
                                )
                            ))
                            .small(),
                        )
                        .clicked()
                    {
                        self.arm_midi_learn(target, ui_time);
                    }
                }
            });
        }
        let mappings = self.project.midi_mappings.clone();
        if !mappings.is_empty() {
            ui.collapsing(format!("MIDI Mappings ({})", mappings.len()), |ui| {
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
                            if let Some(stored) = self.project.midi_mappings.get_mut(index) {
                                stored.min = min.min(max);
                                stored.max = max.max(min);
                            }
                            self.commit_edit(&before, crate::edit::Sync::NONE);
                        }
                        let mut invert = mapping.invert;
                        if ui.checkbox(&mut invert, "Invert").changed() {
                            let before = self.project.clone();
                            if let Some(stored) = self.project.midi_mappings.get_mut(index) {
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
            });
        }
    }
}

fn ports(ui: &mut egui::Ui, title: &str, available: &[String], enabled: &mut Vec<String>) {
    card(ui, |ui| {
        ui.label(theme::heading(title));
        let mut all = available.to_vec();
        all.extend(
            enabled
                .iter()
                .filter(|port| !available.contains(port))
                .cloned(),
        );
        if all.is_empty() {
            ui.weak("No ports found");
        }
        for port in all {
            let mut on = enabled.contains(&port);
            let label = if available.contains(&port) {
                port.clone()
            } else {
                format!("{port} (offline)")
            };
            if ui.checkbox(&mut on, label).changed() {
                if on {
                    enabled.push(port);
                } else {
                    enabled.retain(|p| *p != port);
                }
            }
        }
    });
}

fn card(ui: &mut egui::Ui, contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(palette::BG1)
        .inner_margin(12)
        .corner_radius(8.)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            contents(ui);
        });
}

fn level(ui: &mut egui::Ui, peak: f32, label: &str) {
    let db = 20. * peak.max(1e-6).log10();
    let value = ((db + 60.) / 60.).clamp(0., 1.);
    let color = if db >= 0. {
        role::DANGER
    } else if db > -6. {
        role::SOLO
    } else {
        role::ONLINE
    };
    let text = if db < -60. {
        "−∞ dB".to_owned()
    } else {
        format!("{db:.1} dB")
    };
    ui.add(
        egui::ProgressBar::new(value)
            .desired_width((ui.available_width() - 74.).max(48.))
            .desired_height(9.)
            .fill(color),
    )
    .on_hover_text(format!("{label} peak"));
    ui.monospace(text);
}

fn device_picker(
    ui: &mut egui::Ui,
    label: &str,
    current: &mut Option<String>,
    devices: &[OutputDeviceInfo],
) {
    let old = current.clone();
    let list = devices
        .iter()
        .map(|d| (Some(d.name.clone()), d.name.clone()));
    choose(
        ui,
        label,
        current,
        std::iter::once((None, "System default".into())).chain(list),
        old.as_deref(),
    );
}

fn choose<T: PartialEq>(
    ui: &mut egui::Ui,
    label: &str,
    current: &mut T,
    options: impl Iterator<Item = (T, String)>,
    fallback: Option<&str>,
) {
    let options = options.collect::<Vec<_>>();
    let selected = options.iter().find(|(key, _)| key == current).map_or_else(
        || fallback.unwrap_or("Unavailable").to_owned(),
        |(_, s)| s.clone(),
    );
    ui.horizontal(|ui| {
        ui.add_sized(
            [72., 22.],
            egui::Label::new(egui::RichText::new(label).color(palette::TEXT_MUTED))
                .halign(egui::Align::LEFT),
        );
        theme::Dropdown::new(label, selected)
            .accessible_label(label)
            .width(ui.available_width())
            .show(ui, |ui| {
                for (key, name) in options {
                    if ui.selectable_value(current, key, name).clicked() {
                        ui.close();
                    }
                }
            });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tone_reaches_output_meter_only_and_fades_to_silence() {
        let rate = 48_000;
        let tone = test_tone(rate);
        assert_eq!(tone.frame_count(), rate as usize);
        assert_eq!(tone.left_slice(), tone.right_slice());
        assert_eq!(tone.left_slice()[0], 0.);
        assert_eq!(tone.left_slice().last(), Some(&0.));
        assert!(tone.left_slice().iter().all(|s| s.abs() <= 0.16));
        let (mut engine, mut channels) =
            daw_engine::AudioEngine::from_project(rate, &crate::empty_project());
        channels
            .cmd_tx
            .push(daw_core::Command::PreviewAudio(Some(Arc::new(tone))))
            .unwrap();
        let mut out = [0.; 2048];
        engine.render_interleaved_f32(&mut out, 2);
        let peak = out.iter().fold(0f32, |m, s| m.max(s.abs()));
        assert!(peak > 0.05 && peak < 0.1);
        assert_eq!(channels.telemetry.monitor_peak(), peak);
        let master = channels.telemetry.read_and_reset_peaks();
        assert_eq!((master.peak_left, master.peak_right), (0., 0.));
        for _ in 0..48 {
            engine.render_interleaved_f32(&mut out, 2);
        }
        assert_eq!(channels.telemetry.monitor_peak(), 0.);
    }

    #[test]
    fn unavailable_devices_do_not_change_preferences_or_restart_audio() {
        let mut app = DawApp::desktop();
        let old = app.current_settings();
        let telemetry = app.channels.as_ref().map(|ch| ch.telemetry.clone());
        for kind in ["backend", "output", "input"] {
            let mut d = Draft::new(&app);
            let missing = Some("missing device 57df68d8".to_owned());
            match kind {
                "backend" => d.choices.output.backend = missing,
                "output" => d.choices.output.device = missing,
                _ => d.choices.input = missing,
            }
            d.choices.output.safe_mode = !d.choices.output.safe_mode;
            d.choices.offset_ms = 73.;
            d.choices.midi_in.push("Another port".into());
            assert!(app.apply_audio_choices(&mut d, false).is_err());
            assert_eq!(app.current_settings(), old);
            if let Some(tel) = &telemetry {
                assert!(Arc::ptr_eq(tel, &app.channels.as_ref().unwrap().telemetry));
            }
        }
    }

    #[test]
    fn apply_preserves_unavailable_named_input_and_captures_requested_defaults() {
        let mut app = DawApp::desktop();
        app.recording.input_device = Some("Disconnected microphone".into());
        let mut d = Draft::new(&app);
        d.choices.offset_ms = 31.5;
        d.choices.map = InputChannelMap::Mono(0);
        d.inputs.clear();
        if app.audio_host.is_none() {
            assert!(app.apply_audio_choices(&mut d, false).is_err());
            return;
        }
        app.apply_audio_choices(&mut d, false).unwrap();
        let settings = app.current_settings();
        assert_eq!(
            settings.input_device.as_deref(),
            Some("Disconnected microphone")
        );
        assert_eq!(settings.record_offset_ms, 31.5);
        assert_eq!(settings.input_channels, InputChannelMap::Mono(0));
        assert!(settings.audio_setup_complete);
        assert_eq!(Output::from_settings(&settings), app.requested_output);
        assert!(app.recording.live_input.is_none());
    }

    #[test]
    fn setup_cancel_discards_draft_without_restarting_or_saving() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut app = DawApp::new();
        app.audio_setup_complete = false;
        app.show_audio_settings = true;
        let before = app.current_settings();
        let history = app.history.undo_len();
        let draw = |app: &mut DawApp, events| {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(840., 580.),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(raw, |ui| app.draw_audio_settings(ui.ctx(), 1.));
            output.textures_delta.clear();
            output.shapes
        };
        let click = |app: &mut DawApp, label: &str| {
            draw(app, vec![]);
            let pos = draw(app, vec![])
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == label => {
                        Some(t.visual_bounding_rect().center())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing {label}"));
            assert!(pos.y < 580.);
            for pressed in [true, false] {
                draw(
                    app,
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            pressed,
                            button: egui::PointerButton::Primary,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                );
            }
        };
        click(&mut app, "Safe mode");
        assert_ne!(
            app.audio_draft.as_ref().unwrap().choices.output.safe_mode,
            before.audio_safe_mode
        );
        assert_eq!(before, app.current_settings());
        app.recording.input_testing = true;
        app.audio_draft.as_mut().unwrap().tone_until = Some(2.);
        click(&mut app, "MIDI");
        assert!(!app.recording.input_testing);
        assert!(app.audio_draft.as_ref().unwrap().tone_until.is_none());
        click(&mut app, "Cancel");
        assert!(app.audio_draft.is_none() && !app.show_audio_settings);
        assert_eq!(before, app.current_settings());
        assert_eq!(history, app.history.undo_len());
    }
}
