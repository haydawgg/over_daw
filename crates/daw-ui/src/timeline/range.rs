//! Range tool: select a span of time on one or more tracks, then clear,
//! cut, copy, duplicate, loop or time-edit exactly that span. Clips crossing the range
//! edges are cut so the music outside stays put.

use super::*;
use crate::clipboard::{self, ClipboardItem};
use daw_core::RangePiece;

/// What a drag on the arrangement lanes does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum EditMode {
    /// Drag clips; drag empty space for a marquee.
    #[default]
    Clips,
    /// Drag anywhere to select a span of time across tracks.
    Range,
}

/// A selected span of time on a set of tracks (in arrangement order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TimeRange {
    pub start: u64,
    pub end: u64,
    pub tracks: Vec<u64>,
}

/// Range drag in progress: where it began.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RangeDrag {
    anchor_tick: u64,
    anchor_track: u64,
}

impl TimelineView {
    /// The selected range when the Range tool is active and the span is not empty.
    pub(crate) fn active_range(&self) -> Option<&TimeRange> {
        (self.edit_mode == EditMode::Range)
            .then_some(self.range.as_ref())
            .flatten()
            .filter(|r| r.start < r.end && !r.tracks.is_empty())
    }

    /// Every arrangement Paste uses the range's top row and exact start
    /// when one is highlighted, independently of the drag direction,
    /// selected clip, selected track and playhead.
    pub(super) fn range_paste_destination(&self, project: &Project) -> Option<(u64, u64)> {
        let range = self.active_range()?;
        project
            .tracks
            .iter()
            .find(|t| range.tracks.contains(&t.id))
            .map(|t| (t.id, range.start))
    }

    pub(super) fn paste_destination(
        &self,
        project: &Project,
        fallback: Option<(u64, u64)>,
    ) -> Option<(u64, u64)> {
        if self.active_range().is_some() {
            self.range_paste_destination(project)
        } else {
            fallback
        }
    }

    /// Clears the range (Esc). Returns whether there was one.
    pub(crate) fn clear_range_selection(&mut self) -> bool {
        self.range_drag = None;
        self.range.take().is_some()
    }

    pub(crate) fn set_edit_mode(&mut self, mode: EditMode) {
        if mode != self.edit_mode {
            self.edit_mode = mode;
            self.clear_range_selection();
            if mode == EditMode::Range {
                self.selection.clear();
            }
        }
    }

    /// Starts a range drag on `track_id` at `tick` (Range tool, lane drag).
    pub(super) fn begin_range(&mut self, track_id: u64, tick: u64) {
        self.range_drag = Some(RangeDrag {
            anchor_tick: tick,
            anchor_track: track_id,
        });
        self.range = Some(TimeRange {
            start: tick,
            end: tick,
            tracks: vec![track_id],
        });
        self.selection.clear();
    }

    /// Follows the pointer while a range drag is active, then finishes it
    /// on release. `lanes` are the visible lanes in arrangement order.
    pub(super) fn update_range_drag(
        &mut self,
        ui: &egui::Ui,
        project: &Project,
        lanes: &[(u64, egui::Rect, egui::Rect)],
        px_per_tick: f32,
        out: &mut TimelineOutput,
    ) {
        let Some(drag) = self.range_drag else {
            return;
        };
        let (down, pos) = ui.input(|i| (i.pointer.primary_down(), i.pointer.latest_pos()));
        if let (Some(pos), Some(first)) = (pos, lanes.first()) {
            let meter = project.signature_map();
            let tick = meter.snap(pointer_tick(pos, first.1, px_per_tick), self.snap);
            let anchor = lanes.iter().position(|l| l.0 == drag.anchor_track);
            let current = lanes
                .iter()
                .position(|l| pos.y < l.1.bottom())
                .unwrap_or(lanes.len() - 1);
            let dragged: Vec<u64> = match anchor {
                Some(anchor) => {
                    let (lo, hi) = (anchor.min(current), anchor.max(current));
                    lanes[lo..=hi].iter().map(|l| l.0).collect()
                }
                None => vec![drag.anchor_track],
            };
            // Linked takes move together: the range covers every track in
            // an Edit group it touches, so the overlay shows exactly what
            // Delete, Cut and Copy will act on.
            let tracks = with_edit_groups(project, &dragged);
            self.range = Some(TimeRange {
                start: drag.anchor_tick.min(tick),
                end: drag.anchor_tick.max(tick),
                tracks,
            });
        }
        if !down {
            self.range_drag = None;
            match self.range.as_ref() {
                Some(range) if range.start < range.end => {
                    let meter = project.signature_map();
                    out.status = Some(format!(
                        "Range {} to {} on {} · Delete clears · Ctrl/⌘+C copies · Ctrl/⌘+D duplicates · Esc cancels",
                        meter.position(range.start),
                        meter.position(range.end),
                        clipboard::count_label(range.tracks.len(), "track"),
                    ));
                }
                _ => self.range = None,
            }
        }
    }

    /// Paints the range over the lanes it covers.
    pub(super) fn paint_range(
        &self,
        ui: &egui::Ui,
        lanes: &[(u64, egui::Rect, egui::Rect)],
        px_per_tick: f32,
    ) {
        let Some(range) = self
            .range
            .as_ref()
            .filter(|_| self.edit_mode == EditMode::Range)
        else {
            return;
        };
        for (track_id, lane, visible) in lanes {
            if !range.tracks.contains(track_id) {
                continue;
            }
            let rect = egui::Rect::from_min_max(
                egui::pos2(lane.left() + range.start as f32 * px_per_tick, lane.top()),
                egui::pos2(
                    (lane.left() + range.end as f32 * px_per_tick)
                        .max(lane.left() + range.start as f32 * px_per_tick + 1.0),
                    lane.bottom(),
                ),
            );
            let painter = ui.painter_at(*visible);
            painter.rect_filled(rect, 0.0, theme::role::accent().gamma_multiply(0.18));
            painter.rect_stroke(
                rect,
                0.0,
                egui::Stroke::new(1.0, theme::role::accent().gamma_multiply(0.8)),
                egui::StrokeKind::Inside,
            );
        }
    }

    /// Clear, cut, copy, duplicate and loop for the active range. Returns `None` when
    /// the action is not a range edit (so the clip version runs instead).
    pub(super) fn apply_range_action(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        action: &ClipAction,
        selected_clip: &mut Option<SelectedClip>,
        out: &mut TimelineOutput,
    ) -> Option<()> {
        let range = self.active_range()?.clone();
        match action {
            ClipAction::Copy | ClipAction::Cut | ClipAction::Delete => {}
            ClipAction::Duplicate => {
                match duplicate_range(project, &range, self.auto_follow) {
                    Ok((copies, end)) => {
                        mark_group_edit(out, &copies);
                        out.sequence_dirty |= self.auto_follow;
                        // Keep range mode and advance the selection by exactly
                        // its original length, not by the bounds of its clips.
                        self.range = Some(TimeRange {
                            start: range.end,
                            end,
                            tracks: with_edit_groups(project, &range.tracks),
                        });
                        self.selection.clear();
                        *selected_clip = None;
                        out.status = Some("Duplicated the range".to_owned());
                    }
                    Err(reason) => out.status = Some(reason.into()),
                }
                return Some(());
            }
            ClipAction::LoopSelection => {
                project.transport.loop_region.start_tick = range.start;
                project.transport.loop_region.end_tick = range.end;
                project.transport.loop_region.enabled = true;
                out.loop_changed = true;
                out.discrete_edited = true;
                out.status = Some("Looped the range".to_owned());
                return Some(());
            }
            _ => return None,
        }
        if !matches!(action, ClipAction::Delete) {
            let Some(item) = range_clipboard(project, &range) else {
                out.status = Some("The range holds no clips to copy".to_owned());
                return Some(());
            };
            clipboard::store(ui.ctx(), item);
        }
        if matches!(action, ClipAction::Copy) {
            out.status = Some("Copied the range".to_owned());
            return Some(());
        }
        if project.clear_range(&range.tracks, range.start, range.end) {
            out.sequence_dirty = true;
            out.audio_clips_dirty = true;
            out.discrete_edited = true;
            *selected_clip = None;
            self.selection.clear();
            out.status = Some(
                if matches!(action, ClipAction::Cut) {
                    "Cut the range"
                } else {
                    "Cleared the range"
                }
                .to_owned(),
            );
        } else {
            out.status = Some("The range holds no clips".to_owned());
        }
        Some(())
    }
}

/// The range tracks plus every track that shares an Edit group with one of
/// them, in arrangement order, so linked takes stay aligned (as clip edits do).
pub(super) fn with_edit_groups(project: &Project, tracks: &[u64]) -> Vec<u64> {
    let groups: Vec<u8> = tracks
        .iter()
        .filter_map(|id| project.track(*id))
        .map(|t| t.edit_group)
        .filter(|&g| g != 0)
        .collect();
    project
        .tracks
        .iter()
        .filter(|t| tracks.contains(&t.id) || groups.contains(&t.edit_group))
        .map(|t| t.id)
        .collect()
}

/// The clip pieces inside `range`, laid out relative to the range's start
/// and its top track so a paste reproduces the gaps too.
pub(super) fn range_clipboard(project: &Project, range: &TimeRange) -> Option<ClipboardItem> {
    let mut scratch = project.clone();
    let pieces = scratch.split_range(&range.tracks, range.start, range.end);
    range_item_from_pieces(&scratch, range, &pieces)
}

fn range_item_from_pieces(
    scratch: &Project,
    range: &TimeRange,
    pieces: &[RangePiece],
) -> Option<ClipboardItem> {
    let refs: Vec<_> = pieces
        .iter()
        .map(|piece| match *piece {
            RangePiece::Midi { track_id, clip_id } => (track_id, SelectedClip::Midi(clip_id)),
            RangePiece::Audio { track_id, clip_id } => (track_id, SelectedClip::Audio(clip_id)),
        })
        .collect();
    let mut item = ClipboardItem::from_clips(scratch, &refs)?;
    let index = |id: u64| scratch.tracks.iter().position(|t| t.id == id);
    let top_range = range.tracks.iter().filter_map(|&id| index(id)).min()?;
    let top_piece = refs.iter().filter_map(|&(id, _)| index(id)).min()?;
    let first_piece = refs
        .iter()
        .filter_map(|&(t, c)| c.bounds(scratch, t))
        .map(|(start, _)| start)
        .min()?;
    if let ClipboardItem::Clips(clips) = &mut item {
        for clip in clips {
            clip.track_offset += top_piece.saturating_sub(top_range);
            clip.start_offset += first_piece.saturating_sub(range.start);
        }
    }
    Some(item)
}

/// Non-rippling phrase copy. Reserve rests as well as clips, match the
/// repeat gesture's collision policy, and stage all work on snapshots.
fn duplicate_range(
    project: &mut Project,
    range: &TimeRange,
    follow: bool,
) -> Result<(Vec<ClipRef>, u64), &'static str> {
    let len = range
        .end
        .checked_sub(range.start)
        .filter(|&n| n > 0)
        .ok_or("Select a longer range")?;
    let delta = i64::try_from(len).map_err(|_| "Range is too long to duplicate")?;
    let end = range
        .end
        .checked_add(len)
        .ok_or("Copy would extend past the timeline")?;
    let tracks = with_edit_groups(project, &range.tracks);
    // An undo or track edit can invalidate an earlier selection.
    if range.tracks.iter().any(|&id| project.track(id).is_none()) {
        return Err("Select the range again");
    }
    let range = TimeRange {
        tracks,
        ..range.clone()
    };
    let top = *range.tracks.first().ok_or("Select the range again")?;
    let intersects = |start, end, a, b| start < b && end > a;
    for &id in &range.tracks {
        let track = project.track(id).ok_or("Select the range again")?;
        // A return/bus without clips is a valid gap, but a frozen track
        // would silently omit material from the duplicate.
        if track.is_frozen() {
            return Err("Unfreeze every track in the range before duplicating");
        }
        if track.clips.iter().any(|c| {
            intersects(
                c.start_tick,
                c.start_tick.saturating_add(c.length_ticks),
                range.end,
                end,
            )
        }) || track
            .audio_clips
            .iter()
            .any(|c| intersects(c.start_tick, c.end_tick(), range.end, end))
        {
            return Err("Destination occupied · clear space first");
        }
        if follow && project.copied_automation_conflicts(id, range.start, range.end, delta) {
            return Err(
                "Duplicate would overwrite automation. Clear space or turn off Automation Follow.",
            );
        }
        // Splitting pathological loops may clamp their length. Never
        // duplicate a shortened or incomplete phrase without saying so.
        if track.clips.iter().any(|c| {
            c.looped
                && intersects(
                    c.start_tick,
                    c.start_tick.saturating_add(c.length_ticks),
                    range.start,
                    range.end,
                )
                && c.length_ticks
                    > c.loop_cycle_ticks()
                        .saturating_mul(daw_core::MAX_LOOP_ITERATIONS_PER_CLIP)
        }) || track.audio_clips.iter().any(|c| {
            c.looped
                && intersects(c.start_tick, c.end_tick(), range.start, range.end)
                && c.length_ticks
                    > c.loop_cycle_ticks()
                        .saturating_mul(daw_core::MAX_LOOP_ITERATIONS_PER_CLIP)
        }) {
            return Err("Range contains a loop beyond the playback budget");
        }
    }
    let mut scratch = project.clone();
    let pieces = scratch.split_range(&range.tracks, range.start, range.end);
    for &id in &range.tracks {
        let track = scratch.track(id).ok_or("Select the range again")?;
        let crosses = |start, end| {
            [range.start, range.end]
                .into_iter()
                .any(|edge| start < edge && edge < end)
        };
        if track
            .clips
            .iter()
            .any(|c| crosses(c.start_tick, c.start_tick.saturating_add(c.length_ticks)))
            || track
                .audio_clips
                .iter()
                .any(|c| crosses(c.start_tick, c.end_tick()))
        {
            return Err("Could not slice every clip in the range");
        }
    }
    let Some(ClipboardItem::Clips(copied)) = range_item_from_pieces(&scratch, &range, &pieces)
    else {
        return Err("The range holds no clips to duplicate");
    };
    // Slicing a step pattern keeps the rendered MIDI. Its old grid is
    // no longer an accurate editable representation; keep the grid for
    // complete unsliced patterns only.
    let mut copied = copied;
    let top_index = project
        .tracks
        .iter()
        .position(|t| t.id == top)
        .ok_or("Select the range again")?;
    for entry in &mut copied {
        if let clipboard::CopiedClipData::Midi(clip) = &mut entry.data
            && clip.pattern.is_some()
            && !clip.pattern_in_sync()
            && project
                .tracks
                .get(top_index + entry.track_offset)
                .and_then(|t| t.clips.iter().find(|c| c.id == clip.id))
                .is_none_or(|original| {
                    original.start_tick != clip.start_tick
                        || original.length_ticks != clip.length_ticks
                })
        {
            clip.pattern = None;
        }
    }
    let mut trial = project.clone();
    let copies = clipboard::paste_clips_exact(&mut trial, top, range.end, &copied)?;
    for (&(id, clip), entry) in copies.iter().zip(&copied) {
        let source_len = match &entry.data {
            clipboard::CopiedClipData::Midi(c) => c.length_ticks,
            clipboard::CopiedClipData::Audio(c) => c.length_ticks,
        };
        if clip.bounds(&trial, id)
            != range
                .end
                .checked_add(entry.start_offset)
                .map(|start| (start, source_len))
        {
            return Err(clipboard::REPEAT_TEMPO_MISMATCH);
        }
    }
    if follow {
        for &id in &range.tracks {
            trial.duplicate_automation_in_span(id, id, range.start, range.end, delta);
        }
    }
    trial
        .validate_loop_budgets()
        .map_err(|_| "Duplicate exceeds the playback budget")?;
    *project = trial;
    Ok((copies, end))
}

#[cfg(test)]
mod range_duplicate_tests {
    use super::*;

    #[test]
    fn duplicate_refuses_right_edge_crossing_and_preserves_later_clips_in_the_rest() {
        let mut p = crate::empty_project();
        let a = p.tracks[0].id;
        let b = p.add_track("B").unwrap();
        let range = TimeRange {
            start: 1000,
            end: 5000,
            tracks: vec![a, b],
        };
        p.add_clip(a, "First", 1000, 960).unwrap();
        let crossing = p.add_clip(b, "Boundary", 4750, 500).unwrap();
        let before = p.clone();
        assert!(
            duplicate_range(&mut p, &range, false)
                .unwrap_err()
                .contains("occupied")
        );
        assert_eq!(p, before);
        p.delete_clip(b, crossing);
        p.add_clip(b, "Later", 8700, 200).unwrap();
        let before = p.clone();
        assert!(
            duplicate_range(&mut p, &range, false)
                .unwrap_err()
                .contains("occupied")
        );
        assert_eq!(p, before);
    }

    #[test]
    fn duplicate_follows_automation_across_a_gap_or_refuses_conflicts_atomically() {
        let mut p = crate::empty_project();
        let t = p.tracks[0].id;
        p.add_clip(t, "Empty clip", 1000, 500).unwrap();
        let lane = &mut p.track_mut(t).unwrap().volume_automation;
        lane.enabled = true;
        lane.insert_point(1000, 0.2);
        lane.insert_point(2200, 0.7); // a point in the gap outside the clip
        let range = TimeRange {
            start: 1000,
            end: 3000,
            tracks: vec![t],
        };
        let before = p.clone();
        duplicate_range(&mut p, &range, true).unwrap();
        assert_eq!(
            p.track(t)
                .unwrap()
                .volume_automation
                .points
                .iter()
                .map(|p| (p.tick, p.value))
                .collect::<Vec<_>>(),
            // The original phrase holds 0.7 to its end, then the copy starts.
            [
                (1000, 0.2),
                (2200, 0.7),
                (2999, 0.7),
                (3000, 0.2),
                (4200, 0.7)
            ]
        );
        p = before;
        p.track_mut(t)
            .unwrap()
            .volume_automation
            .insert_point(4700, 1.0);
        let occupied = p.clone();
        assert!(
            duplicate_range(&mut p, &range, true)
                .unwrap_err()
                .contains("overwrite automation")
        );
        assert_eq!(p, occupied);
        duplicate_range(&mut p, &range, false).unwrap();
        assert_eq!(
            p.track(t).unwrap().volume_automation,
            occupied.track(t).unwrap().volume_automation
        );
    }

    #[test]
    fn duplicate_cropped_fixed_time_audio_keeps_source_window_offsets_takes_and_fades() {
        let mut p = crate::empty_project();
        let a = p.tracks[0].id;
        let id = p
            .add_audio_clip(a, "Recorded", "silent.wav", 0, 3840)
            .unwrap();
        let tempo = p.tempo_map();
        let c = p.audio_clip_mut(a, id).unwrap();
        c.offset_secs = 1.0;
        c.source_window_secs = Some(tempo.tick_to_seconds(3840));
        c.fade_in_ticks = 120;
        c.fade_out_ticks = 240;
        c.gain = 0.5;
        c.takes = vec![
            daw_core::AudioTake {
                recording_gaps: Vec::new(),
                recording_errors: 0,
                name: "One".into(),
                file_path: "silent.wav".into(),
                offset_secs: 1.,
            },
            daw_core::AudioTake {
                recording_gaps: Vec::new(),
                recording_errors: 0,
                name: "Two".into(),
                file_path: "other.wav".into(),
                offset_secs: 5.,
            },
        ];
        c.recording_gaps = vec![(1.3, 1.5)];
        let before = p.clone();
        let range = TimeRange {
            start: 960,
            end: 4800,
            tracks: vec![a],
        };
        let (copies, end) = duplicate_range(&mut p, &range, false).unwrap();
        assert_eq!(end, 8640);
        assert_eq!(p.audio_clip(a, id), before.audio_clip(a, id));
        let (row, SelectedClip::Audio(copy)) = copies[0] else {
            panic!("audio copy")
        };
        assert_eq!(row, a);
        assert_ne!(id, copy);
        let actual = p.audio_clip(a, copy).unwrap();
        let slip = tempo.tick_to_seconds(960);
        assert_eq!(actual.start_tick, 4800);
        assert_eq!(actual.length_ticks, 2880);
        assert!((actual.offset_secs - (1.0 + slip)).abs() < 1e-8);
        assert!(
            (actual.source_window_secs.unwrap() - (tempo.tick_to_seconds(3840) - slip)).abs()
                < 1e-8
        );
        assert_eq!(actual.fade_in_ticks, 0);
        assert_eq!(actual.fade_out_ticks, 240);
        assert_eq!(actual.gain, 0.5);
        assert_eq!(actual.takes.len(), 2);
        assert!((actual.takes[1].offset_secs - (5. + slip)).abs() < 1e-8);
        assert_eq!(
            actual.recording_gaps,
            before.audio_clip(a, id).unwrap().recording_gaps
        );
    }

    #[test]
    fn duplicate_does_not_retime_fixed_time_audio_across_a_tempo_change() {
        let mut p = crate::empty_project();
        let t = p.tracks[0].id;
        p.add_audio_clip(t, "Take", "silent.wav", 0, 960).unwrap();
        p.tempo_points.push(daw_core::TempoPoint {
            tick: 1920,
            bpm: 60.0,
        });
        let before = p.clone();
        let range = TimeRange {
            start: 0,
            end: 1920,
            tracks: vec![t],
        };
        assert_eq!(
            duplicate_range(&mut p, &range, false).unwrap_err(),
            clipboard::REPEAT_TEMPO_MISMATCH
        );
        assert_eq!(p, before);
    }
}
