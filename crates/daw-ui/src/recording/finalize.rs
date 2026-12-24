//! Background take finalization: draining, parking and landing finished takes.

use super::*;

impl RecordingState {
    /// The saved snapshot, not the potentially newer live project, determines
    /// which recording transactions are now safe to complete.
    pub(crate) fn release_saved_journals(&mut self, saved: &Project) {
        if self.awaiting_save.is_empty() {
            return;
        }
        let referenced: std::collections::HashSet<_> = saved
            .tracks
            .iter()
            .flat_map(|track| track.all_media_paths().map(Path::new))
            .collect();
        for (_, journal) in self
            .awaiting_save
            .extract_if(.., |(path, _)| referenced.contains(path.as_path()))
        {
            let manifest = manifest_path_for(&journal.path);
            // Leave the association with persisted media available until its
            // redundant journal parts have been retired, not the other way around.
            journal.remove();
            let _ = std::fs::remove_file(manifest);
        }
    }
}

impl DawApp {
    /// Drains the residual input ring buffer (frames arrived since the
    /// last capture poll) exactly once, demuxing it into the primary take
    /// and every extra take by their own channel maps. Runs before any
    /// take is finished, and returns the input's dropped/error counters
    /// at drain time. The finalization worker must not drain the live ring
    /// again, because the still-running stream keeps capturing post-stop
    /// audio while earlier takes are written, and a second drain would
    /// demux that tail through the single live channel map (the
    /// primary's) instead of each take's own.
    pub(super) fn drain_finish_residual(
        &mut self,
        primary: &mut AudioTake,
        extras: &mut [(u64, AudioTake)],
        start_tick: u64,
    ) -> Option<(u64, u64)> {
        // Stop can precede the first UI drain. Use the same sample clock
        // as normal capture, even for a take shorter than a screen refresh.
        let now_ns = monotonic_ns();
        let tempo = self.project.tempo_map();
        let capture_clock = self.capture_clock(&tempo);
        let elapsed_frames = |sample_rate: u32| {
            if let Some(clock) = &capture_clock {
                capture_elapsed_frames(clock, now_ns, &tempo, start_tick, sample_rate)
            } else {
                tempo
                    .tick_to_sample(self.transport.playhead_tick, sample_rate)
                    .saturating_sub(tempo.tick_to_sample(start_tick, sample_rate))
            }
        };
        let Some(input) = &mut self.recording.live_input else {
            return None;
        };
        let dropped = input.dropped_frames();
        let errors = input.error_count();
        let mut raw = Vec::new();
        let raw_channels = input.drain_raw_into(&mut raw);
        for take in std::iter::once(primary).chain(extras.iter_mut().map(|(_, take)| take)) {
            let elapsed = elapsed_frames(take.sample_rate);
            // Keep errors attached until the finalization worker can report them.
            if let Some(error) = apply_drained_raw(take, &raw, raw_channels, dropped, elapsed) {
                take.journal_error = Some(error);
            }
        }
        Some((dropped, errors))
    }

    pub(super) fn start_recording_finalization(
        &mut self,
        stopped: Vec<StoppedTake>,
        settings: FinalizeSettings,
        midi: StoppedMidi,
        ui_time: f64,
    ) -> Option<StoppedMidi> {
        let (start, batches) = mpsc::sync_channel::<Vec<StoppedTake>>(1);
        let (complete, finished) = mpsc::channel();
        let worker_settings = settings.clone();
        let worker = std::thread::Builder::new()
            .name("recording-finalization".to_owned())
            .spawn(move || {
                if let Ok(stopped) = batches.recv() {
                    let results = stopped
                        .into_iter()
                        .filter_map(|take| finalize_take(take, &worker_settings, true))
                        .collect();
                    let _ = complete.send(results);
                }
            });
        if let Err(err) = worker {
            // Leave the in-memory take and its queued recovery audio intact.
            for take in stopped {
                if let Some(result) = finalize_take(take, &settings, false) {
                    self.recording.unsaved_takes.push(result.take);
                }
            }
            self.set_status(
                format!("Could not start recording finalization: {err}"),
                true,
                ui_time,
            );
            return Some(midi);
        }
        // The worker's first action is to receive this batch. Capacity one
        // lets the UI hand it off whether the worker has been scheduled or not.
        let audio_tracks = stopped.iter().map(|take| take.track_id).collect();
        if let Err(err) = start.try_send(stopped) {
            // A worker that exited before receiving (or an impossible full
            // queue) must not turn into a panic on the UI thread. Keep the
            // take sources intact and let the user retry from the banner.
            let stopped = match err {
                mpsc::TrySendError::Full(stopped) | mpsc::TrySendError::Disconnected(stopped) => {
                    stopped
                }
            };
            for take in stopped {
                if let Some(result) = finalize_take(take, &settings, false) {
                    self.recording.unsaved_takes.push(result.take);
                }
            }
            self.set_status(
                "Recording finalization stopped unexpectedly; the take was parked",
                true,
                ui_time,
            );
            return Some(midi);
        }
        self.recording.finalization = Some(RecordingFinalization {
            audio_tracks,
            generation: self.doc.generation,
            finished,
            midi,
        });
        self.set_status("Finalizing recording...", false, ui_time);
        None
    }

    pub(crate) fn poll_recording_finalization(&mut self, ui_time: f64) {
        let Some(job) = &self.recording.finalization else {
            return;
        };
        let result = match job.finished.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return,
            result => result,
        };
        let job = self.recording.finalization.take().unwrap();
        self.complete_recording_finalization(job.generation, result.ok(), job.midi, ui_time);
    }

    pub(super) fn complete_recording_finalization(
        &mut self,
        generation: u64,
        result: Option<Vec<FinalizedTake>>,
        midi: StoppedMidi,
        ui_time: f64,
    ) {
        self.recording.finalization = None;
        let save = self.recording.save_after_finalization.take();
        let save_as = self.recording.save_as_after_finalization.take();
        match result {
            Some(results) if generation == self.doc.generation => {
                self.land_finalized_recordings(results, midi, ui_time);
                if save.is_some() || save_as.is_some() {
                    if self.recording.unsaved_takes.is_empty() {
                        self.finish_auto_write(ui_time);
                        match (save_as, save) {
                            (Some((path, overwrite, before_action, copy_journal)), _) => {
                                if copy_journal {
                                    self.finish_save_with_journal(
                                        path,
                                        overwrite,
                                        before_action,
                                        true,
                                        ui_time,
                                    );
                                } else {
                                    self.finish_save(path, overwrite, before_action, ui_time);
                                }
                            }
                            (None, Some(before_action)) => {
                                self.save_project_or_pick(before_action, ui_time);
                            }
                            (None, None) => {}
                        }
                    } else {
                        self.files.pending_action = None;
                        if save_as.is_some() {
                            self.set_status(
                                "Not saved: a recording couldn't be saved — Retry or Save Take As… first",
                                true,
                                ui_time,
                            );
                        }
                    }
                }
            }
            Some(results) => {
                // The project was replaced while the worker was publishing.
                // The clips belong to the old project, but the audio is still
                // the only copy of the performance: park every take in the
                // banner instead of dropping the in-memory buffer or leaving
                // an unreferenced file behind.
                self.park_finalized_recordings(results, ui_time);
            }
            None => {
                if generation == self.doc.generation && !midi.tracks.is_empty() {
                    self.land_finalized_recordings(Vec::new(), midi, ui_time);
                }
                self.files.pending_action = None;
                self.set_status("Recording finalization exited unexpectedly; check Recovered Takes after restarting", true, ui_time);
            }
        }
        // The take's start tick and loop span were measured against the
        // record-start tempo/loop; only now may editors move them again.
        self.recording.timing_lock = None;
    }

    /// Keeps every finished take recoverable when the project it was recorded
    /// into is no longer current. Published media becomes a parked file; a
    /// take that only exists in the journal or in memory keeps that source.
    fn park_finalized_recordings(&mut self, results: Vec<FinalizedTake>, ui_time: f64) {
        let count = results.len();
        for FinalizedTake {
            mut take,
            media,
            warning: _,
        } in results
        {
            if let Some(PublishedTake { path, .. }) = media {
                take.remove_recovery();
                take.source = ParkedSamples::File {
                    path,
                    offset_ms: 0.0,
                };
            }
            self.recording.unsaved_takes.push(take);
        }
        if count > 0 {
            self.set_status(
                "The project changed while finalizing; recorded audio is parked in the banner above",
                true,
                ui_time,
            );
        }
    }

    fn land_finalized_recordings(
        &mut self,
        results: Vec<FinalizedTake>,
        midi: StoppedMidi,
        ui_time: f64,
    ) {
        if results.is_empty() && midi.tracks.is_empty() {
            self.set_status("Recording stopped (no audio captured)", false, ui_time);
            return;
        }
        let before = self.project.clone();
        let mut warning = None;
        let mut landed = !midi.tracks.is_empty() && self.land_midi(midi, ui_time);
        // Landed takes keep their journal + manifest until the project
        // edit is persisted in a recovery snapshot (see below).
        let mut landed_takes = Vec::new();
        for FinalizedTake {
            mut take,
            media,
            warning: take_warning,
        } in results
        {
            if let Some(message) = take_warning {
                warning = Some(message);
            }
            if let Some(media) = media {
                let published = media.path.clone();
                match self.place_audio_take(
                    take.track_id,
                    take.start_tick,
                    take.sample_rate,
                    take.dropped,
                    &take.gaps,
                    take.stream_errors,
                    &take.take_offsets,
                    take.loop_span,
                    media,
                    ui_time,
                ) {
                    Ok(()) => {
                        landed = true;
                        landed_takes.push((published, take));
                        continue;
                    }
                    Err(TakeCommitError::Orphan(path)) => {
                        take.remove_recovery();
                        take.source = ParkedSamples::File {
                            path,
                            offset_ms: 0.0,
                        };
                    }
                    Err(TakeCommitError::Nothing) => unreachable!("placement has published media"),
                }
            }
            self.recording.unsaved_takes.push(take);
        }
        if landed {
            self.sync_audio_clips_to_engine();
            self.commit_recorded_edit(&before, crate::edit::Sync::NONE);
            // Persist before releasing the journal/manifests: a crash from
            // here on recovers placement from the snapshot instead of
            // stranding the published WAV. If the snapshot could not be
            // written, keep the journal leased until a matching save lands
            // or the session exits and startup recovery can reconcile it.
            // Only the synchronous write's own confirmation counts: a
            // snapshot file left by an older state must not release these
            // manifests before the landed placement is durable.
            let persisted = self.write_recovery_now(ui_time);
            for (published, mut take) in landed_takes {
                if persisted {
                    take.discard();
                } else if let Some(journal) = take.recovery.take() {
                    self.recording.awaiting_save.push((published, journal));
                }
            }
        }
        if !self.recording.unsaved_takes.is_empty() {
            warning.get_or_insert_with(|| {
                "Recording could not be placed or saved. Use Retry, Save Take As, or Discard."
                    .to_owned()
            });
        }
        if let Some(message) = warning {
            self.set_status(message, true, ui_time);
        }
    }

    pub(super) fn recording_destination(&self, track_id: u64) -> Option<RecordingDestination> {
        let track = self
            .project
            .track(track_id)
            .filter(|track| track.accepts_clips())?;
        let name: String = track
            .name
            .chars()
            .take(80)
            .map(|c| {
                if c.is_alphanumeric() || c == ' ' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_secs());
        Some(RecordingDestination {
            dir: recordings_dir(self.doc.path.as_deref()),
            name: format!("{} {stamp}.wav", name.trim()),
        })
    }
}
