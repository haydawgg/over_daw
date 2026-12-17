//! Undo history: dirty state, undo/redo/jump, the History menu and the
//! per-frame undo commit.

use super::*;

impl DawApp {
    pub(crate) fn update_dirty_state(&mut self) {
        // Edits, Undo, Redo and history jumps all pass through here. Retire
        // pending imports as soon as their destination leaves the project.
        self.media_loader.retain_import_targets(&self.project);
        let was_dirty = self.doc.dirty;
        self.doc.dirty = self
            .doc
            .saved
            .as_ref()
            .is_none_or(|saved| projects_differ_ignoring_runtime(saved, &self.project));
        if was_dirty && !self.doc.dirty {
            self.clear_recovery();
        }
    }

    pub(crate) fn perform_undo(&mut self, ui_time: f64) {
        // Replacing the project under a live recording session would lose
        // the take (its clip insert targets the pre-undo tracks). The
        // same applies while the landed take is still finalizing: undo
        // would replace the project under the finalization completion.
        if self.recording.session.is_some() || self.recording.is_finalizing() {
            self.set_status("Finish the current recording before undoing", true, ui_time);
            return;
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
        self.undo.param_gesture = None;
        // Capture plugin state changed since the last snapshot, so redo can restore it.
        self.snapshot_clap_states_into_project();
        if let Some(prev) = self.undo.history.undo(&self.project) {
            let label = daw_core::describe_change(&prev, &self.project);
            self.clip_process = None;
            self.track_render = None;
            self.undo.gesture_in_progress = false;
            self.release_all_live_inputs();
            let editor = self.editing_insert();
            self.project = prev;
            self.restore_insert_editor(editor);
            self.update_dirty_state();
            self.sync_project_to_engine(false, Some(ui_time));
            self.set_status(format!("Undid: {label}"), false, ui_time);
        }
    }

    pub(crate) fn perform_redo(&mut self, ui_time: f64) {
        if self.recording.session.is_some() || self.recording.is_finalizing() {
            self.set_status("Finish the current recording before redoing", true, ui_time);
            return;
        }
        self.flush_midi_learn_gesture();
        // Committing an open live write is a new edit, which ends redo.
        self.finish_auto_write(ui_time);
        self.undo.param_gesture = None;
        if let Some(next) = self.undo.history.redo(&self.project) {
            let label = daw_core::describe_change(&self.project, &next);
            self.clip_process = None;
            self.track_render = None;
            self.undo.gesture_in_progress = false;
            self.release_all_live_inputs();
            let editor = self.editing_insert();
            self.project = next;
            self.restore_insert_editor(editor);
            self.update_dirty_state();
            self.sync_project_to_engine(false, Some(ui_time));
            self.set_status(format!("Redid: {label}"), false, ui_time);
        }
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
        self.undo.param_gesture = None;
        if steps < 0 {
            self.snapshot_clap_states_into_project();
        }
        let mut moved = 0;
        for _ in 0..steps.unsigned_abs() {
            let next = if steps < 0 {
                self.undo.history.undo(&self.project)
            } else {
                self.undo.history.redo(&self.project)
            };
            let Some(next) = next else {
                break;
            };
            if moved == 0 {
                self.undo.gesture_in_progress = false;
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
        let undo = self.undo.history.undo_labels(&self.project);
        let redo = self.undo.history.redo_labels(&self.project);
        if undo.is_empty() && redo.is_empty() {
            ui.label(egui::RichText::new("No edits yet").color(theme::palette::TEXT_FAINT));
            return None;
        }
        let mut jump = None;
        egui::ScrollArea::vertical()
            .max_height(420.0)
            .show(ui, |ui| {
                // Undone steps (redo), furthest first, dimmed.
                for (index, label) in redo.iter().enumerate().take(SHOWN).rev() {
                    let text = egui::RichText::new(label)
                        .color(theme::palette::TEXT_FAINT)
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
                            .size(11.0)
                            .color(theme::palette::TEXT_FAINT),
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

/// Applies one frame's continuous/discrete undo signals and returns whether dirty state may
/// have changed. A release frame that ends an active gesture must not also record a fallback
/// `discrete_edited` snapshot on top of `end_gesture`.
pub(crate) fn commit_frame_undo(
    history: &mut UndoHistory,
    gesture_in_progress: &mut bool,
    project: &Project,
    frame_before: Option<&Project>,
    frame_gesture_active: bool,
    frame_discrete_edited: bool,
) -> bool {
    let mut dirty_changed = false;
    let ended_gesture = *gesture_in_progress && !frame_gesture_active;
    if ended_gesture {
        dirty_changed |= history.end_gesture(project);
        *gesture_in_progress = false;
    }
    if frame_gesture_active {
        if let Some(before) = frame_before {
            history.begin_gesture(before);
        }
        *gesture_in_progress = true;
    } else if frame_discrete_edited && !ended_gesture {
        match frame_before {
            Some(before) if projects_differ_ignoring_runtime(before, project) => {
                history.record_snapshot(before);
                dirty_changed = true;
            }
            Some(_) => {}
            None => {
                debug_assert!(false, "an edit happened in a frame with no input");
                dirty_changed = true;
            }
        }
    }
    dirty_changed
}

pub(crate) fn projects_differ_ignoring_runtime(a: &Project, b: &Project) -> bool {
    // Destructured so a new persistent field fails to compile until it is listed here.
    let Project {
        name,
        format_version: _,
        transport,
        tempo_points,
        signature_points,
        tracks,
        next_id,
        master_volume,
        mixes,
        // Legacy switches: always migrated off on load, never edited.
        master_delay: _,
        master_reverb: _,
        master_effects,
        markers,
        master_mono,
        master_volume_automation,
        master_automation_mode,
        master_param_automation,
        midi_mappings,
        device_comparisons: _, // Session-only A/B scratch slots.
    } = a;
    let daw_core::TransportState {
        playing: _,
        bpm,
        loop_region,
        punch_region,
        time_signature,
        playhead_tick: _,
    } = transport;
    *name != b.name
        || *tracks != b.tracks
        || *next_id != b.next_id
        || *mixes != b.mixes
        || *master_volume != b.master_volume
        || *master_effects != b.master_effects
        || *master_mono != b.master_mono
        || *master_volume_automation != b.master_volume_automation
        || *master_automation_mode != b.master_automation_mode
        || *master_param_automation != b.master_param_automation
        || *midi_mappings != b.midi_mappings
        || *markers != b.markers
        || *bpm != b.transport.bpm
        || *tempo_points != b.tempo_points
        || *signature_points != b.signature_points
        || *loop_region != b.transport.loop_region
        || *punch_region != b.transport.punch_region
        || *time_signature != b.transport.time_signature
}
