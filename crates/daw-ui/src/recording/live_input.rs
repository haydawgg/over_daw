//! Opening, updating and capturing the live audio input, and journal recovery.

use super::*;

impl DawApp {
    /// Opens the shared audio input if it isn't open, and hands its monitor feed to the
    /// engine when the input and output run at the same rate. `false` (with a status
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
                self.recording.monitor_sent_track = u64::MAX;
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
        if self.recording.live_input.take().is_some()
            && let Some(ch) = &mut self.audio.engine
        {
            ch.clap_cmd_tx
                .send(ClapTrackCommand::SetMonitor { feed: None });
            ch.clap_cmd_tx
                .send(ClapTrackCommand::SetMonitorTrack { track_id: 0 });
        }
        self.recording.monitor_sent_track = 0;
    }

    /// Opens the input while recording audio, monitoring, or testing needs it, closes it
    /// otherwise, and keeps the engine monitoring the armed track.
    pub(super) fn update_live_input(&mut self, ui_time: f64) {
        let recording_audio = self.is_recording_audio();
        let monitor_track = if self.recording.record_audio
            && self.recording.monitor_audio
            && self.audio.host.is_some()
        {
            self.project
                .tracks
                .iter()
                .find(|t| t.armed && t.accepts_clips())
                .map_or(0, |t| t.id)
        } else {
            0
        };
        if !(self.recording.input_testing || recording_audio || monitor_track != 0) {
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
        if monitor_track != self.recording.monitor_sent_track
            && let Some(ch) = &mut self.audio.engine
        {
            ch.clap_cmd_tx.send(ClapTrackCommand::SetMonitorTrack {
                track_id: monitor_track,
            });
            self.recording.monitor_sent_track = monitor_track;
        }
    }

    /// Moves captured input into the take (dropped during a count-in or when not
    /// recording). The first drain after recording starts keeps only the audio since the
    /// start tick.
    pub(super) fn capture_audio_input(&mut self) {
        let now_ns = monotonic_ns();
        let tempo = self.project.tempo_map();
        let clock = self.latest_telemetry.as_ref().filter(|t| t.playing);
        let primary_map = self
            .recording
            .session
            .as_ref()
            .map(|session| self.input_map_for_track(session.track_id))
            .unwrap_or_default();
        let extra_maps: Vec<(usize, daw_engine::InputChannelMap)> = self
            .recording
            .extra_audio
            .iter()
            .enumerate()
            .map(|(index, (track_id, _))| (index, self.input_map_for_track(*track_id)))
            .collect();
        let RecordingState {
            live_input,
            session,
            extra_audio,
            input_level,
            ..
        } = &mut self.recording;
        let Some(input) = live_input else {
            *input_level = 0.0;
            self.timeline.recording_peaks.clear();
            return;
        };
        *input_level = input.take_peak().max(*input_level * 0.85);
        let Some(RecordSession {
            audio: Some(take),
            phase,
            ..
        }) = session
        else {
            input.discard();
            self.timeline.recording_peaks.clear();
            return;
        };
        let mut journal_errors: Vec<String> = Vec::new();
        match phase {
            RecordPhase::CountIn { .. } | RecordPhase::PreRoll { .. } => input.discard(),
            RecordPhase::Recording { start_tick, .. } => {
                let Some(clock) = clock else {
                    input.discard();
                    return;
                };
                let start_tick = *start_tick;
                let dropped = input.dropped_frames();
                let mut raw = Vec::new();
                let raw_channels = input.drain_raw_into(&mut raw);
                let mut apply = |take: &mut AudioTake, map: daw_engine::InputChannelMap| {
                    let mut fresh = Vec::new();
                    daw_engine::demux_interleaved(&raw, raw_channels, map, &mut fresh);
                    if take.started {
                        take.append_interleaved(&fresh);
                        // Silence-pad frames dropped since the last drain so
                        // the take stays timeline-aligned (drained audio
                        // first, gap after it).
                        take.pad_dropped(dropped);
                    } else {
                        let elapsed = capture_elapsed_frames(
                            clock,
                            now_ns,
                            &tempo,
                            start_tick,
                            take.sample_rate,
                        );
                        take.append_first_drain(&fresh, elapsed);
                        // Drops before the trimmed start are irrelevant.
                        take.dropped_seen = dropped;
                    }
                    // Every take mirrors every drain; each failure is
                    // reported (once) rather than only the first.
                    journal_errors.extend(take.sync_journal());
                };
                apply(take, primary_map);
                for (index, map) in &extra_maps {
                    if let Some((_, extra)) = extra_audio.get_mut(*index) {
                        apply(extra, *map);
                    }
                }
            }
        }
        // Live waveform buckets completed by this drain (computed
        // incrementally in `append_interleaved`).
        let done_peaks = take.take_peaks();
        self.timeline.recording_peaks.extend(done_peaks);
        self.timeline.recording_sample_rate = take.sample_rate;
        for error in journal_errors {
            self.set_status(
                format!("{error} — this take is no longer crash-protected"),
                true,
                self.last_ui_time,
            );
        }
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
        // is discovered before this runs); only unreferenced takes move.
        let persisted: Vec<std::path::PathBuf> = self
            .files
            .recovery
            .as_ref()
            .map_or_else(Vec::new, |recovery| recovery.previous_media_paths());
        let moved = crate::recording_journal::recover_orphans_with_persisted(
            &journal, &recovered, &persisted,
        );
        if !moved.is_empty() {
            self.set_status(
                format!(
                    "Recovered {} unsaved recording take(s) from a crash to {}",
                    moved.len(),
                    recovered.display()
                ),
                true,
                0.0,
            );
        }
    }

    pub(super) fn input_map_for_track(&self, track_id: u64) -> daw_engine::InputChannelMap {
        self.project
            .track(track_id)
            .map_or(self.recording.input_channel_map, |track| {
                match track.input_source {
                    daw_core::TrackInputSource::AudioMono(channel) => {
                        daw_engine::InputChannelMap::Mono(channel)
                    }
                    daw_core::TrackInputSource::AudioStereo(channel) => {
                        daw_engine::InputChannelMap::StereoPair(channel)
                    }
                    daw_core::TrackInputSource::Midi => self.recording.input_channel_map,
                }
            })
    }
}
