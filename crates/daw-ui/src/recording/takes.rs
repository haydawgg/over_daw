//! Committing, placing, retrying and discarding audio takes.

use super::*;

/// Status suffix for what a recording did to the clips it landed on.
pub(super) fn replaced_text(replaced: daw_core::ReplacedClips) -> String {
    match (replaced.stacked_takes, replaced.muted) {
        (0, 0) => String::new(),
        (0, 1) => "; the clip underneath was muted".to_owned(),
        (0, muted) => format!("; {muted} clips underneath were muted"),
        (1, _) => "; the previous take is in the clip's take menu".to_owned(),
        (takes, _) => format!("; {takes} previous takes are in the clip's take menu"),
    }
}

/// How many versions `track` has.
pub(super) fn version_count(project: &Project, track: u64) -> usize {
    let track = project.track(track);
    track.map_or(0, |t| t.take_versions.saved.len())
}

/// Status suffix for a comp that was kept as a version, now that `track` has
/// more than the `before` ones.
pub(super) fn kept_text(project: &Project, track: u64, before: usize) -> String {
    project
        .track(track)
        .filter(|t| t.take_versions.saved.len() > before)
        .and_then(|t| t.take_versions.saved.last())
        .map_or_else(String::new, |version| {
            format!("; what you had is kept as version “{}”", version.name)
        })
}

impl DawApp {
    /// Writes `samples` to a WAV file and places them as an audio clip at
    /// `start_tick`. With `forced_path` the picker already confirmed the
    /// destination; `forced_overwrite` carries that consent into the atomic
    /// write (project-media destinations are refused by the caller).
    /// Otherwise a fresh take filename is picked and existing takes are
    /// never clobbered. When `journal_path` is given (and its offset is
    /// already applied, i.e. `offset_ms == 0`), the finished journal WAV is
    /// adopted by moving it instead of re-encoding the take.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn commit_audio_take(
        &mut self,
        track_id: u64,
        start_tick: u64,
        samples: &[f32],
        sample_rate: u32,
        dropped: u64,
        gaps: &[(f64, f64)],
        stream_errors: u64,
        forced_path: Option<&std::path::Path>,
        forced_overwrite: bool,
        take_offsets: &[f64],
        loop_span: Option<(u64, u64)>,
        journal_path: Option<&std::path::Path>,
        ui_time: f64,
    ) -> Result<(), TakeCommitError> {
        // Retry/normal completion only writes when placement is possible.
        // A picker-confirmed independent rescue copy is handled separately.
        if !self
            .project
            .track(track_id)
            .is_some_and(|track| track.accepts_clips())
        {
            self.set_status(
                "Recording couldn't be saved — its track no longer accepts clips",
                true,
                ui_time,
            );
            return Err(TakeCommitError::Nothing);
        }
        let destination = self
            .recording_destination(track_id)
            .expect("validated track");
        let (media, warning) = publish_take(
            &destination,
            forced_path,
            forced_overwrite,
            journal_path,
            sample_rate,
            samples,
        )
        .map_err(|message| {
            self.set_status(message, true, ui_time);
            TakeCommitError::Nothing
        })?;
        self.place_audio_take(
            track_id,
            start_tick,
            sample_rate,
            dropped,
            gaps,
            stream_errors,
            take_offsets,
            loop_span,
            media,
            ui_time,
        )?;
        self.sync_audio_clips_to_engine();
        if let Some(message) = warning {
            self.set_status(message, true, ui_time);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn place_audio_take(
        &mut self,
        track_id: u64,
        start_tick: u64,
        sample_rate: u32,
        dropped: u64,
        gaps: &[(f64, f64)],
        stream_errors: u64,
        take_offsets: &[f64],
        loop_span: Option<(u64, u64)>,
        media: PublishedTake,
        ui_time: f64,
    ) -> Result<(), TakeCommitError> {
        let PublishedTake {
            path,
            decoded,
            frames,
        } = media;
        let Some(track) = self
            .project
            .track(track_id)
            .filter(|track| track.accepts_clips())
        else {
            return Err(TakeCommitError::Orphan(path));
        };
        let track_name = track.name.clone();
        let tempo = self.project.tempo_map();
        let (clip_start_tick, length_ticks, window_secs) = match loop_span {
            Some((span_start, span_len)) => (
                span_start,
                span_len.max(1),
                tempo.tick_to_seconds(span_start.saturating_add(span_len))
                    - tempo.tick_to_seconds(span_start),
            ),
            None => {
                let end_sample = tempo
                    .tick_to_sample(start_tick, sample_rate)
                    .saturating_add(frames as u64);
                (
                    start_tick,
                    tempo
                        .sample_to_tick(end_sample, sample_rate)
                        .saturating_sub(start_tick)
                        .max(1),
                    frames as f64 / f64::from(sample_rate),
                )
            }
        };
        // Recorded before the loop's first pass: its own clip, up to the loop.
        let pickup = (start_tick < clip_start_tick)
            .then(|| {
                self.project.add_audio_clip(
                    track_id,
                    format!("{track_name} Pickup"),
                    path.to_string_lossy(),
                    start_tick,
                    clip_start_tick - start_tick,
                )
            })
            .flatten();
        let Some(clip_id) = self.project.add_audio_clip(
            track_id,
            format!("{track_name} Take"),
            path.to_string_lossy(),
            clip_start_tick,
            length_ticks,
        ) else {
            if let Some(pickup) = pickup {
                self.project.delete_audio_clip(track_id, pickup);
            }
            // The take file exists but the clip could not be placed: hand it
            // back so the caller can park the file instead of leaking it.
            self.set_status(
                "Recording couldn't be placed — the take is parked in the banner above",
                true,
                ui_time,
            );
            return Err(TakeCommitError::Orphan(path));
        };
        if let Some(clip) = self.project.audio_clip_mut(track_id, clip_id) {
            clip.source_window_secs = Some(window_secs);
            clip.recording_gaps = gaps.to_vec();
            clip.recording_errors = stream_errors;
            if !take_offsets.is_empty() {
                clip.takes = take_offsets
                    .iter()
                    .enumerate()
                    .map(|(index, offset_secs)| daw_core::AudioTake {
                        recording_gaps: gaps.to_vec(),
                        recording_errors: stream_errors,
                        name: format!("Take {}", index + 1),
                        file_path: path.to_string_lossy().into_owned(),
                        offset_secs: *offset_secs,
                    })
                    .collect();
                clip.active_take = clip.takes.len() - 1;
                clip.offset_secs = *take_offsets.last().unwrap_or(&0.0);
            }
        }
        let versions = version_count(&self.project, track_id);
        let mut replaced = self.project.replace_audio_under(track_id, clip_id);
        if let Some(pickup) = pickup {
            if let Some(clip) = self.project.audio_clip_mut(track_id, pickup) {
                clip.source_window_secs = Some(
                    tempo.tick_to_seconds(clip_start_tick) - tempo.tick_to_seconds(start_tick),
                );
                clip.recording_gaps = gaps.to_vec();
                clip.recording_errors = stream_errors;
            }
            let under = self.project.replace_audio_under(track_id, pickup);
            replaced.stacked_takes += under.stacked_takes;
            replaced.muted += under.muted;
        }
        let replaced = replaced_text(replaced) + &kept_text(&self.project, track_id, versions);
        self.audio_cache.insert(path, decoded);
        self.selected_track_id = Some(track_id);
        self.selected_clip = Some(SelectedClip::Audio(clip_id));
        let secs = frames as f64 / f64::from(sample_rate);
        self.studio
            .recorded(track_name.clone(), secs, dropped, stream_errors);
        if dropped > 0 {
            self.set_status(
                format!("Recorded {secs:.1} s of audio; {dropped} frames were lost while the app was busy and replaced with silence{replaced}"),
                true,
                ui_time,
            );
        } else {
            self.set_status(
                format!("Recorded {secs:.1} s of audio onto “{track_name}”{replaced}"),
                false,
                ui_time,
            );
        }
        Ok(())
    }

    /// Discards every parked take, deleting its WAV. Only for an explicit
    /// user Discard (the file is otherwise left for recovery).
    pub(crate) fn discard_unsaved_takes(&mut self) {
        for take in self.recording.unsaved_takes.drain(..) {
            take.discard();
        }
    }

    /// Retries committing the parked failed take to a fresh take filename.
    pub(crate) fn retry_unsaved_take(&mut self, ui_time: f64) -> bool {
        self.commit_unsaved_take(None, false, ui_time)
    }

    /// Commits the parked failed take to a picker-chosen path. The
    /// destination is refused when it is project media (active or inactive
    /// takes, the project file, or a mounted plug-in bundle); the take
    /// stays parked so it can be retried elsewhere.
    pub(crate) fn commit_unsaved_take_to(
        &mut self,
        path: &std::path::Path,
        overwrite: bool,
        ui_time: f64,
    ) -> bool {
        if let Err(err) = daw_save::check_destination(&self.project, path, self.doc.path.as_deref())
        {
            self.set_status(
                format!("Can't save the recording there: {err}"),
                true,
                ui_time,
            );
            return false;
        }
        // Parked audio is not part of the project yet. Replacing its
        // source would let successful adoption delete the new WAV during
        // cleanup, or overwrite another pending take before its turn.
        if self.recording.unsaved_takes.iter_mut().any(|take| {
            take.recovery
                .as_mut()
                .is_some_and(|journal| !journal.poll_sealed())
        }) {
            self.set_status(
                "Recording audio is still flushing. Retry when the writer finishes.",
                true,
                ui_time,
            );
            return false;
        }
        let in_use = self.recording.unsaved_takes.iter().any(|take| {
            let matches = |source: &Path| {
                daw_core::file_io::paths_refer_to_same_file(path, source).unwrap_or(true)
            };
            matches!(&take.source, ParkedSamples::File { path: source, .. } if matches(source))
                || take.recovery.as_ref().is_some_and(|journal| {
                    matches(&journal.path) || journal.parts.iter().any(|part| matches(part))
                })
        });
        if in_use {
            self.set_status(
                "Choose a different file: this WAV is reserved for a parked recording",
                true,
                ui_time,
            );
            return false;
        }
        self.commit_unsaved_take(Some(path), overwrite, ui_time)
    }

    fn commit_unsaved_take(
        &mut self,
        forced_path: Option<&std::path::Path>,
        forced_overwrite: bool,
        ui_time: f64,
    ) -> bool {
        if forced_path.is_some() {
            // Save Take As lands the first parked take at the chosen path;
            // any others stay parked for Retry/Discard.
            if self.recording.unsaved_takes.is_empty() {
                return false;
            }
            let take = self.recording.unsaved_takes.remove(0);
            return match self.try_commit_parked_take(take, forced_path, forced_overwrite, ui_time) {
                Ok(()) => true,
                Err(take) => {
                    self.recording.unsaved_takes.insert(0, *take);
                    self.set_status(
                        "Still couldn't save the recording — Retry, Save Take As…, or Discard",
                        true,
                        ui_time,
                    );
                    false
                }
            };
        }
        // Retry lands every parked take; failures stay parked (in order)
        // for another Retry / Save Take As / Discard.
        let parked = std::mem::take(&mut self.recording.unsaved_takes);
        let mut remaining = Vec::new();
        let mut all_ok = true;
        for take in parked {
            match self.try_commit_parked_take(take, None, false, ui_time) {
                Ok(()) => {}
                Err(take) => {
                    remaining.push(*take);
                    all_ok = false;
                }
            }
        }
        self.recording.unsaved_takes = remaining;
        if !all_ok {
            self.set_status(
                "Still couldn't save the recording — Retry, Save Take As…, or Discard",
                true,
                ui_time,
            );
        }
        all_ok && self.recording.unsaved_takes.is_empty()
    }

    /// Commits one parked take (one undo step on placement), or writes a
    /// rescue copy with no project edit. Returns the take on failure. A take parked as a finished WAV is read
    /// back here (never kept in RAM while it waits) and its record offset
    /// is applied before placing it.
    pub(super) fn try_commit_parked_take(
        &mut self,
        mut take: UnsavedTake,
        forced_path: Option<&std::path::Path>,
        forced_overwrite: bool,
        ui_time: f64,
    ) -> Result<(), Box<UnsavedTake>> {
        let before = self.project.clone();
        let (samples, journal_path) = match &take.source {
            ParkedSamples::Memory(samples) => {
                (std::borrow::Cow::Borrowed(samples.as_slice()), None)
            }
            ParkedSamples::Pending {
                tail,
                expected,
                offset_ms,
            } => {
                let Some(mut samples) = take
                    .recovery
                    .as_mut()
                    .and_then(|j| j.restore_parked(tail, *expected))
                else {
                    return Err(Box::new(take));
                };
                apply_record_offset(&mut samples, *offset_ms, take.sample_rate);
                if let Some(limit) = take.max_frames {
                    samples.truncate(limit.saturating_mul(2));
                }
                (std::borrow::Cow::Owned(samples), None)
            }
            ParkedSamples::File { path, offset_ms } => match read_parked_take(path) {
                Ok(mut samples) => {
                    if *offset_ms != 0.0 {
                        apply_record_offset(&mut samples, *offset_ms, take.sample_rate);
                    }
                    let original_len = samples.len();
                    if let Some(limit) = take.max_frames {
                        samples.truncate(limit.saturating_mul(2));
                    }
                    // Moving the unedited journal would restore the post-punch
                    // tail, and moving the first file of a multi-part journal
                    // would keep only that part: write the samples instead.
                    let journal = (*offset_ms == 0.0
                        && samples.len() == original_len
                        && crate::recording_journal::journal_parts_for(path).len() == 1)
                        .then_some(path.as_path());
                    (std::borrow::Cow::Owned(samples), journal)
                }
                Err(err) => {
                    self.set_status(
                        format!(
                            "Couldn't read the parked recording at {}: {err}",
                            path.display()
                        ),
                        true,
                        ui_time,
                    );
                    return Err(Box::new(take));
                }
            },
        };
        // Explicit Save Take As is also a rescue export. If placement is
        // impossible, keep the parked take and journal for Retry or Discard.
        // Do not record an undo step or adopt/move the source WAV.
        if let Some(path) = forced_path
            && !self
                .project
                .track(take.track_id)
                .is_some_and(|t| t.accepts_clips())
        {
            if let Err(err) = daw_engine::write_recording_wav_with_overwrite(
                path,
                take.sample_rate,
                &samples,
                forced_overwrite,
            ) {
                self.set_status(
                    format!("Could not export the parked recording: {err}"),
                    true,
                    ui_time,
                );
                return Err(Box::new(take));
            }
            self.set_status(
                format!(
                    "Saved a WAV copy to {}. The take remains parked; its track is unavailable.",
                    path.display()
                ),
                false,
                ui_time,
            );
            // Let Save Take As reach the other parked recordings next.
            self.recording.unsaved_takes.push(take);
            return Ok(());
        }
        let result = self.commit_audio_take(
            take.track_id,
            take.start_tick,
            &samples,
            take.sample_rate,
            take.dropped,
            &take.gaps,
            take.stream_errors,
            forced_path,
            forced_overwrite,
            &take.take_offsets,
            take.loop_span,
            journal_path,
            ui_time,
        );
        match result {
            Ok(()) => {
                self.commit_recorded_edit(&before, crate::edit::Sync::NONE);
                // Release the journal/manifest only once the placement is
                // confirmed in a recovery snapshot. On failure the take is
                // dropped without discarding: its manifest stays for
                // startup reconciliation and the next snapshot retries.
                if self.write_recovery_now(ui_time) {
                    take.discard();
                }
                Ok(())
            }
            Err(TakeCommitError::Orphan(path)) => {
                // The take is now a file; park that file (not a duplicate
                // in-memory copy) so a second placement failure loses
                // nothing and pins no audio in RAM.
                take.remove_recovery();
                take.source = ParkedSamples::File {
                    path,
                    offset_ms: 0.0,
                };
                Err(Box::new(take))
            }
            Err(TakeCommitError::Nothing) => Err(Box::new(take)),
        }
    }

    /// Banner for parked failed takes: retry the saves, pick a destination
    /// for the first take, or discard them all. Shown at the top of the
    /// central panel.
    pub(crate) fn draw_unsaved_take_banner(&mut self, ui: &mut egui::Ui, ui_time: f64) {
        if self.recording.unsaved_takes.is_empty() {
            return;
        }
        let parked_count = self.recording.unsaved_takes.len();
        egui::Frame::new()
            .fill(crate::theme::role::DANGER_CONTAINER)
            .corner_radius(crate::theme::radius::MD)
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    use crate::theme::Button;
                    ui.label(
                        egui::RichText::new(if parked_count == 1 {
                            "A recording couldn't be saved.".to_owned()
                        } else {
                            format!("{parked_count} recordings couldn't be saved.")
                        })
                        .color(crate::theme::role::ON_DANGER_CONTAINER),
                    );
                    if ui.add(Button::primary("Retry").small()).clicked() {
                        self.retry_unsaved_take(ui_time);
                    }
                    if ui.add(Button::new("Save Take As…").small()).clicked() {
                        self.files.picker = Some(crate::project_files::FilePicker::SaveTakeAs);
                    }
                    if ui.add(Button::danger("Discard…").small()).clicked() {
                        self.recording.confirm_discard = true;
                    }
                });
            });
        ui.add_space(4.0);
        if self.recording.confirm_discard {
            self.draw_discard_takes_confirmation(ui.ctx(), parked_count, ui_time);
        }
    }

    /// Asks before the banner's Discard deletes the parked takes.
    fn draw_discard_takes_confirmation(
        &mut self,
        ctx: &egui::Context,
        parked_count: usize,
        ui_time: f64,
    ) {
        let mut choice = None;
        let modal = egui::Modal::new(egui::Id::unique("discard_parked_takes")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.label(
                crate::theme::heading(if parked_count == 1 {
                    "Delete the unsaved recording?".to_owned()
                } else {
                    format!("Delete {parked_count} unsaved recordings?")
                })
                .size(15.0),
            );
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(
                    "These takes are the only copies of those performances. \
                     Deleting them can't be undone.",
                )
                .color(crate::theme::palette::text_muted()),
            );
            ui.add_space(12.0);
            crate::theme::footer(ui, |ui| {
                use crate::theme::Button;
                if ui.add(Button::danger("Delete")).clicked() {
                    choice = Some(DiscardChoice::Delete);
                }
                if ui.add(Button::primary("Save Take As…")).clicked() {
                    choice = Some(DiscardChoice::SaveAs);
                }
                if ui.add(Button::new("Cancel")).clicked() {
                    choice = Some(DiscardChoice::Cancel);
                }
            });
        });
        if self
            .focus
            .modal_should_close(&modal, crate::modal_focus::Modal::Files)
        {
            choice.get_or_insert(DiscardChoice::Cancel);
        }
        if let Some(choice) = choice {
            self.apply_discard_takes_choice(choice, ui_time);
        }
    }

    /// Applies the banner's discard confirmation.
    pub(crate) fn apply_discard_takes_choice(&mut self, choice: DiscardChoice, ui_time: f64) {
        self.recording.confirm_discard = false;
        match choice {
            DiscardChoice::Delete => {
                let count = self.recording.unsaved_takes.len();
                if count == 0 {
                    return;
                }
                self.discard_unsaved_takes();
                self.set_status(
                    if count == 1 {
                        "Deleted the unsaved recording".to_owned()
                    } else {
                        format!("Deleted {count} unsaved recordings")
                    },
                    false,
                    ui_time,
                );
            }
            DiscardChoice::SaveAs => {
                self.files.picker = Some(crate::project_files::FilePicker::SaveTakeAs);
            }
            DiscardChoice::Cancel => {}
        }
    }
}

/// The answer to "Delete the unsaved recordings?".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiscardChoice {
    Delete,
    SaveAs,
    Cancel,
}
