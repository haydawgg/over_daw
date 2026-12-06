//! Coalesced project-level Undo/Redo history stack.
//!
//! Snapshots normalize transient playback fields (`transport.playing` and
//! `transport.playhead_tick`) so live playback never interferes with edit history,
//! and restoring a snapshot preserves the caller's live transport playback state.

use std::collections::VecDeque;

use crate::model::Project;

const DEFAULT_HISTORY_CAPACITY: usize = 100;

/// Coalesced Undo/Redo history stack storing normalized [`Project`] snapshots.
#[derive(Debug, Clone)]
pub struct UndoHistory {
    capacity: usize,
    undo_stack: VecDeque<Project>,
    redo_stack: Vec<Project>,
    gesture_start: Option<Project>,
}

impl Default for UndoHistory {
    fn default() -> Self {
        Self::new(DEFAULT_HISTORY_CAPACITY)
    }
}

impl UndoHistory {
    /// Creates an empty undo/redo history retaining up to `capacity` undo entries.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            undo_stack: VecDeque::new(),
            redo_stack: Vec::new(),
            gesture_start: None,
        }
    }

    /// Returns `true` if an undo step is available.
    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    /// Returns `true` if a redo step is available.
    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Number of stored undo steps (useful for tests/diagnostics).
    #[must_use]
    pub fn undo_len(&self) -> usize {
        self.undo_stack.len()
    }

    /// Clears all undo, redo, and active gesture snapshots.
    pub fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.gesture_start = None;
    }

    /// Records a pre-edit snapshot for a discrete mutation, clearing redo and ignoring duplicates.
    pub fn record_snapshot(&mut self, before_edit: &Project) {
        let norm = normalize_snapshot(before_edit);
        if self.undo_stack.back() == Some(&norm) {
            return;
        }
        self.push_normalized(norm);
        self.redo_stack.clear();
    }

    /// Begins a continuous drag/slider gesture, capturing `before_edit` if none is active.
    pub fn begin_gesture(&mut self, before_edit: &Project) {
        if self.gesture_start.is_none() {
            self.gesture_start = Some(normalize_snapshot(before_edit));
        }
    }

    /// Completes an active gesture, pushing one coalesced undo entry if `after_edit` changed.
    ///
    /// Returns `true` if a new undo entry was recorded.
    pub fn end_gesture(&mut self, after_edit: &Project) -> bool {
        let Some(start) = self.gesture_start.take() else {
            return false;
        };
        let end = normalize_snapshot(after_edit);
        if start == end {
            return false;
        }
        if self.undo_stack.back() != Some(&start) {
            self.push_normalized(start);
        }
        self.redo_stack.clear();
        true
    }

    /// Undoes the most recent edit while preserving `current`'s live `playing` & `playhead_tick`.
    pub fn undo(&mut self, current: &Project) -> Option<Project> {
        self.gesture_start = None;
        let prev = self.undo_stack.pop_back()?;
        self.redo_stack.push(normalize_snapshot(current));
        Some(restore_preserving_transport(&prev, current))
    }

    /// Redoes the most recently undone edit while preserving `current`'s live `playing` & `playhead_tick`.
    pub fn redo(&mut self, current: &Project) -> Option<Project> {
        self.gesture_start = None;
        let next = self.redo_stack.pop()?;
        self.push_normalized(normalize_snapshot(current));
        Some(restore_preserving_transport(&next, current))
    }

    fn push_normalized(&mut self, snapshot: Project) {
        if self.undo_stack.len() >= self.capacity {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(snapshot);
    }
}

fn normalize_snapshot(project: &Project) -> Project {
    let mut copy = project.clone();
    copy.transport.playing = false;
    copy.transport.playhead_tick = 0;
    copy
}

fn restore_preserving_transport(snapshot: &Project, live: &Project) -> Project {
    let mut restored = snapshot.clone();
    restored.transport.playing = live.transport.playing;
    restored.transport.playhead_tick = live.transport.playhead_tick;
    restored
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discrete_undo_redo_and_redo_clear_preserve_live_transport() {
        let mut history = UndoHistory::default();
        let mut project = Project::demo_4bar();
        project.transport.playing = true;
        project.transport.playhead_tick = 2_400;

        let before1 = project.clone();
        project.tracks[0].muted = true;
        history.record_snapshot(&before1);

        let before2 = project.clone();
        project.transport.bpm = 140.0;
        history.record_snapshot(&before2);

        // Duplicate snapshot is ignored.
        history.record_snapshot(&before2);
        assert_eq!(history.undo_len(), 2);

        // Undo step 2 while playhead has moved forward.
        project.transport.playhead_tick = 5_120;
        let undone1 = history.undo(&project).expect("first undo");
        assert_eq!(undone1.transport.bpm, 120.0);
        assert!(undone1.tracks[0].muted);
        assert!(undone1.transport.playing);
        assert_eq!(undone1.transport.playhead_tick, 5_120);
        assert!(history.can_redo());

        // Redo restores 140 BPM while keeping live transport state.
        let redone = history.redo(&undone1).expect("redo");
        assert_eq!(redone.transport.bpm, 140.0);
        assert!(redone.transport.playing);
        assert_eq!(redone.transport.playhead_tick, 5_120);

        // Undo once, then perform a new edit -> redo stack must clear.
        let mut current = history.undo(&redone).unwrap();
        assert!(history.can_redo());
        let before3 = current.clone();
        current.master_volume = 0.5;
        history.record_snapshot(&before3);
        assert!(!history.can_redo());
    }

    #[test]
    fn gesture_coalescing_collapses_drag_to_single_entry_and_ignores_noop() {
        let mut history = UndoHistory::default();
        let mut project = Project::demo_4bar();

        // 1. Real drag across multiple intermediate values -> 1 undo step.
        history.begin_gesture(&project);
        project.tracks[0].volume = 0.6;
        history.begin_gesture(&project); // ignored while active
        project.tracks[0].volume = 0.4;
        project.tracks[0].volume = 0.25;
        assert!(history.end_gesture(&project));
        assert_eq!(history.undo_len(), 1);

        // 2. No-op drag that returns to starting value -> 0 undo steps.
        history.begin_gesture(&project);
        project.tracks[0].pan = -0.5;
        project.tracks[0].pan = 0.0;
        assert!(!history.end_gesture(&project));
        assert_eq!(history.undo_len(), 1);

        // Undoing reverts directly to initial 0.8 volume.
        let reverted = history.undo(&project).unwrap();
        assert_eq!(reverted.tracks[0].volume, 0.8);
    }
}
