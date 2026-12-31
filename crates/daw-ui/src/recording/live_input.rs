//! Opening, updating and capturing the live audio input, and journal recovery.

use super::*;

impl DawApp {
    /// Opens the shared audio input if it isn't open, and hands its monitor feed to the
    /// engine. Returns `false` (with a status
    /// message) when the device can't be opened.
    pub(super) fn open_live_input(&mut self, ui_time: f64) -> bool {
        if self.recording.live_input.is_some() {
            return true;
        }
        let host_id = self
            .audio
            .host
            .as_ref()
            .map(|host| host.host_id)
            .or(self.audio.selected_host_id);
        match daw_engine::AudioInput::start(
            host_id,
            self.recording.input_device.as_deref(),
            self.recording.input_channel_map,
        ) {
            Ok(mut input) => {
                self.check_calibrated_path(Some(&input));
                let output_rate = self.audio.host.as_ref().map(|host| host.sample_rate);
                if let Some(mut feed) = input.take_monitor_feed()
                    && let Some(output_rate) = output_rate
                {
                    // The feed resamples, so the input may run at a different rate.
                    feed.set_output_rate(output_rate);
                    if let Some(ch) = &mut self.audio.engine {
                        ch.clap_cmd_tx.send(ClapTrackCommand::SetMonitor {
                            feed: Some(Box::new(feed)),
                        });
                    }
                }
                self.recording.monitor_routes.clear();
                self.recording.live_input = Some(input);
                self.recording.input_failure = None;
                true
            }
            Err(err) => {
                // Remember what failed so `update_live_input` does not hammer
                // the device (and the status bar) every frame; the cache key
                // clears itself when device, backend, or rate changes.
                self.recording.input_failure = Some((
                    self.recording.input_device.clone(),
                    self.audio.selected_host_id,
                    self.audio.host.as_ref().map(|host| host.sample_rate),
                ));
                self.set_status(format!("Can't open the audio input: {err}"), true, ui_time);
                false
            }
        }
    }

    /// Stops the shared input and detaches its monitor feed from the engine.
    pub(crate) fn close_live_input(&mut self) {
        drop(self.detach_live_input());
    }

    /// Closes an input whose device is gone. Closing waits for the device's
    /// own thread, which may never answer once the sound server has stopped,
    /// so the window must not wait with it.
    pub(super) fn abandon_live_input(&mut self) {
        if let Some(input) = self.detach_live_input() {
            let _ = std::thread::Builder::new()
                .name("overdaw-lost-input".into())
                .spawn(move || drop(input));
        }
    }

    fn detach_live_input(&mut self) -> Option<daw_engine::AudioInput> {
        let input = self.recording.live_input.take();
        if input.is_some()
            && let Some(ch) = &mut self.audio.engine
        {
            ch.clap_cmd_tx
                .send(ClapTrackCommand::SetMonitor { feed: None });
            ch.clap_cmd_tx
                .send(ClapTrackCommand::SetMonitorTrack { track_id: 0 });
        }
        self.recording.monitor_routes.clear();
        input
    }

    /// Open one shared stream. Per-track monitor switches never affect capture.
    pub(super) fn update_live_input(&mut self, ui_time: f64) {
        if self.recording.staged_level.is_some() {
            return;
        }
        let mut routes = if self.recording.monitor_audio && self.audio.host.is_some() {
            monitor_routes(&self.project)
        } else {
            Vec::new()
        };
        let panel = self.recording.panel_meter.take();
        if panel.is_none()
            && routes.is_empty()
            && !self.recording.input_testing
            && !self.is_recording_audio()
        {
            self.close_live_input();
            return;
        }
        // The same device/host/rate already failed to open: don't retry (and
        // re-report) every frame. Re-toggling monitoring/testing, changing
        // the input device, or switching backend clears the cached failure.
        let failure_key = (
            self.recording.input_device.clone(),
            self.audio.selected_host_id,
            self.audio.host.as_ref().map(|host| host.sample_rate),
        );
        if self.recording.input_failure.as_ref() == Some(&failure_key) {
            return;
        }
        if !self.open_live_input(ui_time) {
            // Don't retry every frame; the user can turn these back on.
            self.recording.input_testing = false;
            self.recording.monitor_audio = false;
            return;
        }
        if let Some(input) = &self.recording.live_input {
            routes.retain(|(_, map)| map.available_on(input.capture_channels()));
            let meter = self
                .recording
                .session
                .as_ref()
                .and_then(|s| s.audio.as_ref())
                .map(|take| take.map)
                .or(panel)
                .or_else(|| routes.first().map(|(_, map)| *map))
                .unwrap_or(self.recording.input_channel_map);
            input.set_channel_map(meter);
        }
        if routes != self.recording.monitor_routes
            && let Some(ch) = &mut self.audio.engine
        {
            for &(track_id, _) in &self.recording.monitor_routes {
                if !routes.iter().any(|&(id, _)| id == track_id) {
                    ch.clap_cmd_tx.send(ClapTrackCommand::SetMonitorRoute {
                        track_id,
                        map: None,
                    });
                }
            }
            for &(track_id, map) in &routes {
                ch.clap_cmd_tx.send(ClapTrackCommand::SetMonitorRoute {
                    track_id,
                    map: Some(map),
                });
            }
            self.recording.monitor_routes = routes;
        }
    }

    /// Moves captured input into the take (dropped during a count-in or when not
    /// recording). The first drain after recording starts keeps only the audio since the
    /// start tick.
    pub(super) fn capture_audio_input(&mut self) {
        let now_ns = monotonic_ns();
        let tempo = self.project.tempo_map();
        let clock = self.capture_clock(&tempo);
        let RecordingState {
            live_input,
            session,
            input_level,
            staged_level,
            ..
        } = &mut self.recording;
        let Some(input) = live_input else {
            *input_level = staged_level.unwrap_or(0.0);
            return;
        };
        *input_level = input.take_peak().max(*input_level * 0.85);
        let Some(RecordSession {
            audio: Some(take),
            extra_audio,
            phase,
            ..
        }) = session
        else {
            input.discard();
            return;
        };
        let mut journal_errors: Vec<String> = Vec::new();
        match phase {
            RecordPhase::CountIn { .. } | RecordPhase::PreRoll { .. } => {
                input.discard();
                let dropped = input.dropped_frames();
                for dest in
                    std::iter::once(take).chain(extra_audio.iter_mut().map(|(_, take)| take))
                {
                    dest.dropped_at_start = dropped;
                    dest.dropped_seen = dropped;
                    dest.errors_at_start = input.error_count();
                }
            }
            RecordPhase::Recording { start_tick, .. } => {
                let Some(clock) = clock else {
                    input.discard();
                    return;
                };
                let start_tick = *start_tick;
                let dropped = input.dropped_frames();
                let mut raw = Vec::new();
                let raw_channels = input.drain_raw_into(&mut raw);
                let elapsed =
                    capture_elapsed_frames(&clock, now_ns, &tempo, start_tick, take.sample_rate);
                for destination in
                    std::iter::once(take).chain(extra_audio.iter_mut().map(|(_, take)| take))
                {
                    journal_errors.extend(apply_drained_raw(
                        destination,
                        &raw,
                        raw_channels,
                        dropped,
                        elapsed,
                    ));
                }
            }
        }
        for error in journal_errors {
            self.set_status(
                format!("{error} — this take is no longer crash-protected"),
                true,
                self.last_ui_time,
            );
        }
    }

    /// Shows a take in progress on `track_id` from made-up samples, without
    /// opening an input or playing anything. For screenshots only.
    pub(crate) fn stage_live_take(&mut self, track_id: u64, start_tick: u64, stereo: &[f32]) {
        let mut take = AudioTake {
            started: true,
            sample_rate: 48_000,
            ..Default::default()
        };
        take.append_interleaved(stereo);
        self.recording.staged_level = Some(0.6);
        self.recording.session = Some(RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick,
                loop_len_ticks: 0,
                wrap_count: 0,
                last_raw_tick: start_tick,
                prev_playhead_tick: start_tick,
                audio_pass_frames: Vec::new(),
            },
            audio: Some(take),
            extra_audio: Vec::new(),
            midi: Vec::new(),
        });
    }

    /// Moves take journals left by a crashed session to `Recovered Takes`
    /// and says where they went (runs once at startup).
    pub(crate) fn recover_journaled_takes(&mut self) {
        let (Some(journal), Some(recovered)) = (
            crate::recording_journal::journal_dir(),
            crate::recording_journal::recovered_dir(),
        ) else {
            return;
        };
        // A published take the latest recovery snapshot already references
        // must stay where the restored project expects it (the snapshot
        // is discovered before this runs); other published takes are copied.
        let persisted: Vec<std::path::PathBuf> = self
            .files
            .recovery
            .as_ref()
            .map_or_else(Vec::new, |recovery| recovery.previous_media_paths());
        let (moved, offline) =
            crate::recording_journal::recover_orphans_report(&journal, &recovered, &persisted);
        let mut messages = Vec::new();
        if !moved.is_empty() {
            messages.push(format!(
                "Recovered {} from a crash to {}",
                crate::theme::counted(moved.len(), "unsaved recording take"),
                recovered.display()
            ));
        }
        if let Some(first) = offline.first() {
            messages.push(format!("Kept placement for {}. Reconnect the drive containing {} and restart OverDAW to retry.", crate::theme::counted(offline.len(), "unavailable take"), first.display()));
        }
        if !messages.is_empty() {
            self.set_status(messages.join(" "), true, 0.0);
        }
    }
}

pub(super) fn monitor_routes(project: &Project) -> Vec<(u64, daw_engine::InputChannelMap)> {
    project
        .tracks
        .iter()
        .filter(|t| t.armed && t.monitor_input && t.accepts_clips())
        .filter_map(|t| audio_map(t.input_source).map(|map| (t.id, map)))
        .collect()
}
