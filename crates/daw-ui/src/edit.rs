//! The app's side of the shared edit funnel ([`daw_core::EditLog`]).
//!
//! Every mutation of `DawApp::project` has to keep five invariants in step:
//! fold live plug-in state into the project first, record exactly one undo
//! step from the pre-edit project, refresh the dirty flag, resync the parts
//! of the engine the edit touched, and leave the per-frame widget-undo
//! snapshot consistent so a later edit in the same frame is neither lost nor
//! recorded twice. The edit log decides the steps; [`DawApp::edit`] adds
//! what only the app can do (plug-in state, engine resyncs, status, the
//! selection after a rolled-back edit). Call sites only say what changed
//! ([`Sync`]) and perform the mutation.
//!
//! Widget edits that mutate the project in place during drawing (timeline,
//! piano roll, mixer faders) still use the frame transaction: the frame's
//! pre-edit project is captured at the start of a frame that may edit and
//! committed at its end. An explicit edit mid-frame *rebases* that snapshot
//! onto its own result instead of suppressing the frame commit, which used
//! to swallow any second edit made in the same frame.

use daw_core::{BatchEnd, CommitKind, CommitOutcome, GestureKey, Project};

use crate::DawApp;

/// Engine state an edit invalidated. Combine with `|`. The same flags the
/// co-producer's tools report.
pub(crate) type Sync = daw_core::EditSync;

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
        if self.edits.last_edit_rejected() {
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
        self.commit_labeled_edit(before, sync, None)
    }

    /// [`Self::commit_edit`] with a name for the step, shown in Edit >
    /// History and in the Undo/Redo status.
    pub(crate) fn commit_labeled_edit(
        &mut self,
        before: &Project,
        sync: Sync,
        label: Option<&str>,
    ) -> bool {
        let outcome = self
            .edits
            .commit(before, &mut self.project, CommitKind::Immediate, label);
        self.finish_commit(outcome, sync)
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
        let outcome = self
            .edits
            .commit(before, &mut self.project, CommitKind::RecordedTake, None);
        self.finish_commit(outcome, sync)
    }

    /// Ends the open automation-write batch (its last lane finished):
    /// the whole write becomes one undo step.
    pub(crate) fn commit_write_batch(&mut self, sync: Sync) {
        match self.edits.end_batch(&mut self.project) {
            BatchEnd::Committed(outcome) => {
                self.finish_commit(outcome, sync);
            }
            BatchEnd::NotOpen | BatchEnd::Unchanged => self.apply_sync(sync),
        }
    }

    /// The app's part of a commit: dirty flag, engine resync, and the
    /// status and full resync after a rolled-back edit.
    fn finish_commit(&mut self, outcome: CommitOutcome, sync: Sync) -> bool {
        match outcome {
            // Engine-only changes (e.g. a send already pushed) still resync.
            CommitOutcome::Unchanged => {
                self.apply_sync(sync);
                false
            }
            CommitOutcome::Rejected(err) => {
                self.after_rejected_edit(&err);
                false
            }
            CommitOutcome::Recorded => {
                self.update_dirty_state();
                self.apply_sync(sync);
                true
            }
        }
    }

    /// The edit log rolled an edit back because it would make the project
    /// unsaveable (past the compiled-event or scheduled-audio budgets the
    /// loader enforces): resync the engine and tell the user why.
    pub(crate) fn after_rejected_edit(&mut self, err: &str) {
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
    }

    /// Records this frame's widget edits (piano roll, arrangement, mixer) as
    /// one undo step, or extends or ends the drag they belong to.
    /// Returns the frame's pre-edit snapshot.
    pub(crate) fn commit_frame_edits(&mut self, gesture: bool, discrete: bool) -> Option<Project> {
        let frame = self
            .edits
            .commit_frame(&mut self.project, gesture, discrete);
        if let Some(err) = &frame.rejected {
            self.after_rejected_edit(err);
        } else if frame.dirty_may_have_changed {
            self.update_dirty_state();
        }
        frame.frame_before
    }

    /// Applies resyncs queued with `EditLog::queue_sync`.
    pub(crate) fn flush_queued_sync(&mut self) {
        let sync = self.edits.take_queued_sync();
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
            self.sync_midi_mappings();
        }
    }

    /// Starts a continuous parameter gesture keyed by `key` (a plug-in
    /// slider drag, a device-chain knob): the first frame records one undo
    /// step from the pre-edit project; later frames of the same gesture
    /// fold into it. Returns whether this call started the gesture.
    pub(crate) fn begin_param_gesture(&mut self, key: ParamGestureKey) -> bool {
        if self.edits.param_gesture_active(key.key()) {
            return false;
        }
        // The project still holds the pre-edit state; refresh it from the
        // plug-ins first so Undo returns to exactly what was heard.
        self.snapshot_clap_states_into_project();
        self.edits.begin_param_gesture(key.key(), &self.project)
    }

    /// Ends the gesture started by [`Self::begin_param_gesture`] (if `key`
    /// owns it), folding the final plug-in state into the project without
    /// recording another undo step.
    pub(crate) fn end_param_gesture(&mut self, key: ParamGestureKey) {
        if !self.edits.end_param_gesture(key.key()) {
            return;
        }
        self.snapshot_clap_states_into_project();
        self.edits.rebase_frame(&self.project);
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
    MidiMappingRange,
}

impl ParamGestureKey {
    /// The edit log's name for this owner.
    pub(crate) const fn key(self) -> GestureKey {
        match self {
            Self::ClapWindow => GestureKey::new("clap-window"),
            Self::DeviceChain => GestureKey::new("device-chain"),
            Self::MidiLearn => GestureKey::new("midi-learn"),
            Self::MidiMappingRange => GestureKey::new("midi-mapping-range"),
        }
    }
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
        app.edits.begin_frame(Some(app.project.clone()));
        app.edit(Sync::NONE, |app| app.project.add_marker(0));
        app.edit(Sync::NONE, |app| app.project.master_volume = 0.5);
        // A widget edit in the same frame after both explicit edits.
        app.project.tracks[0].volume = 0.25;
        app.commit_frame_edits(false, true);
        assert_eq!(app.edits.undo_len(), 3, "marker, master volume, fader");
        let step1 = app.edits.undo_project(&app.project).unwrap();
        assert_eq!(step1.tracks[0].volume, original.tracks[0].volume);
        assert_eq!(step1.master_volume, 0.5, "fader undone alone");
        let step2 = app.edits.undo_project(&step1).unwrap();
        assert_eq!(step2.master_volume, original.master_volume);
        assert_eq!(step2.markers.len(), 1, "master volume undone alone");
        let step3 = app.edits.undo_project(&step2).unwrap();
        assert!(
            !daw_core::unsaved_change(&step3, &original),
            "all edits undone"
        );
    }

    #[test]
    fn explicit_edit_after_a_same_frame_widget_edit_keeps_both_undo_steps() {
        let mut app = app();
        let original = app.project.clone();
        app.edits.begin_frame(Some(app.project.clone()));
        // A widget mutates directly before the explicit edit.
        app.project.tracks[0].volume = 0.25;
        // The explicit edit captures the post-widget state and mutates again.
        app.edit(Sync::NONE, |app| app.project.master_volume = 0.5);
        app.commit_frame_edits(false, true);
        assert_eq!(
            app.edits.undo_len(),
            2,
            "widget fader and explicit edit are separate steps"
        );
        let step1 = app.edits.undo_project(&app.project).unwrap();
        assert_eq!(step1.master_volume, original.master_volume);
        assert_eq!(step1.tracks[0].volume, 0.25, "fader edit survives");
        let step2 = app.edits.undo_project(&step1).unwrap();
        assert_eq!(step2.tracks[0].volume, original.tracks[0].volume);
    }

    #[test]
    fn edits_that_change_nothing_record_nothing() {
        let mut app = app();
        app.edit(Sync::NONE, |_| {});
        let volume = app.project.master_volume;
        app.edit(Sync::NONE, |app| app.project.master_volume = volume);
        assert_eq!(app.edits.undo_len(), 0);
        assert!(!app.edits.is_dirty());
    }

    #[test]
    fn undo_redo_and_jump_clear_active_param_gesture() {
        let mut app = app();
        assert!(app.begin_param_gesture(ParamGestureKey::DeviceChain));
        app.perform_undo(0.0);
        assert!(
            !app.edits
                .param_gesture_active(ParamGestureKey::DeviceChain.key()),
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
        assert!(app.begin_param_gesture(ParamGestureKey::ClapWindow));
        app.perform_redo(0.0);
        assert!(
            !app.edits
                .param_gesture_active(ParamGestureKey::ClapWindow.key()),
            "redo abandons the in-flight drag gesture"
        );
        // History-jump path.
        assert!(app.begin_param_gesture(ParamGestureKey::DeviceChain));
        app.jump_history(-1, 0.0);
        assert!(
            !app.edits
                .param_gesture_active(ParamGestureKey::DeviceChain.key()),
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
        assert!(app.edits.undo_len() > 0 && app.edits.undo_len() <= edits);
        while let Some(prev) = app.edits.undo_project(&app.project) {
            app.project = prev;
        }
        assert!(!daw_core::unsaved_change(&app.project, &original));
    }

    #[test]
    fn a_labeled_edit_names_its_step_in_history_and_status() {
        let mut app = app();
        let before = app.project.clone();
        app.project.master_volume = 0.5;
        assert!(app.commit_labeled_edit(&before, Sync::NONE, Some("Co-Producer: set volume")));
        assert_eq!(
            app.edits
                .undo_labels(&app.project)
                .last()
                .map(String::as_str),
            Some("Co-Producer: set volume")
        );
        app.perform_undo(0.0);
        assert!(
            app.status_messages_for_test()
                .iter()
                .any(|msg| msg == "Undid: Co-Producer: set volume")
        );
        assert_eq!(
            app.edits
                .redo_labels(&app.project)
                .first()
                .map(String::as_str),
            Some("Co-Producer: set volume")
        );
        app.perform_redo(0.0);
        assert!(
            app.status_messages_for_test()
                .iter()
                .any(|msg| msg == "Redid: Co-Producer: set volume")
        );
    }

    #[test]
    fn queued_syncs_coalesce_until_flushed() {
        let mut app = app();
        app.edits.queue_sync(Sync::SEQUENCE);
        app.edits.queue_sync(Sync::SEQUENCE | Sync::AUDIO);
        assert_eq!(app.edits.queued_sync(), Sync::SEQUENCE | Sync::AUDIO);
        app.flush_queued_sync();
        assert!(app.edits.queued_sync().is_empty());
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
            !daw_core::unsaved_change(&original, &app.project),
            "no part of the rejected edit may remain"
        );
        assert_eq!(
            app.edits.undo_len(),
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
        assert!(daw_core::unsaved_change(&before, &app.project));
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
        attach_engine_with_midi(app).0
    }

    /// [`attach_engine`], also returning the engine's hardware MIDI inputs
    /// (what a connected controller feeds on the device's behalf).
    pub(crate) fn attach_engine_with_midi(
        app: &mut DawApp,
    ) -> (
        daw_engine::AudioEngine,
        [rtrb::Producer<daw_core::TaggedMidiEvent>; daw_core::MAX_MIDI_IN_PORTS],
    ) {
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
            midi_control_rx: ch.midi_control_rx,
        });
        (engine, ch.midi_in_txs)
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
        assert!(!daw_core::unsaved_change(before, &app.project));
        assert_eq!(app.edits.undo_len(), 0, "no undo step");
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
        let dirty = app.edits.is_dirty();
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
        assert_eq!(app.edits.is_dirty(), dirty, "dirty flag unchanged");
        assert_eq!((app.selected_track_id, app.selected_clip), selected);
        // The same edit on a light project still commits normally.
        let mut light = dense_app(10);
        let mut engine = attach_engine(&mut light);
        let track = light.project.tracks[0].id;
        light.edit(Sync::NONE, |app| app.duplicate_track(track, 0.0));
        assert!(!light.edits.last_edit_rejected());
        assert_eq!(light.edits.undo_len(), 1);
        assert_eq!(engine_ids(&mut engine), project_ids(&light));
    }

    #[test]
    fn rejected_note_insertion_and_clip_duplication_roll_back() {
        // Notes: one more note per clip is fine; a burst of 60k is not.
        let mut app = dense_app(124_000);
        let mut engine = attach_engine(&mut app);
        let before = app.project.clone();
        let dirty = app.edits.is_dirty();
        let (track, clip) = (app.project.tracks[0].id, app.project.tracks[0].clips[0].id);
        app.edit(Sync::SEQUENCE, |app| {
            for i in 0..2_000 {
                app.project.add_note(track, clip, 60, 100, i, 10);
            }
        });
        assert!(app.edits.last_edit_rejected());
        assert_rolled_back(&app, &mut engine, &before);
        assert_eq!(app.edits.is_dirty(), dirty, "dirty flag unchanged");

        let mut app = dense_app(70_000);
        let mut engine = attach_engine(&mut app);
        let before = app.project.clone();
        let dirty = app.edits.is_dirty();
        let (track, clip) = (app.project.tracks[0].id, app.project.tracks[0].clips[0].id);
        app.edit(Sync::SEQUENCE, |app| {
            let dup = crate::clipboard::duplicate_clips(
                &mut app.project,
                &[(track, crate::SelectedClip::Midi(clip))],
                false,
            )
            .unwrap();
            app.selected_clip = dup.first().map(|(_, c)| *c);
        });
        assert_rolled_back(&app, &mut engine, &before);
        assert_eq!(app.edits.is_dirty(), dirty, "dirty flag unchanged");
        assert_eq!(app.selected_clip, Some(crate::SelectedClip::Midi(clip)));
    }

    #[test]
    fn rejected_widget_frame_edit_resyncs_the_engine() {
        // Timeline / piano-roll edits mutate in place during the frame and
        // are guarded at frame end.
        let mut app = dense_app(70_000);
        let mut engine = attach_engine(&mut app);
        let before = app.project.clone();
        let dirty = app.edits.is_dirty();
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
        app.edits.begin_frame(Some(before.clone()));
        app.commit_frame_edits(false, true);
        assert!(app.edits.last_edit_rejected());
        assert!(
            !engine_ids(&mut engine).contains(&copy),
            "rejected track removed"
        );
        assert_eq!(engine_ids(&mut engine), project_ids(&app));
        assert!(app.project.track(app.selected_track_id.unwrap()).is_some());
        assert_eq!(app.edits.is_dirty(), dirty, "dirty flag unchanged");
        assert_eq!(app.edits.undo_len(), 0);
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
        let dirty = app.edits.is_dirty();
        app.import_midi(&path, 0.0);
        assert_rolled_back(&app, &mut engine, &before);
        assert_eq!(app.edits.is_dirty(), dirty, "dirty flag unchanged");
    }
}
