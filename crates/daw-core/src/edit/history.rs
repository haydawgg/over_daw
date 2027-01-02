//! Coalesced project-level Undo/Redo history stack.
//!
//! This is the raw stack. Hosts record steps through [`super::EditLog`],
//! which owns the rules for when a step is recorded and how steps merge.
//!
//! Snapshots normalize transient playback fields (`transport.playing` and
//! `transport.playhead_tick`) so live playback never interferes with edit history,
//! and restoring a snapshot preserves the caller's live transport playback state.

use std::collections::VecDeque;

use crate::model::{Project, SubmixOutput, Track};

const DEFAULT_HISTORY_CAPACITY: usize = 100;

/// One stored state and, optionally, the name the host gave the edit that
/// left it (used instead of the guessed [`describe_change`] label).
#[derive(Debug, Clone)]
struct Entry {
    project: Project,
    label: Option<String>,
}

impl Entry {
    fn new(project: Project, label: Option<String>) -> Self {
        Self { project, label }
    }
}

/// Coalesced Undo/Redo history stack storing normalized [`Project`] snapshots.
#[derive(Debug, Clone)]
pub struct UndoHistory {
    revision: u64,
    capacity: usize,
    undo_stack: VecDeque<Entry>,
    redo_stack: Vec<Entry>,
    gesture_start: Option<Project>,
}

impl Default for UndoHistory {
    fn default() -> Self {
        Self::new(DEFAULT_HISTORY_CAPACITY)
    }
}

impl UndoHistory {
    pub(super) fn snapshots_mut(&mut self) -> impl Iterator<Item = &mut Project> {
        self.undo_stack
            .iter_mut()
            .chain(&mut self.redo_stack)
            .map(|e| &mut e.project)
            .chain(&mut self.gesture_start)
    }

    /// Creates an empty undo/redo history retaining up to `capacity` undo entries.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            revision: 0,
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

    /// Number of stored redo steps.
    #[must_use]
    pub fn redo_len(&self) -> usize {
        self.redo_stack.len()
    }

    /// Session-local change counter. Unlike stack depth, this changes even
    /// at capacity and after undo followed by redo. Pair with a document ID.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Clears all undo, redo, and active gesture snapshots.
    pub fn clear(&mut self) {
        self.undo_stack.clear();
        self.revision = self.revision.wrapping_add(1);
        self.redo_stack.clear();
        self.gesture_start = None;
    }

    /// Records a pre-edit snapshot for a discrete mutation, clearing redo and ignoring duplicates.
    pub fn record_snapshot(&mut self, before_edit: &Project) {
        self.record_labeled_snapshot(before_edit, None);
    }

    /// Like [`Self::record_snapshot`], naming the edit (shown in the history
    /// list and in "Undid: …" instead of a label guessed from the change).
    pub fn record_labeled_snapshot(&mut self, before_edit: &Project, label: Option<&str>) {
        let norm = normalize_snapshot(before_edit);
        if let Some(back) = self.undo_stack.back_mut()
            && back.project == norm
        {
            if back.label.is_none() {
                back.label = label.map(str::to_owned);
            }
            return;
        }
        self.push_normalized(Entry::new(norm, label.map(str::to_owned)));
        self.redo_stack.clear();
    }

    /// Whether a drag/slider gesture is open.
    #[must_use]
    pub fn gesture_active(&self) -> bool {
        self.gesture_start.is_some()
    }

    /// The snapshot the open gesture started from.
    #[must_use]
    pub fn gesture_start(&self) -> Option<&Project> {
        self.gesture_start.as_ref()
    }

    /// Begins a continuous drag/slider gesture, capturing `before_edit` if none is active.
    pub fn begin_gesture(&mut self, before_edit: &Project) {
        if self.gesture_start.is_none() {
            self.gesture_start = Some(normalize_snapshot(before_edit));
        }
    }

    /// Drops any in-progress gesture snapshot without recording it (used
    /// when another path already recorded the gesture's undo step).
    pub fn cancel_gesture(&mut self) {
        self.gesture_start = None;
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
        if self
            .undo_stack
            .back()
            .is_none_or(|back| back.project != start)
        {
            self.push_normalized(Entry::new(start, None));
        }
        self.redo_stack.clear();
        true
    }

    /// Undoes the most recent edit while preserving `current`'s live `playing` & `playhead_tick`.
    pub fn undo(&mut self, current: &Project) -> Option<Project> {
        self.undo_labeled(current).map(|(project, _)| project)
    }

    /// Redoes the most recently undone edit while preserving `current`'s live `playing` & `playhead_tick`.
    pub fn redo(&mut self, current: &Project) -> Option<Project> {
        self.redo_labeled(current).map(|(project, _)| project)
    }

    /// [`Self::undo`], also returning the name of the edit that was undone.
    pub fn undo_labeled(&mut self, current: &Project) -> Option<(Project, String)> {
        // With nothing to undo, a drag in progress stays open: dropping
        // its start here used to lose the drag's step.
        let prev = self.undo_stack.pop_back()?;
        self.revision = self.revision.wrapping_add(1);
        self.gesture_start = None;
        let label = prev
            .label
            .clone()
            .unwrap_or_else(|| describe_change(&prev.project, current));
        let restored = restore_preserving_transport(&prev.project, current);
        self.redo_stack
            .push(Entry::new(normalize_snapshot(current), prev.label));
        Some((restored, label))
    }

    /// [`Self::redo`], also returning the name of the edit that was redone.
    pub fn redo_labeled(&mut self, current: &Project) -> Option<(Project, String)> {
        let next = self.redo_stack.pop()?;
        self.gesture_start = None;
        let label = next
            .label
            .clone()
            .unwrap_or_else(|| describe_change(current, &next.project));
        let restored = restore_preserving_transport(&next.project, current);
        self.push_normalized(Entry::new(normalize_snapshot(current), next.label));
        Some((restored, label))
    }

    /// The name the host gave the step [`Self::undo`] would take back, if
    /// it gave one. Unlike [`Self::undo_labels`] this never guesses a label
    /// from the change, so hosts can tell their own named steps apart.
    #[must_use]
    pub fn next_undo_label(&self) -> Option<&str> {
        self.undo_stack.back()?.label.as_deref()
    }

    /// The name the host gave the step [`Self::redo`] would restore, if any.
    #[must_use]
    pub fn next_redo_label(&self) -> Option<&str> {
        self.redo_stack.last()?.label.as_deref()
    }

    /// Labels for the stored undo steps, oldest first: what each step changed on the way
    /// to the next stored state (the last one leads to `current`).
    #[must_use]
    pub fn undo_labels(&self, current: &Project) -> Vec<String> {
        let len = self.undo_stack.len();
        (0..len)
            .map(|i| {
                let entry = &self.undo_stack[i];
                if let Some(label) = &entry.label {
                    return label.clone();
                }
                let after = if i + 1 < len {
                    &self.undo_stack[i + 1].project
                } else {
                    current
                };
                describe_change(&entry.project, after)
            })
            .collect()
    }

    /// Labels for the stored redo steps, next redo first.
    #[must_use]
    pub fn redo_labels(&self, current: &Project) -> Vec<String> {
        let len = self.redo_stack.len();
        (0..len)
            .rev()
            .map(|i| {
                let entry = &self.redo_stack[i];
                if let Some(label) = &entry.label {
                    return label.clone();
                }
                let before = if i + 1 < len {
                    &self.redo_stack[i + 1].project
                } else {
                    current
                };
                describe_change(before, &entry.project)
            })
            .collect()
    }

    fn push_normalized(&mut self, snapshot: Entry) {
        if self.undo_stack.len() >= self.capacity {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(snapshot);
        self.revision = self.revision.wrapping_add(1);
    }
}

/// Short description of what changed from `before` to `after`, for undo history labels.
#[must_use]
pub fn describe_change(before: &Project, after: &Project) -> String {
    if created_submix(before, after) {
        return "Create Submix".to_owned();
    }
    if let Some(label) = count_change(before.tracks.len(), after.tracks.len(), "Track") {
        return label;
    }
    let track_ids = |p: &Project| p.tracks.iter().map(|t| t.id).collect::<Vec<_>>();
    if track_ids(before) != track_ids(after) {
        return "Reorder Tracks".to_owned();
    }
    if before.device_comparisons != after.device_comparisons
        && after.device_comparisons.len() >= before.device_comparisons.len()
    {
        return "Device A/B".to_owned();
    }
    if before.markers != after.markers {
        return count_change(before.markers.len(), after.markers.len(), "Marker")
            .unwrap_or_else(|| "Edit Marker".to_owned());
    }
    let (bt, at) = (&before.transport, &after.transport);
    let project_label = if bt.bpm != at.bpm || before.tempo_points != after.tempo_points {
        Some("Change Tempo")
    } else if bt.time_signature != at.time_signature
        || before.signature_points != after.signature_points
    {
        Some("Change Time Signature")
    } else if bt.loop_region != at.loop_region {
        Some("Change Loop")
    } else if bt.punch_region != at.punch_region {
        Some("Change Punch Region")
    } else if before.master_volume != after.master_volume {
        Some("Master Volume")
    } else if before.master_effects != after.master_effects {
        Some("Master Plug-in")
    } else if before.midi_mappings != after.midi_mappings {
        Some("MIDI Mapping")
    } else if before.master_mono != after.master_mono {
        Some("Master Mono")
    } else if before.master_volume_automation != after.master_volume_automation {
        Some("Master Volume Automation")
    } else if before.master_param_automation != after.master_param_automation {
        Some("Master Plug-in Automation")
    } else {
        None
    };
    let mut changes: Vec<String> = before
        .tracks
        .iter()
        .zip(&after.tracks)
        .filter(|(b, a)| b != a)
        .map(|(b, a)| describe_track_change(b, a))
        .collect();
    if let Some(label) = project_label {
        return label.to_owned();
    }
    changes.dedup();
    match changes.len() {
        0 if before.phrase_links != after.phrase_links => {
            let linked = |p: &Project| p.phrase_links.iter().map(|l| l.clips.len()).sum::<usize>();
            if linked(after) > linked(before) {
                "Link Clips"
            } else {
                "Make Clip Independent"
            }
            .to_owned()
        }
        0 => "Edit Project".to_owned(),
        1 => changes.remove(0),
        _ => "Edit Several Tracks".to_owned(),
    }
}

// The routing edit appends one group and inserts it into two or more
// existing paths. Distinguish it from adding an empty bus without changing
// what is stored in the undo snapshots.
fn created_submix(before: &Project, after: &Project) -> bool {
    if after.tracks.len() != before.tracks.len() + 1 {
        return false;
    }
    let bus = &after.tracks[before.tracks.len()];
    if !bus.is_group() || before.track(bus.id).is_some() {
        return false;
    }
    let target = SubmixOutput::of(bus);
    let mut rerouted = 0;
    for (old, new) in before.tracks.iter().zip(&after.tracks) {
        if old.id != new.id {
            return false;
        }
        if old.output_bus != new.output_bus || old.hardware_output != new.hardware_output {
            if SubmixOutput::of(old) != target
                || new.output_bus != Some(bus.id)
                || new.hardware_output.is_some()
            {
                return false;
            }
            rerouted += 1;
        }
    }
    rerouted >= 2
}

fn count_change(before: usize, after: usize, noun: &str) -> Option<String> {
    match after.cmp(&before) {
        std::cmp::Ordering::Greater => Some(format!("Add {noun}")),
        std::cmp::Ordering::Less => Some(format!("Delete {noun}")),
        std::cmp::Ordering::Equal => None,
    }
}

/// "Split Clip" when audio clips were cut into pieces that stay inside
/// their original spans, or "Remove Gaps" when parts between the pieces
/// were dropped (as Strip Silence does). `None` for any other change.
fn describe_audio_split(b: &Track, a: &Track) -> Option<&'static str> {
    if a.audio_clips.len() <= b.audio_clips.len() || a.clips != b.clips {
        return None;
    }
    let mut gaps = false;
    for old in &b.audio_clips {
        let span = old.start_tick..old.end_tick();
        // The pieces of `old`: itself (keeping its ID) and new clips of the
        // same media inside its span.
        let pieces: Vec<_> = a
            .audio_clips
            .iter()
            .filter(|c| {
                c.id == old.id
                    || (!b.audio_clips.iter().any(|o| o.id == c.id)
                        && c.file_path == old.file_path
                        && span.contains(&c.start_tick)
                        && c.end_tick() <= span.end)
            })
            .collect();
        if !pieces.iter().any(|c| c.id == old.id) {
            return None;
        }
        if pieces.len() > 1 || pieces[0] != old {
            let kept: u64 = pieces.iter().map(|c| c.length_ticks).sum();
            gaps |= kept < old.length_ticks;
        }
    }
    let accounted = b
        .audio_clips
        .iter()
        .all(|old| a.audio_clips.iter().any(|c| c.id == old.id))
        && a.audio_clips.iter().all(|c| {
            b.audio_clips.iter().any(|o| {
                o.id == c.id
                    || (c.file_path == o.file_path
                        && (o.start_tick..o.end_tick()).contains(&c.start_tick)
                        && c.end_tick() <= o.end_tick())
            })
        });
    accounted.then_some(if gaps { "Remove Gaps" } else { "Split Clip" })
}

/// Names an edit to the saved take versions. `None` when they only went
/// along with another edit, like a recording or a tempo change.
fn describe_take_versions(b: &Track, a: &Track) -> Option<&'static str> {
    let (old, new) = (&b.take_versions, &a.take_versions);
    if old == new {
        return None;
    }
    let same_clips = b.audio_clips == a.audio_clips && b.clips == a.clips;
    match new.saved.len().cmp(&old.saved.len()) {
        // What played before was kept as a version of its own.
        std::cmp::Ordering::Greater
            if new.playing != old.playing
                && new.playing.is_some_and(|id| old.get(id).is_some()) =>
        {
            return Some("Switch Version");
        }
        std::cmp::Ordering::Greater => return same_clips.then_some("Save Version"),
        std::cmp::Ordering::Less => return same_clips.then_some("Delete Version"),
        std::cmp::Ordering::Equal => {}
    }
    if old.saved == new.saved {
        return Some("Switch Version");
    }
    if !same_clips {
        return None;
    }
    let renamed = old
        .saved
        .iter()
        .zip(&new.saved)
        .all(|(x, y)| x.id == y.id && x.clips == y.clips && x.midi == y.midi);
    Some(if renamed {
        "Rename Version"
    } else {
        "Update Version"
    })
}

fn describe_track_change(b: &Track, a: &Track) -> String {
    let name = &a.name;
    if b.name != a.name {
        return "Rename Track".to_owned();
    }
    if let Some(label) = describe_take_versions(b, a) {
        return label.to_owned();
    }
    if let Some(label) = describe_audio_split(b, a) {
        return label.to_owned();
    }
    let clip_count = |t: &Track| t.clips.len() + t.audio_clips.len();
    if let Some(label) = count_change(clip_count(b), clip_count(a), "Clip") {
        return label;
    }
    for clip in &a.clips {
        let Some(old) = b.clips.iter().find(|c| c.id == clip.id) else {
            continue;
        };
        if old == clip {
            continue;
        }
        if old.takes != clip.takes || old.active_take != clip.active_take {
            return "Comp Take".to_owned();
        }
        if old.pattern != clip.pattern {
            return if clip.pattern.is_some() {
                "Edit Step Pattern"
            } else {
                "Convert Pattern to MIDI"
            }
            .to_owned();
        }
        if let Some(label) = count_change(old.notes.len(), clip.notes.len(), "Notes") {
            return label;
        }
        return if old.notes != clip.notes {
            "Edit Notes"
        } else if old.control_events != clip.control_events {
            "Edit Controllers"
        } else if old.muted != clip.muted {
            if clip.muted {
                "Mute Clip"
            } else {
                "Unmute Clip"
            }
        } else if old.looped != clip.looped || old.loop_length_ticks != clip.loop_length_ticks {
            "Loop Clip"
        } else if old.color != clip.color {
            "Clip Color"
        } else if old.name != clip.name {
            "Rename Clip"
        } else if old.start_tick != clip.start_tick {
            "Move Clip"
        } else {
            "Resize Clip"
        }
        .to_owned();
    }
    for clip in &a.audio_clips {
        let Some(old) = b.audio_clips.iter().find(|c| c.id == clip.id) else {
            continue;
        };
        if old == clip {
            continue;
        }
        if old.takes != clip.takes || old.active_take != clip.active_take {
            return "Comp Take".to_owned();
        }
        return if (old.pitch_semitones, old.detune_cents)
            != (clip.pitch_semitones, clip.detune_cents)
        {
            "Clip Pitch"
        } else if old.stretch_mode != clip.stretch_mode {
            "Stretch Mode"
        } else if old.warp_markers != clip.warp_markers {
            "Warp Markers"
        } else if old.follow_tempo != clip.follow_tempo {
            "Follow Tempo"
        } else if old.muted != clip.muted {
            if clip.muted {
                "Mute Clip"
            } else {
                "Unmute Clip"
            }
        } else if old.looped != clip.looped || old.loop_length_ticks != clip.loop_length_ticks {
            "Loop Clip"
        } else if old.color != clip.color {
            "Clip Color"
        } else if (old.offset_secs - clip.offset_secs).abs() > f64::EPSILON
            && old.length_ticks == clip.length_ticks
        {
            "Slip Clip"
        } else if old.name != clip.name {
            "Rename Clip"
        } else if old.start_tick != clip.start_tick {
            "Move Clip"
        } else if (old.fade_in_ticks, old.fade_out_ticks)
            != (clip.fade_in_ticks, clip.fade_out_ticks)
            && old.length_ticks == clip.length_ticks
        {
            "Edit Fades"
        } else if (old.gain - clip.gain).abs() > f32::EPSILON
            && old.length_ticks == clip.length_ticks
        {
            "Clip Gain"
        } else {
            "Resize Clip"
        }
        .to_owned();
    }
    if b.volume_automation != a.volume_automation {
        format!("Volume Automation: {name}")
    } else if b.pan_automation != a.pan_automation {
        format!("Pan Automation: {name}")
    } else if b.send_automation != a.send_automation {
        format!("Send Automation: {name}")
    } else if b.param_automation != a.param_automation {
        format!("Plug-in Automation: {name}")
    } else if b.sends != a.sends {
        format!("Send: {name}")
    } else if b.volume != a.volume {
        format!("Volume: {name}")
    } else if b.pan != a.pan {
        format!("Pan: {name}")
    } else if b.muted != a.muted {
        format!("{}: {name}", if a.muted { "Mute" } else { "Unmute" })
    } else if b.solo != a.solo {
        format!("{}: {name}", if a.solo { "Solo" } else { "Unsolo" })
    } else if b.patch != a.patch {
        format!("Synth: {name}")
    } else if b.filter != a.filter {
        format!("Filter: {name}")
    } else if b.input_trim_db != a.input_trim_db
        || b.phase_invert != a.phase_invert
        || b.stereo_width != a.stereo_width
    {
        format!("Utility: {name}")
    } else if b.clap_instrument != a.clap_instrument || b.clap_effects != a.clap_effects {
        format!("Plug-in: {name}")
    } else if b.modulators != a.modulators {
        format!("Modulators: {name}")
    } else if b.note_fx != a.note_fx {
        format!("Note FX: {name}")
    } else if b.color != a.color {
        "Track Color".to_owned()
    } else {
        format!("Edit {name}")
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
    fn next_labels_report_only_stored_names() {
        let mut history = UndoHistory::default();
        let mut project = Project::demo_4bar();
        assert_eq!(history.next_undo_label(), None);

        let before = project.clone();
        project.transport.bpm = 132.0;
        history.record_labeled_snapshot(&before, Some("Co-Producer: set_tempo_meter_loop"));
        assert_eq!(
            history.next_undo_label(),
            Some("Co-Producer: set_tempo_meter_loop")
        );

        // An unnamed step is never given a guessed name here.
        let before = project.clone();
        project.tracks[0].volume = 0.3;
        history.record_snapshot(&before);
        assert_eq!(history.next_undo_label(), None);

        let project = history.undo(&project).unwrap();
        assert_eq!(history.next_redo_label(), None);
        assert_eq!(
            history.next_undo_label(),
            Some("Co-Producer: set_tempo_meter_loop")
        );
        let project = history.undo(&project).unwrap();
        assert_eq!(
            history.next_redo_label(),
            Some("Co-Producer: set_tempo_meter_loop")
        );
        history.redo(&project).unwrap();
        assert_eq!(history.next_redo_label(), None);
    }

    #[test]
    fn history_labels_describe_each_step_in_order() {
        let mut history = UndoHistory::default();
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip = project.tracks[0].clips[0].id;

        let before = project.clone();
        project.add_note(track, clip, 72, 100, 0, 240).unwrap();
        history.record_snapshot(&before);

        let before = project.clone();
        project.transport.bpm = 132.0;
        history.record_snapshot(&before);

        let before = project.clone();
        project.tracks[0].volume = 0.3;
        history.record_snapshot(&before);

        let name = project.tracks[0].name.clone();
        assert_eq!(
            history.undo_labels(&project),
            vec![
                "Add Notes".to_owned(),
                "Change Tempo".to_owned(),
                format!("Volume: {name}")
            ]
        );
        let project = history.undo(&project).unwrap();
        let project = history.undo(&project).unwrap();
        assert_eq!(history.undo_labels(&project), vec!["Add Notes".to_owned()]);
        assert_eq!(
            history.redo_labels(&project),
            vec!["Change Tempo".to_owned(), format!("Volume: {name}")]
        );

        let mut after = project.clone();
        after.add_marker(960);
        assert_eq!(describe_change(&project, &after), "Add Marker");
        let mut two = project.clone();
        let mut copy = two.tracks[0].clone();
        copy.id = 9_999;
        two.tracks.push(copy);
        assert_eq!(describe_change(&project, &two), "Add Track");
        let mut after = two.clone();
        after.tracks.swap(0, 1);
        assert_eq!(describe_change(&two, &after), "Reorder Tracks");

        let mut auto_vol = project.clone();
        auto_vol.tracks[0].volume_automation.enabled = true;
        assert_eq!(
            describe_change(&project, &auto_vol),
            format!("Volume Automation: {name}")
        );
        let mut auto_pan = project.clone();
        auto_pan.tracks[0].pan_automation.enabled = true;
        assert_eq!(
            describe_change(&project, &auto_pan),
            format!("Pan Automation: {name}")
        );

        let mut with_audio = project.clone();
        let ac_id = with_audio
            .add_audio_clip(track, "Loop", "loop.wav", 0, 1_920)
            .unwrap();
        let mut gained = with_audio.clone();
        gained.set_audio_clip_gain(track, ac_id, 0.5);
        assert_eq!(describe_change(&with_audio, &gained), "Clip Gain");
        let mut faded = with_audio.clone();
        faded.audio_clip_mut(track, ac_id).unwrap().fade_in_ticks = 240;
        assert_eq!(describe_change(&with_audio, &faded), "Edit Fades");
        let mut split = with_audio.clone();
        split.split_audio_clip(track, ac_id, 960).unwrap();
        assert_eq!(describe_change(&with_audio, &split), "Split Clip");
        assert_eq!(describe_change(&split, &with_audio), "Delete Clip");
        let mut stripped = with_audio.clone();
        stripped
            .keep_audio_ranges(track, ac_id, &[0..480, 960..1_440])
            .unwrap();
        assert_eq!(describe_change(&with_audio, &stripped), "Remove Gaps");
        let mut pasted = with_audio.clone();
        pasted
            .add_audio_clip(track, "Other", "other.wav", 480, 480)
            .unwrap();
        assert_eq!(describe_change(&with_audio, &pasted), "Add Clip");
    }

    #[test]
    fn clip_toggle_labels_do_not_fall_through_to_resize() {
        let project = Project::demo_4bar();

        let mut muted = project.clone();
        muted.tracks[0].clips[0].muted = true;
        assert_eq!(describe_change(&project, &muted), "Mute Clip");

        let mut looped = project.clone();
        looped.tracks[0].clips[0].looped = true;
        assert_eq!(describe_change(&project, &looped), "Loop Clip");

        let mut controlled = project.clone();
        controlled.tracks[0].clips[0].control_events = vec![crate::model::MidiControlPoint {
            channel: None,
            id: 42_424,
            tick: 0,
            kind: crate::model::MidiControlKind::ControlChange(64),
            value: 127,
        }];
        assert_eq!(describe_change(&project, &controlled), "Edit Controllers");

        // A real comp changes notes AND takes: the take change wins.
        let mut comped = project.clone();
        comped.tracks[0].clips[0].takes = vec![crate::model::MidiTake {
            name: "Take 2".to_owned(),
            notes: Vec::new(),
            control_events: Vec::new(),
        }];
        comped.tracks[0].clips[0].active_take = 0;
        comped.tracks[0].clips[0].notes.clear();
        assert_eq!(describe_change(&project, &comped), "Comp Take");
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

        // Undoing reverts directly to initial volume.
        let reverted = history.undo(&project).unwrap();
        assert_eq!(reverted.tracks[0].volume, 1.0);
    }
}
