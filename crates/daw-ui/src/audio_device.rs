//! Opening, restarting and watching the audio output device.

use super::*;

/// Why sound didn't start, for someone who only wants it back. The driver's own words
/// stay in the tooltip.
fn start_failure(err: &daw_engine::AudioHostError) -> String {
    use daw_engine::AudioHostError as E;
    match err {
        E::DeviceNotFound(name) => {
            format!("“{name}” isn't connected. Choose another output or plug it in.")
        }
        _ if list_output_devices(None).is_ok_and(|devices| !devices.is_empty()) => {
            "The sound device didn't open. Another app may be using it.".to_owned()
        }
        _ => "No sound device found. Connect one, then Reconnect.".to_owned(),
    }
}

impl DawApp {
    /// Stereo hardware output pairs currently available to the mixer. The
    /// first pair (main 1/2) is always offered so headless/offline sessions
    /// can still route direct outputs.
    pub(crate) fn available_output_pairs(&self) -> usize {
        self.audio.host.as_ref().map_or(1, |host| {
            usize::from(host.channels / 2).clamp(1, daw_core::MAX_OUTPUT_PAIRS)
        })
    }

    /// Publish the request only after the stream opens. A failed attempt
    /// restores the previous effective stream and leaves its preferences intact.
    pub(crate) fn start_audio_device(
        &mut self,
        request: audio_settings::Output,
    ) -> Result<(), String> {
        let host_id = request.host(&self.audio.available_hosts)?;
        let device_name = request.device.as_deref();
        // Snapshot plug-in state before any teardown: if a plug-in
        // refuses to save, abort the switch with the working device
        // (and its instances) still intact instead of tearing them
        // down and losing their state.
        let failures = self.snapshot_all_clap_states_into_project();
        if let Some(first) = failures.first() {
            return Err(format!(
                "Could not save {} state. Audio switch cancelled. {}",
                first.plugin_id, first.error
            ));
        }
        // Remember the currently working device so a failed switch can
        // fall back to it instead of leaving the session engineless.
        let previous = self.audio.host.as_ref().map(|host| {
            (
                host.host_id,
                host.device_name.clone(),
                host.sample_rate,
                host.requested_buffer_size,
            )
        });
        self.end_recording_for_engine_restart();
        let position = self.transport.playhead_tick;
        let was_playing = self.project.transport.playing;
        self.release_all_live_inputs();
        self.project.transport.playing = false;

        self.retire_all_clap_nodes(CLAP_TEARDOWN_TIMEOUT);
        self.audio.host = None;
        self.drain_clap_garbage();
        // The monitor feed belongs to the old engine; the input reopens (and hands its new
        // feed to the new engine) next frame if still needed.
        self.close_live_input();
        self.audio.engine = None;
        self.clap.mounted.clear();
        self.clap.instances.clear();
        self.clap.restarting.clear();
        self.clap.inactive.clear();
        self.clap.sync_pending = false;
        self.clap.mount_backlog = false;
        self.clap.failed_mounts.clear();
        self.clap.error = None;
        self.audio.error = None;
        self.audio.error_detail = None;
        self.latest_telemetry = None;
        self.status_bar.reset_engine_load();
        let requested_options = daw_engine::AudioOutputOptions {
            sample_rate: request.rate,
            buffer_size: request.buffer,
        };
        match AudioHost::start_with_options(host_id, device_name, requested_options, &self.project)
        {
            Ok(connected) => {
                self.audio.requested_output = request;
                self.finish_audio_device_start(connected, host_id, was_playing, position);
                Ok(())
            }
            Err(err) => {
                // Fall back to the previously working device immediately:
                // a failed switch must not strand the session without
                // audio (or silently lose the just-torn-down engine).
                match previous {
                    Some((prev_host, prev_name, prev_rate, prev_buffer)) => {
                        let fallback_options = daw_engine::AudioOutputOptions {
                            sample_rate: Some(prev_rate),
                            buffer_size: prev_buffer,
                        };
                        match AudioHost::start_with_options(
                            Some(prev_host),
                            Some(&prev_name),
                            fallback_options,
                            &self.project,
                        ) {
                            Ok(connected) => {
                                self.finish_audio_device_start(
                                    connected,
                                    Some(prev_host),
                                    was_playing,
                                    position,
                                );
                                Err(format!(
                                    "Could not switch audio output. Restored {prev_name}. {err}"
                                ))
                            }
                            Err(fallback_err) => {
                                self.audio.error_detail = Some(format!(
                                    "{err}. Could not restore {prev_name}. {fallback_err}"
                                ));
                                let reason = start_failure(&err);
                                self.audio.error = Some(reason.clone());
                                Err(reason)
                            }
                        }
                    }
                    None => {
                        self.audio.error_detail = Some(err.to_string());
                        let reason = start_failure(&err);
                        self.audio.error = Some(reason.clone());
                        Err(reason)
                    }
                }
            }
        }
    }

    /// Installs a freshly started audio host/engine pair (the success
    /// path of [`Self::start_audio_device`], for both the requested
    /// device and the previous-device fallback).
    pub(crate) fn finish_audio_device_start(
        &mut self,
        connected: (AudioHost, EngineChannels),
        requested_host: Option<HostId>,
        was_playing: bool,
        position: u64,
    ) {
        let (host, ch) = connected;
        let EngineChannels {
            cmd_tx,
            midi_in_txs,
            midi_out_rx,
            armed_track_id,
            telemetry,
            garbage_rx,
            clap_cmd_tx,
            clap_garbage_rx,
            monitor_garbage_rx,
            delay_grow_rx,
            midi_control_rx,
        } = ch;

        self.audio.selected_host_id = Some(host.host_id);
        self.audio.available_devices = list_output_devices(Some(host.host_id)).unwrap_or_default();
        // The opened backend is the effective one; say so when it fell back
        // from what was requested.
        self.audio.backend_note = match requested_host {
            Some(requested) if requested != host.host_id => Some(format!(
                "Requested {} is unavailable; using {} instead.",
                requested.name(),
                host.host_id.name()
            )),
            _ => None,
        };
        if let Some(note) = &host.fallback_note {
            match &mut self.audio.backend_note {
                Some(existing) => {
                    existing.push(' ');
                    existing.push_str(note);
                }
                None => self.audio.backend_note = Some(note.clone()),
            }
        }
        // Keep a missing named input selected. Opening it must fail explicitly,
        // never switch recording or monitoring to an unintended microphone.
        self.recording.available_inputs =
            list_input_devices(Some(host.host_id)).unwrap_or_default();
        self.recording.inputs_listed = true;
        self.recording.input_failure = None;
        self.transport.reset_stream_state(host.sample_rate);

        self.engine_track_ids = self.project.tracks.iter().map(|t| t.id).collect();

        armed_track_id.store(0, Ordering::Relaxed);

        self.midi_learn.local.reset_switches();
        self.midi_learn.armed_sent = None;
        self.midi.attach(midi_in_txs);
        // A prior output host belongs to the old engine queue; replace it.
        self.midi_out.host = Some(daw_engine::MidiOutputHost::new(midi_out_rx));
        for port in self.midi_out.enabled_ports.clone() {
            if let Some(output) = &mut self.midi_out.host
                && let Err(err) = output.connect_port(&port)
            {
                self.set_status(
                    format!("Could not open MIDI output “{port}”: {err}"),
                    true,
                    self.last_ui_time,
                );
            }
        }
        self.reliability.engine_started();
        self.audio.host = Some(host);
        self.check_calibrated_path(None);
        self.audio.stream_errors_seen = self
            .audio
            .host
            .as_ref()
            .map_or(0, |host| host.error_count.load(Ordering::Relaxed));
        self.audio.engine = Some(ActiveEngine {
            cmd_tx: EngineCommands::new(cmd_tx),
            armed_track_id,
            telemetry,
            garbage_rx,
            clap_cmd_tx: engine_commands::ClapCommands::new(clap_cmd_tx),
            clap_garbage_rx,
            monitor_garbage_rx,
            delay_grow_rx,
            midi_control_rx,
        });
        self.sync_armed_track();
        self.sync_selected_track_telemetry();
        // The fresh engine starts with no MIDI Learn table; send it so
        // mapped controls keep working across a device restart.
        self.sync_midi_mappings();
        self.sync_sequence_to_engine();
        self.sync_audio_clips_to_engine();
        self.sync_clap_plugins_to_engine(None);
        self.send_metronome_params();
        // The reference belongs to the session, not the departing engine.
        // Restore it on both the requested and fallback devices before playback resumes.
        if self.reference_ready() {
            self.sync_reference();
        }
        let cmd_tx = self.audio.engine.as_mut().map(|ch| &mut ch.cmd_tx);
        self.transport
            .issue_seek_tick(position, &mut self.project.transport, cmd_tx);
        if was_playing && !self.playback_blocked_over_budget() {
            let cmd_tx = self.audio.engine.as_mut().map(|ch| &mut ch.cmd_tx);
            self.transport
                .toggle_play(&mut self.project.transport, cmd_tx);
        }
    }

    /// Surfaces live CPAL stream errors (device unplug/disconnect) the
    /// moment the host's error counter increments, instead of leaving
    /// the user listening to silence with no explanation.
    pub(crate) fn poll_audio_stream_errors(&mut self, ui_time: f64) {
        let (errors, detail) = match &self.audio.host {
            Some(host) => (
                host.error_count.load(Ordering::Relaxed),
                // A later driver error must not hide that the engine has
                // stopped and the output is silent until a restart.
                if host.engine_panicked() {
                    Some(daw_engine::host::ENGINE_PANIC_MESSAGE.to_owned())
                } else {
                    host.last_stream_error()
                },
            ),
            None => (0, None),
        };
        if errors > self.audio.stream_errors_seen {
            self.audio.stream_errors_seen = errors;
            let detail = detail.unwrap_or_else(|| "unknown stream error".to_owned());
            self.set_status(
                format!(
                    "Audio output error ({errors} total) — {detail}. Check Session reliability or Audio settings."
                ),
                true,
                ui_time,
            );
        }
    }
}
