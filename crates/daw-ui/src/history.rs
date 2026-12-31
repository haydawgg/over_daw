//! Undo history: dirty state, undo/redo/jump and the History menu. The
//! steps themselves live in the shared [`daw_core::EditLog`].

use super::*;

impl DawApp {
    pub(crate) fn update_dirty_state(&mut self) {
        // Edits, Undo, Redo and history jumps all pass through here. Retire
        // pending imports as soon as their destination leaves the project.
        self.media_loader.retain_import_targets(&self.project);
        self.desk.retain_live_clips(&self.project);
        if self.edits.refresh_dirty(&self.project) && !self.recording.has_pending_midi() {
            self.clear_recovery();
        }
    }

    pub(crate) fn perform_undo(&mut self, ui_time: f64) -> bool {
        // Replacing the project under a live recording session would lose
        // the take (its clip insert targets the pre-undo tracks). The
        // same applies while the landed take is still finalizing: undo
        // would replace the project under the finalization completion.
        if self.recording.session.is_some() || self.recording.is_finalizing() {
            self.set_status("Finish the current recording before undoing", true, ui_time);
            return false;
        }
        // A MIDI sweep in flight folds into one undo step first, so Undo
        // pops the whole sweep instead of abandoning it mid-gesture.
        self.flush_midi_learn_gesture();
        // A live write in progress is an open edit: commit it as its own
        // step first, so Undo takes back exactly what was written (it used
        // to be dropped, leaving the points with no step to undo them).
        self.finish_auto_write(ui_time);
        // A param drag in flight belongs to the pre-undo state too: abandon
        // it so the next dragged frame records a fresh snapshot instead of
        // folding into the undone gesture (which would lose its undo step).
        self.edits.abandon_param_gesture();
        // Capture plugin state changed since the last snapshot, so redo can restore it.
        self.snapshot_clap_states_into_project();
        // A drag in progress is recorded first, so Undo takes it back.
        let Some(step) = self.edits.undo(&self.project) else {
            self.update_dirty_state();
            return false;
        };
        self.clip_process = None;
        self.track_render = None;
        self.release_all_live_inputs();
        let editor = self.editing_insert();
        let arming = self.followed_arming();
        self.project = step.project;
        self.restore_insert_editor(editor);
        self.restore_followed_arming(&arming);
        self.accept_followed_arming();
        self.update_dirty_state();
        self.sync_project_to_engine(false, Some(ui_time));
        self.set_status(format!("Undid: {}", step.label), false, ui_time);
        true
    }

    pub(crate) fn perform_redo(&mut self, ui_time: f64) -> bool {
        if self.recording.session.is_some() || self.recording.is_finalizing() {
            self.set_status("Finish the current recording before redoing", true, ui_time);
            return false;
        }
        self.flush_midi_learn_gesture();
        // Committing an open live write is a new edit, which ends redo.
        self.finish_auto_write(ui_time);
        self.edits.abandon_param_gesture();
        let Some(step) = self.edits.redo(&self.project) else {
            self.update_dirty_state();
            return false;
        };
        self.clip_process = None;
        self.track_render = None;
        self.release_all_live_inputs();
        let editor = self.editing_insert();
        let arming = self.followed_arming();
        self.project = step.project;
        self.restore_insert_editor(editor);
        self.restore_followed_arming(&arming);
        self.accept_followed_arming();
        self.update_dirty_state();
        self.sync_project_to_engine(false, Some(ui_time));
        self.set_status(format!("Redid: {}", step.label), false, ui_time);
        true
    }

    /// Undoes (`steps < 0`) or redoes (`steps > 0`) several edits at once (Edit > History).
    pub(crate) fn jump_history(&mut self, steps: isize, ui_time: f64) {
        if self.recording.session.is_some() || self.recording.is_finalizing() {
            self.set_status(
                "Finish the current recording before jumping through history",
                true,
                ui_time,
            );
            return;
        }
        self.flush_midi_learn_gesture();
        self.finish_auto_write(ui_time);
        self.edits.abandon_param_gesture();
        if steps < 0 {
            self.snapshot_clap_states_into_project();
        }
        let arming = self.followed_arming();
        let mut moved = 0;
        for _ in 0..steps.unsigned_abs() {
            let next = if steps < 0 {
                self.edits.undo_project(&self.project)
            } else {
                self.edits.redo_project(&self.project)
            };
            let Some(next) = next else {
                break;
            };
            if moved == 0 {
                self.release_all_live_inputs();
            }
            let editor = self.editing_insert();
            self.project = next;
            self.restore_insert_editor(editor);
            moved += 1;
        }
        if moved > 0 {
            self.clip_process = None;
            self.track_render = None;
            self.restore_followed_arming(&arming);
            self.accept_followed_arming();
            self.update_dirty_state();
            self.sync_project_to_engine(false, Some(ui_time));
            let verb = if steps < 0 { "Undid" } else { "Redid" };
            let noun = if moved == 1 { "edit" } else { "edits" };
            self.set_status(format!("{verb} {moved} {noun}"), false, ui_time);
        }
    }

    /// Edit > History: every stored step, newest at the top. Returns how far to move
    /// (negative undoes, positive redoes) when an entry is clicked.
    pub(crate) fn history_menu(&self, ui: &mut egui::Ui) -> Option<isize> {
        const SHOWN: usize = 40;
        ui.set_min_width(260.0);
        let undo = self.edits.undo_labels(&self.project);
        let redo = self.edits.redo_labels(&self.project);
        if undo.is_empty() && redo.is_empty() {
            ui.label(egui::RichText::new("No edits yet").color(theme::palette::text_faint()));
            return None;
        }
        let mut jump = None;
        egui::ScrollArea::vertical()
            .max_height(420.0)
            .show(ui, |ui| {
                // Undone steps (redo), furthest first, dimmed.
                for (index, label) in redo.iter().enumerate().take(SHOWN).rev() {
                    let text = egui::RichText::new(label)
                        .color(theme::palette::text_faint())
                        .italics();
                    if ui
                        .add(egui::Button::selectable(false, text))
                        .on_hover_text("Redo up to this edit")
                        .clicked()
                    {
                        jump = Some(index as isize + 1);
                    }
                }
                // Done steps, newest first; the newest is the current state.
                for (age, label) in undo.iter().rev().enumerate().take(SHOWN) {
                    let current = age == 0;
                    let response = ui.add(egui::Button::selectable(current, label.as_str()));
                    let response = if current {
                        response.on_hover_text("Current state")
                    } else {
                        response.on_hover_text("Go back to just after this edit")
                    };
                    if response.clicked() && !current {
                        jump = Some(-(age as isize));
                    }
                }
                if undo.len() > SHOWN {
                    ui.label(
                        egui::RichText::new(format!("{} older edits", undo.len() - SHOWN))
                            .size(12.0)
                            .color(theme::palette::text_faint()),
                    );
                }
                ui.separator();
                if ui
                    .add(egui::Button::selectable(
                        undo.is_empty(),
                        "Start of history",
                    ))
                    .on_hover_text("Undo every stored edit")
                    .clicked()
                    && !undo.is_empty()
                {
                    jump = Some(-(undo.len() as isize));
                }
            });
        jump
    }
}
