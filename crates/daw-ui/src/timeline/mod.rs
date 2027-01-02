//! Arrangement timeline view rendered with `egui::Painter`.
//!
//! Pins the bar/beat ruler above vertical scrolling, displays the loop bracket,
//! track gutter (Mute/Solo/Delete/+ Track), MIDI & audio clip blocks with previews,
//! and click/drag/resize/delete interactions.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use daw_core::{Command, GridDivision, MAX_TRACKS, Project};
use daw_engine::AudioBufferCache;
use eframe::egui;

use crate::clipboard::{self, ClipRef, ClipboardItem};
use crate::tempo_lane::{self, TempoLane};
use crate::theme::{self, Button, Icon, Kind, OnStyle, role};
use crate::{CommandId as Id, EditorFocus, SelectedClip};

mod actions;
mod automation;
mod canvas;
mod drag;
mod geometry;
mod linked;
pub(crate) use drag::SlipMember;
use linked::*;
pub(crate) use linked::{
    LINK_WARNING, fade_linked, members as linked_audio_members, slip_linked, slip_members,
};
mod gutter;
mod menus;
mod navigation;
mod paint;
mod punch;
mod range;
pub(crate) use range::{EditMode, TimeRange};
mod repeat;
mod ruler;
mod sections;
pub(crate) use gutter::normalize_folder;
#[cfg(test)]
pub(crate) use sections::SECTIONS_HEIGHT;
pub(crate) use sections::{bar_span, section_color, sections_lane_height};
#[cfg(test)]
mod tests;
mod versions;
mod view;

use actions::*;
use automation::*;
use drag::*;
use geometry::*;
use menus::*;
pub(crate) use paint::draw_waveform;
use paint::*;

/// Include the empty bars at the end of the ruler when navigating.
pub(crate) fn canvas_bars(display_bars: u32) -> u32 {
    display_bars.saturating_add(2).max(8)
}

pub(crate) const TRACK_ROW_HEIGHT: f32 = 56.0;
/// Space around the buttons at the right end of the header column.
const HEADER_INSET: f32 = 4.0;
/// Small, medium (default), and large track rows.
const ROW_HEIGHTS: [f32; 3] = [40.0, TRACK_ROW_HEIGHT, 88.0];
/// The Add Track button under the last row, with the space above it.
const ADD_TRACK_HEIGHT: f32 = 30.0;
/// Rows sized to fit never get smaller than one line of buttons.
const MIN_FIT_ROW_HEIGHT: f32 = 28.0;

/// Result returned from [`TimelineView::ui`] so the host can dispatch audio updates cleanly.
#[derive(Debug, Default)]
pub struct TimelineOutput {
    pub new_pattern: bool,
    /// "Add > Drum Track": a new Drums track with a step pattern.
    pub new_drum_track: bool,
    pub new_audio_track: bool,
    pub sequence_dirty: bool,
    pub audio_clips_dirty: bool,
    pub open_audio_import_modal: bool,
    pub seek_tick: Option<u64>,
    pub commands: Vec<Command>,
    pub deleted_track_id: Option<u64>,
    /// Track to copy below itself (main runs it so plug-ins and the engine follow).
    pub duplicate_track_id: Option<u64>,
    /// Track whose sound to save as a track template.
    pub save_template_track_id: Option<u64>,
    /// Track template file to add as a new track.
    pub add_template: Option<std::path::PathBuf>,
    /// The template menu opened: re-read the templates folder.
    pub refresh_templates: bool,
    pub track_render_action: Option<crate::track_render::TrackRenderAction>,
    pub gesture_active: bool,
    pub discrete_edited: bool,
    pub open_clip_editor: bool,
    pub edit_tick: Option<u64>,
    pub relink_path: Option<std::path::PathBuf>,
    /// A single-clip command bound to the right-click target.
    pub audio_command: Option<(Id, u64, u64)>,
    /// Offline edit to run on these `(track, audio clip)` pairs.
    pub clip_process: Option<(crate::clip_process::ClipProcess, Vec<(u64, u64)>)>,
    pub loop_changed: bool,
    pub tempo_changed: bool,
    pub meter_changed: bool,
    /// Section edits (insert silence / delete / duplicate time) shifted
    /// tempo points, frozen clips and every track: the host must resync
    /// tempo map, tracks, CLAP mounts, sequence and audio schedule together.
    pub full_engine_sync: bool,
    /// Short confirmation for the status bar (e.g. "Copied clip “Verse”").
    pub status: Option<String>,
}

/// Live automation writing mode: the global toolbar default, which tracks
/// (and the master bus) may override with a persisted per-track mode.
pub(crate) type AutoWriteMode = daw_core::AutomationMode;

/// Which track parameter an automation lane edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AutoParam {
    Volume,
    Pan,
    /// Stable `return_id` key into the track's `send_automation`.
    Send {
        return_id: u64,
    },
    /// Stable `(slot, param_id)` key into the track's `param_automation`
    /// (never a vector index, so removing an earlier lane or swapping a
    /// plug-in cannot silently retarget this open lane).
    Plugin {
        slot: u8,
        param_id: u32,
    },
}

/// Where an automation lane lives: a track or the master bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LaneTarget {
    Track(u64),
    Master,
}

impl LaneTarget {
    fn id(self) -> u64 {
        match self {
            Self::Track(id) => id,
            Self::Master => daw_core::MASTER_BUS_ID,
        }
    }
}

/// Height of one expandable automation sub-lane row.
pub(crate) const AUTO_LANE_HEIGHT: f32 = 44.0;
/// Height of one vertical take sub-lane row.
const TAKE_LANE_HEIGHT: f32 = 34.0;

/// A Ctrl+wheel zoom easing toward `target` pixels per beat while `anchor_tick`
/// stays under the pointer at `local_x` points from the lanes' left edge.
#[derive(Debug, Clone, Copy)]
struct ZoomGlide {
    target: f32,
    anchor_tick: f32,
    local_x: f32,
    /// The zoom this glide last set; anything else changing it cancels the glide.
    applied: f32,
}

/// An automation point or segment being dragged.
#[derive(Debug, Clone, Copy, PartialEq)]
struct AutoDrag {
    track_id: u64,
    param: AutoParam,
    index: usize,
    /// Alt+drag on a segment bends it: `(curve at the press, pointer y at the press)`.
    bend: Option<(f32, f32)>,
}

/// Interactive Arrangement View state.
pub struct TimelineView {
    pub(crate) review_clips: std::collections::HashSet<(u64, u64)>,
    pub(crate) can_add_pattern: bool,
    pub pixels_per_beat: f32,
    pub snap: GridDivision,
    drag: TimelineDrag,
    /// Every clip a slip drag moves (the grabbed clip first, then its linked
    /// Edit-group partners) with its source offset and warp markers at drag
    /// start. Each frame is recomputed from these, so drag reversals stay
    /// lossless and linked takes slip together.
    slip_members: Vec<SlipMember>,
    last_ruler_seek: Option<u64>,
    revealed_track: Option<(u64, f32)>,
    menu_clip: Option<(u64, SelectedClip)>,
    /// Empty-lane right-click target: `(track_id, snapped tick)`.
    menu_lane: Option<(u64, u64)>,
    /// Every selected clip. Always contains the primary selection (the clip the piano
    /// roll edits) when there is one.
    pub(crate) selection: Vec<ClipRef>,
    /// Selection snapshot at marquee-drag start (Shift/Ctrl adds to it).
    marquee_base: Vec<ClipRef>,
    /// Take-pill rects from the previous frame (click targets), and the
    /// rects being collected for the next frame while painting.
    pub(crate) take_pill_rects: Vec<(u64, SelectedClip, egui::Rect)>,
    take_pill_rects_next: Vec<(u64, SelectedClip, egui::Rect)>,
    /// Open take-switcher menu for this clip, if any.
    take_menu: Option<(u64, SelectedClip)>,
    versions: versions::Versions,
    /// Tracks showing an automation lane over their clips, and which parameter.
    pub(crate) automation_lanes: HashMap<u64, Vec<AutoParam>>,
    /// Master automation sub-lane section under the tracks.
    pub(crate) show_master_automation: bool,
    pub(crate) master_auto_lanes: Vec<AutoParam>,
    /// Group track ids whose member tracks are folded away (folder view).
    pub(crate) folded_folders: HashSet<String>,
    pub(crate) collapsed_groups: HashSet<u64>,
    /// Track ids whose clip take-lanes are expanded vertically.
    pub(crate) expanded_takes: HashSet<u64>,
    /// Contextual hint for the status bar, set while hovering a clip.
    pub(crate) hover_hint: Option<&'static str>,
    pub(crate) tempo_lane: TempoLane,
    auto_drag: Option<AutoDrag>,
    /// Automation right-click target: `(track_id, lane param, point index)`.
    auto_menu: Option<(u64, AutoParam, Option<usize>)>,
    /// Inline track rename: `(track_id, draft name, focus already requested)`.
    renaming: Option<(u64, String, bool)>,
    /// Inline clip rename: `(track_id, clip, draft name, focus already requested)`.
    clip_renaming: Option<(u64, SelectedClip, String, bool)>,
    /// Current peak level per track id (linear), drawn as a meter on each header.
    pub track_levels: HashMap<u64, f32>,
    /// Saved track templates offered by the "From template" menu (kept
    /// current by the app; see `track_templates`).
    pub track_templates: Vec<crate::track_templates::TemplateEntry>,
    /// Index into [`ROW_HEIGHTS`], unless the rows fit the view.
    row_height_index: usize,
    /// Rows shrink from the medium size until every track is in view.
    pub(crate) fit_rows: bool,
    /// The row height that fits, worked out as the tracks are drawn.
    fit_row_height: f32,
    /// Track whose header is being dragged to a new position.
    track_drag: Option<u64>,
    /// Clips (drag clips, marquee) or Range (select a span of time).
    pub(crate) edit_mode: EditMode,
    /// The Range tool's selection.
    pub(crate) range: Option<TimeRange>,
    range_drag: Option<range::RangeDrag>,
    /// The track whose take lane is being swiped, and the tick it was pressed at.
    take_swipe: Option<(u64, u64)>,
    /// Track whose bottom edge is being dragged to resize its row:
    /// `(track id, row height when the drag began)`.
    height_drag: Option<(u64, f32)>,
    /// Inline marker rename: `(marker_id, draft, focus already requested)`.
    marker_renaming: Option<(u64, String, bool)>,
    // All three refer to the marker that starts the section.
    selected_section: Option<u64>,
    section_drag: Option<u64>,
    section_menu: Option<u64>,
    /// Ruler right-click target: `(marker under the pointer, snapped tick)`.
    ruler_menu: (Option<u64>, u64),
    pub(crate) file_drop_target: Option<(u64, u64)>,
    /// A sample-browser file drag is in flight (set by the app shell before
    /// the timeline draws, so drop lanes highlight during the drag).
    pub(crate) browser_file_dragging: bool,
    /// Pointer is below the last track lane: dropping imports onto a new
    /// track created at this snapped tick.
    pub(crate) file_drop_new_track_tick: Option<u64>,
    pub(crate) viewport_ticks: Option<(u64, u64)>,
    pub(crate) follow_playhead: bool,
    /// Automation points move/duplicate/delete along with their clips.
    pub(crate) auto_follow: bool,
    /// Live automation writing mode for fader/pan/plug-in drags while playing.
    pub auto_write_mode: AutoWriteMode,
    /// The Cue Desk docked beside the arrangement, opened from the
    /// Sections lane header.
    pub(crate) cue_panel_open: bool,
    /// Mirrored from the app: Perform keeps zoom and Follow, not edit tools.
    pub(crate) performing: bool,
    /// Touch release: how long the value glides back to the lane's
    /// underlying (or the control's pre-gesture) value, in milliseconds.
    /// `0` jumps back immediately.
    pub touch_return_ms: f32,
    pub(crate) fit_starter: bool,
    pending_scroll_tick: Option<u64>,
    /// Lanes + ruler viewport, its left edge, and horizontal scroll from the previous
    /// frame, used to keep the tick under the mouse fixed while Ctrl+wheel zooming.
    zoom_anchor: Option<(egui::Rect, f32, f32)>,
    /// Follow-playhead page turn in flight: from and to (left-edge tick) and start time.
    follow_scroll: Option<(f64, f64, f64)>,
    /// Ctrl+wheel zoom easing toward its target, keeping one tick under the mouse.
    zoom_glide: Option<ZoomGlide>,
    /// Gaps that Strip Silence would remove, shaded over their clip.
    pub(crate) strip_preview: Option<StripPreview>,
    /// First track header's rect from the last frame (test positioning).
    #[cfg(test)]
    pub(crate) last_track_header_rect: Option<egui::Rect>,
    /// Per-track header rects from the last frame (test positioning).
    #[cfg(test)]
    pub(crate) last_track_header_rects: Vec<(u64, egui::Rect)>,
    /// Per-track lane rects from the last frame (test positioning).
    #[cfg(test)]
    pub(crate) last_lane_rects: Vec<(u64, egui::Rect)>,
    /// The track list's scroll viewport and the bottom of the space the
    /// arrangement was given, from the last frame (layout tests).
    #[cfg(test)]
    pub(crate) last_tracks_viewport: (egui::Rect, f32),
    /// Left edge of the ruler, sections and tempo rows, each beside the left
    /// edge of the lanes they sit above (layout tests).
    #[cfg(test)]
    pub(crate) last_bar_one: Vec<(f32, f32)>,
    /// Visible track headers drawn this frame: drop targets for browser
    /// plug-ins and templates. The app clears these each frame.
    pub(crate) header_drop_rects: Vec<(u64, egui::Rect)>,
    /// The "+ Add Track" row: instruments and templates dropped here make a new track.
    pub(crate) add_track_drop_rect: Option<egui::Rect>,
}

/// The arrangement preview of a pending Strip Silence edit.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StripPreview {
    pub(crate) track_id: u64,
    pub(crate) clip_id: u64,
    /// Song-tick ranges that would be removed.
    pub(crate) removed: Vec<std::ops::Range<u64>>,
}

impl Default for TimelineView {
    fn default() -> Self {
        Self {
            review_clips: Default::default(),
            strip_preview: None,
            can_add_pattern: true,
            pixels_per_beat: 48.0,
            snap: GridDivision::Beat,
            drag: TimelineDrag::None,
            slip_members: Vec::new(),
            last_ruler_seek: None,
            revealed_track: None,
            menu_clip: None,
            menu_lane: None,
            selection: Vec::new(),
            marquee_base: Vec::new(),
            take_pill_rects: Vec::new(),
            take_pill_rects_next: Vec::new(),
            take_menu: None,
            versions: Default::default(),
            automation_lanes: HashMap::new(),
            show_master_automation: false,
            master_auto_lanes: vec![AutoParam::Volume],
            folded_folders: HashSet::new(),
            collapsed_groups: HashSet::new(),
            expanded_takes: HashSet::new(),
            hover_hint: None,
            tempo_lane: TempoLane::default(),
            auto_drag: None,
            auto_menu: None,
            renaming: None,
            clip_renaming: None,
            track_levels: HashMap::new(),
            track_templates: Vec::new(),
            row_height_index: 1,
            fit_rows: true,
            fit_row_height: TRACK_ROW_HEIGHT,
            track_drag: None,
            height_drag: None,
            edit_mode: EditMode::Clips,
            range: None,
            range_drag: None,
            take_swipe: None,
            marker_renaming: None,
            selected_section: None,
            section_drag: None,
            section_menu: None,
            ruler_menu: (None, 0),
            file_drop_target: None,
            browser_file_dragging: false,
            file_drop_new_track_tick: None,
            viewport_ticks: None,
            follow_playhead: false,
            auto_follow: true,
            auto_write_mode: AutoWriteMode::Read,
            cue_panel_open: false,
            performing: false,
            touch_return_ms: 0.0,
            fit_starter: false,
            pending_scroll_tick: None,
            zoom_anchor: None,
            follow_scroll: None,
            zoom_glide: None,
            #[cfg(test)]
            last_track_header_rect: None,
            #[cfg(test)]
            last_track_header_rects: Vec::new(),
            #[cfg(test)]
            last_lane_rects: Vec::new(),
            #[cfg(test)]
            last_tracks_viewport: (egui::Rect::NOTHING, 0.0),
            #[cfg(test)]
            last_bar_one: Vec::new(),
            header_drop_rects: Vec::new(),
            add_track_drop_rect: None,
        }
    }
}

impl TimelineView {
    pub fn is_renaming(&self) -> bool {
        self.renaming.is_some() || self.clip_renaming.is_some() || self.marker_renaming.is_some()
    }

    /// Clears per-track UI state (open automation lanes, active drags/menus) for a deleted track.
    pub(crate) fn clear_track_ui_state(&mut self, track_id: u64) {
        self.automation_lanes.remove(&track_id);
        if self.auto_drag.is_some_and(|d| d.track_id == track_id) {
            self.auto_drag = None;
        }
        if self.auto_menu.is_some_and(|(t, _, _)| t == track_id) {
            self.auto_menu = None;
        }
    }

    /// Closes one open automation lane on a track or the master bus.
    fn close_target_lane(&mut self, target: LaneTarget, param: AutoParam) {
        match target {
            LaneTarget::Track(track_id) => self.close_auto_lane(track_id, param),
            LaneTarget::Master => {
                self.master_auto_lanes.retain(|p| *p != param);
                if self.master_auto_lanes.is_empty() {
                    self.show_master_automation = false;
                }
            }
        }
    }

    /// Closes one open automation sub-lane on a track.
    pub(crate) fn close_auto_lane(&mut self, track_id: u64, param: AutoParam) {
        let mut remove_track = false;
        if let Some(params) = self.automation_lanes.get_mut(&track_id) {
            params.retain(|p| *p != param);
            remove_track = params.is_empty();
        }
        if remove_track {
            self.automation_lanes.remove(&track_id);
        }
    }

    /// Whether this track row is folded away inside a collapsed group.
    fn track_hidden(&self, project: &Project, idx: usize) -> bool {
        let folder = &project.tracks[idx].folder;
        self.folded_folders.iter().any(|parent| {
            folder == parent
                || folder
                    .strip_prefix(parent)
                    .is_some_and(|suffix| suffix.starts_with('/'))
        }) || project.tracks[idx].output_bus.is_some_and(|gid| {
            gid != project.tracks[idx].id && self.collapsed_groups.contains(&gid)
        })
    }

    /// Resets transient per-project UI state when opening or creating a project.
    pub(crate) fn reset_project_state(&mut self) {
        self.fit_starter = false;
        self.drag = TimelineDrag::None;
        self.last_ruler_seek = None;
        self.menu_clip = None;
        self.menu_lane = None;
        self.selection.clear();
        self.automation_lanes.clear();
        self.show_master_automation = false;
        self.master_auto_lanes = vec![AutoParam::Volume];
        self.collapsed_groups.clear();
        self.folded_folders.clear();
        self.expanded_takes.clear();
        self.versions.reset();
        self.auto_drag = None;
        self.auto_menu = None;
        self.renaming = None;
        self.clip_renaming = None;
        self.marker_renaming = None;
        self.selected_section = None;
        self.section_drag = None;
        self.section_menu = None;
        self.track_drag = None;
        self.height_drag = None;
        self.range = None;
        self.range_drag = None;
        self.take_swipe = None;
        self.tempo_lane = TempoLane::default();
    }

    /// Default height of a track row (lane and header): View zoom's row size.
    pub(crate) fn row_height(&self) -> f32 {
        if self.fit_rows {
            self.fit_row_height
        } else {
            ROW_HEIGHTS[self.row_height_index]
        }
    }

    /// The height `track`'s row asks for when the arrangement is sized to its
    /// tracks: rows that fit want the medium size.
    pub(crate) fn wanted_track_height(&self, track: &daw_core::Track) -> f32 {
        track.lane_height.unwrap_or(if self.fit_rows {
            TRACK_ROW_HEIGHT
        } else {
            self.row_height()
        })
    }

    /// Sizes the rows so that every track and Add Track fit in `room` points.
    /// Rows the user resized keep their height; open lanes keep theirs.
    fn fit_row_height_to(&mut self, project: &Project, room: f32) {
        if !self.fit_rows {
            return;
        }
        let mut fixed = ADD_TRACK_HEIGHT;
        let mut rows = 0_u32;
        for (idx, track) in project.tracks.iter().enumerate() {
            if self.track_hidden(project, idx) {
                continue;
            }
            match track.lane_height {
                Some(height) => fixed += height,
                None => rows += 1,
            }
            if track.is_frozen() {
                continue;
            }
            fixed +=
                self.automation_lanes.get(&track.id).map_or(0, Vec::len) as f32 * AUTO_LANE_HEIGHT;
            fixed += self.take_lanes_height(track);
        }
        if self.show_master_automation {
            rows += 1;
            fixed += self.master_auto_lanes.len() as f32 * AUTO_LANE_HEIGHT;
        }
        self.fit_row_height = ((room - fixed) / rows.max(1) as f32)
            .floor()
            .clamp(MIN_FIT_ROW_HEIGHT, TRACK_ROW_HEIGHT);
    }

    /// Opens or closes the take lanes of `track`.
    fn toggle_take_lanes(&mut self, track: u64) {
        if !self.expanded_takes.remove(&track) {
            self.expanded_takes.insert(track);
        }
    }

    /// Height of `track`'s take lanes and versions row while they are open.
    pub(crate) fn take_lanes_height(&self, track: &daw_core::Track) -> f32 {
        if self.expanded_takes.contains(&track.id) {
            versions::lanes_height(track)
        } else {
            0.0
        }
    }

    /// Height of `track`'s row: its own size if resized, else the default.
    pub(crate) fn track_height(&self, track: &daw_core::Track) -> f32 {
        track.lane_height.unwrap_or_else(|| self.row_height())
    }
}

/// Take lanes `track` shows when its takes are expanded.
fn take_rows(track: &daw_core::Track) -> usize {
    track
        .clips
        .iter()
        .map(|c| c.takes.len())
        .chain(track.audio_clips.iter().map(|c| c.takes.len()))
        .max()
        .filter(|&n| n > 1)
        .unwrap_or(0)
}

/// Appends a track named after its position, registers it with the engine, and
/// selects it.
fn add_track(
    project: &mut Project,
    out: &mut TimelineOutput,
    selected_track_id: &mut Option<u64>,
    selected_clip: &mut Option<SelectedClip>,
    editor_focus: &mut EditorFocus,
) {
    let (tid, cmd) = crate::append_track(project);
    out.commands.push(cmd);
    *selected_track_id = Some(tid);
    *selected_clip = None;
    *editor_focus = EditorFocus::Timeline;
    out.discrete_edited = true;
}

/// Marker flags and their guide lines.
const MARKER_COLOR: egui::Color32 = theme::role::MARKER;

/// Height of a clip's name strip (double-click it to rename).
const CLIP_HEADER_HEIGHT: f32 = 15.0;

/// Clip headers round only the top corners, matching the clip body's 4 px radius.
const CLIP_HEADER_RADIUS: egui::CornerRadius = egui::CornerRadius {
    nw: 4,
    ne: 4,
    sw: 0,
    se: 0,
};

/// Unselected lane background (recessed below `palette::bg1()`).
fn lane_bg() -> egui::Color32 {
    theme::grid::lane()
}

/// Clip bodies stay dark so their note previews and labels carry the contrast.
fn clip_fill(accent: egui::Color32, selected: bool) -> egui::Color32 {
    lerp_color(lane_bg(), accent, if selected { 0.44 } else { 0.24 })
}

fn clip_outline(accent: egui::Color32, selected: bool) -> egui::Color32 {
    if selected {
        lerp_color(accent, theme::palette::HIGHLIGHT, 0.82)
    } else {
        lerp_color(lane_bg(), accent, 0.68)
    }
}

fn first_clip_on_track(project: &Project, track_id: u64) -> Option<SelectedClip> {
    let track = project.track(track_id).filter(|t| !t.is_frozen())?;
    track
        .clips
        .first()
        .map(|c| SelectedClip::Midi(c.id))
        .or_else(|| track.audio_clips.first().map(|c| SelectedClip::Audio(c.id)))
}

fn clip_widget_id(clip: SelectedClip) -> egui::Id {
    egui::Id::NULL.with(("arrangement clip", clip))
}

#[allow(clippy::too_many_arguments)]
fn register_clip(
    ui: &egui::Ui,
    rect: egui::Rect,
    track: u64,
    clip: SelectedClip,
    name: &str,
    selected_track: &mut Option<u64>,
    selected_clip: &mut Option<SelectedClip>,
    editor_focus: &mut EditorFocus,
    clip_has_focus: &mut bool,
) -> (bool, bool) {
    let mut focused = false;
    let visible = rect.intersect(ui.clip_rect());
    if visible.is_positive() {
        let id = clip_widget_id(clip);
        let response = ui.interact(visible, id, egui::Sense::focusable_noninteractive());
        if response.gained_focus()
            || ui.input(|input| {
                input.has_accesskit_action_request(id, egui::accesskit::Action::Click)
            })
        {
            *selected_track = Some(track);
            *selected_clip = Some(clip);
            *editor_focus = EditorFocus::Timeline;
        }
        focused = response.has_focus();
        *clip_has_focus |= focused;
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Button, true, *selected_clip == Some(clip), name)
        });
        ui.ctx()
            .accesskit_node_builder(id, |node| node.add_action(egui::accesskit::Action::Click));
    }
    (*selected_clip == Some(clip), focused)
}

/// Per-pass state shared by the gutter, lanes and pinned ruler. Actions are
/// applied only after all three have finished borrowing the project.
struct TimelineFrame<'a> {
    project: &'a mut Project,
    selected_track_id: &'a mut Option<u64>,
    selected_clip: &'a mut Option<SelectedClip>,
    editor_focus: &'a mut EditorFocus,
    out: &'a mut TimelineOutput,
    actions: &'a mut Vec<ClipAction>,
    rename_rect: Option<egui::Rect>,
    clip_has_focus: bool,
    section_time_locked: bool,
}

#[derive(Clone, Copy)]
struct Grid<'a> {
    meter: &'a daw_core::SignatureMap,
    canvas_ticks: u64,
    ticks_per_beat: u64,
    px_per_tick: f32,
    playhead_tick: u64,
    release: bool,
}
