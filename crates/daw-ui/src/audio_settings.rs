//! Device choices are private to the settings window until Apply succeeds.
//! Live tests have a separate lifetime and never start a recording.
use crate::theme::PickerExt as _;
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

/// The actual endpoints can change behind a "system default" selection.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct CalibratedPath {
    backend: String,
    output: String,
    output_rate: u32,
    buffer: Option<u32>,
    input: String,
    input_rate: u32,
}

impl CalibratedPath {
    fn matches(&self, host: &daw_engine::AudioHost, input: Option<&AudioInput>) -> bool {
        self.backend == host.host_id.name()
            && self.output == host.device_name
            && self.output_rate == host.sample_rate
            && self.buffer == host.requested_buffer_size
            && input.is_none_or(|i| self.input == i.device_name && self.input_rate == i.sample_rate)
    }
}

#[derive(Clone, PartialEq)]
struct Choices {
    output: Output,
    input: Option<String>,
    map: InputChannelMap,
    offset_ms: f32,
    measured: Option<CalibratedPath>,
    midi_in: Vec<String>,
    midi_out: Vec<String>,
}

impl Choices {
    fn same_path(&self, old: &Self) -> bool {
        self.output.backend == old.output.backend
            && self.output.device == old.output.device
            && self.output.rate == old.output.rate
            && self.output.buffer == old.output.buffer
            && self.input == old.input
            && self.map == old.map
    }

    fn stale(&self, old: &Self) -> bool {
        self.measured.is_some() && !self.same_path(old)
    }

    fn offset_for_apply(&self, old: &Self) -> (f32, Option<CalibratedPath>) {
        if self.stale(old) {
            (0., None)
        } else {
            (self.offset_ms, self.measured.clone())
        }
    }

    fn current(app: &DawApp) -> Self {
        Self {
            output: app.audio.requested_output.clone(),
            input: app.recording.input_device.clone(),
            map: app.recording.input_channel_map,
            offset_ms: app.recording.offset_ms,
            measured: app.recording.calibrated_path.clone(),
            midi_in: app.midi.enabled_ports.clone(),
            midi_out: app.midi_out.enabled_ports.clone(),
        }
    }
}

fn output_errors(app: &DawApp) -> u64 {
    app.audio.host.as_ref().map_or(0, |host| {
        host.error_count
            .load(Ordering::Relaxed)
            .saturating_add(host.xruns.load(Ordering::Relaxed))
    })
}

struct Calibration {
    input: AudioInput,
    measurement: daw_engine::calibration::Measurement,
    ready: std::time::Instant,
    sent: Option<(std::time::Instant, u64)>,
    output_errors: u64,
}

impl Draft {
    fn show_calibration_setup(&mut self, app: &mut DawApp, ui: &mut egui::Ui, locked: bool) {
        ui.heading("Automatic latency calibration");
        ui.label(
            "1. Turn off input monitoring in OverDAW and direct monitoring on your interface.",
        );
        ui.label("2. Connect a line output to the selected line input.");
        ui.label(
            "3. Measure five quiet pulses, then disconnect the cable before restoring monitoring.",
        );
        ui.add_space(10.);
        ui.horizontal_wrapped(|ui| {
            let ready = !locked
                && !app.project.transport.playing
                && !app.recording.monitor_audio
                && app.audio.host.is_some()
                && app.audio.engine.is_some();
            if ui
                .add_enabled(ready, theme::Button::primary("Measure loopback"))
                .clicked()
            {
                self.calibrate(app);
            }
            if ui.button("Back").clicked() {
                self.calibration_setup = false;
            }
            if !ready {
                ui.label("Stop playback and monitoring and connect audio first.");
            }
        });
    }

    /// Keep one line above the action row, even when the user is scrolled
    /// down to a device at the bottom of the form.
    fn show_feedback(
        &mut self,
        ui: &mut egui::Ui,
        applied: &Choices,
        audio_error: Option<&str>,
        locked: bool,
        offline: bool,
    ) {
        let ms = self.choices.offset_ms;
        let changed = self.choices != *applied;
        let error = self.message.as_deref().or(audio_error);
        let (text, color) = if self.choices.stale(applied) {
            ui.horizontal(|ui| {
                if ui.button("Keep as manual").clicked() {
                    self.choices.measured = None;
                }
                let warning =
                    format!("Applying resets the {ms:.2} ms offset. Recalibrate afterward.");
                ui.add(
                    egui::Label::new(egui::RichText::new(&warning).color(role::SOLO)).truncate(),
                )
                .on_hover_text(warning);
            });
            return;
        } else if locked {
            ("Finish recording to apply changes".to_owned(), role::SOLO)
        } else if let Some(message) = error {
            let text = if changed {
                format!("Pending changes · {message}")
            } else {
                message.to_owned()
            };
            (text, role::SOLO)
        } else if self.choices.measured.is_some() {
            let text = if applied.measured != self.choices.measured || applied.offset_ms != ms {
                format!(
                    "Measured {ms:.2} ms  ·  Current {:.2} ms  ·  Apply to use for new recordings.",
                    applied.offset_ms
                )
            } else if changed {
                format!("Pending changes  ·  Calibrated offset {ms:.2} ms")
            } else {
                format!("Calibrated offset {ms:.2} ms")
            };
            (text, role::ONLINE)
        } else if changed {
            ("Pending changes".to_owned(), role::SOLO)
        } else if !offline {
            ("Using applied settings".to_owned(), palette::text_muted())
        } else {
            return;
        };
        ui.add(egui::Label::new(egui::RichText::new(&text).color(color)).truncate())
            .on_hover_text(text);
    }

    fn offline_output(&mut self, app: &mut DawApp, ui: &mut egui::Ui) {
        let output = &self.choices.output;
        let custom = output.backend.is_some()
            || output.device.is_some()
            || output.rate.is_some()
            || output.buffer.is_some();
        ui.horizontal_wrapped(|ui| {
            theme::badge(ui, "Offline", role::SOLO);
            if custom && ui.button("Use system output")
                .on_hover_text("Reset backend, output, rate and buffer in this draft. Safe mode and inputs stay unchanged.")
                .clicked() {
                self.choices.output = Output {
                    backend: None,
                    device: None,
                    rate: None,
                    buffer: None,
                    safe_mode: self.choices.output.safe_mode,
                };
                self.rescan(app);
            }
            ui.weak(if custom {
                if app.audio.setup_complete { "Apply to connect." } else { "Continue to connect." }
            } else if app.audio.setup_complete {
                "Choose an output and Apply, or Reconnect."
            } else {
                "Choose an output, then Continue or work offline."
            });
        });
    }

    fn calibrate(&mut self, app: &mut DawApp) {
        self.stop_tests(app);
        self.message = None;
        self.calibration_setup = false;
        match AudioInput::start(
            app.audio.selected_host_id,
            self.choices.input.as_deref(),
            self.choices.map,
        ) {
            Ok(input) => {
                self.calibration = Some(Calibration {
                    input,
                    measurement: Default::default(),
                    ready: std::time::Instant::now() + std::time::Duration::from_millis(500),
                    sent: None,
                    output_errors: output_errors(app),
                })
            }
            Err(e) => self.message = Some(e.to_string()),
        }
    }

    fn poll_calibration(&mut self, app: &mut DawApp, ui: &mut egui::Ui) {
        let mut run = self.calibration.take().unwrap();
        let now = std::time::Instant::now();
        ui.heading("Measuring recording delay");
        ui.label("Keep the line loop connected and monitoring off.");
        ui.spinner();
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(16));
        if ui.button("Cancel measurement").clicked()
            || app.project.transport.playing
            || app.recording.monitor_audio
            || app.recording.session.is_some()
            || app.audio.host.is_none()
            || app.audio.engine.is_none()
        {
            self.stop_tests(app);
            self.message = Some("Calibration cancelled. Offset unchanged.".into());
            return;
        }
        if let Some((sent, earliest)) = run.sent {
            run.measurement.drain(&mut run.input);
            if sent.elapsed() >= std::time::Duration::from_millis(2200) {
                let stamp = app
                    .audio
                    .engine
                    .as_ref()
                    .unwrap()
                    .telemetry
                    .preview_started_ns
                    .load(Ordering::Acquire);
                self.stop_tests(app);
                let result = if run.input.dropped_frames() != 0
                    || run.input.error_count() != 0
                    || output_errors(app) != run.output_errors
                    || stamp < earliest
                {
                    Err("Audio stream interrupted. Check devices and retry.")
                } else {
                    run.measurement.offset_ms(run.input.sample_rate, stamp)
                };
                match result {
                    Ok(ms) => {
                        self.choices.offset_ms = ms;
                        let host = app.audio.host.as_ref().unwrap();
                        self.choices.measured = Some(CalibratedPath {
                            backend: host.host_id.name().to_string(),
                            output: host.device_name.clone(),
                            output_rate: host.sample_rate,
                            buffer: host.requested_buffer_size,
                            input: run.input.device_name.clone(),
                            input_rate: run.input.sample_rate,
                        });
                    }
                    Err(message) => self.message = Some(message.into()),
                }
                return;
            }
        } else if now >= run.ready {
            let signal =
                daw_engine::calibration::signal(app.audio.host.as_ref().unwrap().sample_rate);
            app.stop_sample_preview();
            run.input.discard();
            run.sent = Some((now, daw_core::monotonic_ns()));
            app.send_command(daw_core::Command::SetPreviewGain(0.5));
            app.send_command(daw_core::Command::PreviewAudio(Some(signal)));
            self.tone_until = Some(f64::INFINITY);
        } else {
            run.input.discard();
        }
        self.calibration = Some(run);
    }
}

pub(super) struct Draft {
    calibration: Option<Calibration>,
    calibration_setup: bool,
    choices: Choices,
    outputs: Vec<OutputDeviceInfo>,
    inputs: Vec<OutputDeviceInfo>,
    midi_tab: bool,
    message: Option<String>,
    test: Option<AudioInput>,
    input_peak: f32,
    output_peak: f32,
    tone_until: Option<f64>,
    /// Hardware output pair chosen for the per-pair test tone.
    pair_choice: u8,
    /// When the sounding per-pair test tone stops (engine-generated).
    pair_tone_until: Option<f64>,
}

impl Draft {
    fn new(app: &DawApp) -> Self {
        Self {
            calibration: None,
            calibration_setup: false,
            choices: Choices::current(app),
            outputs: app.audio.available_devices.clone(),
            inputs: app.recording.available_inputs.clone(),
            midi_tab: app.midi_learn.mode,
            message: None,
            test: None,
            input_peak: 0.,
            output_peak: 0.,
            tone_until: None,
            pair_choice: 0,
            pair_tone_until: None,
        }
    }

    fn rescan(&mut self, app: &mut DawApp) {
        self.stop_tests(app);
        self.message = None;
        self.outputs.clear();
        self.inputs.clear();
        app.audio.caps_cache = None;
        match self.choices.output.host(&app.audio.available_hosts) {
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
        app.audio.available_hosts = list_available_hosts();
        self.rescan(app);
        match list_midi_input_ports() {
            Ok(ports) => {
                app.midi.available_ports = ports;
                app.midi.error = None;
            }
            Err(e) => app.midi.error = Some(e.to_string()),
        }
        if let Ok(ports) = daw_engine::list_midi_output_ports() {
            app.midi_out.available_ports = ports;
        }
    }

    fn stop_tests(&mut self, app: &mut DawApp) {
        self.calibration = None;
        self.stop_tone(app);
        self.stop_pair_tone(app);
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

    fn stop_pair_tone(&mut self, app: &mut DawApp) {
        if self.pair_tone_until.take().is_some() {
            app.send_command(daw_core::Command::SetOutputTestTone(None));
        }
    }

    /// Toggles a two-second test tone on the chosen hardware output pair
    /// (generated by the engine after the mix; never exported).
    fn pair_test(&mut self, app: &mut DawApp, now: f64) {
        if self.pair_tone_until.is_some() {
            self.stop_pair_tone(app);
        } else if app.audio.host.is_some() {
            let pair = usize::from(self.pair_choice).min(app.available_output_pairs() - 1);
            app.send_command(daw_core::Command::SetOutputTestTone(Some(pair as u8)));
            self.pair_tone_until = Some(now + 2.);
        }
    }

    fn output_test(&mut self, app: &mut DawApp, now: f64) {
        if self.tone_until.is_some() {
            self.stop_tone(app);
        } else if let Some(rate) = app.audio.host.as_ref().map(|h| h.sample_rate) {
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
        if choice.output.backend == app.audio.requested_output.backend
            && choice.input == app.recording.input_device
            && choice.map == app.recording.input_channel_map
            && app.recording.live_input.is_some()
        {
            app.recording.input_testing = true;
            return;
        }
        let opened = choice
            .output
            .host(&app.audio.available_hosts)
            .and_then(|id| {
                AudioInput::start(id, choice.input.as_deref(), choice.map)
                    .map_err(|e| e.to_string())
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
        if self.midi.enabled_ports == inputs && self.midi_out.enabled_ports == outputs {
            return Ok(());
        }
        self.panic_all_notes();
        self.midi_learn.local.reset_switches();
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
        for port in self.midi_out.enabled_ports.clone() {
            if !outputs.contains(&port) {
                if let Some(host) = &mut self.midi_out.host {
                    host.disconnect_port(&port);
                }
                self.midi_out.enabled_ports.retain(|n| *n != port);
            }
        }
        for port in outputs {
            if !self.midi_out.enabled_ports.contains(port) {
                if let Some(host) = &mut self.midi_out.host {
                    host.connect_port(port).map_err(|e| e.to_string())?;
                }
                self.midi_out.enabled_ports.push(port.clone());
            }
        }
        self.sync_armed_track();
        Ok(())
    }

    pub(crate) fn check_calibrated_path(&mut self, input: Option<&AudioInput>) {
        if let (Some(path), Some(host)) = (&self.recording.calibrated_path, &self.audio.host)
            && !path.matches(host, input)
        {
            self.recording.offset_ms = 0.;
            self.recording.calibrated_path = None;
            self.set_status(
                "Audio device changed. Recording offset cleared. Recalibrate in Audio settings.",
                true,
                self.last_ui_time,
            );
        }
    }

    fn apply_audio_choices(&mut self, draft: &mut Draft, reconnect: bool) -> Result<(), String> {
        if self.recording.session.is_some() || self.recording.is_finalizing() {
            return Err("Finish recording before changing devices.".into());
        }
        let new = &draft.choices;
        let old = Choices::current(self);
        let restart = reconnect || self.audio.host.is_none() || old.output != new.output;
        new.output.host(&self.audio.available_hosts)?;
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
            self.midi_out.enabled_ports = old.midi_out;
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
        (self.recording.offset_ms, self.recording.calibrated_path) = new.offset_for_apply(&old);
        self.check_calibrated_path(None);
        self.audio.setup_complete = true;
        draft.choices = Choices::current(self);
        Ok(())
    }

    pub(crate) fn open_input_settings(&mut self) {
        let mut draft = self.audio.draft.take().unwrap_or_else(|| Draft::new(self));
        if !self.recording.inputs_listed {
            draft.rescan(self);
        }
        draft.midi_tab = false;
        self.audio.draft = Some(draft);
        self.layout.show_audio_settings = true;
    }

    pub(crate) fn draw_audio_settings(&mut self, ctx: &egui::Context, now: f64) {
        let mut open = self.layout.show_audio_settings;
        if !open && self.audio.draft.is_none() {
            return;
        }
        let opening = self.audio.draft.is_none();
        let mut d = self.audio.draft.take().unwrap_or_else(|| {
            let mut draft = Draft::new(self);
            if !self.recording.inputs_listed || self.audio.host.is_none() {
                draft.rescan(self);
            }
            draft
        });
        let first = !self.audio.setup_complete;
        let size = ctx.content_rect().size();
        let mut close = false;
        if d.tone_until.is_some_and(|end| now >= end) {
            d.stop_tone(self);
        }
        // The engine already silenced it when playback started.
        if d.pair_tone_until.is_some_and(|end| now >= end) || self.project.transport.playing {
            d.stop_pair_tone(self);
        }
        if open {
            let compact = size.x < 550. || size.y < 400.;
            let mut frame = egui::Frame::window(&ctx.global_style());
            if compact {
                frame.inner_margin = egui::Margin::same(8);
            }
            let width = (size.x - if compact { 12. } else { 55. }).clamp(280., 750.);
            let height = (size.y - if compact { 12. } else { 42. }).clamp(160., 535.);
            let locked = self.recording.session.is_some() || self.recording.is_finalizing();
            let mut apply = false;
            let mut reconnect = false;
            egui::Window::new(crate::theme::window_title(if first {
                "Set up audio"
            } else {
                "Audio & MIDI Settings"
            }))
            .id(crate::modal_focus::Window::Settings.id())
            .open(&mut open)
            .default_pos(ctx.content_rect().center() - egui::vec2(width, height) * 0.5)
            .fixed_size(egui::vec2(width, height))
            .frame(frame)
            .collapsible(false)
            .show(ctx, |ui| {
                let narrow = ui.available_width() < 340.;
                if compact {
                    ui.spacing_mut().item_spacing = egui::vec2(if narrow { 4. } else { 6. }, 4.);
                    ui.spacing_mut().button_padding.x = if narrow { 4. } else { 8. };
                }
                if d.calibration.is_some() || d.calibration_setup {
                    egui::ScrollArea::vertical()
                        .id_salt("calibration")
                        .min_scrolled_height(1.)
                        .show(ui, |ui| {
                            if d.calibration.is_some() {
                                d.poll_calibration(self, ui);
                            } else {
                                d.show_calibration_setup(self, ui, locked);
                            }
                            reveal_focused_setting(ui);
                        });
                    return;
                }
                // Keep the actions out of the scrolling content. A wrapped toolbar,
                // error, or pending calibration must not push them off-screen.
                let applied = Choices::current(self);
                let changed = d.choices != applied;
                let offline = self.audio.host.is_none();
                let actions_height = ui.spacing().interact_size.y;
                egui::Panel::bottom("audio_settings_actions")
                    .frame(egui::Frame::NONE)
                    .exact_size(actions_height)
                    .show_separator_line(false)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let can_apply = !locked && (first || changed || offline);
                            let apply_label = if first { "Continue" } else { "Apply" };
                            let button = theme::Button::primary(apply_label);
                            let primary = ui.add_enabled(can_apply, if narrow { button.small() } else { button })
                                .on_disabled_hover_text(if locked {
                                    "Finish recording before applying changes"
                                } else {
                                    "No changes to apply"
                                });
                            if opening && first && can_apply
                                && crate::modal_focus::window_owns_keys(ctx, crate::modal_focus::Window::Settings)
                            {
                                primary.request_focus();
                            }
                            apply = primary.clicked();
                            let label = if first || changed { "Cancel" } else { "Done" };
                            if ui.button(label).clicked() {
                                close = true;
                            }
                            if first && offline && ui.button("Work offline")
                                .on_hover_text("Edit without audio playback. Discard pending device changes.")
                                .clicked()
                            {
                                self.audio.setup_complete = true;
                                self.save_settings();
                                close = true;
                            }
                            reconnect = ui.add_enabled(!locked && !changed, egui::Button::new("Reconnect"))
                                .on_hover_text("Restart the applied audio output")
                                .on_disabled_hover_text(if locked { "Finish recording first" } else { "Apply or cancel pending changes first" })
                                .clicked();
                        });
                    });
                let overflow = ui.available_width() < 460.;
                ui.horizontal_wrapped(|ui| {
                    if theme::tabs(
                        ui,
                        "settings_tabs",
                        &mut d.midi_tab,
                        &[(false, "Audio"), (true, "MIDI")],
                        &[],
                        theme::Size::Medium,
                    ) && d.midi_tab
                    {
                        d.stop_tests(self);
                    }
                    ui.separator();
                    if ui.button("Refresh").clicked() {
                        d.refresh(self);
                    }
                    let mut tools = |ui: &mut egui::Ui| {
                        if ui.button("Release all notes").clicked() {
                            self.panic_all_notes();
                        }
                        if ui.add_enabled(!changed, egui::Button::new("Diagnostics")).clicked() {
                            self.reliability.open = true;
                            close = true;
                        }
                    };
                    if overflow {
                        ui.menu_button("More", tools);
                    } else {
                        tools(ui);
                    }
                });
                ui.separator();
                let scroll_height = ui.available_height()
                    - ui.spacing().interact_size.y
                    - 2. * ui.spacing().item_spacing.y;
                egui::ScrollArea::vertical()
                    .id_salt(("device_options", d.midi_tab))
                    .min_scrolled_height(1.)
                    .max_height(scroll_height.max(1.))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if d.midi_tab {
                            self.midi_choices(ui, &mut d, now);
                        } else {
                            if offline {
                                d.offline_output(self, ui);
                            } else {
                                if first {
                                    ui.weak("Test the active output or choose another device below.");
                                }
                                self.live_output(ui, &mut d, now, locked);
                                ui.add_space(4.);
                            }
                            if first {
                                device_picker(
                                    ui,
                                    "Output",
                                    &mut d.choices.output.device,
                                    &d.outputs,
                                );
                            }
                            if first {
                                ui.checkbox(
                                    &mut d.choices.output.safe_mode,
                                    "Safe mode (skip third-party plug-ins)",
                                );
                            }
                            let mut devices = |ui: &mut egui::Ui| {
                                if ui.available_width() >= 620. {
                                    ui.columns(2, |columns| {
                                        self.output_choices(&mut columns[0], &mut d);
                                        self.input_choices(&mut columns[1], &mut d, locked);
                                    });
                                } else {
                                    self.output_choices(ui, &mut d);
                                    self.input_choices(ui, &mut d, locked);
                                }
                            };
                            if first {
                                ui.collapsing(
                                    "Advanced · backend, buffer, input and calibration",
                                    devices,
                                );
                            } else {
                                devices(ui);
                            }
                        }
                        if let Some(note) = &self.audio.backend_note {
                            ui.weak(note);
                        }
                        reveal_focused_setting(ui);
                    });
                d.show_feedback(ui, &applied, self.audio.error.as_deref(), locked, offline);
            });
            if apply || reconnect {
                d.message = self.apply_audio_choices(&mut d, reconnect).err();
                if let Some(err) = &d.message {
                    self.set_status(err.clone(), true, now);
                } else {
                    close |= first && apply;
                    self.save_settings();
                }
            }
        }
        self.layout.show_audio_settings = open && !close;
        if !self.layout.show_audio_settings || !ctx.input(|i| i.pointer.primary_down()) {
            self.end_param_gesture(crate::edit::ParamGestureKey::MidiMappingRange);
        }
        if self.layout.show_audio_settings {
            self.audio.draft = Some(d);
        } else {
            d.stop_tests(self);
        }
    }

    fn live_output(&mut self, ui: &mut egui::Ui, d: &mut Draft, now: f64, locked: bool) {
        card(ui, |ui| {
            let mut test = false;
            ui.horizontal_wrapped(|ui| {
                if let Some(host) = &self.audio.host {
                    theme::badge(ui, "Active output", role::ONLINE);
                    ui.label(theme::heading(&host.device_name));
                    // One line of facts, one separator style, so it wraps as a unit.
                    let mut facts = vec![
                        host.host_id.name().to_string(),
                        format!("{} Hz", host.sample_rate),
                        format!("{} ch", host.channels),
                    ];
                    if let Some(s) = self.latest_telemetry.filter(|s| s.block_frames > 0) {
                        let buffer_ms = 1000. * s.block_frames as f64 / host.sample_rate as f64;
                        facts.push(format!("{} frames ({buffer_ms:.1} ms)", s.block_frames));
                    }
                    let delay = host.playback_delay_us.load(Ordering::Relaxed);
                    let delay_known = delay > 0;
                    facts.push(if delay_known {
                        format!("{:.1} ms output", delay as f64 / 1000.)
                    } else {
                        "output delay unknown".to_owned()
                    });
                    ui.weak(facts.join(" · ")).on_hover_text(if delay_known {
                        "Output delay is the driver's estimate from the callback to playback. Input latency is separate."
                    } else {
                        "This driver does not report its output delay."
                    });
                }
            });
            ui.horizontal(|ui| {
                test = ui
                    .add_enabled(
                        !locked && self.audio.host.is_some(),
                        egui::Button::new(if d.tone_until.is_some() {
                            "Stop tone"
                        } else {
                            "Play test sound"
                        }),
                    )
                    .on_hover_text("Play one second of 440 Hz through the active output")
                    .clicked();
                let live = self
                    .audio
                    .engine
                    .as_ref()
                    .map_or(0., |ch| ch.telemetry.monitor_peak());
                d.output_peak = live.max(d.output_peak * 0.85);
                level(ui, d.output_peak, "Output");
            });
            if test {
                d.output_test(self, now);
            }
            let pairs = self.available_output_pairs();
            if pairs > 1 {
                let mut pair_test = false;
                ui.horizontal(|ui| {
                    let label = |pair: u8| format!("Out {}/{}", pair * 2 + 1, pair * 2 + 2);
                    d.pair_choice = d.pair_choice.min(pairs as u8 - 1);
                    egui::ComboBox::from_id_salt("output_pair_test_choice")
                        .selected_text(label(d.pair_choice))
                        .width(90.)
                        .show_picker(ui, |ui| {
                            for pair in 0..pairs as u8 {
                                if ui
                                    .selectable_label(d.pair_choice == pair, label(pair))
                                    .clicked()
                                    && d.pair_choice != pair
                                {
                                    d.pair_choice = pair;
                                    // Retarget a sounding tone to the new pair.
                                    if d.pair_tone_until.is_some() {
                                        d.pair_tone_until = None;
                                        pair_test = true;
                                    }
                                }
                            }
                        });
                    pair_test |= ui
                        .add_enabled(
                            !locked && self.audio.host.is_some(),
                            egui::Button::new(if d.pair_tone_until.is_some() {
                                "Stop pair tone"
                            } else {
                                "Test pair"
                            }),
                        )
                        .on_hover_text(
                            "Play two seconds of 440 Hz on only this output pair, to check \
                             cue mixes and direct hardware routes",
                        )
                        .clicked();
                });
                if pair_test {
                    d.pair_test(self, now);
                }
            }
        });
    }

    fn output_choices(&mut self, ui: &mut egui::Ui, d: &mut Draft) {
        card(ui, |ui| {
            ui.label(theme::heading("Requested output"));
            let old = d.choices.output.backend.clone();
            let backends = self
                .audio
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
            if self.audio.setup_complete {
                device_picker(ui, "Output", &mut output.device, &d.outputs);
            }
            let id = output.host(&self.audio.available_hosts).ok().flatten();
            if !self
                .audio
                .caps_cache
                .as_ref()
                .is_some_and(|(h, dev, _)| *h == id && *dev == output.device)
            {
                let caps = daw_engine::query_output_capabilities(id, output.device.as_deref());
                self.audio.caps_cache = Some((id, output.device.clone(), caps));
            }
            let caps = &self.audio.caps_cache.as_ref().unwrap().2;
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
            if self.audio.setup_complete {
                // One line, so the explanation is never clipped below the panel.
                ui.checkbox(
                    &mut output.safe_mode,
                    "Safe mode (skip third-party plug-ins)",
                )
                .on_hover_text("Skip third-party plug-ins during live playback.");
            }
        });
    }

    fn input_choices(&mut self, ui: &mut egui::Ui, d: &mut Draft, locked: bool) {
        card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(theme::heading("Recording input"));
                if ui
                    .add_enabled(
                        !locked && d.choices.same_path(&Choices::current(self)),
                        theme::Button::new("Calibrate latency…").small(),
                    )
                    .on_disabled_hover_text(
                        "Apply audio device changes and finish recording first.",
                    )
                    .clicked()
                {
                    d.stop_tests(self);
                    d.calibration_setup = true;
                }
            });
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
                if ui.add(
                    // Rounding while displaying a measured value would turn
                    // the calibration into a manual edit on the very next frame.
                    crate::theme::ValueSlider::new(&mut d.choices.offset_ms, -100.0..=200.0)
                        .fixed_decimals(2)
                        .suffix(" ms"),
                )
                    .on_hover_text("Positive values move recorded audio earlier to compensate for round-trip delay.").changed() {
                    d.choices.measured = None;
                    d.message = None;
                }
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
        if self.audio.host.is_none() {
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
                &self.midi_out.available_ports,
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
        if self.midi_learn.mode || !self.project.midi_mappings.is_empty() {
            ui.weak("Project mapping edits apply immediately and support Undo.");
        }
        if self.midi_learn.mode {
            ui.separator();
            crate::theme::caption_fixed(ui, "MIDI Learn");
            match &self.midi_learn.target {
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
        self.midi_mapping_editor(ui);
    }

    fn midi_mapping_editor(&mut self, ui: &mut egui::Ui) {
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
                        let min_resp = ui.add(crate::theme::boxed(
                            egui::DragValue::new(&mut min)
                                .range(0.0..=1.0)
                                .update_while_editing(false)
                                .speed(0.01)
                                .prefix("Min "),
                        ));
                        let max_resp = ui.add(crate::theme::boxed(
                            egui::DragValue::new(&mut max)
                                .range(0.0..=1.0)
                                .update_while_editing(false)
                                .speed(0.01)
                                .prefix("Max "),
                        ));
                        if min_resp.changed() || max_resp.changed() {
                            self.begin_param_gesture(
                                crate::edit::ParamGestureKey::MidiMappingRange,
                            );
                            if let Some(stored) = self.project.midi_mappings.get_mut(index) {
                                stored.min = min.min(max);
                                stored.max = max.max(min);
                            }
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
                    }
                }
            });
        }
        // Publish once after the widgets have handled this pass, not on the
        // next recording poll (which may not run again while the UI is idle).
        // The engine queue already coalesces pending table replacements.
        if self.project.midi_mappings != mappings {
            self.sync_midi_mappings();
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

/// Tab should reveal the selected device control, not scroll to another
/// window or follow the pointer when the user manually scrolls away.
fn reveal_focused_setting(ui: &egui::Ui) {
    if let Some(id) = ui.memory(|memory| memory.focused())
        && let Some(response) = ui.ctx().read_response(id)
        && response.layer_id == ui.layer_id()
        && response.gained_focus()
        && ui.min_rect().contains(response.rect.center())
    {
        response.scroll_to_me(None);
    }
}

fn card(ui: &mut egui::Ui, contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(palette::bg1())
        .inner_margin(12)
        .corner_radius(crate::theme::radius::MD)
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
            egui::Label::new(egui::RichText::new(label).color(palette::text_muted()))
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
    fn midi_mapping_widgets_update_the_running_engine_before_the_next_poll() {
        use daw_core::{MidiControlFeedback, MidiControlResult, MidiLearnTarget};
        use egui::{Event, Modifiers, PointerButton, Pos2};

        let ctx = egui::Context::default();
        ctx.global_style_mut(|style| style.animation_time = 0.0);
        let mut app = DawApp::new();
        app.project.midi_mappings.push(daw_core::MidiMapping {
            source: daw_core::MidiControlSource {
                channel: 0,
                kind: daw_core::MidiLearnSourceKind::Cc(7),
            },
            target: MidiLearnTarget::MasterVolume,
            min: 0.0,
            max: 1.0,
            invert: false,
        });
        let (mut engine, mut midi_in) = crate::edit::tests::attach_engine_with_midi(&mut app);
        app.sync_midi_mappings();
        let mut cc_low = |app: &mut DawApp| {
            midi_in[0]
                .push(daw_core::TaggedMidiEvent {
                    port_index: 0,
                    channel: 0,
                    event: daw_core::LiveMidiEvent::ControlChange { cc: 7, value: 0 },
                })
                .unwrap();
            engine.render_interleaved_f32(&mut [0.0; 512], 2);
            let report = app.audio.engine.as_mut().unwrap().midi_control_rx.pop();
            let Ok(MidiControlFeedback::Applied {
                result: Some(MidiControlResult::Value(gain)),
                ..
            }) = report
            else {
                panic!("expected an applied master volume, got {report:?}");
            };
            gain
        };
        let frame = |app: &mut DawApp, events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| app.midi_mapping_editor(ui),
            );
            output.textures_delta.clear();
            output
        };
        let label = |output: egui::FullOutput, prefix: &str| {
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(t) if t.galley.text().starts_with(prefix) => {
                        Some(t.visual_bounding_rect().center())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing widget: {prefix}"))
        };
        let button = |pos: Pos2, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let click = |app: &mut DawApp, pos| {
            frame(app, vec![Event::PointerMoved(pos), button(pos, true)]);
            frame(app, vec![button(pos, false)]);
        };
        let queued = |app: &DawApp| app.audio.engine.as_ref().unwrap().cmd_tx.queue_stats().0;

        assert_eq!(cc_low(&mut app), 0.0);
        let header = label(frame(&mut app, vec![]), "MIDI Mappings");
        click(&mut app, header);
        let pos = label(frame(&mut app, vec![]), "Min ");
        let steps = app.edits.undo_len();
        frame(&mut app, vec![Event::PointerMoved(pos), button(pos, true)]);
        let mut previous = 0.0;
        for dx in [15., 30., 45.] {
            let moved = pos + egui::vec2(dx, 0.);
            frame(&mut app, vec![Event::PointerMoved(moved)]);
            let min = app.project.midi_mappings[0].min;
            assert!(min > previous);
            previous = min;
            assert_eq!(queued(&app), 1, "one table per changed UI pass");
            assert!((cc_low(&mut app) - min * 1.5).abs() < 1e-6);
        }
        let moved = pos + egui::vec2(45., 0.);
        frame(&mut app, vec![button(moved, false)]);
        app.end_param_gesture(crate::edit::ParamGestureKey::MidiMappingRange);
        assert_eq!(app.edits.undo_len(), steps + 1);
        assert_eq!(
            queued(&app),
            0,
            "release without a change does not republish"
        );

        let invert = label(frame(&mut app, vec![]), "Invert");
        click(&mut app, invert);
        assert!(app.project.midi_mappings[0].invert);
        assert_eq!(queued(&app), 1);
        assert_eq!(cc_low(&mut app), 1.5);
        app.perform_undo(1.0);
        assert!((cc_low(&mut app) - previous * 1.5).abs() < 1e-6);
        app.perform_undo(2.0);
        assert_eq!(cc_low(&mut app), 0.0);
        app.perform_redo(3.0);
        assert!((cc_low(&mut app) - previous * 1.5).abs() < 1e-6);
        app.perform_redo(4.0);
        assert_eq!(cc_low(&mut app), 1.5);
    }

    #[test]
    fn closing_settings_stops_a_sounding_pair_tone() {
        let mut app = DawApp::new();
        let mut engine = crate::edit::tests::attach_engine(&mut app);
        let mut draft = Draft::new(&app);
        app.send_command(daw_core::Command::SetOutputTestTone(Some(1)));
        draft.pair_tone_until = Some(10.);
        let mut out = vec![0.0_f32; 1_024 * 4];
        engine.render_interleaved_f32(&mut out, 4);
        assert!(
            out.as_chunks::<4>().0.iter().any(|f| f[2].abs() > 0.05),
            "tone on Out 3/4"
        );
        draft.stop_tests(&mut app);
        assert!(draft.pair_tone_until.is_none());
        engine.render_interleaved_f32(&mut out, 4); // fade-out
        engine.render_interleaved_f32(&mut out, 4);
        assert!(out.iter().all(|s| *s == 0.0), "silent after closing");
    }

    #[test]
    #[ignore = "private PipeWire loop only, run scripts/virtual-loopback.sh --settings"]
    fn loopback_settings_measure_and_apply() {
        assert_eq!(
            std::env::var("PULSE_SOURCE").as_deref(),
            Ok("overdaw_test.monitor")
        );
        let mut app = DawApp::desktop();
        assert!(app.audio.host.is_some(), "{:?}", app.audio.error);
        let mut draft = Draft::new(&app);
        let initial = app.recording.offset_ms;
        draft.calibrate(&mut app);
        let ctx = egui::Context::default();
        let now = std::time::Instant::now();
        while draft.calibration.is_some() {
            assert!(now.elapsed().as_secs() < 6);
            let mut frame = ctx.run_ui(Default::default(), |ui| {
                if draft.calibration.is_some() {
                    draft.poll_calibration(&mut app, ui);
                }
            });
            frame.textures_delta.clear();
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        assert_eq!(app.recording.offset_ms, initial);
        assert!(draft.choices.offset_ms > 0., "{:?}", draft.message);
        assert!(draft.choices.measured.is_some());
        app.apply_audio_choices(&mut draft, false).unwrap();
        assert!(app.current_settings().calibrated_path.is_some());
        assert_eq!(
            app.current_settings().record_offset_ms,
            draft.choices.offset_ms
        );
        eprintln!("Applied {:.2} ms", app.recording.offset_ms);
    }

    fn measured_path() -> CalibratedPath {
        CalibratedPath {
            backend: "Driver".into(),
            output: "Interface".into(),
            output_rate: 48000,
            buffer: Some(128),
            input: "Line".into(),
            input_rate: 44100,
        }
    }

    #[test]
    fn calibrated_offset_survives_display_and_cancel_but_not_path_changes() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut app = DawApp::new();
        app.audio.setup_complete = true;
        app.layout.show_audio_settings = true;
        let mut draft = Draft::new(&app);
        let ms = 731000.0 / 48000.0;
        draft.choices.offset_ms = ms;
        draft.choices.measured = Some(measured_path());
        app.audio.draft = Some(draft);
        for (w, h) in [(960., 540.), (1340., 880.)] {
            for pass in 0..3 {
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(w, h),
                        )),
                        ..Default::default()
                    },
                    |ui| app.draw_audio_settings(ui.ctx(), 1.),
                );
                output.textures_delta.clear();
                if pass == 2 {
                    for label in ["Measured ", "Apply", "Calibrate latency"] {
                        assert!(output.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t) if t.galley.text().starts_with(label) && s.clip_rect.contains_rect(t.visual_bounding_rect()))),"missing {label} at {w}");
                    }
                }
            }
        }
        let measured = app.audio.draft.take().unwrap().choices;
        assert_eq!(measured.offset_ms, ms);
        assert_eq!(measured.measured, Some(measured_path()));
        assert_eq!(app.recording.offset_ms, 0.);
        let settings = AppSettings {
            record_offset_ms: ms,
            calibrated_path: measured.measured.clone(),
            ..app.current_settings()
        };
        let saved = serde_json::to_string(&settings).unwrap();
        let restored = DawApp::from_settings(serde_json::from_str(&saved).unwrap(), vec![]);
        let old = Choices::current(&restored);
        assert_eq!(old.measured, measured.measured);
        for change in 0..6 {
            let mut new = old.clone();
            match change {
                0 => new.output.backend = Some("Other".into()),
                1 => new.output.device = Some("Other".into()),
                2 => new.output.rate = Some(96000),
                3 => new.output.buffer = Some(512),
                4 => new.input = Some("Mic".into()),
                _ => new.map = InputChannelMap::Mono(1),
            }
            assert_eq!(new.offset_for_apply(&old), (0., None));
            new.measured = None;
            assert_eq!(new.offset_for_apply(&old), (ms, None));
        }
        let mut midi = old.clone();
        midi.midi_in.push("Keys".into());
        assert_eq!(midi.offset_for_apply(&old), (ms, Some(measured_path())));
    }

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
    #[ignore = "temporary crash hunt"]
    fn hunt_open_and_close_real_devices() {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(240);
        let mut n = 0;
        while std::time::Instant::now() < end {
            let mut app = DawApp::desktop();
            if n == 0 {
                eprintln!(
                    "devices {:?} running {} error {:?}",
                    app.audio.available_devices,
                    app.audio.host.is_some(),
                    app.audio.error
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(n % 40));
            let mut d = Draft::new(&app);
            let _ = app.apply_audio_choices(&mut d, false);
            drop(app);
            n += 1;
        }
        eprintln!("opened {n} times");
    }

    #[test]
    fn unavailable_devices_do_not_change_preferences_or_restart_audio() {
        let mut app = DawApp::desktop();
        let old = app.current_settings();
        let telemetry = app.audio.engine.as_ref().map(|ch| ch.telemetry.clone());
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
                assert!(Arc::ptr_eq(
                    tel,
                    &app.audio.engine.as_ref().unwrap().telemetry
                ));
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
        if app.audio.host.is_none() {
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
        assert_eq!(Output::from_settings(&settings), app.audio.requested_output);
        assert!(app.recording.live_input.is_none());
    }

    #[test]
    fn setup_cancel_discards_draft_without_restarting_or_saving() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut app = DawApp::new();
        app.audio.setup_complete = false;
        app.layout.show_audio_settings = true;
        let before = app.current_settings();
        let history = app.edits.undo_len();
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
        click(&mut app, "Safe mode (skip third-party plug-ins)");
        assert_ne!(
            app.audio.draft.as_ref().unwrap().choices.output.safe_mode,
            before.audio_safe_mode
        );
        assert_eq!(before, app.current_settings());
        app.recording.input_testing = true;
        app.audio.draft.as_mut().unwrap().tone_until = Some(2.);
        click(&mut app, "MIDI");
        assert!(!app.recording.input_testing);
        assert!(app.audio.draft.as_ref().unwrap().tone_until.is_none());
        click(&mut app, "Cancel");
        assert!(app.audio.draft.is_none() && !app.layout.show_audio_settings);
        assert_eq!(before, app.current_settings());
        assert_eq!(history, app.edits.undo_len());
    }
}
