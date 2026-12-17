//! The single funnel for undoable project edits (Architecture plan, Phase 2).
//!
//! Every mutation of `DawApp::project` has to keep five invariants in step:
//! fold live plug-in state into the project first, record exactly one undo
//! step from the pre-edit project, refresh the dirty flag, resync the parts
//! of the engine the edit touched, and leave the per-frame widget-undo
//! snapshot consistent so a later edit in the same frame is neither lost nor
//! recorded twice. [`DawApp::edit`] does all of it; call sites only say what
//! changed ([`Sync`]) and perform the mutation.
//!
//! Widget edits that mutate the project in place during drawing (timeline,
//! piano roll, mixer faders) still use the frame transaction: `frame_before`
//! is captured at the start of a frame that may edit and committed at its
//! end. An explicit edit mid-frame *rebases* that snapshot onto its own
//! result ([`UndoState::rebase_frame`](crate::app_state::UndoState::rebase_frame)) instead of suppressing the frame
//! commit, which used to swallow any second edit made in the same frame.

use daw_core::Project;

use crate::DawApp;

/// Engine state an edit invalidated. Combine with `|`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sync(u8);

impl Sync {
    /// Nothing beyond what the edit sent itself.
    pub(crate) const NONE: Self = Self(0);
    /// Notes, controllers and automation (recompile and swap the sequence).
    pub(crate) const SEQUENCE: Self = Self(1);
    /// Audio clip schedule.
    pub(crate) const AUDIO: Self = Self(1 << 1);
    /// Tempo map.
    pub(crate) const TEMPO: Self = Self(1 << 2);
    /// Mounted CLAP plug-ins (insert/remove/reorder/state).
    pub(crate) const CLAP: Self = Self(1 << 3);
    /// Every track's mixer/routing/modulator state (full engine resync).
    pub(crate) const TRACKS: Self = Self(1 << 4);
    /// Modulator targets and learned-CC ownership (after plug-in refs change).
    pub(crate) const MODULATION: Self = Self(1 << 5);
    /// Plug-ins plus the sequence that addresses their parameters, and the
    /// modulator/CC state that references their slot/UIDs.
    pub(crate) const PLUGINS: Self = Self(Self::CLAP.0 | Self::SEQUENCE.0 | Self::MODULATION.0);

    pub(crate) const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0 && other.0 != 0
    }

    pub(crate) const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl std::ops::BitOr for Sync {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl std::ops::BitOrAssign for Sync {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// Recording commits and multi-frame automation sessions have different
/// undo boundaries from a normal, immediate editor command.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CommitSource {
    Immediate,
    RecordedTake,
    Session,
}

impl DawApp {
    /// Performs one undoable edit: snapshots dirty plug-in state, runs `f`,
    /// and — if the project changed — records one undo step, rebases the
    /// frame snapshot, refreshes the dirty flag and resyncs `sync`.
    pub(crate) fn edit<R>(&mut self, sync: Sync, f: impl FnOnce(&mut Self) -> R) -> R {
        self.snapshot_clap_states_into_project();
        let before = self.project.clone();
        let selection = (
            self.selected_track_id,
            self.selected_clip,
            self.timeline.selection.clone(),
        );
        let result = f(self);
        self.commit_edit(&before, sync);
        if self.undo.last_edit_rejected {
            // The edit may have selected entities it created; go back to
            // what the user had selected before it.
            (
                self.selected_track_id,
                self.selected_clip,
                self.timeline.selection,
            ) = selection;
            self.timeline
                .selection
                .retain(|(track, clip)| clip.bounds(&self.project, *track).is_some());
            self.sync_selection_bounds();
        }
        result
    }

    /// Commits an edit whose pre-edit project the caller captured itself
    /// (for flows that must decide what to do before mutating). Returns
    /// whether the project changed. Callers capture `before` after
    /// `snapshot_clap_states_into_project`, as [`Self::edit`] does.
    pub(crate) fn commit_edit(&mut self, before: &Project, sync: Sync) -> bool {
        self.commit_edit_inner(before, sync, CommitSource::Immediate)
    }

    /// Commits a recorded take. Recording is never rolled back (the take's
    /// audio is already on disk and the performance cannot be repeated),
    /// so a take that pushes the project past the playback budgets is kept
    /// (the project still saves; playback is disabled in safe mode) and
    /// the user is told what to remove to re-enable playback.
    pub(crate) fn commit_recorded_edit(&mut self, before: &Project, sync: Sync) -> bool {
        if let Err(err) = self.project.edit_budget_error(before) {
            self.set_status(
                format!(
                    "Recording kept, but the project is now too large for playback ({err}). \
                     Playback is disabled until you delete or shorten clips; saving still works."
                ),
                true,
                self.last_ui_time,
            );
        }
        self.commit_edit_inner(before, sync, CommitSource::RecordedTake)
    }

    /// Rolls back an edit that would make the project unsaveable (past the
    /// compiled-event or scheduled-audio budgets the loader enforces). The
    /// whole edit is undone, never a part of it, and the user is told why.
    /// Returns whether the edit was rejected.
    pub(crate) fn reject_over_budget_edit(&mut self, before: &Project) -> bool {
        let Err(err) = self.project.edit_budget_error(before) else {
            return false;
        };
        self.project = before.clone();
        self.undo.last_edit_rejected = true;
        // Parts of the edit may already have reached the engine (helpers
        // such as track duplication publish immediately): a full resync
        // removes rejected tracks, unmounts their plug-ins, and rebuilds
        // routing, sequence and audio schedule from the restored project.
        // It also drops selections that point at rejected entities.
        self.apply_sync(Sync::TRACKS);
        self.update_dirty_state();
        self.set_status(
            format!("Edit cancelled: the project would become too large to save ({err})."),
            true,
            self.last_ui_time,
        );
        true
    }

    /// Commits a multi-frame session whose `before` predates this frame (live
    /// automation writes). The frame's widget snapshot is not flushed: it
    /// already contains the session's intermediate points, and recording it
    /// before `before` would put the undo stack out of order.
    pub(crate) fn commit_session_edit(&mut self, before: &Project, sync: Sync) -> bool {
        self.commit_edit_inner(before, sync, CommitSource::Session)
    }

    fn commit_edit_inner(&mut self, before: &Project, sync: Sync, source: CommitSource) -> bool {
        self.undo.last_edit_rejected = false;
        // Chain edits only mutate chains: references re-derive their slots
        // from stable plug-in uids here (and drop when their plug-in left).
        self.project.normalize_derived_state();
        if before.device_comparisons == self.project.device_comparisons
            && !crate::projects_differ_ignoring_runtime(before, &self.project)
        {
            // Engine-only changes (e.g. a send already pushed) still resync.
            self.apply_sync(sync);
            return false;
        }
        if source != CommitSource::RecordedTake && self.reject_over_budget_edit(before) {
            return false;
        }
        // A take can finish between two frames of the same fader drag.
        // Split the drag at this real edit: undo walks back the movement
        // after landing, the take, then the movement before landing.
        let split_gesture = source == CommitSource::RecordedTake && self.undo.gesture_in_progress;
        if split_gesture {
            if self.auto_write.writing() {
                // The active automation batch owns the pre-drag snapshot.
                // checkpoint_auto_write below records it exactly once.
                self.undo.history.cancel_gesture();
            } else {
                self.undo.history.end_gesture(before);
            }
        }
        if !self.undo.gesture_in_progress || split_gesture {
            // Other in-gesture widget edits still belong to the same drag.
            // An earlier same-frame widget edit is not yet in history: record
            // its snapshot before this edit's, or rebasing below would drop it.
            if source != CommitSource::Session {
                self.checkpoint_auto_write(before);
            }
            if source != CommitSource::Session
                && !split_gesture
                && let Some(frame_before) = self.undo.frame_before.as_ref()
                && crate::projects_differ_ignoring_runtime(frame_before, before)
            {
                self.undo.history.record_snapshot(frame_before);
            }
            self.undo.history.record_snapshot(before);
        }
        if split_gesture {
            // Continuing an already-held drag doesn't clone a new frame
            // snapshot on pointer motion; provide its new starting point.
            self.undo.history.begin_gesture(&self.project);
        }
        self.undo.rebase_frame(&self.project);
        self.update_dirty_state();
        self.apply_sync(sync);
        true
    }

    /// Records this frame's widget edits (piano roll, arrangement, mixer) as
    /// one undo step, or extends or ends the gesture they belong to.
    /// Returns the frame's pre-edit snapshot.
    pub(crate) fn commit_frame_edits(&mut self, gesture: bool, discrete: bool) -> Option<Project> {
        let frame_before = self.undo.frame_before.take();
        if let Some(before) = &frame_before {
            self.guard_frame_edits(before);
            // A held Latch fader and a discrete keyboard edit can share
            // a frame. Commit the write so far, then the edit. A new
            // gesture starts *after* the edit so release cannot replay
            // the old pre-fader snapshot. A release alone still belongs
            // to the original gesture (some controls report it as discrete).
            if discrete
                && self.auto_write.writing()
                && (gesture || !self.undo.gesture_in_progress)
                && crate::projects_differ_ignoring_runtime(before, &self.project)
            {
                self.checkpoint_auto_write(before);
                if gesture {
                    self.undo.history.cancel_gesture();
                    self.undo.history.record_snapshot(before);
                    self.undo.history.begin_gesture(&self.project);
                    self.update_dirty_state();
                }
            }
        }
        if crate::commit_frame_undo(
            &mut self.undo.history,
            &mut self.undo.gesture_in_progress,
            &self.project,
            frame_before.as_ref(),
            gesture,
            discrete,
        ) {
            self.update_dirty_state();
        }
        frame_before
    }

    /// An explicit edit made while live automation is still being written
    /// (Latch holds until playback stops): the points written so far become
    /// their own undo step before this edit's, and the write continues as a
    /// new step after it. Otherwise the write's pre-session snapshot would
    /// land on the stack after this edit, and one Undo would skip back past
    /// both.
    fn checkpoint_auto_write(&mut self, edit_before: &Project) {
        let Some(batch_before) = self.auto_write.batch_before.as_ref() else {
            return;
        };
        if crate::projects_differ_ignoring_runtime(batch_before, edit_before) {
            self.undo.history.record_snapshot(batch_before);
        }
        self.auto_write.batch_before = Some(self.project.clone());
        self.auto_write.batch_changed = false;
    }

    /// Applies resyncs queued with [`UndoState::queue_sync`](crate::app_state::UndoState::queue_sync).
    pub(crate) fn flush_queued_sync(&mut self) {
        let sync = std::mem::take(&mut self.undo.frame_sync);
        self.apply_sync(sync);
    }

    /// Pushes the engine state named by `sync`.
    pub(crate) fn apply_sync(&mut self, sync: Sync) {
        if sync.is_empty() {
            return;
        }
        if self.playback_over_budget.is_some() || self.project.validate_loop_budgets().is_err() {
            // Safe mode: a full resync re-evaluates the gate (clearing it
            // and re-preparing playback once back under budget).
            self.sync_project_to_engine(false, Some(self.last_ui_time));
            return;
        }
        if sync.contains(Sync::TRACKS) {
            // A full resync covers every other subsystem too.
            self.sync_project_to_engine(false, Some(self.last_ui_time));
            return;
        }
        if sync.contains(Sync::TEMPO) {
            self.sync_tempo_to_engine();
        }
        if sync.contains(Sync::CLAP) {
            self.sync_clap_plugins_to_engine(Some(self.last_ui_time));
        }
        if sync.contains(Sync::SEQUENCE) {
            self.sync_sequence_to_engine();
        }
        if sync.contains(Sync::AUDIO) {
            self.sync_audio_clips_to_engine();
        }
        if sync.contains(Sync::MODULATION) {
            self.sync_modulators_to_engine();
            self.sync_consumed_midi_ccs();
        }
    }

    /// Starts a continuous parameter gesture keyed by `key` (a plug-in
    /// slider drag, a device-chain knob): the first frame records one undo
    /// step from the pre-edit project; later frames of the same gesture
    /// fold into it. Returns whether this call started the gesture.
    pub(crate) fn begin_param_gesture(&mut self, key: ParamGestureKey) -> bool {
        if self.undo.param_gesture == Some(key) {
            return false;
        }
        // The project still holds the pre-edit state; refresh it from the
        // plug-ins first so Undo returns to exactly what was heard.
        self.snapshot_clap_states_into_project();
        self.undo.history.record_snapshot(&self.project);
        self.undo.param_gesture = Some(key);
        self.undo.rebase_frame(&self.project);
        true
    }

    /// Ends the gesture started by [`Self::begin_param_gesture`] (if `key`
    /// owns it), folding the final plug-in state into the project without
    /// recording another undo step.
    pub(crate) fn end_param_gesture(&mut self, key: ParamGestureKey) {
        if self.undo.param_gesture != Some(key) {
            return;
        }
        self.undo.param_gesture = None;
        self.snapshot_clap_states_into_project();
        self.undo.rebase_frame(&self.project);
        self.update_dirty_state();
    }
}

/// Which UI surface owns the current plug-in parameter gesture. One gesture
/// system for every surface (it used to be one flag per window).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ParamGestureKey {
    /// The floating generic plug-in parameter window.
    ClapWindow,
    /// The device chain's inline parameter knobs.
    DeviceChain,
    /// A hardware MIDI Learn CC sweep: every CC of one sweep folds into
    /// a single undo step instead of one step per message.
    MidiLearn,
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::DawApp;

    fn app() -> DawApp {
        let mut app = DawApp::new();
        app.project = Project::demo_4bar();
        app
    }

    #[test]
    fn two_explicit_edits_in_one_frame_are_two_undo_steps() {
        let mut app = app();
        let original = app.project.clone();
        // Start of a frame that may edit.
        app.undo.frame_before = Some(app.project.clone());
        app.edit(Sync::NONE, |app| app.project.add_marker(0));
        app.edit(Sync::NONE, |app| app.project.master_volume = 0.5);
        // A widget edit in the same frame after both explicit edits.
        app.project.tracks[0].volume = 0.25;
        let frame_before = app.undo.frame_before.take();
        crate::commit_frame_undo(
            &mut app.undo.history,
            &mut app.undo.gesture_in_progress,
            &app.project,
            frame_before.as_ref(),
            false,
            true,
        );
        assert_eq!(
            app.undo.history.undo_len(),
            3,
            "marker, master volume, fader"
        );
        let step1 = app.undo.history.undo(&app.project).unwrap();
        assert_eq!(step1.tracks[0].volume, original.tracks[0].volume);
        assert_eq!(step1.master_volume, 0.5, "fader undone alone");
        let step2 = app.undo.history.undo(&step1).unwrap();
        assert_eq!(step2.master_volume, original.master_volume);
        assert_eq!(step2.markers.len(), 1, "master volume undone alone");
        let step3 = app.undo.history.undo(&step2).unwrap();
        assert!(
            !crate::projects_differ_ignoring_runtime(&step3, &original),
            "all edits undone"
        );
    }

    #[test]
    fn explicit_edit_after_a_same_frame_widget_edit_keeps_both_undo_steps() {
        let mut app = app();
        let original = app.project.clone();
        app.undo.frame_before = Some(app.project.clone());
        // A widget mutates directly before the explicit edit.
        app.project.tracks[0].volume = 0.25;
        // The explicit edit captures the post-widget state and mutates again.
        app.edit(Sync::NONE, |app| app.project.master_volume = 0.5);
        let frame_before = app.undo.frame_before.take();
        crate::commit_frame_undo(
            &mut app.undo.history,
            &mut app.undo.gesture_in_progress,
            &app.project,
            frame_before.as_ref(),
            false,
            true,
        );
        assert_eq!(
            app.undo.history.undo_len(),
            2,
            "widget fader and explicit edit are separate steps"
        );
        let step1 = app.undo.history.undo(&app.project).unwrap();
        assert_eq!(step1.master_volume, original.master_volume);
        assert_eq!(step1.tracks[0].volume, 0.25, "fader edit survives");
        let step2 = app.undo.history.undo(&step1).unwrap();
        assert_eq!(step2.tracks[0].volume, original.tracks[0].volume);
    }

    #[test]
    fn edits_that_change_nothing_record_nothing() {
        let mut app = app();
        app.edit(Sync::NONE, |_| {});
        let volume = app.project.master_volume;
        app.edit(Sync::NONE, |app| app.project.master_volume = volume);
        assert_eq!(app.undo.history.undo_len(), 0);
        assert!(!app.doc.dirty);
    }

    #[test]
    fn undo_redo_and_jump_clear_active_param_gesture() {
        let mut app = app();
        assert!(app.begin_param_gesture(ParamGestureKey::DeviceChain));
        app.perform_undo(0.0);
        assert!(
            !app.undo.param_gesture_active(ParamGestureKey::DeviceChain),
            "undo abandons the in-flight drag gesture"
        );
        assert!(
            app.begin_param_gesture(ParamGestureKey::DeviceChain),
            "the next drag frame records a fresh pre-edit snapshot"
        );
        app.end_param_gesture(ParamGestureKey::DeviceChain);
        // Redo path: stage a redoable edit, then simulate a live gesture.
        app.edit(Sync::NONE, |app| app.project.master_volume = 0.5);
        app.perform_undo(0.0);
        app.undo.param_gesture = Some(ParamGestureKey::ClapWindow);
        app.perform_redo(0.0);
        assert!(
            !app.undo.param_gesture_active(ParamGestureKey::ClapWindow),
            "redo abandons the in-flight drag gesture"
        );
        // History-jump path.
        app.undo.param_gesture = Some(ParamGestureKey::DeviceChain);
        app.jump_history(-1, 0.0);
        assert!(
            !app.undo.param_gesture_active(ParamGestureKey::DeviceChain),
            "jumping through history abandons the in-flight drag gesture"
        );
    }

    #[test]
    fn random_edit_sequences_undo_back_to_the_original() {
        let mut app = app();
        let original = app.project.clone();
        let mut state = 0x1234_5678_u32;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        let mut edits = 0;
        for _ in 0..40 {
            let r = next();
            let changed = app.edit(Sync::NONE, |app| match r % 5 {
                0 => {
                    app.project.add_marker(u64::from(r % 10_000));
                    true
                }
                1 => {
                    app.project.master_volume = (r % 100) as f32 / 100.0;
                    true
                }
                2 => app.project.add_track(format!("T{r}")).is_some(),
                3 => {
                    let t = &mut app.project.tracks[0];
                    t.pan = ((r % 200) as f32 / 100.0) - 1.0;
                    true
                }
                _ => {
                    app.project.name = format!("Song {r}");
                    true
                }
            });
            if changed {
                edits += 1;
            }
        }
        assert!(app.undo.history.undo_len() > 0 && app.undo.history.undo_len() <= edits);
        while let Some(prev) = app.undo.history.undo(&app.project) {
            app.project = prev;
        }
        assert!(!crate::projects_differ_ignoring_runtime(
            &app.project,
            &original
        ));
    }

    /// Guard: undo steps are recorded only by the funnel (`edit.rs`) and the
    /// frame transaction (`commit_frame_undo`). A new direct
    /// `self.undo.history.record_snapshot` would bypass dirty-state, plug-in
    /// snapshots and frame rebasing again.
    #[test]
    fn undo_steps_are_only_recorded_through_the_funnel() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut dirs = vec![root.clone()];
        let mut offenders = Vec::new();
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                if entry.file_type().unwrap().is_dir() {
                    dirs.push(path);
                    continue;
                }
                let name = path.strip_prefix(&root).unwrap();
                if name == std::path::Path::new("edit.rs")
                    || path.extension().is_none_or(|e| e != "rs")
                {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                // Match rustfmt line breaks as well as single-line calls.
                let compact: String = text
                    .lines()
                    .map(|line| line.split("//").next().unwrap())
                    .flat_map(str::split_whitespace)
                    .collect();
                for call in [
                    "self.undo.history.record_snapshot(",
                    "self.undo.history.begin_gesture(",
                ] {
                    if compact.contains(call) {
                        offenders.push(format!("{}: {call}", name.display()));
                    }
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "record undo through DawApp::edit/commit_edit instead:\n{}",
            offenders.join("\n")
        );
    }

    #[test]
    fn queued_syncs_coalesce_until_flushed() {
        let mut app = app();
        app.undo.queue_sync(Sync::SEQUENCE);
        app.undo.queue_sync(Sync::SEQUENCE | Sync::AUDIO);
        assert_eq!(app.undo.frame_sync, Sync::SEQUENCE | Sync::AUDIO);
        app.flush_queued_sync();
        assert!(app.undo.frame_sync.is_empty());
    }

    #[test]
    fn sync_flags_combine_and_test() {
        let s = Sync::SEQUENCE | Sync::AUDIO;
        assert!(s.contains(Sync::SEQUENCE));
        assert!(s.contains(Sync::AUDIO));
        assert!(!s.contains(Sync::CLAP));
        assert!(Sync::PLUGINS.contains(Sync::CLAP));
        assert!(!Sync::NONE.contains(Sync::NONE));
        assert!(Sync::NONE.is_empty());
    }

    /// Pushes enough notes into the first clip to exceed the compiled
    /// note-event budget the save path and the loader enforce.
    fn overfill(project: &mut Project) {
        let track = project.tracks[0].id;
        let clip_id = project.tracks[0].clips[0].id;
        let template = project.tracks[0].clips[0].notes[0];
        let count = daw_core::MAX_COMPILED_NOTE_EVENTS / 2 + 1;
        let mut next = project.next_id;
        let clip = project.clip_mut(track, clip_id).unwrap();
        clip.looped = false;
        for i in 0..count {
            let mut note = template;
            note.id = next;
            next += 1;
            note.start_tick = (i as u64) % clip.length_ticks;
            clip.notes.push(note);
        }
        project.next_id = next;
    }

    #[test]
    fn edit_that_would_make_the_project_unsaveable_is_rolled_back_whole() {
        let mut app = app();
        let original = app.project.clone();
        assert!(original.validate_loop_budgets().is_ok());
        app.edit(Sync::NONE, |app| {
            app.project.master_volume = 0.5; // part one of the edit
            overfill(&mut app.project); // part two breaks the budget
        });
        assert!(
            !crate::projects_differ_ignoring_runtime(&original, &app.project),
            "no part of the rejected edit may remain"
        );
        assert_eq!(
            app.undo.history.undo_len(),
            0,
            "a rejected edit records no undo step"
        );
        assert!(
            app.project.validate_loop_budgets().is_ok(),
            "still saveable"
        );
        assert!(
            app.status_messages_for_test()
                .iter()
                .any(|m| m.contains("too large to save")),
            "the user is told why"
        );
    }

    #[test]
    fn recorded_takes_are_kept_even_past_the_budget_with_a_warning() {
        let mut app = app();
        let before = app.project.clone();
        overfill(&mut app.project);
        assert!(app.commit_recorded_edit(&before, Sync::NONE));
        assert!(app.project.validate_loop_budgets().is_err(), "take kept");
        assert!(
            app.status_messages_for_test()
                .iter()
                .any(|m| m.contains("Recording kept"))
        );
        // Deleting material from an already over-budget project is allowed.
        let before = app.project.clone();
        app.edit(Sync::NONE, |app| {
            let track = app.project.tracks[0].id;
            let clip_id = app.project.tracks[0].clips[0].id;
            app.project
                .clip_mut(track, clip_id)
                .unwrap()
                .notes
                .truncate(10);
        });
        assert!(crate::projects_differ_ignoring_runtime(
            &before,
            &app.project
        ));
        assert!(app.project.validate_loop_budgets().is_ok());
    }

    #[test]
    fn over_budget_project_saves_and_gates_playback_until_repaired() {
        let mut app = app();
        let before = app.project.clone();
        overfill(&mut app.project);
        assert!(app.commit_recorded_edit(&before, Sync::NONE));
        // Safe mode: playback preparation is blocked, but the project
        // still serializes (lossless save/load round-trip).
        assert!(app.playback_blocked_over_budget());
        assert!(app.project.to_json_pretty().is_ok());
        let json = app.project.to_json_pretty().unwrap();
        assert!(Project::from_json(&json).is_ok());
        // Repair under budget; the next full sync clears the gate.
        app.project.tracks[0].clips[0].notes.truncate(10);
        assert!(!app.playback_blocked_over_budget());
        app.sync_project_to_engine(false, None);
        assert!(app.playback_over_budget.is_none());
    }

    /// Attaches a real (headless) engine to `app`, like `start_audio` does
    /// for a device. Commands are applied when the test renders a block.
    pub(crate) fn attach_engine(app: &mut DawApp) -> daw_engine::AudioEngine {
        let (engine, ch) = daw_engine::AudioEngine::from_project(48_000, &app.project);
        app.engine_track_ids = app.project.tracks.iter().map(|t| t.id).collect();
        app.audio.engine = Some(crate::ActiveEngine {
            cmd_tx: crate::engine_commands::EngineCommands::new(ch.cmd_tx),
            armed_track_id: ch.armed_track_id,
            telemetry: ch.telemetry,
            garbage_rx: ch.garbage_rx,
            clap_cmd_tx: crate::engine_commands::ClapCommands::new(ch.clap_cmd_tx),
            clap_garbage_rx: ch.clap_garbage_rx,
            monitor_garbage_rx: ch.monitor_garbage_rx,
            delay_grow_rx: ch.delay_grow_rx,
        });
        engine
    }

    pub(crate) fn engine_ids(engine: &mut daw_engine::AudioEngine) -> Vec<u64> {
        let mut buf = vec![0.0_f32; 256];
        engine.render_interleaved_f32(&mut buf, 2);
        engine.mixer_track_ids()
    }

    pub(crate) fn project_ids(app: &DawApp) -> Vec<u64> {
        let mut ids: Vec<u64> = app.project.tracks.iter().map(|t| t.id).collect();
        ids.sort_unstable();
        ids
    }

    /// A project whose first clip holds `notes` notes (~55% of the
    /// compiled-note budget at 70,000): saveable alone, not when doubled.
    pub(crate) fn dense_app(notes: usize) -> DawApp {
        let mut app = DawApp::new();
        app.project = Project::demo_4bar();
        let track = app.project.tracks[0].id;
        let clip = app.project.tracks[0].clips[0].id;
        let template = app.project.tracks[0].clips[0].notes[0];
        let mut next = app.project.next_id;
        let c = app.project.clip_mut(track, clip).unwrap();
        c.looped = false;
        c.notes.clear();
        for i in 0..notes {
            let mut note = template;
            note.id = next;
            next += 1;
            note.start_tick = (i as u64) % c.length_ticks;
            c.notes.push(note);
        }
        app.project.next_id = next;
        app.selected_track_id = Some(track);
        app.selected_clip = Some(crate::SelectedClip::Midi(clip));
        // Whatever the saved baseline says; rejection must not change it.
        app.update_dirty_state();
        app
    }

    /// Everything a rejected edit must leave as it was.
    fn assert_rolled_back(app: &DawApp, engine: &mut daw_engine::AudioEngine, before: &Project) {
        assert!(!crate::projects_differ_ignoring_runtime(
            before,
            &app.project
        ));
        assert_eq!(app.undo.history.undo_len(), 0, "no undo step");
        assert_eq!(
            engine_ids(engine),
            project_ids(app),
            "engine matches the model"
        );
        let track = app.selected_track_id.expect("selection kept");
        assert!(app.project.track(track).is_some());
        assert!(
            app.selected_clip
                .is_none_or(|clip| clip.bounds(&app.project, track).is_some())
        );
    }

    #[test]
    fn rejected_track_duplication_leaves_engine_selection_and_history_intact() {
        let mut app = dense_app(70_000);
        let mut engine = attach_engine(&mut app);
        let before = app.project.clone();
        let dirty = app.doc.dirty;
        let selected = (app.selected_track_id, app.selected_clip);
        let track = app.project.tracks[0].id;
        // The keyboard shortcut path: `duplicate_track` publishes the copy
        // to the engine and selects it before the funnel validates.
        // The core preflight refuses the copy before anything is built or
        // published, and the user is told why.
        app.edit(Sync::NONE, |app| app.duplicate_track(track, 0.0));
        assert_rolled_back(&app, &mut engine, &before);
        assert!(
            app.status_messages_for_test()
                .iter()
                .any(|m| m.contains("too large to save")),
            "{:?}",
            app.status_messages_for_test()
        );
        assert_eq!(app.doc.dirty, dirty, "dirty flag unchanged");
        assert_eq!((app.selected_track_id, app.selected_clip), selected);
        // The same edit on a light project still commits normally.
        let mut light = dense_app(10);
        let mut engine = attach_engine(&mut light);
        let track = light.project.tracks[0].id;
        light.edit(Sync::NONE, |app| app.duplicate_track(track, 0.0));
        assert!(!light.undo.last_edit_rejected);
        assert_eq!(light.undo.history.undo_len(), 1);
        assert_eq!(engine_ids(&mut engine), project_ids(&light));
    }

    #[test]
    fn rejected_note_insertion_and_clip_duplication_roll_back() {
        // Notes: one more note per clip is fine; a burst of 60k is not.
        let mut app = dense_app(124_000);
        let mut engine = attach_engine(&mut app);
        let before = app.project.clone();
        let dirty = app.doc.dirty;
        let (track, clip) = (app.project.tracks[0].id, app.project.tracks[0].clips[0].id);
        app.edit(Sync::SEQUENCE, |app| {
            for i in 0..2_000 {
                app.project.add_note(track, clip, 60, 100, i, 10);
            }
        });
        assert!(app.undo.last_edit_rejected);
        assert_rolled_back(&app, &mut engine, &before);
        assert_eq!(app.doc.dirty, dirty, "dirty flag unchanged");

        let mut app = dense_app(70_000);
        let mut engine = attach_engine(&mut app);
        let before = app.project.clone();
        let dirty = app.doc.dirty;
        let (track, clip) = (app.project.tracks[0].id, app.project.tracks[0].clips[0].id);
        app.edit(Sync::SEQUENCE, |app| {
            let dup = crate::clipboard::duplicate_clips(
                &mut app.project,
                &[(track, crate::SelectedClip::Midi(clip))],
                false,
            );
            app.selected_clip = dup.first().map(|(_, c)| *c);
        });
        assert_rolled_back(&app, &mut engine, &before);
        assert_eq!(app.doc.dirty, dirty, "dirty flag unchanged");
        assert_eq!(app.selected_clip, Some(crate::SelectedClip::Midi(clip)));
    }

    #[test]
    fn rejected_widget_frame_edit_resyncs_the_engine() {
        // Timeline / piano-roll edits mutate in place during the frame and
        // are guarded at frame end.
        let mut app = dense_app(70_000);
        let mut engine = attach_engine(&mut app);
        let before = app.project.clone();
        let dirty = app.doc.dirty;
        let track = app.project.tracks[0].id;
        // A widget adds a dense copy of the track and publishes it (built
        // by hand: the core duplicate would refuse it up front).
        let mut dense = daw_core::Track::clone(&app.project.tracks[0]);
        dense.id = app.project.allocate_id();
        let copy = dense.id;
        app.project.tracks.push(dense.into());
        let _ = track;
        app.sync_project_to_engine(false, None);
        app.selected_track_id = Some(copy);
        // Safe mode: the over-budget state never reaches the engine at
        // all (the frame guard below then rolls the project back).
        assert!(
            !engine_ids(&mut engine).contains(&copy),
            "over-budget state must not be prepared for the engine"
        );
        app.guard_frame_edits(&before);
        assert!(app.undo.last_edit_rejected);
        assert!(
            !engine_ids(&mut engine).contains(&copy),
            "rejected track removed"
        );
        assert_eq!(engine_ids(&mut engine), project_ids(&app));
        assert!(app.project.track(app.selected_track_id.unwrap()).is_some());
        assert_eq!(app.doc.dirty, dirty, "dirty flag unchanged");
        assert_eq!(app.undo.history.undo_len(), 0);
    }

    #[test]
    fn rejected_dense_midi_import_adds_nothing() {
        // A MIDI file that alone fits, imported into a project already near
        // the budget: refused whole, engine untouched.
        let source = dense_app(70_000);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dense.mid");
        daw_core::export_project_to_midi_file(&source.project, &path).unwrap();
        let mut app = dense_app(70_000);
        let mut engine = attach_engine(&mut app);
        let before = app.project.clone();
        let dirty = app.doc.dirty;
        app.import_midi(&path, 0.0);
        assert_rolled_back(&app, &mut engine, &before);
        assert_eq!(app.doc.dirty, dirty, "dirty flag unchanged");
    }
}
