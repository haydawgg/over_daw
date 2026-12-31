//! Crash recovery in the app: when to snapshot, and the restore prompt.
//!
//! Snapshot files, their locks and the background writer are in
//! `daw_save::recovery`. This module captures plug-in state on the UI
//! thread, decides when a snapshot is due, reports failures and shows the
//! "Recover your last session?" dialog.

use daw_save::RecoveryStore;

use super::*;

impl DawApp {
    pub(crate) fn recovery_activity(&self) -> &'static str {
        match self.files.recovery.as_ref() {
            None => "Unavailable",
            Some(r) if r.previous().is_some() => "Review pending",
            Some(r) if r.is_writing() => "Writing",
            Some(r) if r.has_written() => "Snapshot written",
            Some(_) if self.edits.is_dirty() => "Pending",
            Some(_) => "Idle",
        }
    }

    pub(crate) fn poll_recovery(&mut self, ui_time: f64) {
        if let Some(r) = &mut self.files.recovery
            && r.previous().is_none()
        {
            r.release_previous_lock();
        }
        self.write_recovery(ui_time, false);
    }

    /// Starts a recovery snapshot when one is due. The plugin state is captured here (it
    /// needs the UI thread); serializing and writing happen on a worker thread. `wait`
    /// blocks until the file is written.
    ///
    /// Returns whether the snapshot file on disk now holds the *current*
    /// project state: the synchronous worker joined with `Ok(())`, or
    /// the last written state already matched the live project and its file is
    /// still there. A merely-started (async) or skipped write returns
    /// `false` — callers releasing recording journals rely on this instead
    /// of guessing from the mere existence of some snapshot file. A poll
    /// without `wait` that isn't due returns `false` without touching disk.
    fn write_recovery(&mut self, ui_time: f64, wait: bool) -> bool {
        self.reap_recovery_writer(false, ui_time);
        // A writer may still be running with an older capture. Joined
        // synchronously when forced; otherwise the caller cannot treat
        // the current state as persisted yet.
        let writer_running = self
            .files
            .recovery
            .as_ref()
            .is_some_and(RecoveryStore::is_writing);
        if writer_running {
            if !wait {
                return false;
            }
            if !self.reap_recovery_writer(true, ui_time) {
                return false;
            }
            // The reaped writer may have captured an older project; fall
            // through and write the current state if it differs.
        }
        let Some(recovery) = self.files.recovery.as_mut() else {
            return false;
        };
        // The per-frame poll (`wait == false`) ignores the answer, so it
        // skips the file stat and the project comparison behind it.
        if recovery.previous().is_some() || (!wait && !recovery.is_due(ui_time)) {
            return wait && self.recovery_snapshot_matches_current();
        }
        let dirty = self.edits.is_dirty();
        if dirty {
            recovery.schedule_next(ui_time);
            self.snapshot_clap_states_into_project();
        }
        // Audio takes have a journal; a MIDI take is only kept here until it
        // stops. Callers that wait are asking about the project itself.
        let take = if wait {
            None
        } else {
            self.project_with_midi_take()
        };
        if !dirty && take.is_none() {
            return wait && self.recovery_snapshot_matches_current();
        }
        let origin = self.doc.path.clone();
        let origin_stamp = self.doc.on_disk;
        let Some(recovery) = self.files.recovery.as_mut() else {
            return false;
        };
        recovery.schedule_next(ui_time);
        let state = take.as_ref().unwrap_or(&self.project);
        if recovery.matches(state) {
            return take.is_none();
        }
        match recovery.start_write(origin, origin_stamp, state) {
            Ok(()) if wait => self.reap_recovery_writer(true, ui_time),
            // Started, but not yet confirmed on disk.
            Ok(()) => false,
            Err(err) => {
                // Nothing was written; the next tick retries this state.
                self.set_status(format!("Recovery snapshot failed: {err}"), true, ui_time);
                false
            }
        }
    }

    /// Whether the recovery snapshot file on disk holds exactly the live project.
    fn recovery_snapshot_matches_current(&self) -> bool {
        self.files
            .recovery
            .as_ref()
            .is_some_and(|recovery| recovery.matches(&self.project))
    }

    /// Forces a recovery snapshot of the current project now (bypassing
    /// the 10 s poll gate) and waits for it. Used after a recording lands
    /// so its journal/manifest can be released with placement durable.
    ///
    /// Returns whether the current project state is confirmed in the
    /// snapshot file: the synchronous worker wrote it with `Ok(())`, or
    /// the last written state already matched the live project on disk. Callers
    /// must release transaction records only on `true` — a snapshot file
    /// merely *existing* (written for an older state) proves nothing
    /// about the take that just landed.
    pub(crate) fn write_recovery_now(&mut self, ui_time: f64) -> bool {
        if let Some(recovery) = self.files.recovery.as_mut() {
            recovery.make_due();
        }
        self.write_recovery(ui_time, true)
    }

    /// Collects a finished recovery write (or waits for it when `block`), reporting errors.
    /// Returns `false` only when a collected writer failed or panicked;
    /// no-in-flight-writer is `true` (callers that need an in-flight write
    /// confirmed call with `block`, which always collects it).
    pub(crate) fn reap_recovery_writer(&mut self, block: bool, ui_time: f64) -> bool {
        let Some(result) = self
            .files
            .recovery
            .as_mut()
            .and_then(|recovery| recovery.reap(block))
        else {
            return true;
        };
        if let Err(err) = result {
            self.set_status(format!("Recovery snapshot failed: {err}"), true, ui_time);
            false
        } else {
            true
        }
    }

    /// A MIDI take was thrown away: drop the snapshot that may hold it, or
    /// replace it at the next poll when the song has other unsaved edits.
    pub(crate) fn retire_recovered_take(&mut self) {
        if !self.edits.is_dirty() {
            self.clear_recovery();
        } else if let Some(recovery) = &mut self.files.recovery {
            recovery.make_due();
        }
    }

    pub(crate) fn clear_recovery(&mut self) {
        if let Some(recovery) = &mut self.files.recovery {
            recovery.clear();
        }
    }

    pub(super) fn draw_recovery_dialog(&mut self, ctx: &egui::Context, ui_time: f64) {
        let Some(path) = self
            .files
            .recovery
            .as_ref()
            .and_then(|state| state.previous().map(Path::to_path_buf))
        else {
            if let Some(open) = self.files.open_after_recovery.take() {
                self.open_at_launch(open, ui_time);
            }
            return;
        };
        let mut restore = None;
        egui::Modal::new(egui::Id::unique("restore_project")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.label(crate::theme::heading("Recover your last session?").size(15.0));
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(
                    "OverDAW closed before your latest edits were saved. A recovery copy is available.",
                )
                .color(crate::theme::palette::text_muted()),
            );
            if let Some(name) = self
                .files
                .recovery
                .as_ref()
                .and_then(RecoveryStore::previous_name)
            {
                ui.label(
                    egui::RichText::new(format!("Project: {name}"))
                        .color(crate::theme::palette::text()),
                );
            }
            if let Some(saved_at) = self
                .files
                .recovery
                .as_ref()
                .and_then(RecoveryStore::previous_saved_at)
            {
                ui.label(
                    egui::RichText::new(format!(
                        "Snapshot saved {}",
                        daw_save::recovery::format_snapshot_time(saved_at)
                    ))
                    .color(crate::theme::palette::text_muted()),
                );
            }
            ui.add_space(12.0);
            crate::theme::footer(ui, |ui| {
                use crate::theme::Button;
                if ui.add(Button::primary("Recover").min_width(84.0)).clicked() {
                    restore = Some(true);
                }
                if ui.add(Button::danger("Discard")).clicked() {
                    restore = Some(false);
                }
            });
        });
        if let Some(restore) = restore {
            // `recovery.previous` is cleared only once the restore has
            // succeeded (or the user Discards): a failed read must keep
            // the prompt (and the snapshot file) available for retry.
            if restore {
                self.restore_recovery_snapshot(&path, ui_time);
            } else if let Some(recovery) = &mut self.files.recovery {
                recovery.discard_previous();
            }
        }
    }

    /// Applies the recovery dialog's Recover choice for the snapshot at
    /// `path`. On success the dialog closes exactly once: `previous` is
    /// cleared immediately after the project is replaced (before the new
    /// snapshot is written, whose writer refuses to run while a previous
    /// snapshot is still pending) so the modal cannot loop. The old
    /// snapshot file and its lock are released only once the new current
    /// state is confirmed in this session's snapshot file; if that write
    /// fails the old file stays on disk for the next launch and the user
    /// is warned, without the modal reopening.
    pub(super) fn restore_recovery_snapshot(&mut self, path: &Path, ui_time: f64) {
        if self.export_blocks_project_change(ui_time) {
            return;
        }
        let snapshot = match daw_save::read_snapshot(path) {
            Ok(snapshot) => snapshot,
            Err(err) => {
                self.set_status(err.to_string(), true, ui_time);
                return;
            }
        };
        // The song was saved again after this snapshot (another window, a
        // sync client): restoring onto its path would let the next Save
        // replace that newer work, so restore it as an untitled copy.
        let newer_on_disk = snapshot
            .origin_changed_on_disk()
            .then(|| snapshot.origin.clone())
            .flatten();
        let origin = if newer_on_disk.is_some() {
            None
        } else {
            snapshot.origin
        };
        let (sanitized, repair_notes) = snapshot.project.sanitized_with_report();
        // Over-budget snapshots restore too: replace_project
        // lands them in safe mode (editing/saving work,
        // playback preparation is withheld).
        let recovered_with_repairs = !repair_notes.is_empty();
        // Keep the baseline we actually checked. Re-reading after the check could
        // bless an intervening write and let the next Save silently replace it.
        let on_disk = origin.as_deref().and_then(|path| {
            snapshot
                .origin_stamp
                .or_else(|| daw_save::FileStamp::read(path))
        });
        self.replace_project(sanitized, origin, true, ui_time);
        self.doc.on_disk = on_disk;
        // Clear `previous` *now*: `write_recovery` early-returns while a
        // previous snapshot is pending, and leaving it set would redraw
        // this modal every frame (an infinite loop). The local `path`
        // still names the old file for the cleanup below.
        if let Some(recovery) = &mut self.files.recovery {
            recovery.forget_previous();
        }
        // Written synchronously: the old file is only removed once the
        // new snapshot is confirmed to hold the recovered state.
        let persisted = self.write_recovery_now(ui_time);
        if persisted {
            let _ = std::fs::remove_file(path);
            if let Some(recovery) = &mut self.files.recovery {
                recovery.release_previous_lock();
            }
            if let Some(saved) = &newer_on_disk {
                self.set_status(
                    format!(
                        "Recovered unsaved edits as an untitled copy: {} was saved \
                         again after this recovery copy, so it was left unchanged",
                        saved.display()
                    ),
                    true,
                    ui_time,
                );
            } else if recovered_with_repairs {
                self.set_status(repair_warning_message(&repair_notes), true, ui_time);
            } else {
                self.set_status("Recovered unsaved edits", false, ui_time);
            }
        } else {
            self.set_status(
                format!(
                    "Recovered unsaved edits, but the new recovery snapshot could \
                     not be written; the previous snapshot was kept at {}",
                    path.display()
                ),
                true,
                ui_time,
            );
        }
    }
}
