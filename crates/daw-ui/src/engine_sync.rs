//! Keeping the audio engine in step with the project: commands, tempo,
//! sequence, modulators, full project resyncs and draining engine queues.

use super::*;

impl DawApp {
    pub(crate) fn send_metronome_params(&mut self) {
        self.send_command(Command::SetMetronome {
            enabled: self.metronome.enabled,
            gain: self.metronome.gain,
        });
    }

    pub(crate) fn send_command(&mut self, cmd: Command) {
        // Track which tracks the engine holds, so a later sync can remove any that undo or
        // loading made disappear, whichever pane added them.
        match cmd {
            Command::UpsertTrack { track_id, .. } if !self.engine_track_ids.contains(&track_id) => {
                self.engine_track_ids.push(track_id);
            }
            Command::RemoveTrack { track_id } => self.engine_track_ids.retain(|&id| id != track_id),
            _ => {}
        }
        // While a take records or finalizes, loop/tempo commands carry the
        // values locked at record start (see `recording::TimingLock`).
        let cmd = match &self.recording.timing_lock {
            Some(lock) if self.recording.session.is_some() || self.recording.is_finalizing() => {
                lock.pin(cmd)
            }
            _ => cmd,
        };
        let mut overflowed = false;
        if let Some(ch) = &mut self.audio.engine {
            ch.cmd_tx.send(cmd);
            overflowed = ch.cmd_tx.take_overflowed();
        }
        if overflowed {
            self.set_status(
                "The audio engine stopped responding; pending changes were dropped. \
                 Restart the audio device to resync.",
                true,
                self.last_ui_time,
            );
        }
    }

    pub(crate) fn sync_tempo_to_engine(&mut self) {
        self.send_command(Command::SwapTempoMap(self.project.tempo_map()));
        self.send_command(Command::SwapSignatureMap(self.project.signature_map()));
    }

    pub(crate) fn sync_sequence_to_engine(&mut self) {
        if self.playback_blocked_over_budget() {
            return;
        }
        let seq = daw_core::PreparedSequence::new(self.project.compile_sequence());
        self.send_command(Command::SwapPreparedSequence(Box::new(seq)));
    }

    pub(crate) fn sync_modulators_to_engine(&mut self) {
        let mod_cmds: Vec<Command> = self
            .project
            .tracks
            .iter()
            .map(|t| Command::SetTrackModulators {
                track_id: t.id,
                modulators: Box::new(t.fixed_modulators()),
            })
            .collect();
        for cmd in mod_cmds {
            self.send_command(cmd);
        }
    }

    /// Whether playback preparation is blocked by the loop budgets.
    /// Sets/clears the safe-mode flag and announces transitions. Saving,
    /// loading and editing stay available in safe mode; only engine
    /// preparation (sequence/audio/plug-in syncs) is withheld.
    pub(crate) fn playback_blocked_over_budget(&mut self) -> bool {
        match self.project.validate_loop_budgets() {
            Ok(()) => false,
            Err(err) => {
                if self.playback_over_budget.is_none() {
                    self.set_status(
                        format!(
                            "Project too large for playback ({err}). Playback is disabled — \
                             editing and saving still work; delete or shorten material to \
                             re-enable playback."
                        ),
                        true,
                        self.last_ui_time,
                    );
                }
                self.playback_over_budget = Some(err);
                true
            }
        }
    }

    pub(crate) fn sync_project_to_engine(&mut self, stop_and_rewind: bool, ui_time: Option<f64>) {
        if self.playback_blocked_over_budget() {
            // Safe mode: empty the engine so nothing stale plays under a
            // project that must not be prepared, and stop the transport.
            let cmd_tx = self.audio.engine.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .stop_and_rewind(&mut self.project.transport, cmd_tx);
            for old_id in std::mem::take(&mut self.engine_track_ids) {
                self.send_command(Command::RemoveTrack { track_id: old_id });
            }
            return;
        }
        if self.playback_over_budget.take().is_some() {
            self.set_status(
                "Project is back within playback budgets; playback re-enabled.".to_owned(),
                false,
                ui_time.unwrap_or(self.last_ui_time),
            );
        }
        self.project.ensure_valid_next_id();
        self.sync_selection_bounds();

        let prev_ids = self.engine_track_ids.clone();
        for old_id in prev_ids {
            if self.project.track(old_id).is_none() {
                self.send_command(Command::RemoveTrack { track_id: old_id });
            }
        }

        let track_cmds: Vec<Command> = self
            .project
            .tracks
            .iter()
            .map(|t| Command::UpsertTrack {
                frozen: t.is_frozen(),
                track_id: t.id,
                patch: t.patch,
                volume: t.volume,
                pan: t.pan,
                muted: t.muted,
                solo: t.solo,
                filter: t.filter,
            })
            .collect();
        for cmd in track_cmds {
            self.send_command(cmd);
        }
        // Routing after every upsert, so sends never name a return the engine lacks.
        let routing_cmds: Vec<Command> = self
            .project
            .tracks
            .iter()
            .map(|t| {
                let (kind, output_bus, sends) = t.routing();
                Command::SetTrackRouting {
                    track_id: t.id,
                    kind,
                    output_bus,
                    sends: Box::new(sends),
                }
            })
            .collect();
        for cmd in routing_cmds {
            self.send_command(cmd);
        }
        let utility_cmds: Vec<Command> = self
            .project
            .tracks
            .iter()
            .map(|t| Command::SetTrackUtility {
                track_id: t.id,
                trim_db: t.input_trim_db,
                phase_invert: t.phase_invert,
                stereo_width: t.stereo_width,
            })
            .collect();
        for cmd in utility_cmds {
            self.send_command(cmd);
        }
        self.sync_modulators_to_engine();
        let fx_cmds: Vec<Command> = self
            .project
            .tracks
            .iter()
            .map(|t| Command::SetTrackNoteFx {
                track_id: t.id,
                note_fx: t.fixed_note_fx(),
            })
            .collect();
        for cmd in fx_cmds {
            self.send_command(cmd);
        }

        self.sync_tempo_to_engine();
        self.send_command(Command::SetLoopEnabled(
            self.project.transport.loop_region.enabled,
        ));
        self.send_command(Command::SetLoopRange {
            start_tick: self.project.transport.loop_region.start_tick,
            end_tick: self.project.transport.loop_region.end_tick,
        });
        self.send_command(Command::SetMasterVolume(self.project.master_volume));
        self.send_command(Command::SetMasterMono(self.project.master_mono));
        self.sync_sequence_to_engine();
        self.sync_audio_clips_to_engine();
        self.sync_clap_plugins_to_engine(ui_time);

        if stop_and_rewind {
            let cmd_tx = self.audio.engine.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .stop_and_rewind(&mut self.project.transport, cmd_tx);
        }

        self.engine_track_ids = self.project.tracks.iter().map(|t| t.id).collect();
        self.sync_consumed_midi_ccs();
        self.sync_armed_track();
    }

    /// Keeps the engine's selected-track telemetry target in sync (called on
    /// engine init and every frame the queues drain, covering all selection
    /// changes without patching each assignment site).
    pub(crate) fn sync_selected_track_telemetry(&self) {
        if let Some(ch) = &self.audio.engine {
            ch.telemetry
                .set_selected_track_id(self.selected_track_id.unwrap_or(0));
        }
    }

    pub(crate) fn drain_engine_queues(&mut self, dt_secs: f32) {
        self.sync_selected_track_telemetry();
        for flash in &mut self.meters.pitch_flash {
            *flash = (*flash - dt_secs / 0.14).max(0.0);
        }
        self.drain_clap_garbage();
        self.service_clap_instances();

        // Delay-line growth is capped per frame: one latent insert can ask
        // for dozens of large buffers, and allocating them all in one frame
        // stalls the UI. Leftover requests stay in the ring for next frame.
        let mut grow_requests = [None; 32];
        let (snap, retired_now) = {
            let Some(ch) = &mut self.audio.engine else {
                return;
            };
            ch.cmd_tx.flush();
            ch.clap_cmd_tx.flush();

            // Growable live engines start with empty compensation delay lines;
            // allocate what they asked for here (never on the audio thread).
            for slot in &mut grow_requests {
                let Ok(request) = ch.delay_grow_rx.pop() else {
                    break;
                };
                *slot = Some(request);
            }

            let mut retired = 0_u64;
            while let Ok(garbage) = ch.garbage_rx.pop() {
                // A retired preview buffer means that audition ended on the
                // engine side; clear the browser marker unless a newer
                // preview is already pending.
                if matches!(garbage, daw_core::Garbage::PreviewAudio(_))
                    && self.samples.preview_pending.is_none()
                {
                    self.samples.previewing = None;
                }
                drop(garbage);
                retired += 1;
            }

            let snap = ch.telemetry.read_and_reset_peaks();
            (snap, retired)
        };
        for request in grow_requests.into_iter().flatten() {
            self.send_command(daw_engine::grow_delay_line(request));
        }

        self.retired_garbage_count += retired_now;

        let decay = (-dt_secs / 0.12).exp();
        self.meters.peak_left = (self.meters.peak_left * decay).max(snap.peak_left);
        self.meters.peak_right = (self.meters.peak_right * decay).max(snap.peak_right);
        self.meters.hold_left =
            transport::peak_hold_decay(self.meters.hold_left, snap.peak_left, dt_secs);
        self.meters.hold_right =
            transport::peak_hold_decay(self.meters.hold_right, snap.peak_right, dt_secs);
        self.meters.master_clipped |= snap.peak_left.max(snap.peak_right) >= 1.0;

        for pitch in 0..128 {
            let word = snap.triggered_pitches[pitch / 64];
            if word >> (pitch % 64) & 1 == 1 {
                self.meters.pitch_flash[pitch] = 1.0;
            }
        }
        self.mixer.update_track_meters(&snap, dt_secs);
        self.status_bar.update_engine_load(&snap, dt_secs);
        self.transport
            .sync_from_telemetry(&snap, &mut self.project.transport);
        let newly_capped = snap.latency_capped
            && !self
                .latest_telemetry
                .is_some_and(|previous| previous.latency_capped);
        self.latest_telemetry = Some(snap);
        if newly_capped {
            self.set_status(
                "A plug-in chain's latency is too long to compensate fully; that track plays late",
                true,
                self.last_ui_time,
            );
        }
    }
}
