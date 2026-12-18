//! Range tool: select a span of time on one or more tracks, then clear,
//! cut, copy, loop or time-edit exactly that span. Clips crossing the range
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
                        "Range {} to {} on {} · Delete clears · Ctrl/⌘+C copies · Esc cancels",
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
            painter.rect_filled(rect, 0.0, theme::role::ACCENT.gamma_multiply(0.18));
            painter.rect_stroke(
                rect,
                0.0,
                egui::Stroke::new(1.0, theme::role::ACCENT.gamma_multiply(0.8)),
                egui::StrokeKind::Inside,
            );
        }
    }

    /// Clear, cut, copy and loop for the active range. Returns `None` when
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
    let refs: Vec<_> = pieces
        .iter()
        .map(|piece| match *piece {
            RangePiece::Midi { track_id, clip_id } => (track_id, SelectedClip::Midi(clip_id)),
            RangePiece::Audio { track_id, clip_id } => (track_id, SelectedClip::Audio(clip_id)),
        })
        .collect();
    let mut item = ClipboardItem::from_clips(&scratch, &refs)?;
    let index = |id: u64| scratch.tracks.iter().position(|t| t.id == id);
    let top_range = range.tracks.iter().filter_map(|&id| index(id)).min()?;
    let top_piece = refs.iter().filter_map(|&(id, _)| index(id)).min()?;
    let first_piece = refs
        .iter()
        .filter_map(|&(t, c)| c.bounds(&scratch, t))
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
