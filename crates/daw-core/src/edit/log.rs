//! [`EditLog`]: the rules for turning project edits into undo steps.

use super::{EditSync, UndoHistory, undoable_change, unsaved_change};
use crate::model::{PhraseNews, Project};

/// Names the surface that owns a continuous plug-in parameter gesture (a
/// plug-in window slider, an inline device knob, a MIDI Learn controller
/// sweep). Only one surface owns the gesture at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GestureKey(&'static str);

impl GestureKey {
    /// A gesture owner identified by a short, stable name.
    #[must_use]
    pub const fn new(name: &'static str) -> Self {
        Self(name)
    }

    /// The owner's name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        self.0
    }
}

/// What kind of edit is being committed. Each kind has its own undo
/// boundary rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitKind {
    /// A normal editor command (menu, shortcut, dialog, MCP tool).
    Immediate,
    /// A recorded take. Never rolled back for size (the audio is already on
    /// disk and the performance can't be repeated), and it splits a drag
    /// that is held while the take lands.
    RecordedTake,
    /// A multi-frame batch (live automation writing) whose `before`
    /// predates the current frame. The frame snapshot is not flushed: it
    /// already contains the batch's intermediate points.
    Batch,
}

/// The result of [`EditLog::commit`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommitOutcome {
    /// Nothing undoable changed; no step was recorded. The host should still
    /// apply its resync (engine-only changes such as an already-sent send).
    Unchanged,
    /// The edit is in the log (as its own step, or folded into the drag
    /// that is in progress).
    Recorded,
    /// The edit would have made the project too large to save, so it was
    /// rolled back whole and no step was recorded. The host should fully
    /// resync the engine (parts of the edit may already have reached it)
    /// and tell the user why.
    Rejected(String),
}

impl CommitOutcome {
    /// Whether the project changed and the change was kept.
    #[must_use]
    pub fn is_recorded(&self) -> bool {
        matches!(self, Self::Recorded)
    }
}

/// The result of [`EditLog::commit_frame`].
#[derive(Debug, Default)]
pub struct FrameOutcome {
    /// The frame's pre-edit snapshot, if the frame could edit.
    pub frame_before: Option<Project>,
    /// Set when the frame's widget edits were rolled back for size.
    pub rejected: Option<String>,
    /// Whether the unsaved state may have changed.
    pub dirty_may_have_changed: bool,
}

/// The result of [`EditLog::end_batch`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BatchEnd {
    /// No batch was open.
    NotOpen,
    /// The batch changed nothing; no step was recorded.
    Unchanged,
    /// The batch was committed as one step (or rejected for size).
    Committed(CommitOutcome),
}

/// One undo or redo move.
#[derive(Clone, Debug)]
pub struct UndoStep {
    /// The project to switch to (live playback state preserved).
    pub project: Project,
    /// What the step undid or redid, for the status line.
    pub label: String,
}

/// A live automation write in progress across several frames.
#[derive(Debug, Clone)]
struct Batch {
    /// The project before the first lane of the batch started.
    before: Project,
    /// Whether any already-finished lane of the batch changed.
    changed: bool,
    /// When the batch's current step started (see [`EditLog::tick`]).
    since: u64,
}

/// The one shared place for project edits and Undo/Redo.
///
/// Owns the undo stack and every piece of state that decides how edits
/// become steps: the drag in progress, this frame's pre-edit snapshot, the
/// owner of a plug-in parameter gesture, an open automation-write batch,
/// queued engine resyncs, and the saved baseline that decides whether the
/// project has unsaved changes. It does not own the project.
///
/// Rules (each covered by a test in `edit/tests.rs`):
///
/// | Situation | Result |
/// | --- | --- |
/// | Command or tool call | one step |
/// | Several commands in one frame | one step each, in order |
/// | Widget drag | one step at release; a drag that ends where it started records none |
/// | Plug-in knob gesture | one step per owner; the final state folds in without a second step |
/// | Automation write batch | one step; a command during the batch splits it |
/// | Recorded take during a held drag | the drag splits around the take |
/// | Edit that would make the project unsaveable | rolled back whole, no step |
/// | Same snapshot twice in a row | recorded once |
/// | Undo/Redo while playing | playhead and play state stay |
/// | Undo/Redo during a drag | the drag is recorded first, as if released |
/// | Knob gesture or tool change during a drag | part of the drag's step |
/// | Drag and batch overlapping | steps land in the order they started |
/// | Edit to one copy of a linked phrase | the other copies follow in the same step |
#[derive(Debug, Clone)]
pub struct EditLog {
    history: UndoHistory,
    dragging: bool,
    last_edit_rejected: bool,
    frame_before: Option<Project>,
    param_gesture: Option<GestureKey>,
    queued_sync: EditSync,
    batch: Option<Batch>,
    /// Orders the starts of the open drag and the open batch, so whichever
    /// closes first records its steps in the order they happened.
    clock: u64,
    /// When the open drag's start was captured.
    drag_since: u64,
    saved: Option<Project>,
    dirty: bool,
    /// What edits since the last look did to linked phrases.
    phrase_news: PhraseNews,
}

impl Default for EditLog {
    fn default() -> Self {
        Self::new(UndoHistory::default())
    }
}

impl EditLog {
    /// Keep Undo and Redo on the new document after a successful Save As.
    pub fn rebind_journal(&mut self, project: &mut Project, id: &str) {
        for p in self
            .history
            .snapshots_mut()
            .chain(&mut self.frame_before)
            .chain(self.batch.iter_mut().map(|b| &mut b.before))
            .chain(std::iter::once(project))
        {
            if let Some(old) = &mut p.journal_id {
                id.clone_into(old);
            }
        }
    }

    /// A log over `history` with no saved baseline (the project counts as
    /// unsaved until [`Self::reset`] or [`Self::mark_saved`]).
    #[must_use]
    pub fn new(history: UndoHistory) -> Self {
        Self {
            history,
            dragging: false,
            last_edit_rejected: false,
            frame_before: None,
            param_gesture: None,
            queued_sync: EditSync::NONE,
            batch: None,
            clock: 0,
            drag_since: 0,
            saved: None,
            dirty: false,
            phrase_news: PhraseNews::default(),
        }
    }

    // ----- Reading the stack -------------------------------------------

    /// The undo stack (read-only: steps are recorded through the log).
    #[must_use]
    pub fn history(&self) -> &UndoHistory {
        &self.history
    }

    /// Whether an undo step is available.
    #[must_use]
    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    /// Whether a redo step is available.
    #[must_use]
    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    /// Number of undo steps.
    #[must_use]
    pub fn undo_len(&self) -> usize {
        self.history.undo_len()
    }

    /// Number of redo steps.
    #[must_use]
    pub fn redo_len(&self) -> usize {
        self.history.redo_len()
    }

    /// Names of the undo steps, oldest first.
    #[must_use]
    pub fn undo_labels(&self, current: &Project) -> Vec<String> {
        self.history.undo_labels(current)
    }

    /// Names of the redo steps, next redo first.
    #[must_use]
    pub fn redo_labels(&self, current: &Project) -> Vec<String> {
        self.history.redo_labels(current)
    }

    /// The stored name of the step Undo would take back (see
    /// [`UndoHistory::next_undo_label`]).
    #[must_use]
    pub fn next_undo_label(&self) -> Option<&str> {
        self.history.next_undo_label()
    }

    /// The stored name of the step Redo would restore.
    #[must_use]
    pub fn next_redo_label(&self) -> Option<&str> {
        self.history.next_redo_label()
    }

    /// Whether the last commit was rolled back for size.
    #[must_use]
    pub fn last_edit_rejected(&self) -> bool {
        self.last_edit_rejected
    }

    // ----- Committing edits --------------------------------------------

    /// Commits an edit: `before` is the project before it, `project` the
    /// project after it. Normalizes derived state, rolls the whole edit back
    /// if it would make the project unsaveable (except for recorded takes),
    /// and records one undo step unless the edit belongs to the drag in
    /// progress. `label` names the step; `None` keeps a label guessed from
    /// the change.
    ///
    /// Callers capture `before` after folding any live state (plug-in
    /// parameters) into the project, so Undo returns to what was heard.
    pub fn commit(
        &mut self,
        before: &Project,
        project: &mut Project,
        kind: CommitKind,
        label: Option<&str>,
    ) -> CommitOutcome {
        self.last_edit_rejected = false;
        // Chain edits only mutate chains: references re-derive their slots
        // from stable plug-in uids here (and drop when their plug-in left).
        let news = project.follow_linked_phrases(before);
        project.normalize_derived_state();
        project.carry_take_versions(before);
        if !undoable_change(before, project) {
            return CommitOutcome::Unchanged;
        }
        if kind != CommitKind::RecordedTake
            && let Some(err) = self.reject_if_over_budget(before, project)
        {
            return CommitOutcome::Rejected(err);
        }
        self.phrase_news.merge(news);
        // A take can finish between two frames of the same fader drag.
        // Split the drag at this real edit: undo walks back the movement
        // after landing, the take, then the movement before landing.
        let split_drag = kind == CommitKind::RecordedTake && self.dragging;
        if !self.dragging || split_drag {
            // Other in-drag widget edits still belong to the same drag.
            // An earlier same-frame widget edit is not yet in history:
            // record its snapshot before this edit's, or rebasing below
            // would drop it.
            if kind != CommitKind::Batch {
                self.split_open_steps(before, project);
            }
            if kind != CommitKind::Batch
                && !split_drag
                && let Some(frame_before) = self.frame_before.as_ref()
                && unsaved_change(frame_before, before)
            {
                self.history.record_snapshot(frame_before);
            }
            self.history.record_labeled_snapshot(before, label);
        }
        if split_drag {
            // A held drag doesn't capture a new frame snapshot on pointer
            // motion; give it its new starting point.
            self.start_drag_step(project);
        }
        self.rebase_frame(project);
        CommitOutcome::Recorded
    }

    /// Records a step for a change that has reached the engine but not the
    /// project yet (a third-party plug-in parameter set asynchronously), and
    /// marks the project unsaved. The project catches up at the next
    /// plug-in state snapshot.
    pub fn record_pending_change(&mut self, before: &Project, label: Option<&str>) {
        if !self.drag_holds_step() {
            self.checkpoint_batch(before, before);
            self.history.record_labeled_snapshot(before, label);
        }
        self.dirty = true;
    }

    /// Whether a widget drag is open with its start captured. Steps taken
    /// meanwhile fold into the drag: recording one would put it before the
    /// drag's own start on the stack, and undoing past it would then skip
    /// part of the drag.
    fn drag_holds_step(&self) -> bool {
        self.dragging && self.history.gesture_active()
    }

    /// Rolls `project` back to `before` if the edit between them would make
    /// it unsaveable (past the compiled-event or scheduled-audio budgets the
    /// loader enforces). Returns why, if it did.
    fn reject_if_over_budget(&mut self, before: &Project, project: &mut Project) -> Option<String> {
        let err = project.edit_budget_error(before).err()?;
        *project = before.clone();
        self.last_edit_rejected = true;
        Some(err)
    }

    // ----- Frame transaction (widgets that edit while drawing) ---------

    /// Checks edits that widgets made in place since `before`: normalizes
    /// derived state and rolls everything back if the project would become
    /// unsaveable. Returns why, if it did. [`Self::commit_frame`] runs this.
    pub fn guard_widget_edits(
        &mut self,
        before: &Project,
        project: &mut Project,
    ) -> Option<String> {
        // Widget edits (device chain, mixer inserts) may have changed a
        // chain or created references this frame.
        let news = project.follow_linked_phrases(before);
        project.normalize_derived_state();
        project.carry_take_versions(before);
        self.last_edit_rejected = false;
        if unsaved_change(before, project)
            && let Some(err) = self.reject_if_over_budget(before, project)
        {
            return Some(err);
        }
        self.phrase_news.merge(news);
        None
    }

    /// Adds news to tell the user, on top of what later edits do.
    pub fn note_phrase_news(&mut self, news: PhraseNews) {
        self.phrase_news.merge(news);
    }

    /// Takes what edits did to linked phrases since the last call, so the
    /// host can tell the user.
    pub fn take_phrase_news(&mut self) -> PhraseNews {
        std::mem::take(&mut self.phrase_news)
    }

    /// Starts a UI frame: `before` is the pre-edit project if the frame's
    /// input could edit (`None` otherwise).
    pub fn begin_frame(&mut self, before: Option<Project>) {
        self.frame_before = before;
    }

    /// This frame's pre-edit snapshot.
    #[must_use]
    pub fn frame_before(&self) -> Option<&Project> {
        self.frame_before.as_ref()
    }

    /// Mutable access to this frame's pre-edit snapshot, for folding state
    /// that belongs to the before image (live plug-in sound captured just
    /// before an edit) into it without recording a step.
    pub fn frame_before_mut(&mut self) -> Option<&mut Project> {
        self.frame_before.as_mut()
    }

    /// Re-anchors this frame's snapshot at `project`, after an edit that is
    /// already recorded or a project replacement.
    pub fn rebase_frame(&mut self, project: &Project) {
        if self.frame_before.is_some() {
            self.frame_before = Some(project.clone());
        }
    }

    /// Ends the frame: records its widget edits as one step, or starts,
    /// extends or ends the drag they belong to. `dragging` says whether a
    /// continuous drag is held this frame; `discrete` whether a one-shot
    /// widget edit happened. Edits that would make the project unsaveable
    /// are rolled back first.
    pub fn commit_frame(
        &mut self,
        project: &mut Project,
        dragging: bool,
        discrete: bool,
    ) -> FrameOutcome {
        let frame_before = self.frame_before.take();
        let mut outcome = FrameOutcome::default();
        if let Some(before) = &frame_before {
            if let Some(err) = self.guard_widget_edits(before, project) {
                outcome.rejected = Some(err);
                outcome.dirty_may_have_changed = true;
            }
            // A held Latch fader and a discrete keyboard edit can share a
            // frame. Commit the write so far, then the edit. A new drag
            // starts *after* the edit so release cannot replay the old
            // pre-fader snapshot. A release alone still belongs to the
            // original drag (some controls report it as discrete).
            if discrete
                && self.batch.is_some()
                && (dragging || !self.dragging)
                && unsaved_change(before, project)
            {
                self.split_open_steps(before, project);
                if dragging {
                    self.history.record_snapshot(before);
                    self.start_drag_step(project);
                    outcome.dirty_may_have_changed = true;
                }
            }
        }
        outcome.dirty_may_have_changed |=
            self.commit_frame_undo(project, frame_before.as_ref(), dragging, discrete);
        outcome.frame_before = frame_before;
        outcome
    }

    /// Applies one frame's drag/discrete signals. A release frame that ends
    /// a drag must not also record a fallback discrete snapshot.
    fn commit_frame_undo(
        &mut self,
        project: &Project,
        frame_before: Option<&Project>,
        dragging: bool,
        discrete: bool,
    ) -> bool {
        let mut dirty_changed = false;
        let ended_drag = self.dragging && !dragging;
        if ended_drag {
            dirty_changed |= self.close_drag(project);
        }
        if dragging {
            if let Some(before) = frame_before {
                self.start_drag_step(before);
            }
            self.dragging = true;
        } else if discrete && !ended_drag {
            match frame_before {
                Some(before) if unsaved_change(before, project) => {
                    self.history.record_snapshot(before);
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

    /// Whether a widget drag is in progress.
    #[must_use]
    pub fn dragging(&self) -> bool {
        self.dragging
    }

    /// Ends the drag in progress now (a background job is about to replace
    /// what the drag edits). Returns whether a step was recorded.
    pub fn end_drag(&mut self, project: &Project) -> bool {
        if !self.dragging {
            return false;
        }
        self.close_drag(project)
    }

    /// Captures the open drag's start, unless it already has one.
    fn start_drag_step(&mut self, before: &Project) {
        if !self.history.gesture_active() {
            self.drag_since = self.tick();
        }
        self.history.begin_gesture(before);
    }

    /// Ends the drag at `project`, recording its step. With a batch open,
    /// the steps land in the order their starts happened: a batch that
    /// started first records its part before the drag's step and continues
    /// after it; a batch that started during the drag is part of the
    /// drag's step.
    fn close_drag(&mut self, project: &Project) -> bool {
        self.dragging = false;
        let Some(drag_start) = self.history.gesture_start().cloned() else {
            return false;
        };
        if !self.drag_predates_batch() {
            self.checkpoint_batch(&drag_start, project);
            return self.history.end_gesture(project);
        }
        let recorded = self.history.end_gesture(project);
        self.rebase_batch(project);
        recorded
    }

    /// Whether the open drag started before the open batch's current step.
    fn drag_predates_batch(&self) -> bool {
        self.history.gesture_active()
            && self
                .batch
                .as_ref()
                .is_some_and(|batch| self.drag_since < batch.since)
    }

    /// An edit at `edit_before` while a drag or a batch may be open: one
    /// step covers whatever opened first (the other is part of it), the
    /// drag is dropped (the caller starts a new one after the edit), and
    /// the batch continues from `project`.
    fn split_open_steps(&mut self, edit_before: &Project, project: &Project) {
        if self.drag_predates_batch() || (self.batch.is_none() && self.dragging) {
            if let Some(start) = self.history.gesture_start().cloned()
                && undoable_change(&start, edit_before)
            {
                self.history.record_snapshot(&start);
            }
            self.history.cancel_gesture();
            self.rebase_batch(project);
        } else {
            self.history.cancel_gesture();
            self.checkpoint_batch(edit_before, project);
        }
    }

    /// A fresh time for ordering the starts of the drag and the batch.
    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    /// Engine resyncs requested by this frame's widget edits, applied once
    /// at the end of the frame.
    pub fn queue_sync(&mut self, sync: EditSync) {
        self.queued_sync |= sync;
    }

    /// The resyncs queued this frame.
    #[must_use]
    pub fn queued_sync(&self) -> EditSync {
        self.queued_sync
    }

    /// Takes the queued resyncs, leaving none.
    pub fn take_queued_sync(&mut self) -> EditSync {
        std::mem::take(&mut self.queued_sync)
    }

    // ----- Plug-in parameter gestures ----------------------------------

    /// The surface that owns the plug-in parameter gesture, if any.
    #[must_use]
    pub fn param_gesture(&self) -> Option<GestureKey> {
        self.param_gesture
    }

    /// Whether `key` owns the plug-in parameter gesture.
    #[must_use]
    pub fn param_gesture_active(&self, key: GestureKey) -> bool {
        self.param_gesture == Some(key)
    }

    /// Starts a plug-in parameter gesture owned by `key`: records one step
    /// from `project` (the pre-gesture state, with live plug-in state already
    /// folded in). Later frames of the same gesture fold into it, and so
    /// does the whole gesture when it starts during a widget drag (a MIDI
    /// controller or plug-in window moved while the mouse holds a fader).
    /// Returns whether this call started it.
    pub fn begin_param_gesture(&mut self, key: GestureKey, project: &Project) -> bool {
        if self.param_gesture == Some(key) {
            return false;
        }
        if !self.drag_holds_step() {
            self.checkpoint_batch(project, project);
            self.history.record_snapshot(project);
        }
        self.param_gesture = Some(key);
        self.rebase_frame(project);
        true
    }

    /// Ends `key`'s gesture without recording another step. Returns whether
    /// `key` owned it; the caller then folds the final plug-in state into
    /// the project and calls [`Self::rebase_frame`].
    pub fn end_param_gesture(&mut self, key: GestureKey) -> bool {
        if self.param_gesture != Some(key) {
            return false;
        }
        self.param_gesture = None;
        true
    }

    /// Forgets any plug-in parameter gesture (undo, redo, project switch):
    /// the next dragged frame records a fresh step.
    pub fn abandon_param_gesture(&mut self) {
        self.param_gesture = None;
    }

    // ----- Automation write batches ------------------------------------

    /// Whether an automation write batch is open.
    #[must_use]
    pub fn batch_open(&self) -> bool {
        self.batch.is_some()
    }

    /// The project before the open batch started (or before its last
    /// checkpoint).
    #[must_use]
    pub fn batch_before(&self) -> Option<&Project> {
        self.batch.as_ref().map(|batch| &batch.before)
    }

    /// Opens a batch with `before` as its pre-edit project. Does nothing if
    /// one is already open. Returns whether this call opened it.
    pub fn begin_batch(&mut self, before: Project) -> bool {
        if self.batch.is_some() {
            return false;
        }
        let since = self.tick();
        self.batch = Some(Batch {
            before,
            changed: false,
            since,
        });
        true
    }

    /// Notes whether a part of the open batch changed the project.
    pub fn note_batch_change(&mut self, changed: bool) {
        if let Some(batch) = &mut self.batch {
            batch.changed |= changed;
        }
    }

    /// Drops the open batch without recording it (undo, redo, project switch).
    pub fn discard_batch(&mut self) {
        self.batch = None;
    }

    /// Closes the open batch as one undo step if it changed anything.
    pub fn end_batch(&mut self, project: &mut Project) -> BatchEnd {
        let Some(batch) = self.batch.take() else {
            return BatchEnd::NotOpen;
        };
        if !batch.changed {
            return BatchEnd::Unchanged;
        }
        // The slider drag that drove this write may also have a coalesced
        // drag step pending; cancel it so the frame commit does not record
        // a second, slightly different step. A drag that started before
        // the batch takes the batch into its step instead.
        let drag_first = self.history.gesture_active() && self.drag_since < batch.since;
        let before = if drag_first {
            self.history
                .gesture_start()
                .cloned()
                .unwrap_or(batch.before)
        } else {
            batch.before
        };
        self.history.cancel_gesture();
        self.dragging = false;
        BatchEnd::Committed(self.commit(&before, project, CommitKind::Batch, None))
    }

    /// An edit made while a batch is open: the batch so far becomes its own
    /// step before this edit's, and the batch continues as a new step after
    /// it. Otherwise the batch's pre-edit snapshot would land after this
    /// edit, and one Undo would skip back past both.
    fn checkpoint_batch(&mut self, edit_before: &Project, project: &Project) {
        let Some(batch) = self.batch.as_ref() else {
            return;
        };
        if unsaved_change(&batch.before, edit_before) {
            self.history.record_snapshot(&batch.before);
        }
        self.rebase_batch(project);
    }

    /// Continues the open batch as a new step from `project`.
    fn rebase_batch(&mut self, project: &Project) {
        let since = self.tick();
        if let Some(batch) = self.batch.as_mut() {
            batch.before = project.clone();
            batch.changed = false;
            batch.since = since;
        }
    }

    // ----- Undo / Redo --------------------------------------------------

    /// Undoes one step. Live playback state is preserved. An open plug-in
    /// gesture is abandoned (it belongs to the pre-undo state) and an open
    /// drag is recorded first.
    pub fn undo(&mut self, project: &Project) -> Option<UndoStep> {
        self.param_gesture = None;
        self.close_drag_before_jump(project);
        let (project, label) = self.history.undo_labeled(project)?;
        Some(UndoStep { project, label })
    }

    /// Redoes one step. See [`Self::undo`].
    pub fn redo(&mut self, project: &Project) -> Option<UndoStep> {
        self.param_gesture = None;
        self.close_drag_before_jump(project);
        let (project, label) = self.history.redo_labeled(project)?;
        Some(UndoStep { project, label })
    }

    /// Undo or Redo during a drag records the drag first, as if released:
    /// Undo then takes back the drag so far, and Redo has nothing left to
    /// redo once the drag changed the project. Jumping without this used
    /// to drop the drag's start and lose its step.
    fn close_drag_before_jump(&mut self, project: &Project) {
        if self.dragging {
            self.close_drag(project);
        }
    }

    /// [`Self::undo`], returning only the project (tests, simple hosts).
    pub fn undo_project(&mut self, project: &Project) -> Option<Project> {
        self.undo(project).map(|step| step.project)
    }

    /// [`Self::redo`], returning only the project.
    pub fn redo_project(&mut self, project: &Project) -> Option<Project> {
        self.redo(project).map(|step| step.project)
    }

    // ----- Unsaved state ------------------------------------------------

    /// Whether the project has unsaved changes (as of the last refresh).
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// The last saved project, if the current document has one.
    #[must_use]
    pub fn saved(&self) -> Option<&Project> {
        self.saved.as_ref()
    }

    /// Applies a change that is not an edit (such as arming that follows the
    /// selection) to the saved baseline too, so it doesn't count as unsaved.
    pub fn adjust_saved(&mut self, change: impl FnOnce(&mut Project)) {
        if let Some(saved) = &mut self.saved {
            change(saved);
        }
    }

    /// Recomputes the unsaved state from `project`. Returns whether the
    /// project just went from unsaved to saved (an undo back to the saved
    /// state), so the host can drop its crash-recovery copy.
    pub fn refresh_dirty(&mut self, project: &Project) -> bool {
        let was_dirty = self.dirty;
        self.dirty = self
            .saved
            .as_ref()
            .is_none_or(|saved| unsaved_change(saved, project));
        was_dirty && !self.dirty
    }

    /// Marks the project unsaved (a change the comparison can't see, such
    /// as plug-in state that hasn't been folded into the project yet).
    pub fn mark_unsaved(&mut self) {
        self.dirty = true;
    }

    /// Marks the project as clean without a saved baseline (only for
    /// documents that are discarded rather than saved, such as a template
    /// being previewed).
    pub fn mark_clean(&mut self) {
        self.dirty = false;
    }

    /// A save of `saved` finished; `project` is the project now (it may have
    /// changed while the save ran in the background).
    pub fn mark_saved(&mut self, saved: Project, project: &Project) {
        self.dirty = unsaved_change(&saved, project);
        self.saved = Some(saved);
    }

    /// The saved baseline no longer matches the file on disk (the file was
    /// moved or failed to reload): every state counts as unsaved.
    pub fn forget_saved(&mut self) {
        self.saved = None;
        self.dirty = true;
    }

    /// Starts a new document with `project`: clears the stack, the drag,
    /// any plug-in gesture and the open batch, and sets the saved baseline
    /// (`dirty`: whether the project starts unsaved, e.g. a recovered
    /// session).
    pub fn reset(&mut self, project: &Project, dirty: bool) {
        self.history.clear();
        self.dragging = false;
        self.param_gesture = None;
        self.batch = None;
        self.last_edit_rejected = false;
        self.saved = (!dirty).then(|| project.clone());
        self.dirty = dirty;
    }
}
