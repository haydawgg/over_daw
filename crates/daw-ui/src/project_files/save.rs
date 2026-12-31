//! Saving the open project: the app's side of `daw_save::SaveJob`.
//!
//! The file work (relative paths, destination checks, the background
//! writer) is in the `daw-save` crate. This module decides when a save can
//! start, keeps undo and the unsaved flag right around it, and runs what
//! waited on the save.

use super::*;
use daw_save::Existing;

const CONFLICT: &str = "Not saved: the song file changed since you opened it";

/// A save that was refused because the song file on disk is not the
/// version this session opened or saved.
pub(super) struct SaveConflict {
    path: PathBuf,
    generation: u64,
    before_action: bool,
    collect: bool,
}

#[derive(Clone, Copy)]
pub(super) enum ConflictChoice {
    SaveAs,
    Replace,
    Cancel,
}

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
            self.start_save(path, self.replace_known(), before_action, false, ui_time);
        } else {
            self.files.picker = Some(FilePicker::SaveProject { before_action });
        }
    }

    /// Replace the open song's file only while it still is the version this
    /// session opened or saved. Nobody was asked about any other.
    pub(super) fn replace_known(&self) -> Existing {
        self.doc
            .on_disk
            .map_or(Existing::Replace, Existing::ReplaceKnown)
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
        self.save_project_as_with_journal(path, overwrite, before_action, false, ui_time);
    }

    pub(crate) fn save_project_as_with_journal(
        &mut self,
        path: PathBuf,
        overwrite: bool,
        before_action: bool,
        copy_journal: bool,
        ui_time: f64,
    ) {
        if self.recording.is_finalizing() {
            self.recording.save_as_after_finalization =
                Some((path, overwrite, before_action, copy_journal));
            self.set_status("Finalizing recording before saving…", false, ui_time);
            return;
        }
        self.finish_save_with_journal(path, overwrite, before_action, copy_journal, ui_time);
    }

    pub(crate) fn finish_save(
        &mut self,
        path: PathBuf,
        overwrite: bool,
        before_action: bool,
        ui_time: f64,
    ) {
        self.finish_save_with_journal(path, overwrite, before_action, false, ui_time);
    }

    pub(crate) fn finish_save_with_journal(
        &mut self,
        path: PathBuf,
        overwrite: bool,
        before_action: bool,
        copy_journal: bool,
        ui_time: f64,
    ) {
        let existing = if overwrite {
            Existing::Replace
        } else {
            Existing::Refuse
        };
        self.start_save_with_journal(path, existing, before_action, false, copy_journal, ui_time);
    }

    pub(super) fn finish_save_with_collection(
        &mut self,
        path: PathBuf,
        overwrite: bool,
        before_action: bool,
        collect: bool,
        ui_time: f64,
    ) {
        let existing = if overwrite {
            Existing::Replace
        } else {
            Existing::Refuse
        };
        self.start_save(path, existing, before_action, collect, ui_time);
    }

    pub(super) fn start_save(
        &mut self,
        path: PathBuf,
        existing: Existing,
        before_action: bool,
        collect: bool,
        ui_time: f64,
    ) {
        self.start_save_with_journal(path, existing, before_action, collect, false, ui_time);
    }

    fn start_save_with_journal(
        &mut self,
        path: PathBuf,
        existing: Existing,
        before_action: bool,
        collect: bool,
        copy_journal: bool,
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
        let source = self.doc.path.clone();
        let identity = self.project.journal_id.clone();
        let destination = path.clone();
        let mut snapshot = self.project.clone();
        if identity.is_some() && source.as_ref().is_some_and(|p| *p != destination) {
            match daw_mcp::generate_session_token() {
                Ok(id) => snapshot.journal_id = Some(id),
                Err(err) => {
                    self.set_status(err.to_string(), true, ui_time);
                    return;
                }
            }
        }
        let fork_id = snapshot.journal_id.clone();
        let job = daw_save::SaveJob::start_with_preparation(
            snapshot,
            path,
            existing,
            self.files.background_saves,
            move || {
                let guard = match (source, identity) {
                    (Some(source), Some(id)) if source != destination => Some(
                        daw_mcp::journal::ForkGuard::prepare(
                            &source,
                            &id,
                            &destination,
                            copy_journal,
                            fork_id.as_deref().expect("enabled journal"),
                        )
                        .map_err(std::io::Error::other)?,
                    ),
                    _ if copy_journal => {
                        return Err(std::io::Error::other(
                            "Choose a new project path with a saved Creative Journal.",
                        ));
                    }
                    // A new or recovered song has no path yet, and most songs
                    // have no journal. Neither may take over another song's.
                    (source, _) if source.as_ref() != Some(&destination) => {
                        daw_mcp::journal::refuse_occupied(&destination)
                            .map_err(std::io::Error::other)?;
                        None
                    }
                    _ => None,
                };
                Ok(move || {
                    if let Some(guard) = guard {
                        guard.commit();
                    }
                })
            },
        );
        self.files.saving = Some(PendingSave {
            job,
            generation: self.doc.generation,
            before_action,
            collect,
        });
        // Supersede the old folder's collection as soon as Save As starts.
        // Even a failed writer must not fall back to saving over the source.
        if self.save_path_change_pending() {
            self.cancel_collecting();
        }
        if self.files.background_saves {
            self.set_status("Saving…", false, ui_time);
        } else {
            self.poll_pending_save(true, ui_time);
        }
    }

    /// Do not apply file-scoped agent edits to the source while a Save As
    /// is on its writer thread. The destination becomes live on completion.
    pub(crate) fn save_path_change_pending(&self) -> bool {
        self.files.saving.as_ref().is_some_and(|pending| {
            pending.generation == self.doc.generation
                && Some(pending.job.path()) != self.doc.path.as_deref()
        })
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
            stamp,
            changed_on_disk,
            kept_copy,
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
                if self.doc.path.as_ref() != Some(&path) {
                    self.invalidate_coproducer_file_scope();
                    if self.doc.path.is_some()
                        && let Some(id) = snapshot.journal_id.as_deref()
                    {
                        self.edits.rebind_journal(&mut self.project, id);
                    }
                }
                self.doc.path = Some(path.clone());
                self.doc.on_disk = stamp;
                // Edits made while the file was being written stay dirty.
                self.edits.mark_saved(snapshot, &self.project);
                // A clean song may still have a MIDI performance in recovery.
                // Keep that snapshot until the next poll replaces it atomically.
                if !self.edits.is_dirty() && !self.recording.has_pending_midi() {
                    self.clear_recovery();
                } else if let Some(recovery) = &mut self.files.recovery {
                    // A snapshot taken during the save can already contain
                    // these edits but still point at the original song, or
                    // at the version of it that was just replaced.
                    // Keep the file until the next poll replaces it atomically.
                    recovery.rewrite_at(ui_time);
                }
                self.set_status(
                    match kept_copy.as_deref().map(media_name) {
                        Some(copy) => format!(
                            "Saved {}. The other version is now “{copy}”",
                            path.display()
                        ),
                        None => format!("Saved {}", path.display()),
                    },
                    false,
                    ui_time,
                );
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
            Err(_) if changed_on_disk => {
                self.files.save_conflict = Some(SaveConflict {
                    path,
                    generation,
                    before_action,
                    collect,
                });
                self.set_status(CONFLICT, true, ui_time);
                false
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

    /// Asks what to do when a plain Save found a version of the song that
    /// this session never saw: another window or a sync client wrote it.
    pub(super) fn draw_save_conflict(&mut self, ctx: &egui::Context, ui_time: f64) {
        let Some(conflict) = &self.files.save_conflict else {
            return;
        };
        if conflict.generation != self.doc.generation {
            self.files.save_conflict = None;
            return;
        }
        let name = media_name(&conflict.path);
        let mut choice = None;
        let modal = egui::Modal::new(egui::Id::unique("song_changed_on_disk")).show(ctx, |ui| {
            ui.set_width(400.0);
            ui.label(crate::theme::heading("This song was changed somewhere else").size(15.0));
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(format!(
                    "“{name}” is not the version you opened. Another window, computer or \
                     sync app saved it since. Replacing it keeps that version as a copy \
                     in the same folder."
                ))
                .color(crate::theme::palette::text_muted()),
            );
            ui.add_space(12.0);
            crate::theme::footer(ui, |ui| {
                use crate::theme::Button;
                if ui.add(Button::primary("Save As…")).clicked() {
                    choice = Some(ConflictChoice::SaveAs);
                }
                if ui.add(Button::new("Replace and Keep a Copy")).clicked() {
                    choice = Some(ConflictChoice::Replace);
                }
                if ui.add(Button::new("Cancel")).clicked() {
                    choice = Some(ConflictChoice::Cancel);
                }
            });
        });
        if choice.is_none()
            && self
                .focus
                .modal_should_close(&modal, crate::modal_focus::Modal::Files)
        {
            choice = Some(ConflictChoice::Cancel);
        }
        if let Some(choice) = choice {
            self.resolve_save_conflict(choice, ui_time);
        }
    }

    pub(super) fn resolve_save_conflict(&mut self, choice: ConflictChoice, ui_time: f64) {
        let Some(conflict) = self.files.save_conflict.take() else {
            return;
        };
        if !matches!(choice, ConflictChoice::Cancel) {
            self.withdraw_error(CONFLICT);
        }
        match choice {
            ConflictChoice::SaveAs => {
                self.files.picker = Some(FilePicker::SaveProject {
                    before_action: conflict.before_action,
                });
            }
            ConflictChoice::Replace => self.start_save(
                conflict.path,
                Existing::KeepCopy,
                conflict.before_action,
                conflict.collect,
                ui_time,
            ),
            // A project action that waited on this save asks again.
            ConflictChoice::Cancel => {}
        }
    }
}
