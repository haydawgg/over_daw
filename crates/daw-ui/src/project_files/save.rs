//! Saving the open project: the app's side of `daw_save::SaveJob`.
//!
//! The file work (relative paths, destination checks, the background
//! writer) is in the `daw-save` crate. This module decides when a save can
//! start, keeps undo and the unsaved flag right around it, and runs what
//! waited on the save.

use super::*;

impl DawApp {
    /// A pending Save As can change the implicit destination. A guarded
    /// save can even replace the whole document. Resolve these *before*
    /// reading the path or snapshotting anything for the next request.
    pub(super) fn settle_prior_saves(&mut self, ui_time: f64) -> bool {
        let generation = self.doc.generation;
        // A completed Save As can start another write (Collect All).
        while self.files.saving.is_some() {
            if !self.poll_pending_save(true, ui_time)
                || self.doc.generation != generation
                || self.files.closing
            {
                return false;
            }
        }
        true
    }

    pub(super) fn guard_save_pending(&self) -> bool {
        self.files
            .saving
            .as_ref()
            .is_some_and(|save| save.before_action && save.generation == self.doc.generation)
    }

    pub(crate) fn save_project_or_pick(&mut self, before_action: bool, ui_time: f64) {
        if self.recording.is_finalizing() {
            self.recording.save_after_finalization = Some(before_action);
            self.set_status("Finalizing recording before saving…", false, ui_time);
            return;
        }
        if !self.settle_prior_saves(ui_time) {
            return;
        }
        self.flush_midi_learn_gesture();
        if let Some(path) = self.doc.path.clone() {
            self.finish_save(path, true, before_action, ui_time);
        } else {
            self.files.picker = Some(FilePicker::SaveProject { before_action });
        }
    }

    /// Saves to a destination chosen in the Save picker. While a stopped
    /// take is finalizing the save waits for it: writing now would store
    /// the project without the recording, report it saved and drop its
    /// recovery snapshot.
    pub(crate) fn save_project_as(
        &mut self,
        path: PathBuf,
        overwrite: bool,
        before_action: bool,
        ui_time: f64,
    ) {
        if self.recording.is_finalizing() {
            self.recording.save_as_after_finalization = Some((path, overwrite, before_action));
            self.set_status("Finalizing recording before saving…", false, ui_time);
            return;
        }
        self.finish_save(path, overwrite, before_action, ui_time);
    }

    pub(crate) fn finish_save(
        &mut self,
        path: PathBuf,
        overwrite: bool,
        before_action: bool,
        ui_time: f64,
    ) {
        self.finish_save_with_collection(path, overwrite, before_action, false, ui_time);
    }

    pub(super) fn finish_save_with_collection(
        &mut self,
        path: PathBuf,
        overwrite: bool,
        before_action: bool,
        collect: bool,
        ui_time: f64,
    ) {
        // Explicit Save As and recording finalization also enter here.
        if !self.settle_prior_saves(ui_time) {
            return;
        }
        self.flush_midi_learn_gesture();
        let failures = self.snapshot_all_clap_states_into_project();
        if let Some(message) = crate::clap_sync::snapshot_abort_message(&failures) {
            // A plug-in refused to save its state: abort before writing so
            // the project keeps its previous blob, stays dirty, and keeps
            // its recovery snapshot (never silently lose the edits).
            self.set_status(message, true, ui_time);
            return;
        }
        // Saving mid-drag is an undo boundary. Clearing only the UI flag
        // leaves the pre-drag snapshot behind for the next gesture. Commit
        // it now so even a failed write leaves the change dirty and undoable.
        if self.edits.dragging() {
            self.edits.end_drag(&self.project);
            self.edits.rebase_frame(&self.project);
            self.update_dirty_state();
        }
        // Paths are made relative here; the destination check, serializing
        // and fsync run on the writer thread when background saves are on.
        let job = daw_save::SaveJob::start(
            self.project.clone(),
            path,
            overwrite,
            self.files.background_saves,
        );
        self.files.saving = Some(PendingSave {
            job,
            generation: self.doc.generation,
            before_action,
            collect,
        });
        if self.files.background_saves {
            self.set_status("Saving…", false, ui_time);
        } else {
            self.poll_pending_save(true, ui_time);
        }
    }

    /// Whether a project save is still being written.
    pub(crate) fn save_in_progress(&self) -> bool {
        self.files.saving.is_some()
    }

    /// Completes a finished background save (or waits for it when `block`):
    /// updates the saved baseline and runs whatever waited on the save.
    /// Returns false when a failed write or a guarded action must stop a follow-up save.
    pub(crate) fn poll_pending_save(&mut self, block: bool, ui_time: f64) -> bool {
        let Some(pending) = self
            .files
            .saving
            .take_if(|pending| block || pending.job.is_finished())
        else {
            return true;
        };
        let PendingSave {
            job,
            generation,
            before_action,
            collect,
        } = pending;
        let daw_save::SaveOutcome {
            path,
            snapshot,
            result,
        } = job.finish();
        if result.is_ok() {
            self.recording.release_saved_journals(&snapshot);
        }
        // The old write may finish after opening or creating another project.
        // The file belongs to the old project, not the current document.
        if generation != self.doc.generation {
            if let Err(err) = result {
                self.set_status(
                    format!("Save failed for {}: {err}", path.display()),
                    true,
                    ui_time,
                );
            }
            return true;
        }
        match result {
            Ok(()) => {
                self.doc.remember_recent(&path);
                let origin_changed = self.doc.path.as_ref() != Some(&path);
                self.doc.path = Some(path.clone());
                // Edits made while the file was being written stay dirty.
                self.edits.mark_saved(snapshot, &self.project);
                if !self.edits.is_dirty() {
                    self.clear_recovery();
                } else if origin_changed && let Some(recovery) = &mut self.files.recovery {
                    // A snapshot taken during Save As can already contain
                    // these edits but still point at the original song.
                    // Keep the file until the next poll replaces it atomically.
                    recovery.rewrite_at(ui_time);
                }
                self.set_status(format!("Saved {}", path.display()), false, ui_time);
                if before_action && self.edits.is_dirty() && self.files.pending_action.is_some() {
                    self.files.action_error =
                        Some("The project changed during saving. Save the new edits first.".into());
                    return false;
                }
                if before_action && let Some(action) = self.files.pending_action.take() {
                    self.apply_project_action(action, ui_time);
                    return false;
                }
                if collect {
                    self.collect_all_media(ui_time);
                }
                true
            }
            Err(err) => {
                let message = format!("Save failed: {err}");
                if before_action {
                    self.files.action_error = Some(message.clone());
                }
                self.set_status(message, true, ui_time);
                false
            }
        }
    }

    /// Copies every referenced audio file into `<project_dir>/Media/`
    /// (de-duplicated by file name), rewrites the clips to point at the
    /// copies as one undo step, and saves. For an unsaved project the save
    /// picker runs first and the collection follows the save.
    pub(crate) fn collect_all_media(&mut self, ui_time: f64) {
        if !self.settle_prior_saves(ui_time) {
            return;
        }
        if self.recording.is_finalizing() {
            self.set_status(
                "Wait for recording to finish before collecting media",
                true,
                ui_time,
            );
            return;
        }
        let Some(project_path) = self.doc.path.clone() else {
            // Only this picker can request collection. Cancellation, a bad
            // suffix or a failed writer no longer arms a later ordinary save.
            self.files.picker = Some(FilePicker::CollectProject(self.doc.generation));
            return;
        };
        let Some(project_dir) = project_path.parent().map(Path::to_path_buf) else {
            self.set_status(
                "Project folder is unknown; save the project first",
                true,
                ui_time,
            );
            return;
        };
        let mut sources: Vec<PathBuf> = Vec::new();
        for track in &self.project.tracks {
            for clip in track.media_clips() {
                for reference in std::iter::once(&clip.file_path)
                    .chain(clip.takes.iter().map(|take| &take.file_path))
                {
                    let path = PathBuf::from(reference);
                    if !sources.contains(&path) {
                        sources.push(path);
                    }
                }
            }
        }
        // Sampler / drum rack sample files are project media too.
        for sample in daw_engine::sample_refs::project_sample_paths(&self.project) {
            let path = PathBuf::from(sample);
            if !sources.contains(&path) {
                sources.push(path);
            }
        }
        if sources.is_empty() {
            self.set_status("This project references no audio files", false, ui_time);
            return;
        }
        let (mapping, missing) = match daw_save::collect_media_files(&project_dir, &sources) {
            Ok(result) => result,
            Err(err) => {
                self.set_status(format!("Collect All failed: {err}"), true, ui_time);
                return;
            }
        };
        if mapping.is_empty() {
            self.set_status(
                "None of the referenced media files exist on disk",
                true,
                ui_time,
            );
            return;
        }
        let before = self.project.clone();
        let rewrite = |reference: &mut String, mapping: &[(PathBuf, PathBuf)]| {
            let path = Path::new(reference.as_str());
            if let Some((_, destination)) = mapping.iter().find(|(source, _)| source == path) {
                *reference = destination.to_string_lossy().into_owned();
            }
        };
        for track in &mut self.project.tracks {
            let track = &mut **track;
            for clip in track.audio_clips.iter_mut().chain(&mut track.frozen) {
                rewrite(&mut clip.file_path, &mapping);
                for take in &mut clip.takes {
                    rewrite(&mut take.file_path, &mapping);
                }
            }
        }
        daw_engine::sample_refs::remap_project_sample_paths(&mut self.project, |reference| {
            mapping
                .iter()
                .find(|(source, _)| source == Path::new(reference))
                .map(|(_, destination)| destination.to_string_lossy().into_owned())
        });
        self.commit_edit(&before, crate::edit::Sync::CLAP);
        self.sync_audio_clips_to_engine();
        // The copy is complete even if the project save is asynchronous.
        // Errors persist in the status bar across the later "Saved" notice.
        if let Some(first) = missing.first() {
            self.set_status(
                format!(
                    "Collected {} into Media/, but {} missing (first: {})",
                    crate::theme::counted(mapping.len(), "media file"),
                    if missing.len() == 1 {
                        "1 referenced file is".to_owned()
                    } else {
                        format!("{} referenced files are", missing.len())
                    },
                    first.display()
                ),
                true,
                ui_time,
            );
        }
        self.finish_save(project_path, true, false, ui_time);
        if missing.is_empty() && !self.edits.is_dirty() {
            self.set_status(
                format!(
                    "Collected {} into Media/",
                    crate::theme::counted(mapping.len(), "media file")
                ),
                false,
                ui_time,
            );
        }
    }
}
