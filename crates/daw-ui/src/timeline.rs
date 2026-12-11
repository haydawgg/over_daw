//! Arrangement timeline view rendered with `egui::Painter`.
//!
//! Pins the bar/beat ruler above vertical scrolling, displays the loop bracket,
//! track gutter (Mute/Solo/Delete/+ Track), MIDI & audio clip blocks with previews,
//! and click/drag/resize/delete interactions.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use daw_core::{Command, GridDivision, MAX_TRACKS, Project, snap_tick, snap_tick_floor};
use daw_engine::AudioBufferCache;
use eframe::egui;

use crate::clipboard::{self, ClipRef, ClipboardItem};
use crate::tempo_lane::{self, TempoLane};
use crate::theme::{self, Button, Icon, Kind, OnStyle, role};
use crate::{EditorFocus, SelectedClip};

pub(crate) const TRACK_ROW_HEIGHT: f32 = 56.0;
/// Small, medium (default), and large track rows.
const ROW_HEIGHTS: [f32; 3] = [40.0, TRACK_ROW_HEIGHT, 88.0];

/// Result returned from [`TimelineView::ui`] so the host can dispatch audio updates cleanly.
#[derive(Debug, Default)]
pub struct TimelineOutput {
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
    pub relink_path: Option<std::path::PathBuf>,
    /// Offline edit to run on these `(track, audio clip)` pairs.
    pub clip_process: Option<(crate::clip_process::ClipProcess, Vec<(u64, u64)>)>,
    pub loop_changed: bool,
    pub tempo_changed: bool,
    /// Section edits (insert silence / delete / duplicate time) shifted
    /// tempo points, frozen clips and every track: the host must resync
    /// tempo map, tracks, CLAP mounts, sequence and audio schedule together.
    pub full_engine_sync: bool,
    /// Short confirmation for the status bar (e.g. "Copied clip “Verse”").
    pub status: Option<String>,
}

/// Live automation writing mode (runtime only, never persisted).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum AutoWriteMode {
    #[default]
    Read,
    Touch,
    Latch,
}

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

/// Empty lane returned for a send that has no stored points yet.
static EMPTY_AUTOMATION_LANE: daw_core::AutomationLane = daw_core::AutomationLane {
    enabled: false,
    points: Vec::new(),
};

/// Master plug-in parameter lane by stable `(slot, param_id)`.
fn master_param_lane(
    project: &daw_core::Project,
    slot: u8,
    param_id: u32,
) -> Option<&daw_core::ParamLane> {
    project
        .master_param_automation
        .iter()
        .find(|p| p.slot == slot && p.param_id == param_id)
}

/// Every automation lane available on a target (master only has volume and
/// master insert parameters).
fn target_all(project: &daw_core::Project, target: LaneTarget) -> Vec<AutoParam> {
    match target {
        LaneTarget::Master => {
            let mut lanes = vec![AutoParam::Volume];
            lanes.extend(
                project
                    .master_param_automation
                    .iter()
                    .map(|p| AutoParam::Plugin {
                        slot: p.slot,
                        param_id: p.param_id,
                    }),
            );
            lanes
        }
        LaneTarget::Track(id) => project
            .track(id)
            .map_or_else(Vec::new, |track| AutoParam::all(project, track)),
    }
}

fn lane_exists(project: &daw_core::Project, target: LaneTarget, param: AutoParam) -> bool {
    match target {
        LaneTarget::Master => match param {
            AutoParam::Volume => true,
            AutoParam::Plugin { slot, param_id } => {
                master_param_lane(project, slot, param_id).is_some()
            }
            AutoParam::Pan | AutoParam::Send { .. } => false,
        },
        LaneTarget::Track(id) => project
            .track(id)
            .is_some_and(|track| param.exists(project, track)),
    }
}

fn lane_title(project: &daw_core::Project, target: LaneTarget, param: AutoParam) -> String {
    match target {
        LaneTarget::Master => match param {
            AutoParam::Volume => "Master Volume".to_owned(),
            AutoParam::Plugin { slot, param_id } => master_param_lane(project, slot, param_id)
                .map_or_else(|| "Master Parameter".to_owned(), |p| p.name.clone()),
            AutoParam::Pan | AutoParam::Send { .. } => "Master".to_owned(),
        },
        LaneTarget::Track(id) => project.track(id).map_or_else(
            || "Automation".to_owned(),
            |track| param.title(project, track),
        ),
    }
}

fn lane_range(
    project: &daw_core::Project,
    target: LaneTarget,
    param: AutoParam,
) -> (f64, f64, bool) {
    if target == LaneTarget::Master
        && let AutoParam::Plugin { slot, param_id } = param
    {
        return master_param_lane(project, slot, param_id)
            .map_or((0.0, 1.0, false), |p| (p.min, p.max, p.stepped));
    }
    if target == LaneTarget::Master && param == AutoParam::Volume {
        return (0.0, 1.5, false);
    }
    project
        .track(target.id())
        .map_or((0.0, 1.0, false), |track| param.range(track))
}

fn lane_static_value(project: &daw_core::Project, target: LaneTarget, param: AutoParam) -> f32 {
    if target == LaneTarget::Master {
        return match param {
            AutoParam::Volume => project.master_volume,
            AutoParam::Plugin { .. } => 0.5,
            AutoParam::Pan | AutoParam::Send { .. } => 0.0,
        };
    }
    project
        .track(target.id())
        .map_or(0.0, |track| param.static_value(track))
}

/// Read-only lane lookup for a track or the master bus.
fn lane_ref(
    project: &daw_core::Project,
    target: LaneTarget,
    param: AutoParam,
) -> Option<&daw_core::AutomationLane> {
    match target {
        LaneTarget::Master => match param {
            AutoParam::Volume => Some(&project.master_volume_automation),
            AutoParam::Plugin { slot, param_id } => {
                master_param_lane(project, slot, param_id).map(|p| &p.lane)
            }
            AutoParam::Pan | AutoParam::Send { .. } => None,
        },
        LaneTarget::Track(track_id) => {
            let track = project.track(track_id)?;
            Some(match param {
                AutoParam::Volume => &track.volume_automation,
                AutoParam::Pan => &track.pan_automation,
                AutoParam::Send { return_id } => track
                    .send_automation
                    .iter()
                    .find(|send| send.return_id == return_id)
                    .map_or(&EMPTY_AUTOMATION_LANE, |send| &send.lane),
                AutoParam::Plugin { slot, param_id } => {
                    &track
                        .param_automation
                        .iter()
                        .find(|p| p.slot == slot && p.param_id == param_id)?
                        .lane
                }
            })
        }
    }
}

/// Mutable lane lookup for a track or the master bus. Send lanes and
/// master plug-in lanes are created on first edit.
fn lane_mut(
    project: &mut daw_core::Project,
    target: LaneTarget,
    param: AutoParam,
) -> Option<&mut daw_core::AutomationLane> {
    match target {
        LaneTarget::Master => match param {
            AutoParam::Volume => Some(&mut project.master_volume_automation),
            AutoParam::Plugin { slot, param_id } => {
                let existing = project
                    .master_param_automation
                    .iter()
                    .position(|p| p.slot == slot && p.param_id == param_id);
                if let Some(index) = existing {
                    return Some(&mut project.master_param_automation[index].lane);
                }
                if project.master_param_automation.len() >= daw_core::MAX_PARAM_LANES {
                    return None;
                }
                project.master_param_automation.push(daw_core::ParamLane {
                    plugin_uid: 0,
                    slot,
                    param_id,
                    name: "Parameter".to_owned(),
                    min: 0.0,
                    max: 1.0,
                    stepped: false,
                    lane: daw_core::AutomationLane::default(),
                });
                Some(&mut project.master_param_automation.last_mut().unwrap().lane)
            }
            AutoParam::Pan | AutoParam::Send { .. } => None,
        },
        LaneTarget::Track(track_id) => {
            if let AutoParam::Send { return_id } = param
                && !project.send_targets(track_id).contains(&return_id)
            {
                return None;
            }
            let track = project.track_mut(track_id)?;
            Some(match param {
                AutoParam::Volume => &mut track.volume_automation,
                AutoParam::Pan => &mut track.pan_automation,
                AutoParam::Send { return_id } => {
                    let existing = track
                        .send_automation
                        .iter()
                        .position(|send| send.return_id == return_id);
                    if let Some(index) = existing {
                        return Some(&mut track.send_automation[index].lane);
                    }
                    if track.send_automation.len() >= daw_core::MAX_RETURNS {
                        return None;
                    }
                    track.send_automation.push(daw_core::SendLane {
                        return_id,
                        lane: daw_core::AutomationLane::default(),
                    });
                    &mut track.send_automation.last_mut().unwrap().lane
                }
                AutoParam::Plugin { slot, param_id } => {
                    let existing = track
                        .param_automation
                        .iter()
                        .position(|param| param.slot == slot && param.param_id == param_id);
                    if let Some(index) = existing {
                        return Some(&mut track.param_automation[index].lane);
                    }
                    if track.param_automation.len() >= daw_core::MAX_PARAM_LANES {
                        return None;
                    }
                    track.param_automation.push(daw_core::ParamLane {
                        plugin_uid: 0,
                        slot,
                        param_id,
                        name: "Parameter".to_owned(),
                        min: 0.0,
                        max: 1.0,
                        stepped: false,
                        lane: daw_core::AutomationLane::default(),
                    });
                    &mut track.param_automation.last_mut().unwrap().lane
                }
            })
        }
    }
}

/// Plug-in parameter lanes draw in violet.
const PLUGIN_LANE_COLOR: egui::Color32 = egui::Color32::from_rgb(196, 150, 255);

/// Height of one expandable automation sub-lane row.
pub(crate) const AUTO_LANE_HEIGHT: f32 = 44.0;
/// Height of one vertical take sub-lane row.
const TAKE_LANE_HEIGHT: f32 = 34.0;

impl AutoParam {
    /// Every lane the track can show, in menu / cycling order.
    fn all(project: &daw_core::Project, track: &daw_core::Track) -> Vec<AutoParam> {
        let mut lanes = vec![Self::Volume, Self::Pan];
        if !track.is_return() {
            // Only returns a send could reach without closing a routing cycle.
            lanes.extend(
                project
                    .send_targets(track.id)
                    .into_iter()
                    .map(|return_id| Self::Send { return_id }),
            );
        }
        lanes.extend(track.param_automation.iter().map(|p| Self::Plugin {
            slot: p.slot,
            param_id: p.param_id,
        }));
        lanes
    }

    /// Whether this lane still exists on `track`.
    fn exists(self, project: &daw_core::Project, track: &daw_core::Track) -> bool {
        match self {
            Self::Plugin { .. } => self.param_lane(track).is_some(),
            Self::Send { return_id } => {
                project
                    .track(return_id)
                    .is_some_and(daw_core::Track::is_return)
                    && project.send_targets(track.id).contains(&return_id)
            }
            _ => true,
        }
    }

    fn param_lane(self, track: &daw_core::Track) -> Option<&daw_core::ParamLane> {
        match self {
            Self::Plugin { slot, param_id } => track
                .param_automation
                .iter()
                .find(|p| p.slot == slot && p.param_id == param_id),
            _ => None,
        }
    }

    fn title(self, project: &daw_core::Project, track: &daw_core::Track) -> String {
        match self {
            Self::Volume => "Volume".to_owned(),
            Self::Pan => "Pan".to_owned(),
            Self::Send { return_id } => project
                .track(return_id)
                .map_or_else(|| "Send".to_owned(), |t| format!("Send → {}", t.name)),
            Self::Plugin { .. } => self
                .param_lane(track)
                .map_or_else(|| "Parameter".to_owned(), |p| p.name.clone()),
        }
    }

    fn color(self) -> egui::Color32 {
        match self {
            Self::Volume => egui::Color32::from_rgb(255, 196, 96),
            Self::Pan => egui::Color32::from_rgb(120, 214, 255),
            Self::Send { .. } => theme::role::MONITOR,
            Self::Plugin { .. } => PLUGIN_LANE_COLOR,
        }
    }

    fn lane(self, track: &daw_core::Track) -> &daw_core::AutomationLane {
        match self {
            Self::Volume => &track.volume_automation,
            Self::Pan => &track.pan_automation,
            Self::Send { return_id } => track
                .send_automation
                .iter()
                .find(|send| send.return_id == return_id)
                .map_or(&EMPTY_AUTOMATION_LANE, |send| &send.lane),
            Self::Plugin { slot, param_id } => {
                &track
                    .param_automation
                    .iter()
                    .find(|p| p.slot == slot && p.param_id == param_id)
                    .expect("lane checked to exist before draw")
                    .lane
            }
        }
    }

    fn lane_mut(self, track: &mut daw_core::Track) -> &mut daw_core::AutomationLane {
        match self {
            Self::Volume => &mut track.volume_automation,
            Self::Pan => &mut track.pan_automation,
            Self::Send { return_id } => {
                if let Some(index) = track
                    .send_automation
                    .iter()
                    .position(|send| send.return_id == return_id)
                {
                    return &mut track.send_automation[index].lane;
                }
                track.send_automation.push(daw_core::SendLane {
                    return_id,
                    lane: daw_core::AutomationLane::default(),
                });
                &mut track.send_automation.last_mut().unwrap().lane
            }
            Self::Plugin { slot, param_id } => {
                &mut track
                    .param_automation
                    .iter_mut()
                    .find(|p| p.slot == slot && p.param_id == param_id)
                    .expect("lane checked to exist before draw")
                    .lane
            }
        }
    }

    /// Lane height fraction (`0..=1`) for a parameter value.
    fn norm_of(self, value: f32) -> f32 {
        match self {
            Self::Volume => crate::mixer::gain_to_fader(value),
            Self::Pan => (value.clamp(-1.0, 1.0) + 1.0) * 0.5,
            Self::Send { .. } => value.clamp(0.0, 1.0),
            Self::Plugin { .. } => value.clamp(0.0, 1.0),
        }
    }

    fn value_from_norm(self, norm: f32) -> f32 {
        let norm = norm.clamp(0.0, 1.0);
        match self {
            Self::Volume => crate::mixer::fader_to_gain(norm),
            Self::Pan => {
                let pan = norm * 2.0 - 1.0;
                // Snap to center within 2 %.
                if pan.abs() < 0.02 { 0.0 } else { pan }
            }
            Self::Send { .. } | Self::Plugin { .. } => norm,
        }
    }

    /// `range` is the plug-in parameter's `(min, max, stepped)` for plug-in lanes.
    fn format(self, value: f32, range: (f64, f64, bool)) -> String {
        match self {
            Self::Volume => crate::mixer::format_db(value),
            Self::Pan => crate::mixer::format_pan(value),
            Self::Send { .. } => format!("{:.0}%", value.clamp(0.0, 1.0) * 100.0),
            Self::Plugin { .. } => {
                let (min, max, stepped) = range;
                let v = min + f64::from(value.clamp(0.0, 1.0)) * (max - min);
                if stepped || v.abs() >= 100.0 {
                    format!("{v:.0}")
                } else if v.abs() >= 10.0 {
                    format!("{v:.1}")
                } else {
                    format!("{v:.2}")
                }
            }
        }
    }

    fn range(self, track: &daw_core::Track) -> (f64, f64, bool) {
        match self {
            Self::Send { .. } => (0.0, 1.0, false),
            _ => self
                .param_lane(track)
                .map_or((0.0, 1.0, false), |p| (p.min, p.max, p.stepped)),
        }
    }

    /// The fader / knob value the lane falls back to.
    fn static_value(self, track: &daw_core::Track) -> f32 {
        match self {
            Self::Volume => track.volume,
            Self::Pan => track.pan,
            Self::Send { return_id } => track.send_level(return_id),
            Self::Plugin { .. } => 0.5,
        }
    }
}

/// A lane name cut to fit the automation chip.
fn chip_name(name: &str) -> String {
    let mut chars = name.chars();
    let short: String = chars.by_ref().take(8).collect();
    if chars.next().is_some() {
        format!("{short}…")
    } else {
        short
    }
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

#[derive(Debug, Clone, Copy, PartialEq)]
enum TimelineDrag {
    None,
    ScrubbingRuler,
    LoopEdge {
        start: bool,
    },
    /// Shift+drag on the ruler: draws a new loop from `anchor` (snapped tick).
    LoopNew {
        anchor: u64,
    },
    Moving {
        track_id: u64,
        clip: SelectedClip,
        grab_offset_ticks: i64,
    },
    Trimming {
        track_id: u64,
        clip: SelectedClip,
        start: bool,
    },
    /// Dragging a marker flag along the ruler.
    Marker {
        id: u64,
    },
    /// Dragging an audio clip's fade-in (or fade-out) handle.
    Fade {
        track_id: u64,
        clip_id: u64,
        fade_out: bool,
    },
    /// Alt+drag inside an audio clip: slip the source window without moving the clip.
    Slip {
        track_id: u64,
        clip_id: u64,
        start_x: f32,
        start_offset_secs: f64,
    },
    /// Rubber-band selection across lanes (screen-space origin/current).
    Marquee {
        origin: egui::Pos2,
        current: egui::Pos2,
    },
}

/// Interactive Arrangement View state.
pub struct TimelineView {
    pub pixels_per_beat: f32,
    pub snap: GridDivision,
    drag: TimelineDrag,
    /// Warp markers snapshot at slip-drag start; each frame's markers are
    /// recomputed from it (see `daw_core::shifted_warp_markers`), so drag
    /// reversals stay lossless.
    slip_start_warp_markers: Vec<daw_core::WarpMarker>,
    last_ruler_seek: Option<u64>,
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
    take_pill_rects: Vec<(u64, SelectedClip, egui::Rect)>,
    take_pill_rects_next: Vec<(u64, SelectedClip, egui::Rect)>,
    /// Open take-switcher menu for this clip, if any.
    take_menu: Option<(u64, SelectedClip)>,
    /// Tracks showing an automation lane over their clips, and which parameter.
    pub(crate) automation_lanes: HashMap<u64, Vec<AutoParam>>,
    /// Master automation sub-lane section under the tracks.
    pub(crate) show_master_automation: bool,
    pub(crate) master_auto_lanes: Vec<AutoParam>,
    /// Group track ids whose member tracks are folded away (folder view).
    pub(crate) collapsed_groups: HashSet<u64>,
    /// Track ids whose clip take-lanes are expanded vertically.
    pub(crate) expanded_takes: HashSet<u64>,
    /// Contextual hint for the status bar, set while hovering a clip.
    pub(crate) hover_hint: Option<&'static str>,
    /// Peaks of the audio take being recorded (drawn in the recording box).
    pub(crate) recording_peaks: Vec<f32>,
    /// Sample rate of the audio take being recorded.
    pub(crate) recording_sample_rate: u32,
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
    /// Index into [`ROW_HEIGHTS`].
    row_height_index: usize,
    /// Track whose header is being dragged to a new position.
    track_drag: Option<u64>,
    /// Inline marker rename: `(marker_id, draft, focus already requested)`.
    marker_renaming: Option<(u64, String, bool)>,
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
    /// Touch release: how long the value glides back to the lane's
    /// underlying (or the control's pre-gesture) value, in milliseconds.
    /// `0` jumps back immediately.
    pub touch_return_ms: f32,
    pending_scroll_tick: Option<u64>,
    /// Lanes + ruler viewport, its left edge, and horizontal scroll from the previous
    /// frame, used to keep the tick under the mouse fixed while Ctrl+wheel zooming.
    zoom_anchor: Option<(egui::Rect, f32, f32)>,
    /// First track header's rect from the last frame (test positioning).
    #[cfg(test)]
    pub(crate) last_track_header_rect: Option<egui::Rect>,
    /// Per-track header rects from the last frame (test positioning).
    #[cfg(test)]
    pub(crate) last_track_header_rects: Vec<(u64, egui::Rect)>,
    /// Per-track lane rects from the last frame (test positioning).
    #[cfg(test)]
    pub(crate) last_lane_rects: Vec<(u64, egui::Rect)>,
}

impl Default for TimelineView {
    fn default() -> Self {
        Self {
            pixels_per_beat: 48.0,
            snap: GridDivision::Beat,
            drag: TimelineDrag::None,
            slip_start_warp_markers: Vec::new(),
            last_ruler_seek: None,
            menu_clip: None,
            menu_lane: None,
            selection: Vec::new(),
            marquee_base: Vec::new(),
            take_pill_rects: Vec::new(),
            take_pill_rects_next: Vec::new(),
            take_menu: None,
            automation_lanes: HashMap::new(),
            show_master_automation: false,
            master_auto_lanes: vec![AutoParam::Volume],
            collapsed_groups: HashSet::new(),
            expanded_takes: HashSet::new(),
            hover_hint: None,
            recording_peaks: Vec::new(),
            recording_sample_rate: 0,
            tempo_lane: TempoLane::default(),
            auto_drag: None,
            auto_menu: None,
            renaming: None,
            clip_renaming: None,
            track_levels: HashMap::new(),
            track_templates: Vec::new(),
            row_height_index: 1,
            track_drag: None,
            marker_renaming: None,
            ruler_menu: (None, 0),
            file_drop_target: None,
            browser_file_dragging: false,
            file_drop_new_track_tick: None,
            viewport_ticks: None,
            follow_playhead: false,
            auto_follow: true,
            auto_write_mode: AutoWriteMode::Read,
            touch_return_ms: 0.0,
            pending_scroll_tick: None,
            zoom_anchor: None,
            #[cfg(test)]
            last_track_header_rect: None,
            #[cfg(test)]
            last_track_header_rects: Vec::new(),
            #[cfg(test)]
            last_lane_rects: Vec::new(),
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
        project.tracks[idx].output_bus.is_some_and(|gid| {
            gid != project.tracks[idx].id && self.collapsed_groups.contains(&gid)
        })
    }

    /// Resets transient per-project UI state when opening or creating a project.
    pub(crate) fn reset_project_state(&mut self) {
        self.drag = TimelineDrag::None;
        self.last_ruler_seek = None;
        self.menu_clip = None;
        self.menu_lane = None;
        self.selection.clear();
        self.automation_lanes.clear();
        self.show_master_automation = false;
        self.master_auto_lanes = vec![AutoParam::Volume];
        self.collapsed_groups.clear();
        self.expanded_takes.clear();
        self.auto_drag = None;
        self.auto_menu = None;
        self.renaming = None;
        self.clip_renaming = None;
        self.marker_renaming = None;
        self.track_drag = None;
        self.tempo_lane = TempoLane::default();
    }

    /// Renders the arrangement toolbar, pinned ruler, track gutter, and scrollable clip canvas.
    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        project: &mut Project,
        audio_cache: &AudioBufferCache,
        selected_track_id: &mut Option<u64>,
        selected_clip: &mut Option<SelectedClip>,
        editor_focus: &mut EditorFocus,
        playhead_tick: u64,
        total_display_bars: u32,
        recording_preview: Option<(u64, u64, u64)>,
    ) -> TimelineOutput {
        let mut out = TimelineOutput::default();
        let pane_top = ui.cursor().top();
        // Screen rect of the header of the clip being renamed, found while painting.
        let mut rename_rect: Option<egui::Rect> = None;
        let sig = project.transport.time_signature;
        let tempo = project.tempo_map();
        let ticks_per_beat = sig.ticks_per_beat().max(1);
        let ticks_per_bar = sig.ticks_per_bar().max(1);
        let snap_step = self.snap.ticks(sig);
        self.apply_wheel_zoom(ui, ticks_per_beat);
        self.sync_selection(project, *selected_track_id, *selected_clip);
        self.automation_lanes.retain(|id, params| {
            let Some(track) = project.track(*id) else {
                return false;
            };
            params.retain(|param| param.exists(project, track));
            !params.is_empty()
        });
        if self.auto_drag.is_some_and(|d| {
            !self
                .automation_lanes
                .get(&d.track_id)
                .is_some_and(|params| params.contains(&d.param))
        }) {
            self.auto_drag = None;
        }
        let mut actions: Vec<ClipAction> = Vec::new();

        let release = ui.input(|input| input.pointer.primary_released());
        if !release && !ui.input(|i| i.pointer.primary_down()) {
            self.drag = TimelineDrag::None;
            self.auto_drag = None;
            self.last_ruler_seek = None;
        }
        self.file_drop_target = None;
        self.file_drop_new_track_tick = None;
        self.hover_hint = None;

        // Toolbar row.
        let view_width = ui.available_width();
        ui.horizontal_wrapped(|ui| {
            if theme::editor_heading(ui, "Arrangement", *editor_focus == EditorFocus::Timeline)
                .clicked()
            {
                *editor_focus = EditorFocus::Timeline;
            }
            ui.add_space(6.0);

            let can_add_track = project.tracks.len() < MAX_TRACKS;
            // Ctrl+T works from any pane; the piano keys ignore Ctrl chords.
            let add_track_shortcut = can_add_track
                && crate::editor_shortcuts_allowed(ui.ctx())
                && !ui.ctx().text_edit_focused()
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::T));
            if ui
                .add_enabled(
                    can_add_track,
                    Button::new("Track")
                        .with_icon(Icon::Plus)
                        .small()
                        .tooltip(format!(
                            "Add a track ({})",
                            clipboard::shortcut_text(ui.ctx(), egui::Key::T)
                        )),
                )
                .on_disabled_hover_text(format!("Maximum {MAX_TRACKS} tracks reached"))
                .clicked()
                || add_track_shortcut
            {
                add_track(
                    project,
                    &mut out,
                    selected_track_id,
                    selected_clip,
                    editor_focus,
                );
            }

            let (template_button, ()) = ui
                .add_enabled_ui(can_add_track, |ui| {
                    let (response, _) = theme::menu_button(
                        ui,
                        Button::new("From Template")
                            .small()
                            .tooltip("Add a track from a saved track template"),
                        |ui| {
                            if self.track_templates.is_empty() {
                                ui.label(
                                    egui::RichText::new(
                                        "No templates yet. Right-click a track header and \
                                         choose “Save as Track Template”.",
                                    )
                                    .color(theme::palette::TEXT_MUTED),
                                );
                            }
                            for template in &self.track_templates {
                                if ui.button(&template.name).clicked() {
                                    out.add_template = Some(template.path.clone());
                                    ui.close();
                                }
                            }
                        },
                    );
                    (response, ())
                })
                .inner;
            if template_button.clicked() {
                out.refresh_templates = true;
            }

            if ui
                .add_enabled(
                    selected_track_id.is_some(),
                    Button::new("Clip").with_icon(Icon::Plus).small().tooltip(
                        "Create a 2-bar MIDI clip at the playhead (or double-click a lane)",
                    ),
                )
                .clicked()
                && let Some(tid) = *selected_track_id
            {
                let start_tick = snap_tick_floor(playhead_tick, snap_step);
                let len = 2 * ticks_per_bar;
                let clip_count = project.track(tid).map_or(0, |t| t.clips.len());
                if let Some(cid) =
                    project.add_clip(tid, format!("Clip {}", clip_count + 1), start_tick, len)
                {
                    *selected_clip = Some(SelectedClip::Midi(cid));
                    *editor_focus = EditorFocus::PianoRoll;
                    out.sequence_dirty = true;
                    out.discrete_edited = true;
                }
            }

            if ui
                .add_enabled(
                    selected_track_id.is_some(),
                    Button::new("Audio…")
                        .with_icon(Icon::Plus)
                        .small()
                        .tooltip("Import a WAV, FLAC, MP3, or OGG file onto the selected track"),
                )
                .clicked()
            {
                *editor_focus = EditorFocus::Timeline;
                out.open_audio_import_modal = true;
            }

            ui.add_space(10.0);
            theme::Dropdown::new(
                "arrangement_snap",
                match self.snap {
                    GridDivision::Bar => "Bar",
                    GridDivision::Beat => "Beat",
                    _ => "Off",
                },
            )
            .small()
            .width(62.0)
            .tooltip("Snap edits to the grid")
            .show(ui, |ui| {
                for (div, label) in [
                    (GridDivision::Bar, "Bar"),
                    (GridDivision::Beat, "Beat"),
                    (GridDivision::Off, "Off"),
                ] {
                    if ui.selectable_value(&mut self.snap, div, label).clicked() {
                        ui.close();
                    }
                }
            });
            ui.add_space(10.0);
            if ui
                .add(
                    Button::icon(Icon::Minus)
                        .small()
                        .kind(Kind::Ghost)
                        .tooltip("Zoom out (Ctrl+scroll)"),
                )
                .clicked()
            {
                self.pixels_per_beat = (self.pixels_per_beat / 1.25).clamp(0.01, 160.0);
            }
            if ui
                .add(
                    Button::icon(Icon::Plus)
                        .small()
                        .kind(Kind::Ghost)
                        .tooltip("Zoom in (Ctrl+scroll)"),
                )
                .clicked()
            {
                self.pixels_per_beat = (self.pixels_per_beat * 1.25).clamp(0.01, 160.0);
            }
            if ui
                .add(Button::icon(Icon::Fit).small().kind(Kind::Ghost).tooltip(
                    if self.selection.is_empty() {
                        "Fit the whole song"
                    } else {
                        "Fit the selected clips (deselect to fit the whole song)"
                    },
                ))
                .clicked()
            {
                let gutter = (view_width * 0.22).clamp(144.0, 190.0);
                let width = view_width - gutter - 6.0;
                let ticks_per_beat = sig.ticks_per_beat().max(1);
                match clipboard::group_span(project, &self.selection) {
                    Some((start, end)) if end > start => {
                        // Leave a little room on both sides of the selection.
                        let beats = (end - start) as f32 / ticks_per_beat as f32;
                        self.pixels_per_beat = (width * 0.9 / beats).clamp(0.01, 160.0);
                        let margin =
                            (width * 0.05 / self.pixels_per_beat * ticks_per_beat as f32) as u64;
                        self.pending_scroll_tick = Some(start.saturating_sub(margin));
                    }
                    _ => {
                        let beats =
                            total_display_bars.max(1) as f32 * f32::from(sig.numerator.max(1));
                        self.pixels_per_beat = (width / beats).clamp(0.01, 160.0);
                        self.pending_scroll_tick = Some(0);
                    }
                }
            }
            if ui
                .add(
                    Button::new("Follow")
                        .small()
                        .toggled(self.follow_playhead, role::ACCENT, OnStyle::Tint)
                        .tooltip("Scroll to keep the playhead in view while playing"),
                )
                .clicked()
            {
                self.follow_playhead = !self.follow_playhead;
            }
            if ui
                .add(
                    Button::new("Auto Follow")
                        .small()
                        .toggled(self.auto_follow, role::ACCENT, OnStyle::Tint)
                        .tooltip(
                            "Automation points move, duplicate, and delete along with their clips",
                        ),
                )
                .clicked()
            {
                self.auto_follow = !self.auto_follow;
            }
            theme::segmented_with_tips(
                ui,
                "auto_write_mode",
                &mut self.auto_write_mode,
                &[
                    (AutoWriteMode::Read, "Read"),
                    (AutoWriteMode::Touch, "Touch"),
                    (AutoWriteMode::Latch, "Latch"),
                ],
                &[
                    "Automation lanes play back as written",
                    "Write automation while dragging faders/knobs during playback; release ramps back",
                    "Write automation during playback and keep writing the held value after release, until stop",
                ],
                theme::Size::Small,
            );
            if self.auto_write_mode == AutoWriteMode::Touch {
                ui.add(
                    egui::DragValue::new(&mut self.touch_return_ms)
                        .range(0.0..=2_000.0)
                        .speed(5.0)
                        .suffix(" ms"),
                )
                .on_hover_text(
                    "Touch return time: how long a released control glides back to the \
                     automation underneath (or to where it was before you touched it)",
                );
            }
            if ui
                .add(
                    Button::new(format!("Rows {}", ["S", "M", "L"][self.row_height_index]))
                        .small()
                        .tooltip("Track height: click to cycle small, medium, and large"),
                )
                .clicked()
            {
                self.row_height_index = (self.row_height_index + 1) % ROW_HEIGHTS.len();
            }
            ui.add_space(10.0);
            let group_len = self.selection.len();
            let group = self.selection.clone();
            let label = if group_len > 1 {
                format!("Actions ({group_len})")
            } else {
                "Actions".to_owned()
            };
            theme::menu_button(ui, Button::new(label).small(), |ui| {
                ui.set_min_width(230.0);
                let action = if let (Some(track), Some(clip)) = (*selected_track_id, *selected_clip)
                {
                    clip_menu(
                        ui,
                        project,
                        audio_cache,
                        track,
                        clip,
                        playhead_tick,
                        snap_step,
                        &group,
                    )
                } else {
                    ui.weak("Select a clip to edit it.");
                    selected_track_id.and_then(|track| {
                        paste_menu_item(
                            ui,
                            track,
                            snap_tick_floor(playhead_tick, snap_step),
                            "Paste at Playhead",
                        )
                    })
                };
                ui.separator();
                let select_all = ui
                    .add(
                        egui::Button::new("Select All Clips")
                            .shortcut_text(clipboard::shortcut_text(ui.ctx(), egui::Key::A)),
                    )
                    .clicked();
                ui.separator();
                let loop_region = project.transport.loop_region;
                let loop_ok = loop_region.enabled && loop_region.is_valid();
                let mut section_action: Option<ClipAction> = None;
                for (label, section) in [
                    ("Insert Loop Length as Silence", ClipAction::InsertSilence),
                    ("Delete Loop Time (Ripple)", ClipAction::DeleteTime),
                    ("Duplicate Loop Section", ClipAction::DuplicateTime),
                ] {
                    if ui
                        .add_enabled(loop_ok, egui::Button::new(label))
                        .on_disabled_hover_text("Enable and set a loop region first")
                        .clicked()
                    {
                        section_action = Some(section);
                    }
                }
                if let Some(action) = action
                    .or(section_action)
                    .or(select_all.then_some(ClipAction::SelectAll))
                {
                    actions.push(action);
                    ui.close();
                }
            });
        });

        ui.add_space(4.0);

        // Markers get their own strip under the bar numbers.
        let ruler_height = if project.markers.is_empty() {
            24.0_f32
        } else {
            34.0
        } + if project.tempo_points.is_empty() {
            0.0
        } else {
            12.0
        };
        let lane_height = self.row_height();
        // Small rows put the name and buttons on one line.
        let compact_rows = lane_height < 50.0;
        let gutter_width = (ui.available_width() * 0.22).clamp(144.0, 190.0);

        let canvas_bars = total_display_bars.saturating_add(2).max(8);
        let canvas_ticks = u64::from(canvas_bars) * ticks_per_bar;
        let beats_per_bar = u32::from(sig.numerator.max(1));
        let canvas_beats = canvas_bars.saturating_mul(beats_per_bar);
        let label_stride = (44.0 / (self.pixels_per_beat * beats_per_bar as f32))
            .ceil()
            .max(1.0) as u32;
        let label_stride = label_stride.next_power_of_two();
        let beat_stride = if self.pixels_per_beat >= 10.0 {
            1
        } else {
            label_stride * beats_per_bar
        };
        let canvas_width = (canvas_beats as f32 * self.pixels_per_beat).max(400.0);
        let px_per_tick = self.pixels_per_beat / (ticks_per_beat as f32);

        // 1. Reserve pinned Header + Bar/Beat Ruler row ABOVE vertical scroll.
        let mut ruler_viewport_rect = egui::Rect::NOTHING;
        let mut ruler_resp_opt = None;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let (spacer_rect, _) = ui
                .allocate_exact_size(egui::vec2(gutter_width, ruler_height), egui::Sense::hover());
            ui.painter()
                .rect_filled(spacer_rect, 0.0, egui::Color32::from_rgb(26, 30, 38));
            ui.painter().text(
                egui::pos2(spacer_rect.left() + 8.0, spacer_rect.center().y),
                egui::Align2::LEFT_CENTER,
                "TRACKS",
                egui::FontId::proportional(9.5),
                theme::palette::TEXT_FAINT,
            );
            let master_button = egui::Rect::from_center_size(
                egui::pos2(spacer_rect.right() - 84.0, spacer_rect.center().y),
                egui::vec2(54.0, 20.0),
            );
            if ui
                .put(
                    master_button,
                    Button::new("Master")
                        .small()
                        .toggled(
                            self.show_master_automation,
                            AutoParam::Volume.color(),
                            OnStyle::Tint,
                        )
                        .tooltip("Show master volume and master plug-in automation lanes"),
                )
                .clicked()
            {
                self.show_master_automation = !self.show_master_automation;
            }
            let tempo_button = egui::Rect::from_center_size(
                egui::pos2(spacer_rect.right() - 26.0, spacer_rect.center().y),
                egui::vec2(46.0, 20.0),
            );
            if ui
                .put(
                    tempo_button,
                    Button::new("Tempo")
                        .small()
                        .toggled(self.tempo_lane.visible, role::ACCENT, OnStyle::Tint)
                        .tooltip("Show the tempo changes lane"),
                )
                .clicked()
            {
                self.tempo_lane.visible = !self.tempo_lane.visible;
            }

            let ruler_w = ui.available_width().max(120.0);
            let (r_rect, r_resp) = ui.allocate_exact_size(
                egui::vec2(ruler_w, ruler_height),
                egui::Sense::click_and_drag(),
            );
            r_resp.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::Role::Button,
                    true,
                    "Arrangement ruler: click to move the playhead",
                )
            });
            ruler_viewport_rect = r_rect;
            ruler_resp_opt = Some(r_resp.on_hover_text(
                "Click or drag to move the playhead · drag a loop edge to resize the loop
Shift+drag: draw a new loop · right-click: add a marker (or press M)",
            ));
        });

        let tempo_response = self.tempo_lane.visible.then(|| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let (name_rect, _) = ui.allocate_exact_size(
                    egui::vec2(gutter_width, tempo_lane::HEIGHT),
                    egui::Sense::hover(),
                );
                ui.painter()
                    .rect_filled(name_rect, 0.0, theme::palette::BG0);
                ui.painter().text(
                    name_rect.left_center() + egui::vec2(8.0, 0.0),
                    egui::Align2::LEFT_CENTER,
                    "Tempo",
                    egui::FontId::proportional(11.0),
                    theme::palette::TEXT_MUTED,
                );
                ui.allocate_exact_size(
                    egui::vec2(ruler_viewport_rect.width(), tempo_lane::HEIGHT),
                    egui::Sense::click_and_drag(),
                )
                .1
                .on_hover_text(
                    "Double-click to add or edit a tempo change. Drag a point to move it.",
                )
            })
            .inner
        });

        // 2. Vertically scrollable Track Gutter + Horizontally scrollable Track Lanes.
        let mut h_scroll_x = 0.0_f32;
        let mut lanes_viewport = egui::Rect::NOTHING;
        let mut clip_has_focus = false;
        let mut lane_rects = Vec::with_capacity(project.tracks.len());
        #[cfg(test)]
        {
            self.last_track_header_rects.clear();
            self.last_lane_rects.clear();
        }
        let mut horizontal_scroll = egui::ScrollArea::horizontal()
            .id_salt("timeline_horizontal_scroll")
            .auto_shrink([false, false]);
        if let Some(tick) = self.pending_scroll_tick.take().or_else(|| {
            let (start, end) = self.viewport_ticks?;
            (self.follow_playhead
                && project.transport.playing
                && (playhead_tick < start || playhead_tick >= end))
                .then_some(playhead_tick)
        }) {
            horizontal_scroll =
                horizontal_scroll.horizontal_scroll_offset(tick as f32 * px_per_tick);
        }
        egui::ScrollArea::vertical()
            .id_salt("timeline_vertical_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    // Left Track Gutter.
                    ui.vertical(|ui| {
                        ui.set_width(gutter_width);
                        ui.spacing_mut().item_spacing.y = 0.0;

                        let mut rows_origin = ui.cursor().left_top();
                        let mut move_request: Option<(u64, usize)> = None;
                        for idx in 0..project.tracks.len() {
                            if self.track_hidden(project, idx) {
                                continue;
                            }
                            let track_id = project.tracks[idx].id;
                            let track_name = project.tracks[idx].name.clone();
                            let muted = project.tracks[idx].muted;
                            let solo = project.tracks[idx].solo;
                            // Silent because another track is soloed (not muted itself).
                            let solo_silenced = !solo
                                && !muted
                                && !project.tracks[idx].is_return()
                                && project.tracks.iter().any(|t| t.solo && !t.is_return())
                                && !daw_core::Track::solo_audible(
                                    &project.tracks[idx],
                                    &project.tracks,
                                );
                            let armed = project.tracks[idx].armed;
                            let monitor = project.tracks[idx].monitor_input;
                            let accepts_clips = project.tracks[idx].accepts_clips();
                            let is_return = project.tracks[idx].is_return();
                            let accent = crate::track_accent_color(&project.tracks[idx]);
                            let is_selected = *selected_track_id == Some(track_id);

                            let (row_rect, row_resp) = ui.allocate_exact_size(
                                egui::vec2(gutter_width, lane_height),
                                egui::Sense::click_and_drag(),
                            );
                            if idx == 0 {
                                rows_origin = row_rect.left_top();
                                #[cfg(test)]
                                {
                                    self.last_track_header_rect = Some(row_rect);
                                }
                            }
                            #[cfg(test)]
                            self.last_track_header_rects.push((track_id, row_rect));
                            if row_resp.drag_started() {
                                self.track_drag = Some(track_id);
                            }
                            row_resp.widget_info(|| {
                                egui::WidgetInfo::selected(
                                    egui::Role::Button,
                                    true,
                                    is_selected,
                                    &track_name,
                                )
                            });
                            if row_resp.clicked() {
                                *selected_track_id = Some(track_id);
                                let still_valid = match *selected_clip {
                                    Some(SelectedClip::Midi(cid)) => {
                                        project.clip(track_id, cid).is_some()
                                    }
                                    Some(SelectedClip::Audio(cid)) => {
                                        project.audio_clip(track_id, cid).is_some()
                                    }
                                    None => false,
                                };
                                if !still_valid {
                                    *selected_clip = first_clip_on_track(project, track_id);
                                }
                                *editor_focus = EditorFocus::Timeline;
                            }
                            let track_count = project.tracks.len();
                            if row_resp.double_clicked() {
                                self.renaming = Some((track_id, track_name.clone(), false));
                            }
                            row_resp.context_menu(|ui| {
                                if ui
                                    .add(egui::Button::new("Rename Track").shortcut_text("F2"))
                                    .clicked()
                                {
                                    self.renaming = Some((track_id, track_name.clone(), false));
                                    ui.close();
                                }
                                if ui
                                    .add_enabled(
                                        track_count < MAX_TRACKS,
                                        egui::Button::new("Duplicate Track")
                                            .shortcut_text(crate::duplicate_track_shortcut(ui.ctx())),
                                    )
                                    .clicked()
                                {
                                    out.duplicate_track_id = Some(track_id);
                                    ui.close();
                                }
                                if ui
                                    .button("Save as Track Template")
                                    .on_hover_text(
                                        "Save this track's instrument, effects and mix settings \
                                         (no clips or automation) to reuse in any project",
                                    )
                                    .clicked()
                                {
                                    out.save_template_track_id = Some(track_id);
                                    ui.close();
                                }
                                if ui.add_enabled(idx > 0, egui::Button::new("Move Up")).clicked() {
                                    move_request = Some((track_id, idx - 1));
                                    ui.close();
                                }
                                if ui
                                    .add_enabled(idx + 1 < track_count, egui::Button::new("Move Down"))
                                    .clicked()
                                {
                                    move_request = Some((track_id, idx + 1));
                                    ui.close();
                                }
                                ui.separator();
                                let open: Vec<AutoParam> =
                                    self.automation_lanes.get(&track_id).cloned().unwrap_or_default();
                                let track = &project.tracks[idx];
                                let track_is_return = track.is_return();
                                let params: Vec<(AutoParam, String)> = AutoParam::all(project, track)
                                    .into_iter()
                                    .filter(|_| !track.is_frozen())
                                    .map(|p| (p, p.title(project, track)))
                                    .collect();
                                for (param, title) in params {
                                    if ui
                                        .add(egui::Button::selectable(
                                            open.contains(&param),
                                            format!("Show {title} Automation"),
                                        ))
                                        .clicked()
                                    {
                                        let lanes =
                                            self.automation_lanes.entry(track_id).or_default();
                                        if !lanes.contains(&param) {
                                            lanes.push(param);
                                        }
                                        ui.close();
                                    }
                                }
                                if ui.add_enabled(!open.is_empty(), egui::Button::new("Hide Automation")).clicked() {
                                    self.automation_lanes.remove(&track_id);
                                    ui.close();
                                }
                                if let Some(action) = crate::track_render::track_render_menu(ui, track, track_count) {
                                    out.track_render_action = Some(action);
                                    ui.close();
                                }
                                ui.separator();
                                ui.label(
                                    egui::RichText::new("Color")
                                        .size(11.0)
                                        .color(theme::palette::TEXT_MUTED),
                                );
                                if let Some(color) = crate::color_swatches(ui, project.tracks[idx].color) {
                                    project.tracks[idx].color = Some(color);
                                    out.discrete_edited = true;
                                    ui.close();
                                }
                                ui.separator();
                                // Mirror the model rule exactly: never the
                                // sole remaining track, the last non-return
                                // track, or the last Instrument-kind track.
                                let can_delete = project.tracks.len() > 1
                                    && !(project.tracks.iter().filter(|t| !t.is_return()).count() <= 1
                                        && !track_is_return
                                        || (project.tracks[idx].kind
                                            == daw_core::TrackKind::Instrument
                                            && project
                                                .tracks
                                                .iter()
                                                .filter(|t| t.kind == daw_core::TrackKind::Instrument)
                                                .count()
                                                <= 1));
                                if ui
                                    .add_enabled(can_delete, egui::Button::new("Delete Track"))
                                    .on_disabled_hover_text(
                                        "A project needs at least one instrument track",
                                    )
                                    .clicked()
                                {
                                    *editor_focus = EditorFocus::Timeline;
                                    out.deleted_track_id = Some(track_id);
                                    ui.close();
                                }
                            });

                            let bg = if is_selected {
                                egui::Color32::from_rgb(40, 48, 62)
                            } else {
                                egui::Color32::from_rgb(28, 33, 42)
                            };
                            ui.painter().rect_filled(row_rect, 2.0, bg);
                            // Members of a group indent 10 px with the group's accent bar.
                            let (bar_left, bar_color) =
                                match project.tracks[idx].output_bus {
                                    Some(gid)
                                        if project
                                            .tracks
                                            .iter()
                                            .find(|t| t.id == gid)
                                            .is_some_and(|g| g.is_group()) =>
                                    {
                                        let group_accent = project
                                            .tracks
                                            .iter()
                                            .find(|t| t.id == gid)
                                            .map_or(accent, |g| crate::track_accent_color(g));
                                        (row_rect.left() + 10.0, group_accent)
                                    }
                                    _ => (row_rect.left(), accent),
                                };
                            ui.painter().rect_filled(
                                egui::Rect::from_min_max(
                                    egui::pos2(bar_left, row_rect.top()),
                                    egui::pos2(bar_left + 4.0, row_rect.bottom()),
                                ),
                                1.0,
                                bar_color,
                            );
                            ui.painter().rect_stroke(
                                row_rect,
                                2.0,
                                egui::Stroke::new(
                                    1.0,
                                    if is_selected {
                                        accent
                                    } else {
                                        egui::Color32::from_rgb(44, 50, 62)
                                    },
                                ),
                                egui::StrokeKind::Inside,
                            );
                            let level = self.track_levels.get(&track_id).copied().unwrap_or(0.0);
                            crate::mixer::paint_zoned_level(
                                ui.painter(),
                                egui::Rect::from_min_max(
                                    egui::pos2(row_rect.right() - 8.0, row_rect.top() + 6.0),
                                    egui::pos2(row_rect.right() - 5.0, row_rect.bottom() - 6.0),
                                ),
                                level,
                                true,
                            );

                            let inner_rect = egui::Rect::from_min_max(
                                egui::pos2(row_rect.left() + 8.0, row_rect.top() + 4.0),
                                egui::pos2(row_rect.right() - 12.0, row_rect.bottom() - 4.0),
                            );
                            let mut child =
                                ui.new_child(egui::UiBuilder::new().max_rect(inner_rect));
                            let header_body = |ui: &mut egui::Ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(3.0, 2.0);
                                ui.horizontal(|ui| {
                                    if compact_rows {
                                        ui.set_max_width((inner_rect.width() - 134.0).max(24.0));
                                    }
                                    let editing = self
                                        .renaming
                                        .as_ref()
                                        .is_some_and(|(id, _, _)| *id == track_id);
                                    if editing && let Some((_, draft, focused)) = self.renaming.as_mut() {
                                        let response = ui.add(
                                            egui::TextEdit::singleline(draft)
                                                .desired_width(ui.available_width() - 4.0)
                                                .hint_text("Track name"),
                                        );
                                        let cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
                                        if !*focused {
                                            response.request_focus();
                                            *focused = true;
                                        } else if response.lost_focus() || !response.has_focus() || cancel {
                                            let name = draft.trim().to_owned();
                                            if !cancel && !name.is_empty() && name != track_name {
                                                out.status = Some(format!("Renamed “{track_name}” to “{name}”"));
                                                project.tracks[idx].name = name;
                                                out.discrete_edited = true;
                                            }
                                            self.renaming = None;
                                        }
                                        return;
                                    }
                                    if project.tracks[idx].is_group()
                                        && project
                                            .tracks
                                            .iter()
                                            .any(|t| t.output_bus == Some(track_id))
                                    {
                                        let collapsed =
                                            self.collapsed_groups.contains(&track_id);
                                        if ui
                                            .add(
                                                Button::new(if collapsed { "▸" } else { "▾" })
                                                    .small()
                                                    .tooltip(if collapsed {
                                                        "Expand group members"
                                                    } else {
                                                        "Collapse group members"
                                                    }),
                                            )
                                            .clicked()
                                        {
                                            if collapsed {
                                                self.collapsed_groups.remove(&track_id);
                                            } else {
                                                self.collapsed_groups.insert(track_id);
                                            }
                                        }
                                    }
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(&track_name)
                                                .strong()
                                                .color(if muted || solo_silenced {
                                                    theme::palette::TEXT_FAINT
                                                } else {
                                                    egui::Color32::from_rgb(224, 232, 242)
                                                }),
                                        )
                                        .selectable(false)
                                        .truncate(),
                                    )
                                    .on_hover_text(if solo_silenced {
                                        "Silent: another track is soloed
Double-click or press F2 to rename · right-click for track options"
                                    } else {
                                        "Double-click or press F2 to rename · right-click for track options"
                                    });
                                    // No hover-only delete ×: track deletion
                                    // lives in the header context menu, keeping
                                    // headers stable under pointer movement.
                                });
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = if compact_rows { 2.0 } else { 4.0 };
                                    let toggle = |text: &str, on: bool, color, style, tip: &str| {
                                        // R / In / A read as icons; M and S stay letters (the DAW convention).
                                        let btn = match text {
                                            "R" => Button::icon(Icon::Record),
                                            "In" => Button::icon(Icon::Monitor),
                                            "A" => Button::icon(Icon::Automation),
                                            _ => Button::new(text),
                                        }
                                            .min_width(if compact_rows { 18.0 } else { 26.0 })
                                            .toggled(on, color, style)
                                            .accessible_label(tip)
                                            .tooltip(tip);
                                        if compact_rows { btn.small() } else { btn }
                                    };
                                    if !accepts_clips {
                                        let (label, tip, color) = if is_return {
                                            (
                                                "RETURN",
                                                "Return track: fed by other tracks' sends",
                                                theme::role::MONITOR,
                                            )
                                        } else if project.tracks[idx].is_group() {
                                            (
                                                "GROUP",
                                                "Group bus: sums its member tracks",
                                                theme::role::ACCENT,
                                            )
                                        } else {
                                            (
                                                "FROZEN",
                                                "Frozen track: plays its rendered audio; unfreeze to edit",
                                                theme::palette::TEXT_MUTED,
                                            )
                                        };
                                        ui.label(
                                            egui::RichText::new(label)
                                                .size(10.0)
                                                .color(color),
                                        )
                                        .on_hover_text(tip);
                                    } else {
                                    if ui
                                        .add(toggle(
                                            "R",
                                            armed,
                                            role::RECORD,
                                            OnStyle::Solid,
                                            "Record arm: MIDI recording and live input go to this track",
                                        ))
                                        .clicked()
                                    {
                                        let alt = ui.input(|i| i.modifiers.alt);
                                        if alt {
                                            crate::recording::set_track_armed_exclusive(
                                                project, track_id, !armed,
                                            );
                                        } else {
                                            crate::recording::set_track_armed(
                                                project, track_id, !armed,
                                            );
                                        }
                                        out.discrete_edited = true;
                                    }
                                    if ui
                                        .add(toggle(
                                            "In",
                                            monitor,
                                            role::MONITOR,
                                            OnStyle::Tint,
                                            "Input monitoring: hear live MIDI through this track",
                                        ))
                                        .clicked()
                                    {
                                        project.tracks[idx].monitor_input = !monitor;
                                        out.discrete_edited = true;
                                    }
                                    }
                                    ui.add_space(if compact_rows { 2.0 } else { 4.0 });
                                    if ui
                                        .add(toggle("M", muted, role::MUTE, OnStyle::Solid, "Mute · Alt-click: unmute all"))
                                        .clicked()
                                    {
                                        let alt = ui.input(|i| i.modifiers.alt);
                                        out.commands.extend(crate::click_mute(project, track_id, alt));
                                        out.discrete_edited = true;
                                    }
                                    // Returns are not soloable: they follow the tracks feeding them.
                                    if !is_return && ui
                                        .add(toggle("S", solo, role::SOLO, OnStyle::Solid, "Solo · Alt-click: solo only this track"))
                                        .clicked()
                                    {
                                        let alt = ui.input(|i| i.modifiers.alt);
                                        out.commands.extend(crate::click_solo(project, track_id, alt));
                                        out.discrete_edited = true;
                                    }
                                    let shown = self.automation_lanes.contains_key(&track_id);
                                    let track = &project.tracks[idx];
                                    let reading = track.volume_automation.is_active()
                                        || track.pan_automation.is_active()
                                        || track.param_automation.iter().any(|p| p.lane.is_active());
                                    let a_tip = if reading {
                                        "Automation (in use): show or hide the automation lane"
                                    } else {
                                        "Automation: draw volume, pan, or plug-in parameter changes over this track's lane"
                                    };
                                    if ui
                                        .add(toggle("A", shown || reading, AutoParam::Volume.color(), if shown { OnStyle::Solid } else { OnStyle::Tint }, a_tip))
                                        .clicked()
                                    {
                                        if shown {
                                            self.automation_lanes.remove(&track_id);
                                        } else {
                                            self.automation_lanes
                                                .insert(track_id, vec![AutoParam::Volume]);
                                        }
                                    }
                                });
                            };
                            if compact_rows {
                                child.horizontal(header_body);
                            } else {
                                child.vertical(header_body);
                            }
                            // Automation sub-headers aligned with the sub-lane rows.
                            if !project.tracks[idx].is_frozen() {
                                let lane_params: Vec<AutoParam> = self
                                    .automation_lanes
                                    .get(&track_id)
                                    .cloned()
                                    .unwrap_or_default();
                                for (lane_pos, param) in lane_params.iter().enumerate() {
                                    let param = *param;
                                    let (rect, _) = ui.allocate_exact_size(
                                        egui::vec2(gutter_width, AUTO_LANE_HEIGHT),
                                        egui::Sense::hover(),
                                    );
                                    ui.painter().rect_filled(
                                        rect,
                                        2.0,
                                        egui::Color32::from_rgb(32, 38, 48),
                                    );
                                    // Render inside the rect allocated above;
                                    // allocating again would consume a second
                                    // AUTO_LANE_HEIGHT and misalign every row.
                                    let mut lane_ui = ui.new_child(
                                        egui::UiBuilder::new().max_rect(rect).layout(
                                            egui::Layout::left_to_right(egui::Align::Center),
                                        ),
                                    );
                                    lane_ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 3.0;
                                            let title = param.title(project, &project.tracks[idx]);
                                            let mut chosen: Option<AutoParam> = None;
                                            theme::Dropdown::new(
                                                format!("auto_lane_{track_id}_{lane_pos}"),
                                                title,
                                            )
                                            .small()
                                            .width(74.0)
                                            .tooltip("Automation parameter for this lane")
                                            .show(ui, |ui| {
                                                for option in
                                                    AutoParam::all(project, &project.tracks[idx])
                                                {
                                                    if option != param
                                                        && lane_params.contains(&option)
                                                    {
                                                        continue;
                                                    }
                                                    if ui
                                                        .selectable_label(
                                                            option == param,
                                                            option
                                                                .title(project, &project.tracks[idx]),
                                                        )
                                                        .clicked()
                                                    {
                                                        chosen = Some(option);
                                                        ui.close();
                                                    }
                                                }
                                            });
                                            if let Some(next_param) = chosen
                                                && let Some(params) = self
                                                    .automation_lanes
                                                    .get_mut(&track_id)
                                                && let Some(slot) =
                                                    params.iter_mut().find(|p| **p == param)
                                            {
                                                *slot = next_param;
                                            }
                                            let enabled =
                                                param.lane(&project.tracks[idx]).enabled;
                                            if ui
                                                .add(
                                                    Button::new(if enabled {
                                                        "Read"
                                                    } else {
                                                        "Off"
                                                    })
                                                    .small()
                                                    .toggled(
                                                        enabled,
                                                        role::ACCENT,
                                                        OnStyle::Tint,
                                                    )
                                                    .tooltip(
                                                        "Read: the lane drives the track · Off: the fader / knob does",
                                                    ),
                                                )
                                                .clicked()
                                            {
                                                let lane =
                                                    param.lane_mut(&mut project.tracks[idx]);
                                                lane.enabled = !lane.enabled;
                                                out.sequence_dirty = true;
                                                out.discrete_edited = true;
                                            }
                                            if ui
                                                .add(
                                                    Button::icon(Icon::Plus)
                                                        .small()
                                                        .kind(Kind::Ghost)
                                                        .tooltip("Add automation lane"),
                                                )
                                                .clicked()
                                                && let Some(next_param) =
                                                    AutoParam::all(project, &project.tracks[idx])
                                                        .into_iter()
                                                        .find(|p| !lane_params.contains(p))
                                            {
                                                self.automation_lanes
                                                    .entry(track_id)
                                                    .or_default()
                                                    .push(next_param);
                                            }
                                            if ui
                                                .add(
                                                    Button::icon(Icon::Close)
                                                        .small()
                                                        .kind(Kind::Ghost)
                                                        .tooltip("Close this automation lane"),
                                                )
                                                .clicked()
                                            {
                                                self.close_auto_lane(track_id, param);
                                            }
                                    });
                                }
                            }
                            // Take-lane sub-headers aligned with the take rows.
                            if !project.tracks[idx].is_frozen()
                                && self.expanded_takes.contains(&track_id)
                            {
                                let take_count = project.tracks[idx]
                                    .clips
                                    .iter()
                                    .map(|c| c.takes.len())
                                    .chain(
                                        project.tracks[idx]
                                            .audio_clips
                                            .iter()
                                            .map(|c| c.takes.len()),
                                    )
                                    .max()
                                    .unwrap_or(0);
                                if take_count > 1 {
                                    for take_idx in 0..take_count {
                                        let (rect, _) = ui.allocate_exact_size(
                                            egui::vec2(gutter_width, TAKE_LANE_HEIGHT),
                                            egui::Sense::hover(),
                                        );
                                        ui.painter().rect_filled(
                                            rect,
                                            2.0,
                                            egui::Color32::from_rgb(32, 38, 48),
                                        );
                                        let mut lane_ui = ui.new_child(
                                            egui::UiBuilder::new().max_rect(rect).layout(
                                                egui::Layout::left_to_right(egui::Align::Center),
                                            ),
                                        );
                                        lane_ui.label(
                                            egui::RichText::new(format!(
                                                "Take {}",
                                                take_idx + 1
                                            ))
                                            .small()
                                            .color(theme::palette::TEXT_MUTED),
                                        );
                                        lane_ui.label(
                                            egui::RichText::new("drag to comp")
                                                .small()
                                                .color(theme::palette::TEXT_FAINT),
                                        );
                                    }
                                }
                            }
                        }

                        if let Some(drag_id) = self.track_drag {
                            let from = project.tracks.iter().position(|t| t.id == drag_id);
                            match (from, ui.ctx().pointer_latest_pos()) {
                                (Some(from), Some(pos)) => {
                                    let count = project.tracks.len();
                                    // Cumulative row starts (sub-lanes add height).
                                    let mut starts = Vec::with_capacity(count + 1);
                                    let mut acc = rows_origin.y;
                                    for (t_idx, t) in project.tracks.iter().enumerate() {
                                        starts.push(acc);
                                        if self.track_hidden(project, t_idx) {
                                            continue;
                                        }
                                        let extra = if t.is_frozen() {
                                            0.0
                                        } else {
                                            let takes_extra =
                                                if self.expanded_takes.contains(&t.id) {
                                                    let take_rows = t
                                                        .clips
                                                        .iter()
                                                        .map(|c| c.takes.len())
                                                        .chain(
                                                            t.audio_clips
                                                                .iter()
                                                                .map(|c| c.takes.len()),
                                                        )
                                                        .max()
                                                        .filter(|&n| n > 1)
                                                        .unwrap_or(0);
                                                    TAKE_LANE_HEIGHT * take_rows as f32
                                                } else {
                                                    0.0
                                                };
                                            AUTO_LANE_HEIGHT
                                                * self
                                                    .automation_lanes
                                                    .get(&t.id)
                                                    .map_or(0, Vec::len) as f32
                                                + takes_extra
                                        };
                                        acc += lane_height + extra;
                                    }
                                    starts.push(acc);
                                    let slot = starts
                                        .iter()
                                        .position(|&y| pos.y < y)
                                        .map_or(count, |i| i.saturating_sub(1))
                                        .min(count);
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                                    if slot != from && slot != from + 1 {
                                        ui.painter().hline(
                                            rows_origin.x..=rows_origin.x + gutter_width,
                                            starts[slot],
                                            egui::Stroke::new(2.0, role::ACCENT),
                                        );
                                    }
                                    if !ui.input(|i| i.pointer.primary_down()) {
                                        self.track_drag = None;
                                        move_request = Some((drag_id, if slot > from { slot - 1 } else { slot }));
                                    }
                                }
                                _ => self.track_drag = None,
                            }
                        }
                        if let Some((id, to)) = move_request
                            && project.move_track(id, to)
                        {
                            out.discrete_edited = true;
                        }

                        if self.show_master_automation {
                            let (header_rect, _) = ui.allocate_exact_size(
                                egui::vec2(gutter_width, lane_height),
                                egui::Sense::hover(),
                            );
                            ui.painter().rect_filled(
                                header_rect,
                                0.0,
                                egui::Color32::from_rgb(30, 35, 44),
                            );
                            ui.painter().text(
                                header_rect.left_center() + egui::vec2(8.0, 0.0),
                                egui::Align2::LEFT_CENTER,
                                "MASTER",
                                egui::FontId::proportional(11.0),
                                theme::palette::TEXT,
                            );
                            let master_lanes = self.master_auto_lanes.clone();
                            for (lane_pos, param) in master_lanes.iter().enumerate() {
                                let param = *param;
                                let (rect, _) = ui.allocate_exact_size(
                                    egui::vec2(gutter_width, AUTO_LANE_HEIGHT),
                                    egui::Sense::hover(),
                                );
                                ui.painter().rect_filled(
                                    rect,
                                    2.0,
                                    egui::Color32::from_rgb(28, 38, 46),
                                );
                                let mut lane_ui = ui.new_child(
                                    egui::UiBuilder::new().max_rect(rect).layout(
                                        egui::Layout::left_to_right(egui::Align::Center),
                                    ),
                                );
                                lane_ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 3.0;
                                    let title = lane_title(project, LaneTarget::Master, param);
                                    let mut chosen: Option<AutoParam> = None;
                                    theme::Dropdown::new(
                                        format!("master_auto_lane_{lane_pos}"),
                                        title,
                                    )
                                    .small()
                                    .width(96.0)
                                    .tooltip("Master automation parameter for this lane")
                                    .show(ui, |ui| {
                                        for option in target_all(project, LaneTarget::Master) {
                                            if option != param && master_lanes.contains(&option) {
                                                continue;
                                            }
                                            if ui
                                                .selectable_label(
                                                    option == param,
                                                    lane_title(project, LaneTarget::Master, option),
                                                )
                                                .clicked()
                                            {
                                                chosen = Some(option);
                                                ui.close();
                                            }
                                        }
                                    });
                                    if let Some(next) = chosen
                                        && let Some(slot) =
                                            self.master_auto_lanes.iter_mut().find(|p| **p == param)
                                    {
                                        *slot = next;
                                    }
                                    let enabled = lane_ref(project, LaneTarget::Master, param)
                                        .is_some_and(|lane| lane.enabled);
                                    if ui
                                        .add(
                                            Button::new(if enabled { "Read" } else { "Off" })
                                                .small()
                                                .toggled(
                                                    enabled,
                                                    role::ACCENT,
                                                    OnStyle::Tint,
                                                )
                                                .tooltip(
                                                    "Read: the lane drives the master · Off: the fader / knob does",
                                                ),
                                        )
                                        .clicked()
                                        && let Some(lane) =
                                            lane_mut(project, LaneTarget::Master, param)
                                    {
                                        lane.enabled = !lane.enabled;
                                        out.sequence_dirty = true;
                                        out.discrete_edited = true;
                                    }
                                    if ui
                                        .add(
                                            Button::icon(Icon::Close)
                                                .small()
                                                .kind(Kind::Ghost)
                                                .tooltip("Close this master automation lane"),
                                        )
                                        .clicked()
                                    {
                                        self.close_target_lane(LaneTarget::Master, param);
                                    }
                                });
                            }
                        }

                        if project.tracks.len() < MAX_TRACKS {
                            ui.add_space(4.0);
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(gutter_width, 26.0),
                                egui::Sense::click(),
                            );
                            resp.widget_info(|| {
                                egui::WidgetInfo::labeled(egui::Role::Button, true, "Add Track")
                            });
                            let resp = resp.on_hover_text(format!(
                                "Add a track ({})",
                                clipboard::shortcut_text(ui.ctx(), egui::Key::T)
                            ));
                            let hovered = resp.hovered();
                            let painter = ui.painter();
                            if hovered {
                                painter.rect_filled(rect, 2.0, egui::Color32::from_rgb(28, 33, 42));
                            }
                            painter.rect_stroke(
                                rect,
                                2.0,
                                egui::Stroke::new(
                                    1.0,
                                    if hovered {
                                        role::ACCENT.gamma_multiply(0.7)
                                    } else {
                                        egui::Color32::from_rgb(40, 46, 58)
                                    },
                                ),
                                egui::StrokeKind::Inside,
                            );
                            painter.text(
                                rect.center(),
                                egui::Align2::CENTER_CENTER,
                                "+  Add Track",
                                egui::FontId::proportional(12.0),
                                if hovered {
                                    theme::palette::TEXT
                                } else {
                                    theme::palette::TEXT_MUTED
                                },
                            );
                            if resp.clicked() {
                                add_track(
                                    project,
                                    &mut out,
                                    selected_track_id,
                                    selected_clip,
                                    editor_focus,
                                );
                            }
                        }
                    });

                    // Right Horizontally Scrollable Track Lanes.
                    let h_out = horizontal_scroll.show(ui, |ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;

                            let mut lanes_top = None;
                            let mut lanes_bottom = 0.0_f32;
                            let mut lanes_left = 0.0_f32;
                            let mut lanes_right = 0.0_f32;

                            for track_idx in 0..project.tracks.len() {
                                if self.track_hidden(project, track_idx) {
                                    continue;
                                }
                                let track_id = project.tracks[track_idx].id;
                                let is_track_selected = *selected_track_id == Some(track_id);
                                // Muted, or silent because another track is soloed.
                                let track_muted = project.tracks[track_idx].muted
                                    || (!project.tracks[track_idx].solo
                                        && !project.tracks[track_idx].is_return()
                                        && project.tracks.iter().any(|t| t.solo && !t.is_return())
                                        && !daw_core::Track::solo_audible(
                                            &project.tracks[track_idx],
                                            &project.tracks,
                                        ));

                                let (lane_rect, lane_resp) = ui.allocate_exact_size(
                                    egui::vec2(canvas_width, lane_height),
                                    egui::Sense::click_and_drag(),
                                );
                                let lane_label = format!("{} lane", project.tracks[track_idx].name);
                                lane_resp.widget_info(|| {
                                    egui::WidgetInfo::labeled(egui::Role::Group, true, &lane_label)
                                });
                                if lanes_top.is_none() {
                                    lanes_top = Some(lane_rect.top());
                                    lanes_left = lane_rect.left();
                                    lanes_right = lane_rect.right();
                                }
                                lanes_bottom = lane_rect.bottom();
                                lane_rects.push((
                                    track_id,
                                    lane_rect,
                                    lane_rect.intersect(ui.clip_rect()),
                                ));
                                #[cfg(test)]
                                self.last_lane_rects.push((track_id, lane_rect));

                                // An open automation lane takes the lane's mouse input.
                                let frozen = project.tracks[track_idx].is_frozen();
                                // Hover cursor over MIDI & audio clip bodies / resize edges.
                                let hovered_clip = lane_resp.hover_pos().filter(|_| !frozen).and_then(|pos| {
                                    find_any_clip_hit(
                                        &project.tracks[track_idx],
                                        lane_rect,
                                        px_per_tick,
                                        pos,
                                    )
                                });
                                if let Some((hit, _, _)) = hovered_clip {
                                    self.hover_hint = Some(match hit {
                                        SelectedClip::Audio(_) => {
                                            "Drag: Move · Edges: Trim · Alt+Drag: Slip · Dots: Fade · 0: Mute"
                                        }
                                        SelectedClip::Midi(_) => {
                                            "Drag: Move · Edges: Trim · Double-click: Edit · 0: Mute"
                                        }
                                    });
                                }
                                if let Some((_, _, edge)) = hovered_clip {
                                    ui.ctx().set_cursor_icon(if edge.is_some() {
                                        egui::CursorIcon::ResizeHorizontal
                                    } else {
                                        egui::CursorIcon::Grab
                                    });
                                }

                                // Clip click / double-click / drag / right-click.
                                // Ctrl/Cmd or Shift adds to / removes from the selection.
                                let additive =
                                    ui.input(|i| i.modifiers.command || i.modifiers.shift);
                                if frozen {
                                    if lane_resp.clicked() || lane_resp.secondary_clicked() {
                                        *selected_track_id = Some(track_id);
                                        *selected_clip = None;
                                        *editor_focus = EditorFocus::Timeline;
                                        self.selection.clear();
                                    }
                                    if lane_resp.double_clicked() {
                                        out.status = Some("Unfreeze the track to edit its clips".to_owned());
                                    }
                                    lane_resp.clone().on_hover_text("Unfreeze the track to edit its clips");
                                    lane_resp.context_menu(|ui| {
                                        if ui.button("Unfreeze Track").clicked() {
                                            out.track_render_action = Some(crate::track_render::TrackRenderAction::Unfreeze(track_id));
                                            ui.close();
                                        }
                                    });
                                } else if lane_resp.secondary_clicked()
                                    && let Some(pos) = lane_resp.hover_pos()
                                    && let Some(&(pill_track, pill_clip, _)) = self
                                        .take_pill_rects
                                        .iter()
                                        .find(|(_, _, rect)| rect.contains(pos))
                                {
                                    *selected_track_id = Some(pill_track);
                                    *selected_clip = Some(pill_clip);
                                    self.selection = vec![(pill_track, pill_clip)];
                                    self.take_menu = Some((pill_track, pill_clip));
                                } else if lane_resp.drag_started()
                                    && let Some(pos) = ui
                                        .input(|i| i.pointer.press_origin())
                                        .or_else(|| lane_resp.interact_pointer_pos())
                                {
                                    *editor_focus = EditorFocus::Timeline;
                                    ui.ctx().memory_mut(|m| m.stop_text_input());
                                    *selected_track_id = Some(track_id);
                                    if let Some(&(pill_track, pill_clip, _)) = self
                                        .take_pill_rects
                                        .iter()
                                        .find(|(_, _, rect)| rect.contains(pos))
                                    {
                                        *selected_track_id = Some(pill_track);
                                        *selected_clip = Some(pill_clip);
                                        self.selection = vec![(pill_track, pill_clip)];
                                        // Left-click toggles vertical take lanes;
                                        // right-click opens the quick switcher.
                                        if self.expanded_takes.contains(&pill_track) {
                                            self.expanded_takes.remove(&pill_track);
                                        } else {
                                            self.expanded_takes.insert(pill_track);
                                        }
                                    } else if let Some((clip_id, fade_out)) = fade_handle_hit(
                                        &project.tracks[track_idx],
                                        lane_rect,
                                        px_per_tick,
                                        pos,
                                    ) {
                                        let hit = SelectedClip::Audio(clip_id);
                                        self.selection = vec![(track_id, hit)];
                                        *selected_clip = Some(hit);
                                        self.drag = TimelineDrag::Fade {
                                            track_id,
                                            clip_id,
                                            fade_out,
                                        };
                                    } else if let Some((hit, cstart, is_resize)) = find_any_clip_hit(
                                        &project.tracks[track_idx],
                                        lane_rect,
                                        px_per_tick,
                                        pos,
                                    ) {
                                        if !self.selection.contains(&(track_id, hit)) {
                                            if additive {
                                                self.selection.push((track_id, hit));
                                            } else {
                                                self.selection = vec![(track_id, hit)];
                                            }
                                        }
                                        *selected_clip = Some(hit);
                                        let pointer_tick =
                                            pointer_tick(pos, lane_rect, px_per_tick);
                                        let slip = match hit {
                                            SelectedClip::Audio(cid)
                                                if ui.input(|i| i.modifiers.alt)
                                                    && is_resize.is_none() =>
                                            {
                                                project.audio_clip(track_id, cid).map(|ac| {
                                                    TimelineDrag::Slip {
                                                        track_id,
                                                        clip_id: cid,
                                                        start_x: pos.x,
                                                        start_offset_secs: ac.offset_secs,
                                                    }
                                                })
                                            }
                                            _ => None,
                                        };
                                        self.drag = slip.unwrap_or(match is_resize {
                                            Some(start) => TimelineDrag::Trimming {
                                                track_id,
                                                clip: hit,
                                                start,
                                            },
                                            None => TimelineDrag::Moving {
                                                track_id,
                                                clip: hit,
                                                grab_offset_ticks: pointer_tick as i64
                                                    - cstart as i64,
                                            },
                                        });
                                        if let TimelineDrag::Slip {
                                            track_id: slip_track,
                                            clip_id: slip_clip,
                                            ..
                                        } = self.drag
                                        {
                                            self.slip_start_warp_markers = project
                                                .audio_clip(slip_track, slip_clip)
                                                .map_or_default(|ac| ac.warp_markers.clone());
                                        }
                                    } else {
                                        // Empty-lane drag: rubber-band (marquee)
                                        // selection across lanes. Shift/Ctrl
                                        // adds to the pre-drag selection.
                                        self.marquee_base = if additive {
                                            self.selection.clone()
                                        } else {
                                            Vec::new()
                                        };
                                        if !additive {
                                            self.selection.clear();
                                        }
                                        self.drag = TimelineDrag::Marquee {
                                            origin: pos,
                                            current: pos,
                                        };
                                    }
                                } else if lane_resp.double_clicked()
                                    && let Some(pos) = lane_resp.interact_pointer_pos()
                                {
                                    *editor_focus = EditorFocus::Timeline;
                                    ui.ctx().memory_mut(|m| m.stop_text_input());
                                    *selected_track_id = Some(track_id);
                                    if let Some((hit, _, _)) = find_any_clip_hit(
                                        &project.tracks[track_idx],
                                        lane_rect,
                                        px_per_tick,
                                        pos,
                                    ) {
                                        *selected_clip = Some(hit);
                                        // Double-click the name strip to rename; the body opens
                                        // the editor.
                                        let on_header = hit.bounds(project, track_id).is_some_and(
                                            |(start, len)| {
                                                let r = clip_rect(lane_rect, start, len, px_per_tick);
                                                pos.y <= r.top() + CLIP_HEADER_HEIGHT
                                            },
                                        );
                                        if on_header {
                                            self.start_clip_rename(project, track_id, hit);
                                        } else {
                                            out.open_clip_editor = true;
                                        }
                                    } else {
                                        let raw_tick = ((pos.x - lane_rect.left()).max(0.0)
                                            / px_per_tick)
                                            .round()
                                            as u64;
                                        let start_tick = snap_tick_floor(raw_tick, snap_step);
                                        let clip_num = project.tracks[track_idx].clips.len() + 1;
                                        if let Some(cid) = project.add_clip(
                                            track_id,
                                            format!("Clip {clip_num}"),
                                            start_tick,
                                            2 * ticks_per_bar,
                                        ) {
                                            *selected_clip = Some(SelectedClip::Midi(cid));
                                            out.sequence_dirty = true;
                                            out.discrete_edited = true;
                                            out.open_clip_editor = true;
                                        }
                                    }
                                } else if lane_resp.clicked()
                                    && let Some(pos) = lane_resp.interact_pointer_pos()
                                {
                                    *editor_focus = EditorFocus::Timeline;
                                    ui.ctx().memory_mut(|m| m.stop_text_input());
                                    let hit = find_any_clip_hit(
                                        &project.tracks[track_idx],
                                        lane_rect,
                                        px_per_tick,
                                        pos,
                                    )
                                    .map(|(hit, _, _)| (track_id, hit));
                                    match hit {
                                        Some(entry) if additive => {
                                            if let Some(index) =
                                                self.selection.iter().position(|e| *e == entry)
                                            {
                                                self.selection.remove(index);
                                                let primary = self.selection.last().copied();
                                                *selected_track_id =
                                                    Some(primary.map_or(track_id, |e| e.0));
                                                *selected_clip = primary.map(|e| e.1);
                                            } else {
                                                self.selection.push(entry);
                                                *selected_track_id = Some(track_id);
                                                *selected_clip = Some(entry.1);
                                            }
                                        }
                                        Some(entry) => {
                                            self.selection = vec![entry];
                                            *selected_track_id = Some(track_id);
                                            *selected_clip = Some(entry.1);
                                        }
                                        None => {
                                            *selected_track_id = Some(track_id);
                                            if !additive {
                                                self.selection.clear();
                                                *selected_clip = None;
                                            }
                                        }
                                    }
                                } else if lane_resp.secondary_clicked()
                                    && let Some(pos) = lane_resp.interact_pointer_pos()
                                {
                                    *editor_focus = EditorFocus::Timeline;
                                    ui.ctx().memory_mut(|m| m.stop_text_input());
                                    *selected_track_id = Some(track_id);
                                    self.menu_clip = find_any_clip_hit(
                                        &project.tracks[track_idx],
                                        lane_rect,
                                        px_per_tick,
                                        pos,
                                    )
                                    .map(|(hit, _, _)| (track_id, hit));
                                    self.menu_lane = None;
                                    if let Some((_, clip)) = self.menu_clip {
                                        if !self.selection.contains(&(track_id, clip)) {
                                            self.selection = vec![(track_id, clip)];
                                        }
                                        *selected_clip = Some(clip);
                                    } else {
                                        let tick = snap_tick_floor(
                                            pointer_tick(pos, lane_rect, px_per_tick),
                                            snap_step,
                                        );
                                        self.menu_lane = Some((track_id, tick));
                                    }
                                }

                                if let Some((owner, clip)) = self.menu_clip
                                    && owner == track_id
                                    && !frozen
                                {
                                    let group = self.selection.clone();
                                    lane_resp.context_menu(|ui| {
                                        if let Some(action) = clip_menu(
                                            ui,
                                            project,
                                            audio_cache,
                                            track_id,
                                            clip,
                                            playhead_tick,
                                            snap_step,
                                            &group,
                                        ) {
                                            actions.push(action);
                                        }
                                    });
                                } else if let Some((owner, tick)) = self.menu_lane
                                    && owner == track_id
                                    && !frozen
                                {
                                    lane_resp.context_menu(|ui| {
                                        if ui.button("New MIDI Clip Here").clicked() {
                                            actions.push(ClipAction::NewClip {
                                                track: track_id,
                                                tick,
                                            });
                                            ui.close();
                                        }
                                        if let Some(action) =
                                            paste_menu_item(ui, track_id, tick, "Paste Here")
                                        {
                                            actions.push(action);
                                            ui.close();
                                        }
                                    });
                                }

                                // Paint lane background & bar/beat lines.
                                let lp = ui.painter_at(lane_rect);
                                // Lanes sit below the panel surface so clips, not chrome, stand out.
                                let lane_bg = if is_track_selected {
                                    egui::Color32::from_rgb(24, 29, 38)
                                } else if track_idx % 2 == 1 {
                                    // Subtle zebra striping on odd lanes.
                                    egui::Color32::from_rgb(19, 22, 30)
                                } else {
                                    LANE_BG
                                };
                                lp.rect_filled(lane_rect, 0.0, lane_bg);
                                // Zebra bar shading (theme tokens).
                                for beat in visible_beats(
                                    lane_rect.left(),
                                    lp.clip_rect(),
                                    self.pixels_per_beat,
                                    canvas_beats,
                                    beat_stride,
                                ) {
                                    let x = lane_rect.left() + (beat as f32) * self.pixels_per_beat;
                                    let is_bar = beat.is_multiple_of(beats_per_bar);
                                    if is_bar {
                                        let bar_idx = beat / beats_per_bar.max(1);
                                        let x1 = (x + beats_per_bar as f32
                                            * self.pixels_per_beat)
                                            .min(lane_rect.right());
                                        lp.rect_filled(
                                            egui::Rect::from_min_max(
                                                egui::pos2(x, lane_rect.top()),
                                                egui::pos2(x1, lane_rect.bottom()),
                                            ),
                                            0.0,
                                            if bar_idx.is_multiple_of(2) {
                                                theme::palette::CANVAS.gamma_multiply(0.55)
                                            } else {
                                                theme::palette::CANVAS_ALT.gamma_multiply(0.55)
                                            },
                                        );
                                    }
                                    lp.line_segment(
                                        [
                                            egui::pos2(x, lane_rect.top()),
                                            egui::pos2(x, lane_rect.bottom()),
                                        ],
                                        egui::Stroke::new(
                                            1.0,
                                            if is_bar {
                                                egui::Color32::from_rgb(48, 56, 70)
                                            } else {
                                                egui::Color32::from_rgb(31, 36, 46)
                                            },
                                        ),
                                    );
                                }
                                lp.line_segment(
                                    [
                                        egui::pos2(lane_rect.left(), lane_rect.bottom()),
                                        egui::pos2(lane_rect.right(), lane_rect.bottom()),
                                    ],
                                    egui::Stroke::new(1.0, egui::Color32::from_rgb(40, 46, 58)),
                                );

                                let track_accent = crate::track_accent_color(&project.tracks[track_idx]);
                                if let Some(clip) = &project.tracks[track_idx].frozen {
                                    let cr = clip_rect(lane_rect, clip.start_tick, clip.length_ticks, px_per_tick);
                                    let decoded = audio_cache.get_cached(Path::new(&clip.file_path));
                                    let fill = if decoded.is_some() {
                                        clip_fill(track_accent, is_track_selected)
                                    } else {
                                        egui::Color32::from_rgb(94, 44, 52)
                                    };
                                    lp.rect_filled(cr, 4.0, fill);
                                    let label = if decoded.is_some() { "Frozen" } else { "Frozen · audio unavailable" };
                                    lp.text(cr.min + egui::vec2(6.0, 3.0), egui::Align2::LEFT_TOP, label,
                                        egui::FontId::proportional(11.0), egui::Color32::WHITE);
                                    if let Some(buffer) = decoded {
                                        let mut waveform = cr.shrink(4.0);
                                        waveform.min.y += 12.0;
                                        draw_arranged_waveform(&lp, waveform, buffer, clip, &tempo, track_accent);
                                    }
                                    continue;
                                }
                                // Collapsed group: translucent silhouettes of member clips.
                                if project.tracks[track_idx].is_group()
                                    && self.collapsed_groups.contains(&track_id)
                                {
                                    for member in project.tracks.iter().filter(|t| {
                                        t.output_bus == Some(track_id)
                                    }) {
                                        let member_accent =
                                            crate::track_accent_color(member);
                                        for clip in member
                                            .clips
                                            .iter()
                                            .map(|c| (c.start_tick, c.length_ticks))
                                            .chain(
                                                member.audio_clips.iter().map(|c| {
                                                    (c.start_tick, c.length_ticks)
                                                }),
                                            )
                                        {
                                            let cr = clip_rect(
                                                lane_rect,
                                                clip.0,
                                                clip.1,
                                                px_per_tick,
                                            );
                                            lp.rect_filled(
                                                cr.shrink(1.0),
                                                3.0,
                                                member_accent.gamma_multiply(0.32),
                                            );
                                        }
                                    }
                                }
                                // Paint MIDI clips in this track.
                                for clip in &project.tracks[track_idx].clips {
                                    let cr = clip_rect(
                                        lane_rect,
                                        clip.start_tick,
                                        clip.length_ticks,
                                        px_per_tick,
                                    );
                                    let selected = self
                                        .selection
                                        .contains(&(track_id, SelectedClip::Midi(clip.id)));
                                    let (_, focused) = register_clip(
                                        ui,
                                        cr,
                                        track_id,
                                        SelectedClip::Midi(clip.id),
                                        &clip.name,
                                        selected_track_id,
                                        selected_clip,
                                        editor_focus,
                                        &mut clip_has_focus,
                                    );
                                    // Off-screen clips stay registered (keyboard focus, screen
                                    // readers) but are not painted.
                                    if !cr.intersects(lp.clip_rect())
                                        && !self.clip_renaming.as_ref().is_some_and(|r| {
                                            (r.0, r.1) == (track_id, SelectedClip::Midi(clip.id))
                                        })
                                    {
                                        continue;
                                    }
                                    let clip_accent = crate::clip_accent_color(
                                        &project.tracks[track_idx],
                                        clip.color,
                                    );
                                    let fill = if track_muted || clip.muted {
                                        egui::Color32::from_rgb(66, 72, 82)
                                    } else {
                                        clip_fill(clip_accent, selected)
                                    };
                                    lp.rect_filled(cr, 4.0, fill);
                                    if clip.muted {
                                        // Diagonal hatch marks muted clips.
                                        let mut x = cr.left() + 6.0;
                                        while x < cr.right() - 4.0 {
                                            lp.line_segment(
                                                [
                                                    egui::pos2(x, cr.bottom() - 3.0),
                                                    egui::pos2(x + 8.0, cr.top() + 3.0),
                                                ],
                                                egui::Stroke::new(
                                                    1.0,
                                                    egui::Color32::from_rgba_unmultiplied(
                                                        200, 205, 215, 70,
                                                    ),
                                                ),
                                            );
                                            x += 14.0;
                                        }
                                    }
                                    // Track identity left accent bar.
                                    lp.rect_filled(
                                        egui::Rect::from_min_max(
                                            cr.min,
                                            egui::pos2(
                                                (cr.left() + 3.0).min(cr.right()),
                                                cr.bottom(),
                                            ),
                                        ),
                                        1.0,
                                        clip_accent.gamma_multiply(if clip.muted { 0.4 } else { 1.0 }),
                                    );
                                    lp.rect_stroke(
                                        cr,
                                        4.0,
                                        egui::Stroke::new(
                                            if focused {
                                                2.5
                                            } else if selected {
                                                2.0
                                            } else {
                                                1.0
                                            },
                                            if focused {
                                                theme::role::FOCUS
                                            } else {
                                                clip_outline(clip_accent, selected)
                                            },
                                        ),
                                        egui::StrokeKind::Inside,
                                    );

                                    let header_h = CLIP_HEADER_HEIGHT;
                                    let header_rect = egui::Rect::from_min_max(
                                        cr.min,
                                        egui::pos2(
                                            cr.right(),
                                            (cr.top() + header_h).min(cr.bottom()),
                                        ),
                                    );
                                    lp.rect_filled(
                                        header_rect,
                                        CLIP_HEADER_RADIUS,
                                        egui::Color32::from_rgba_unmultiplied(0, 0, 0, 56),
                                    );
                                    if self.clip_renaming.as_ref().is_some_and(|r| {
                                        (r.0, r.1) == (track_id, SelectedClip::Midi(clip.id))
                                    }) {
                                        rename_rect = Some(header_rect.intersect(lp.clip_rect()));
                                    }
                                    lp.with_clip_rect(header_rect).text(
                                        egui::pos2(cr.left() + 6.0, cr.top() + 2.0),
                                        egui::Align2::LEFT_TOP,
                                        format!(
                                            "{}MIDI · {}",
                                            if clip.muted { "[Muted] " } else { "" },
                                            clip.name
                                        ),
                                        egui::FontId::proportional(11.0),
                                        egui::Color32::WHITE,
                                    );
                                    if clip.takes.len() > 1 {
                                        let rect = paint_take_pill(
                                            &lp,
                                            cr,
                                            clip.takes.len(),
                                            clip.active_take,
                                        );
                                        self.take_pill_rects_next
                                            .push((track_id, SelectedClip::Midi(clip.id), rect));
                                    }

                                    let preview_rect = egui::Rect::from_min_max(
                                        egui::pos2(cr.left() + 2.0, cr.top() + header_h + 2.0),
                                        egui::pos2(cr.right() - 2.0, cr.bottom() - 3.0),
                                    );
                                    if preview_rect.height() > 4.0 && !clip.notes.is_empty() {
                                        let (min_p, max_p) = clip
                                            .notes
                                            .iter()
                                            .fold((127_u8, 0_u8), |(lo, hi), n| {
                                                (lo.min(n.pitch), hi.max(n.pitch))
                                            });
                                        let span = f32::from((max_p.saturating_sub(min_p)).max(12));
                                        let clip_len_f = clip.length_ticks.max(1) as f32;
                                        let pp = lp.with_clip_rect(preview_rect);
                                        let draw_note = |start_t: u64, end_t: u64, pitch: u8| {
                                            let x0 = preview_rect.left()
                                                + preview_rect.width()
                                                    * (start_t as f32 / clip_len_f);
                                            let x1 = (preview_rect.left()
                                                + preview_rect.width()
                                                    * (end_t as f32 / clip_len_f))
                                                .max(x0 + 2.0);
                                            let norm_y =
                                                1.0 - (f32::from(pitch - min_p) / span);
                                            let y = preview_rect.top()
                                                + norm_y * (preview_rect.height() - 2.0);
                                            pp.line_segment(
                                                [egui::pos2(x0, y), egui::pos2(x1, y)],
                                                egui::Stroke::new(
                                                    2.0,
                                                    lerp_color(
                                                        track_accent,
                                                        egui::Color32::WHITE,
                                                        0.72,
                                                    ),
                                                ),
                                            );
                                        };
                                        if clip.looped {
                                            let cycle = clip.loop_cycle_ticks().max(1);
                                            for n in &clip.notes {
                                                if n.start_tick >= cycle {
                                                    continue;
                                                }
                                                let mut iter_start = 0_u64;
                                                let mut painted = 0_u64;
                                                while iter_start < clip.length_ticks
                                                    && painted
                                                        < daw_core::MAX_LOOP_ITERATIONS_PER_CLIP
                                                {
                                                    let s = iter_start + n.start_tick;
                                                    let e = (s + n.duration_ticks)
                                                        .min(iter_start + cycle)
                                                        .min(clip.length_ticks);
                                                    if e > s {
                                                        draw_note(s, e, n.pitch);
                                                    }
                                                    iter_start = iter_start.saturating_add(cycle);
                                                    painted += 1;
                                                }
                                            }
                                        } else {
                                            for n in &clip.notes {
                                                if n.start_tick >= clip.length_ticks {
                                                    continue;
                                                }
                                                let end_t = (n.start_tick + n.duration_ticks)
                                                    .min(clip.length_ticks);
                                                draw_note(n.start_tick, end_t, n.pitch);
                                            }
                                        }
                                    }
                                    if clip.looped {
                                        paint_loop_dividers(
                                            &lp,
                                            cr,
                                            clip.length_ticks,
                                            clip.loop_cycle_ticks(),
                                        );
                                    }
                                    if selected
                                        || hovered_clip.is_some_and(|(hit, _, _)| {
                                            hit == SelectedClip::Midi(clip.id)
                                        })
                                    {
                                        paint_clip_trim_handle(&lp, cr);
                                    }
                                }

                                // Paint Audio clips in this track (with downsampled peak waveforms).
                                for ac in &project.tracks[track_idx].audio_clips {
                                    let cr = clip_rect(
                                        lane_rect,
                                        ac.start_tick,
                                        ac.length_ticks,
                                        px_per_tick,
                                    );
                                    let selected = self
                                        .selection
                                        .contains(&(track_id, SelectedClip::Audio(ac.id)));
                                    let (_, focused) = register_clip(
                                        ui,
                                        cr,
                                        track_id,
                                        SelectedClip::Audio(ac.id),
                                        &ac.name,
                                        selected_track_id,
                                        selected_clip,
                                        editor_focus,
                                        &mut clip_has_focus,
                                    );
                                    // Off-screen clips stay registered (keyboard focus, screen
                                    // readers) but are not painted.
                                    if !cr.intersects(lp.clip_rect())
                                        && !self.clip_renaming.as_ref().is_some_and(|r| {
                                            (r.0, r.1) == (track_id, SelectedClip::Audio(ac.id))
                                        })
                                    {
                                        continue;
                                    }
                                    let decoded = audio_cache.get_cached(Path::new(&ac.file_path));
                                    let missing = decoded.is_none();

                                    let clip_accent = crate::clip_accent_color(
                                        &project.tracks[track_idx],
                                        ac.color,
                                    );
                                    let fill = if missing {
                                        egui::Color32::from_rgb(94, 44, 52)
                                    } else if track_muted || ac.muted {
                                        egui::Color32::from_rgb(66, 72, 82)
                                    } else {
                                        clip_fill(clip_accent, selected)
                                    };
                                    lp.rect_filled(cr, 4.0, fill);
                                    if ac.muted {
                                        let mut x = cr.left() + 6.0;
                                        while x < cr.right() - 4.0 {
                                            lp.line_segment(
                                                [
                                                    egui::pos2(x, cr.bottom() - 3.0),
                                                    egui::pos2(x + 8.0, cr.top() + 3.0),
                                                ],
                                                egui::Stroke::new(
                                                    1.0,
                                                    egui::Color32::from_rgba_unmultiplied(
                                                        200, 205, 215, 70,
                                                    ),
                                                ),
                                            );
                                            x += 14.0;
                                        }
                                    }
                                    lp.rect_filled(
                                        egui::Rect::from_min_max(
                                            cr.min,
                                            egui::pos2(
                                                (cr.left() + 3.0).min(cr.right()),
                                                cr.bottom(),
                                            ),
                                        ),
                                        1.0,
                                        track_accent,
                                    );
                                    lp.rect_stroke(
                                        cr,
                                        4.0,
                                        egui::Stroke::new(
                                            if focused {
                                                2.5
                                            } else if selected {
                                                2.0
                                            } else {
                                                1.0
                                            },
                                            if focused {
                                                theme::role::FOCUS
                                            } else if missing {
                                                egui::Color32::from_rgb(220, 108, 108)
                                            } else {
                                                clip_outline(clip_accent, selected)
                                            },
                                        ),
                                        egui::StrokeKind::Inside,
                                    );

                                    let header_h = CLIP_HEADER_HEIGHT;
                                    let header_rect = egui::Rect::from_min_max(
                                        cr.min,
                                        egui::pos2(
                                            cr.right(),
                                            (cr.top() + header_h).min(cr.bottom()),
                                        ),
                                    );
                                    lp.rect_filled(
                                        header_rect,
                                        CLIP_HEADER_RADIUS,
                                        egui::Color32::from_rgba_unmultiplied(0, 0, 0, 56),
                                    );
                                    if self.clip_renaming.as_ref().is_some_and(|r| {
                                        (r.0, r.1) == (track_id, SelectedClip::Audio(ac.id))
                                    }) {
                                        rename_rect = Some(header_rect.intersect(lp.clip_rect()));
                                    }
                                    let mut title_label = if missing {
                                        format!("AUD · {} (missing)", ac.name)
                                    } else if ac.muted {
                                        format!("[Muted] AUD · {}", ac.name)
                                    } else {
                                        format!("AUD · {}", ac.name)
                                    };
                                    if ac.has_pitch_shift() {
                                        let semis = i32::from(ac.pitch_semitones);
                                        let cents = ac.detune_cents.round() as i32;
                                        title_label.push_str(&match (semis, cents) {
                                            (0, c) => format!(" ({c:+} ct)"),
                                            (s, 0) => format!(" ({s:+} st)"),
                                            (s, c) => format!(" ({s:+} st {c:+} ct)"),
                                        });
                                    }
                                    lp.with_clip_rect(header_rect).text(
                                        egui::pos2(cr.left() + 6.0, cr.top() + 2.0),
                                        egui::Align2::LEFT_TOP,
                                        title_label,
                                        egui::FontId::proportional(11.0),
                                        egui::Color32::WHITE,
                                    );
                                    if ac.takes.len() > 1 {
                                        let rect = paint_take_pill(
                                            &lp,
                                            cr,
                                            ac.takes.len(),
                                            ac.active_take,
                                        );
                                        self.take_pill_rects_next
                                            .push((track_id, SelectedClip::Audio(ac.id), rect));
                                    }

                                    let preview_rect = egui::Rect::from_min_max(
                                        egui::pos2(cr.left() + 2.0, cr.top() + header_h + 2.0),
                                        egui::pos2(cr.right() - 2.0, cr.bottom() - 3.0),
                                    );
                                    if let Some(buf) = decoded
                                        && preview_rect.height() > 4.0
                                        && !buf.peaks.is_empty()
                                    {
                                        draw_arranged_waveform(
                                            &lp.with_clip_rect(preview_rect),
                                            preview_rect,
                                            buf,
                                            ac,
                                            &tempo,
                                            lerp_color(clip_accent, egui::Color32::WHITE, 0.72),
                                        );
                                    }
                                    paint_fades(&lp, cr, ac, px_per_tick);
                                    if ac.looped {
                                        paint_loop_dividers(
                                            &lp,
                                            cr,
                                            ac.length_ticks,
                                            ac.loop_cycle_ticks(),
                                        );
                                    }
                                    if selected
                                        || hovered_clip.is_some_and(|(hit, _, _)| {
                                            hit == SelectedClip::Audio(ac.id)
                                        })
                                    {
                                        paint_clip_trim_handle(&lp, cr);
                                        if cr.width() >= 24.0 {
                                            for (_, center) in fade_handle_centers(cr, ac, px_per_tick) {
                                                lp.circle(
                                                    center,
                                                    4.0,
                                                    egui::Color32::WHITE,
                                                    egui::Stroke::new(1.0, egui::Color32::from_black_alpha(160)),
                                                );
                                            }
                                        }
                                    }
                                }
                                // Automatic crossfade X-zones for overlapping neighbors.
                                {
                                    let mut sorted: Vec<&daw_core::AudioClip> = project.tracks
                                        [track_idx]
                                        .audio_clips
                                        .iter()
                                        .collect();
                                    sorted.sort_by_key(|ac| (ac.start_tick, ac.id));
                                    for pair in sorted.windows(2) {
                                        let (a, b) = (pair[0], pair[1]);
                                        let a_end = a
                                            .start_tick
                                            .saturating_add(a.length_ticks);
                                        let b_end = b
                                            .start_tick
                                            .saturating_add(b.length_ticks);
                                        if a_end <= b.start_tick
                                            || b.start_tick <= a.start_tick
                                            || a_end >= b_end
                                        {
                                            continue;
                                        }
                                        let x0 = lane_rect.left()
                                            + b.start_tick as f32 * px_per_tick;
                                        let x1 = lane_rect.left()
                                            + a_end as f32 * px_per_tick;
                                        let zone = egui::Rect::from_min_max(
                                            egui::pos2(x0, lane_rect.top()),
                                            egui::pos2(x1, lane_rect.bottom()),
                                        );
                                        if x1 <= x0 || !lp.clip_rect().intersects(zone) {
                                            continue;
                                        }
                                        let stroke = egui::Stroke::new(
                                            1.0,
                                            egui::Color32::from_white_alpha(90),
                                        );
                                        lp.line_segment(
                                            [
                                                egui::pos2(x0, lane_rect.top()),
                                                egui::pos2(x1, lane_rect.bottom()),
                                            ],
                                            stroke,
                                        );
                                        lp.line_segment(
                                            [
                                                egui::pos2(x0, lane_rect.bottom()),
                                                egui::pos2(x1, lane_rect.top()),
                                            ],
                                            stroke,
                                        );
                                    }
                                }
                                // Live recording preview block on armed track.
                                if let Some((rec_track, rec_start, rec_end)) = recording_preview
                                    && rec_track == track_id
                                {
                                    let rec_len =
                                        rec_end.saturating_sub(rec_start).max(ticks_per_beat);
                                    let rec_rect =
                                        clip_rect(lane_rect, rec_start, rec_len, px_per_tick);
                                    lp.rect_filled(
                                        rec_rect,
                                        4.0,
                                        egui::Color32::from_rgb(150, 38, 46),
                                    );
                                    lp.rect_stroke(
                                        rec_rect,
                                        4.0,
                                        egui::Stroke::new(
                                            2.0,
                                            egui::Color32::from_rgb(255, 118, 118),
                                        ),
                                        egui::StrokeKind::Inside,
                                    );
                                    if !self.recording_peaks.is_empty() {
                                        let wave = lp.with_clip_rect(rec_rect.shrink(2.0));
                                        let mid = rec_rect.center().y + 6.0;
                                        let half = (rec_rect.height() - 20.0).max(4.0) * 0.5;
                                        let rate = self.recording_sample_rate.max(1);
                                        let start_sample = tempo.tick_to_sample(rec_start, rate);
                                        let bucket_frames = crate::recording::RECORDING_PEAK_FRAMES as u64;
                                        let step_ticks = tempo.sample_to_tick_f64(start_sample + bucket_frames, rate) - rec_start as f64;
                                        let step_px = step_ticks as f32 * px_per_tick;
                                        // Merge peaks so each drawn column is at least a pixel wide.
                                        let per_px = (1.0 / step_px.max(1e-3)).ceil().max(1.0) as usize;
                                        for (column, chunk) in self.recording_peaks.chunks(per_px).enumerate() {
                                            let peak = chunk.iter().fold(0.0_f32, |a, &b| a.max(b)).min(1.0);
                                            let sample = start_sample.saturating_add((column * per_px) as u64 * bucket_frames);
                                            let tick = tempo.sample_to_tick_f64(sample, rate);
                                            let x = rec_rect.left() + (tick - rec_start as f64).max(0.0) as f32 * px_per_tick;
                                            if x > rec_rect.right() {
                                                break;
                                            }
                                            let h = (peak * half).max(0.5);
                                            wave.vline(x, (mid - h)..=(mid + h), egui::Stroke::new(1.0, egui::Color32::from_rgb(255, 214, 214)));
                                        }
                                    }
                                    lp.with_clip_rect(rec_rect).text(
                                        egui::pos2(rec_rect.left() + 6.0, rec_rect.top() + 3.0),
                                        egui::Align2::LEFT_TOP,
                                        "● Recording…",
                                        egui::FontId::proportional(11.0),
                                        egui::Color32::WHITE,
                                    );
                                }
                                if !frozen {
                                    let params: Vec<AutoParam> = self
                                        .automation_lanes
                                        .get(&track_id)
                                        .cloned()
                                        .unwrap_or_default();
                                    for param in params {
                                        let (sub_rect, sub_resp) = ui.allocate_exact_size(
                                            egui::vec2(canvas_width, AUTO_LANE_HEIGHT),
                                            egui::Sense::click_and_drag(),
                                        );
                                        lanes_bottom = sub_rect.bottom();
                                        self.automation_lane(
                                            ui,
                                            project,
                                            LaneTarget::Track(track_id),
                                            param,
                                            sub_rect,
                                            &sub_resp,
                                            px_per_tick,
                                            snap_step,
                                            &mut out,
                                        );
                                    }
                                    // Vertical take lanes (swipe-comping): one
                                    // row per take; dragging across a row comps
                                    // that take into the clip over the range.
                                    if self.expanded_takes.contains(&track_id) {
                                        let track = &project.tracks[track_idx];
                                        let take_count = track
                                            .clips
                                            .iter()
                                            .map(|c| c.takes.len())
                                            .max()
                                            .into_iter()
                                            .chain(
                                                track
                                                    .audio_clips
                                                    .iter()
                                                    .map(|c| c.takes.len()),
                                            )
                                            .max()
                                            .unwrap_or(0);
                                        if take_count > 1 {
                                            // Snapshot take structure before lending `project` mutably on swipe.
                                            let midi_takes: Vec<(u64, usize, usize)> = track
                                                .clips
                                                .iter()
                                                .filter(|c| c.takes.len() > 1)
                                                .map(|c| (c.id, c.active_take, c.takes.len()))
                                                .collect();
                                            let audio_takes: Vec<(u64, usize, usize)> = track
                                                .audio_clips
                                                .iter()
                                                .filter(|c| c.takes.len() > 1)
                                                .map(|c| (c.id, c.active_take, c.takes.len()))
                                                .collect();
                                            let accent = crate::track_accent_color(track);
                                            for take_idx in 0..take_count {
                                                let (sub_rect, sub_resp) =
                                                    ui.allocate_exact_size(
                                                        egui::vec2(
                                                            canvas_width,
                                                            TAKE_LANE_HEIGHT,
                                                        ),
                                                        egui::Sense::click_and_drag(),
                                                    );
                                                lanes_bottom = sub_rect.bottom();
                                                let lp = ui.painter();
                                                lp.rect_filled(
                                                    sub_rect,
                                                    2.0,
                                                    if take_idx % 2 == 0 {
                                                        egui::Color32::from_rgb(24, 29, 38)
                                                    } else {
                                                        egui::Color32::from_rgb(20, 24, 32)
                                                    },
                                                );
                                                // Mini previews per clip on this take row.
                                                for clip in
                                                    project.tracks[track_idx].clips.iter()
                                                {
                                                    let Some(take) =
                                                        clip.takes.get(take_idx)
                                                    else {
                                                        continue;
                                                    };
                                                    let cr = clip_rect(
                                                        sub_rect,
                                                        clip.start_tick,
                                                        clip.length_ticks,
                                                        px_per_tick,
                                                    );
                                                    if clip.active_take == take_idx {
                                                        lp.rect_stroke(
                                                            cr,
                                                            2.0,
                                                            egui::Stroke::new(
                                                                1.5,
                                                                accent,
                                                            ),
                                                            egui::StrokeKind::Inside,
                                                        );
                                                    }
                                                    for note in &take.notes {
                                                        let nx = cr.left()
                                                            + note.start_tick as f32
                                                                * px_per_tick;
                                                        let nw = (note.duration_ticks
                                                            as f32
                                                            * px_per_tick)
                                                            .max(2.0);
                                                        lp.rect_filled(
                                                            egui::Rect::from_min_size(
                                                                egui::pos2(nx, cr.top() + 4.0),
                                                                egui::vec2(
                                                                    nw,
                                                                    (cr.height() - 8.0)
                                                                        .max(3.0),
                                                                ),
                                                            ),
                                                            1.0,
                                                            accent.gamma_multiply(0.7),
                                                        );
                                                    }
                                                }
                                                for ac in
                                                    project.tracks[track_idx].audio_clips.iter()
                                                {
                                                    let Some(take) =
                                                        ac.takes.get(take_idx)
                                                    else {
                                                        continue;
                                                    };
                                                    let cr = clip_rect(
                                                        sub_rect,
                                                        ac.start_tick,
                                                        ac.length_ticks,
                                                        px_per_tick,
                                                    );
                                                    if ac.active_take == take_idx {
                                                        lp.rect_stroke(
                                                            cr,
                                                            2.0,
                                                            egui::Stroke::new(
                                                                1.5,
                                                                accent,
                                                            ),
                                                            egui::StrokeKind::Inside,
                                                        );
                                                    }
                                                    if let Some(buf) = audio_cache
                                                        .get_cached(Path::new(
                                                            &take.file_path,
                                                        ))
                                                    {
                                                        let mut view = ac.clone();
                                                        view.offset_secs =
                                                            take.offset_secs;
                                                        draw_arranged_waveform(
                                                            &lp.with_clip_rect(cr),
                                                            cr.shrink(1.0),
                                                            buf,
                                                            &view,
                                                            &tempo,
                                                            accent.gamma_multiply(0.8),
                                                        );
                                                    }
                                                }
                                                // Swipe-comp on drag release; plain click activates the take.
                                                let drag_range = if sub_resp.dragged()
                                                    || sub_resp.drag_stopped()
                                                {
                                                    let origin = ui.input(|i| {
                                                        i.pointer.press_origin()
                                                    });
                                                    let current = sub_resp
                                                        .interact_pointer_pos()
                                                        .or_else(|| {
                                                            ui.input(|i| {
                                                                i.pointer.latest_pos()
                                                            })
                                                        });
                                                    match (origin, current) {
                                                        (Some(a), Some(b)) => {
                                                            let t0 = snap_tick_floor(
                                                                pointer_tick(
                                                                    a,
                                                                    sub_rect,
                                                                    px_per_tick,
                                                                ),
                                                                snap_step,
                                                            );
                                                            let t1 = snap_tick_floor(
                                                                pointer_tick(
                                                                    b,
                                                                    sub_rect,
                                                                    px_per_tick,
                                                                ),
                                                                snap_step,
                                                            );
                                                            Some((t0.min(t1), t0.max(t1)))
                                                        }
                                                        _ => None,
                                                    }
                                                } else {
                                                    None
                                                };
                                                if sub_resp.drag_stopped()
                                                    && let Some((t0, t1)) = drag_range
                                                    && t1 > t0
                                                {
                                                    let mut comped = false;
                                                    // No early exit: a swipe spanning
                                                    // several clips comps them all.
                                                    for &(cid, _, tc) in &midi_takes {
                                                        if take_idx < tc
                                                            && project.comp_midi_take_range(
                                                                track_id,
                                                                cid,
                                                                take_idx,
                                                                t0,
                                                                t1,
                                                            )
                                                        {
                                                            comped = true;
                                                            out.sequence_dirty = true;
                                                        }
                                                    }
                                                    // Mixed swipes comp both: audio takes
                                                    // comp even when MIDI already comped.
                                                    for &(cid, _, tc) in &audio_takes {
                                                            if take_idx < tc
                                                                && project.comp_audio_take_range(
                                                                    track_id,
                                                                    cid,
                                                                    take_idx,
                                                                    t0,
                                                                    t1,
                                                                )
                                                            {
                                                                comped = true;
                                                                out.audio_clips_dirty =
                                                                    true;
                                                            }
                                                    }
                                                    if comped {
                                                        out.discrete_edited = true;
                                                        out.status =
                                                            Some(format!(
                                                                "Comped Take {} into the clip",
                                                                take_idx + 1
                                                            ));
                                                    }
                                                } else if sub_resp.clicked() {
                                                    let pos = sub_resp
                                                        .interact_pointer_pos()
                                                        .or_else(|| {
                                                            ui.input(|i| {
                                                                i.pointer.latest_pos()
                                                            })
                                                        });
                                                    if let Some(pos) = pos {
                                                        let tick = pointer_tick(
                                                            pos,
                                                            sub_rect,
                                                            px_per_tick,
                                                        );
                                                        // Only the clip covering the clicked tick switches.
                                                        for &(cid, active, tc) in
                                                            &midi_takes
                                                        {
                                                            let covers = project
                                                                .clip(track_id, cid)
                                                                .is_some_and(|c| {
                                                                    c.start_tick <= tick
                                                                        && tick
                                                                            < c.start_tick
                                                                                .saturating_add(
                                                                                    c.length_ticks,
                                                                                )
                                                                });
                                                            if covers
                                                                && take_idx < tc
                                                                && take_idx != active
                                                                && project.set_midi_clip_take(
                                                                    track_id,
                                                                    cid,
                                                                    take_idx,
                                                                )
                                                            {
                                                                out.sequence_dirty = true;
                                                                out.discrete_edited = true;
                                                                break;
                                                            }
                                                        }
                                                        for &(cid, active, tc) in
                                                            &audio_takes
                                                        {
                                                            let covers = project
                                                                .audio_clip(track_id, cid)
                                                                .is_some_and(|c| {
                                                                    c.start_tick <= tick
                                                                        && tick < c.end_tick()
                                                                });
                                                            if covers
                                                                && take_idx < tc
                                                                && take_idx != active
                                                                && project.set_audio_clip_take(
                                                                    track_id,
                                                                    cid,
                                                                    take_idx,
                                                                )
                                                            {
                                                                out.audio_clips_dirty = true;
                                                                out.discrete_edited = true;
                                                                break;
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            if self.show_master_automation {
                                let (header_rect, _) = ui.allocate_exact_size(
                                    egui::vec2(canvas_width, lane_height),
                                    egui::Sense::hover(),
                                );
                                lanes_bottom = header_rect.bottom();
                                let lp = ui.painter_at(header_rect);
                                lp.rect_filled(
                                    header_rect,
                                    0.0,
                                    egui::Color32::from_rgb(28, 33, 42),
                                );
                                lp.text(
                                    header_rect.left_center() + egui::vec2(8.0, 0.0),
                                    egui::Align2::LEFT_CENTER,
                                    "MASTER BUS · fader & insert automation",
                                    egui::FontId::proportional(11.0),
                                    theme::palette::TEXT_MUTED,
                                );
                                let master_lanes = self.master_auto_lanes.clone();
                                for param in master_lanes {
                                    let (sub_rect, sub_resp) = ui.allocate_exact_size(
                                        egui::vec2(canvas_width, AUTO_LANE_HEIGHT),
                                        egui::Sense::click_and_drag(),
                                    );
                                    lanes_bottom = sub_rect.bottom();
                                    self.automation_lane(
                                        ui,
                                        project,
                                        LaneTarget::Master,
                                        param,
                                        sub_rect,
                                        &sub_resp,
                                        px_per_tick,
                                        snap_step,
                                        &mut out,
                                    );
                                }
                            }

                            let pointer = ui.input(|input| {
                                input
                                    .pointer
                                    .interact_pos()
                                    .or_else(|| input.pointer.latest_pos())
                            });
                            let drop_lane = pointer.and_then(|pos| {
                                lane_rects
                                    .iter()
                                    .find(|(track, _, visible)| {
                                        visible.contains(pos)
                                            && project
                                                .track(*track)
                                                .is_some_and(daw_core::Track::accepts_clips)
                                    })
                                    .map(|&(track, rect, _)| (track, rect, pos))
                            });
                            if let Some((track, rect, pos)) = drop_lane {
                                let tick = snap_tick_floor(
                                    pointer_tick(pos, rect, px_per_tick),
                                    snap_step,
                                );
                                self.file_drop_target = Some((track, tick));
                                if self.browser_file_dragging
                                    || ui.input(|input| !input.raw.hovered_files.is_empty())
                                {
                                    ui.painter().rect_filled(rect, 2.0, theme::role::ACCENT.gamma_multiply(0.18));
                                    let x = rect.left() + tick as f32 * px_per_tick;
                                    ui.painter().vline(
                                        x,
                                        rect.y_range(),
                                        egui::Stroke::new(2.0, theme::role::DROP_TARGET),
                                    );
                                    ui.painter().text(
                                        egui::pos2(x + 5.0, rect.center().y),
                                        egui::Align2::LEFT_CENTER,
                                        format!(
                                            "Drop on {} · {}",
                                            project.track(track).unwrap().name,
                                            daw_core::tick_to_musical_position(tick, sig)
                                        ),
                                        egui::FontId::proportional(12.0),
                                        theme::role::DROP_TARGET,
                                    );
                                }
                            } else if project.tracks.len() < MAX_TRACKS
                                && let Some(pos) = pointer
                                && let Some((_, last_rect, _)) = lane_rects.last()
                                && pos.y > last_rect.bottom()
                                && last_rect.contains(egui::pos2(pos.x, last_rect.center().y))
                            {
                                // Below the last lane: dropping creates a new
                                // track with the imported clip.
                                let tick = snap_tick_floor(
                                    pointer_tick(pos, *last_rect, px_per_tick),
                                    snap_step,
                                );
                                self.file_drop_new_track_tick = Some(tick);
                                if self.browser_file_dragging
                                    || ui.input(|input| !input.raw.hovered_files.is_empty())
                                {
                                    let zone = egui::Rect::from_min_max(
                                        egui::pos2(last_rect.left(), last_rect.bottom()),
                                        egui::pos2(last_rect.right(), last_rect.bottom() + 28.0),
                                    );
                                    ui.painter().rect_filled(
                                        zone,
                                        2.0,
                                        theme::role::ACCENT.gamma_multiply(0.18),
                                    );
                                    ui.painter().text(
                                        egui::pos2(zone.left() + 6.0, zone.center().y),
                                        egui::Align2::LEFT_CENTER,
                                        format!(
                                            "Drop to create a new track · {}",
                                            daw_core::tick_to_musical_position(tick, sig)
                                        ),
                                        egui::FontId::proportional(12.0),
                                        theme::role::DROP_TARGET,
                                    );
                                }
                            }
                            match self.drag {
                                TimelineDrag::Moving {
                                    track_id,
                                    clip,
                                    grab_offset_ticks,
                                } => {
                                    // Off the lanes (above, below, or over the headers) the
                                    // clip follows the nearest lane rather than cancelling.
                                    let move_lane = drop_lane.or_else(|| {
                                        let pos = pointer?;
                                        lane_rects
                                            .iter()
                                            .min_by(|a, b| {
                                                let d = |r: &egui::Rect| {
                                                    (pos.y.clamp(r.top(), r.bottom()) - pos.y).abs()
                                                };
                                                d(&a.2).total_cmp(&d(&b.2))
                                            })
                                            .map(|&(track, rect, _)| (track, rect, pos))
                                    });
                                    if let Some((target, rect, pos)) = move_lane
                                        && let Some((old_start, length)) =
                                            clip.bounds(project, track_id)
                                    {
                                        let relative = (pointer_tick(pos, rect, px_per_tick) as i64
                                            - grab_offset_ticks)
                                            .max(0)
                                            as u64;
                                        let tick = snap_tick(relative, snap_step);
                                        let group = if self.selection.len() > 1
                                            && self.selection.contains(&(track_id, clip))
                                        {
                                            self.selection.clone()
                                        } else {
                                            vec![(track_id, clip)]
                                        };
                                        // Track delta is in project.tracks index space
                                        // (what `move_clips` expects), NOT lane-rect
                                        // space: collapsed-group members have no lane,
                                        // so lane indices diverge from track indices.
                                        let proj_index_of = |id: u64| {
                                            project.tracks.iter().position(|t| t.id == id)
                                        };
                                        let track_delta = proj_index_of(target).unwrap_or(0) as i64
                                            - proj_index_of(track_id).unwrap_or(0) as i64;
                                        let earliest = clipboard::group_span(project, &group)
                                            .map_or(0, |(start, _)| start);
                                        let tick_delta = (tick as i64 - old_start as i64)
                                            .max(-(earliest as i64));
                                        // Drops must land on visible, clip-accepting tracks.
                                        let fits = group.iter().all(|&(t, _)| {
                                            proj_index_of(t).is_some_and(|i| {
                                                let to = i as i64 + track_delta;
                                                (0..project.tracks.len() as i64).contains(&to)
                                                    && project.tracks[to as usize].accepts_clips()
                                                    && !self.track_hidden(project, to as usize)
                                                    && lane_rects.iter().any(|(lane_track, _, _)| {
                                                        *lane_track
                                                            == project.tracks[to as usize].id
                                                    })
                                            })
                                        });
                                        if fits {
                                            for &(member_track, member) in &group {
                                                let Some((start, len)) =
                                                    member.bounds(project, member_track)
                                                else {
                                                    continue;
                                                };
                                                let Some(dest_idx) = proj_index_of(member_track)
                                                    .and_then(|i| {
                                                        usize::try_from(i as i64 + track_delta)
                                                            .ok()
                                                    })
                                                else {
                                                    continue;
                                                };
                                                let dest_track_id = project.tracks[dest_idx].id;
                                                let Some(lane) = lane_rects
                                                    .iter()
                                                    .position(|(t, _, _)| *t == dest_track_id)
                                                else {
                                                    continue;
                                                };
                                                let at = (start as i64 + tick_delta) as u64;
                                                let label = if member == clip {
                                                    format!(
                                                        "{} · {}",
                                                        project
                                                            .track(lane_rects[lane].0)
                                                            .map_or("", |t| t.name.as_str()),
                                                        daw_core::tick_to_musical_position(at, sig)
                                                    )
                                                } else {
                                                    String::new()
                                                };
                                                paint_placement(
                                                    ui,
                                                    clip_rect(lane_rects[lane].1, at, len, px_per_tick),
                                                    &label,
                                                );
                                            }
                                            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                                        } else {
                                            ui.ctx().set_cursor_icon(egui::CursorIcon::NotAllowed);
                                        }
                                        if release && fits {
                                            if group.len() == 1 {
                                                if clip.move_to(project, track_id, target, tick) {
                                                    if self.auto_follow {
                                                        project.carry_automation_on_move(
                                                            track_id,
                                                            target,
                                                            old_start,
                                                            old_start + length,
                                                            tick as i64 - old_start as i64,
                                                        );
                                                    }
                                                    self.selection = vec![(target, clip)];
                                                    *selected_track_id = Some(target);
                                                    *selected_clip = Some(clip);
                                                    mark_clip_edit(&mut out, clip);
                                                }
                                            } else if (tick_delta, track_delta) != (0, 0)
                                                && let Some(moved) = clipboard::move_clips(
                                                    project,
                                                    &group,
                                                    tick_delta,
                                                    track_delta,
                                                    self.auto_follow,
                                                )
                                            {
                                                mark_group_edit(&mut out, &moved);
                                                if let Some(&(t, c)) =
                                                    moved.iter().find(|(_, c)| *c == clip)
                                                {
                                                    *selected_track_id = Some(t);
                                                    *selected_clip = Some(c);
                                                }
                                                self.selection = moved;
                                            }
                                        }
                                        let _ = length;
                                    } else {
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::NotAllowed);
                                    }
                                }
                                TimelineDrag::Trimming {
                                    track_id,
                                    clip,
                                    start,
                                } => {
                                    if let Some(pos) = pointer
                                        && let Some((_, rect, _)) =
                                            lane_rects.iter().find(|(id, _, _)| *id == track_id)
                                        && let Some((old_start, length)) =
                                            clip.bounds(project, track_id)
                                    {
                                        let tick = snap_tick(
                                            pointer_tick(pos, *rect, px_per_tick),
                                            snap_step,
                                        );
                                        let end = old_start.saturating_add(length);
                                        let min_len = snap_step.max(60);
                                        let (next_start, next_length) = if start {
                                            let next = clip
                                                .trim_start_tick(project, track_id, tick.min(end.saturating_sub(min_len.min(length))))
                                                .unwrap_or(old_start);
                                            (next, end.saturating_sub(next).max(1))
                                        } else {
                                            (old_start, tick.saturating_sub(old_start).max(min_len))
                                        };
                                        paint_placement(
                                            ui,
                                            clip_rect(*rect, next_start, next_length, px_per_tick),
                                            &format_clip_length(
                                                next_length,
                                                ticks_per_bar,
                                                ticks_per_beat,
                                            ),
                                        );
                                        ui.ctx()
                                            .set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                                        if release {
                                            let changed =
                                                if start {
                                                    clip.trim_start(project, track_id, next_start)
                                                } else {
                                                    match clip {
                                                        SelectedClip::Midi(id) => project
                                                            .resize_clip(track_id, id, next_length),
                                                        SelectedClip::Audio(id) => project
                                                            .resize_audio_clip(
                                                                track_id,
                                                                id,
                                                                next_length,
                                                            ),
                                                    }
                                                };
                                            if changed {
                                                mark_clip_edit(&mut out, clip);
                                            }
                                        }
                                    }
                                }
                                TimelineDrag::Fade {
                                    track_id,
                                    clip_id,
                                    fade_out,
                                } => {
                                    if let Some(pos) = pointer
                                        && let Some((_, rect, _)) =
                                            lane_rects.iter().find(|(id, _, _)| *id == track_id)
                                        && let Some(ac) = project.audio_clip_mut(track_id, clip_id)
                                    {
                                        let tick = pointer_tick(pos, *rect, px_per_tick);
                                        let end = ac.start_tick.saturating_add(ac.length_ticks);
                                        let previous = (ac.fade_in_ticks, ac.fade_out_ticks);
                                        if fade_out {
                                            ac.fade_out_ticks = end
                                                .saturating_sub(tick)
                                                .min(ac.length_ticks.saturating_sub(ac.fade_in_ticks));
                                        } else {
                                            ac.fade_in_ticks = tick
                                                .saturating_sub(ac.start_tick)
                                                .min(ac.length_ticks.saturating_sub(ac.fade_out_ticks));
                                        }
                                        out.audio_clips_dirty |= previous != (ac.fade_in_ticks, ac.fade_out_ticks);
                                        let (from, to) = if fade_out {
                                            (end.saturating_sub(ac.fade_out_ticks), end)
                                        } else {
                                            (ac.start_tick, ac.start_tick.saturating_add(ac.fade_in_ticks))
                                        };
                                        let secs = tempo.tick_to_seconds(to) - tempo.tick_to_seconds(from);
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                                        egui::Tooltip::always_open(
                                            ui.ctx().clone(),
                                            ui.layer_id(),
                                            egui::Id::unique("fade_drag_tip"),
                                            egui::PopupAnchor::Pointer,
                                        )
                                        .show(|ui| {
                                            ui.label(format!(
                                                "Fade {}: {}",
                                                if fade_out { "out" } else { "in" },
                                                theme::format_unit(secs, theme::Unit::Seconds)
                                            ));
                                        });
                                        if release {
                                            mark_clip_edit(&mut out, SelectedClip::Audio(clip_id));
                                        } else {
                                            out.gesture_active = true;
                                        }
                                    }
                                }
                                TimelineDrag::Slip {
                                    track_id,
                                    clip_id,
                                    start_x,
                                    start_offset_secs,
                                } => {
                                    let source_path =
                                        project.audio_clip(track_id, clip_id).map(|ac| {
                                            (ac.file_path.clone(), ac.start_tick)
                                        });
                                    if let Some(pos) = pointer
                                        && let Some((path, clip_start)) = source_path
                                        && let Some(buf) =
                                            audio_cache.get_cached(std::path::Path::new(&path))
                                    {
                                        let full_secs = buf.duration_secs();
                                        if let Some(ac) =
                                            project.audio_clip_mut(track_id, clip_id)
                                        {
                                            let window_secs =
                                                ac.source_duration_secs(&tempo);
                                            let max_offset =
                                                (full_secs - window_secs).max(0.0);
                                            let dtick = ((pos.x - start_x)
                                                / px_per_tick.max(1e-4))
                                                .round() as i64;
                                            let delta_secs = tempo.tick_to_seconds(
                                                clip_start.saturating_add_signed(dtick),
                                            ) - tempo.tick_to_seconds(clip_start);
                                            let new_offset = (start_offset_secs
                                                - delta_secs)
                                                .clamp(0.0, max_offset);
                                            if (ac.offset_secs - new_offset).abs()
                                                > f64::EPSILON
                                            {
                                                ac.offset_secs = new_offset;
                                                ac.warp_markers =
                                                    daw_core::shifted_warp_markers(
                                                        &self.slip_start_warp_markers,
                                                        new_offset - start_offset_secs,
                                                    );
                                                out.audio_clips_dirty = true;
                                            }
                                            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                                            if release {
                                                mark_clip_edit(
                                                    &mut out,
                                                    SelectedClip::Audio(clip_id),
                                                );
                                            } else {
                                                out.gesture_active = true;
                                            }
                                        }
                                    }
                                }
                                TimelineDrag::Marquee { origin, current } => {
                                    let current = pointer.unwrap_or(current);
                                    let band = egui::Rect::from_two_pos(origin, current);
                                    let mut selection = self.marquee_base.clone();
                                    for &(lane_track, rect, _) in &lane_rects {
                                        let Some(track) = project.track(lane_track) else {
                                            continue;
                                        };
                                        for clip in &track.clips {
                                            let entry = (lane_track, SelectedClip::Midi(clip.id));
                                            if !selection.contains(&entry)
                                                && clip_rect(
                                                    rect,
                                                    clip.start_tick,
                                                    clip.length_ticks,
                                                    px_per_tick,
                                                )
                                                .intersects(band)
                                            {
                                                selection.push(entry);
                                            }
                                        }
                                        for clip in &track.audio_clips {
                                            let entry =
                                                (lane_track, SelectedClip::Audio(clip.id));
                                            if !selection.contains(&entry)
                                                && clip_rect(
                                                    rect,
                                                    clip.start_tick,
                                                    clip.length_ticks,
                                                    px_per_tick,
                                                )
                                                .intersects(band)
                                            {
                                                selection.push(entry);
                                            }
                                        }
                                    }
                                    if let Some(&(track, clip)) = selection.last() {
                                        *selected_track_id = Some(track);
                                        *selected_clip = Some(clip);
                                    }
                                    self.selection = selection;
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
                                    // Overlay the band, clipped to the lanes area.
                                    if let (Some(first), Some(last)) =
                                        (lane_rects.first(), lane_rects.last())
                                    {
                                        let lanes_area = egui::Rect::from_min_max(
                                            egui::pos2(first.1.left(), first.1.top()),
                                            egui::pos2(last.1.right(), last.1.bottom()),
                                        );
                                        let shown = band.intersect(lanes_area);
                                        if shown.is_positive() {
                                            let painter = ui.painter_at(shown);
                                            painter.rect_filled(
                                                shown,
                                                1.0,
                                                egui::Color32::from_rgba_unmultiplied(
                                                    122, 224, 255, 28,
                                                ),
                                            );
                                            painter.rect_stroke(
                                                shown,
                                                1.0,
                                                egui::Stroke::new(
                                                    1.0,
                                                    egui::Color32::from_rgb(122, 224, 255),
                                                ),
                                                egui::StrokeKind::Inside,
                                            );
                                        }
                                    }
                                }
                                _ => {}
                            }

                            // Full-height loop-region wash across all lanes
                            // (translucent amber, dashed boundaries), under
                            // the playhead line but over the clips.
                            if let Some(top_y) = lanes_top {
                                let loop_region = project.transport.loop_region;
                                if loop_region.enabled && loop_region.is_valid() {
                                    let lx0 = lanes_left
                                        + (loop_region.start_tick as f32) * px_per_tick;
                                    let lx1 = lanes_left
                                        + (loop_region.end_tick as f32) * px_per_tick;
                                    let wash_rect = egui::Rect::from_min_max(
                                        egui::pos2(lx0.max(lanes_left), top_y),
                                        egui::pos2(lx1.min(lanes_right), lanes_bottom),
                                    );
                                    if wash_rect.is_positive() {
                                        let overlay = ui.painter_at(wash_rect);
                                        overlay.rect_filled(
                                            wash_rect,
                                            0.0,
                                            egui::Color32::from_rgba_unmultiplied(
                                                250, 194, 72, 34,
                                            ),
                                        );
                                        for x in [lx0, lx1] {
                                            paint_dashed_vline(
                                                &overlay,
                                                x,
                                                top_y,
                                                lanes_bottom,
                                                egui::Color32::from_rgb(250, 194, 72),
                                            );
                                        }
                                    }
                                }
                            }

                            // Vertical playhead line across all track lanes.
                            if let Some(top_y) = lanes_top {
                                let playhead_x = lanes_left + (playhead_tick as f32) * px_per_tick;
                                if playhead_x >= lanes_left && playhead_x <= lanes_right {
                                    let overlay = ui.painter_at(egui::Rect::from_min_max(
                                        egui::pos2(lanes_left, top_y),
                                        egui::pos2(lanes_right, lanes_bottom),
                                    ));
                                    overlay.line_segment(
                                        [
                                            egui::pos2(playhead_x, top_y),
                                            egui::pos2(playhead_x, lanes_bottom),
                                        ],
                                        egui::Stroke::new(
                                            1.8,
                                            egui::Color32::from_rgb(110, 232, 255),
                                        ),
                                    );
                                }
                            }
                        });
                    });
                    h_scroll_x = h_out.state.clamped_offset().x;
                    lanes_viewport = h_out.inner_rect;
                });
            });

        // 3. Paint & handle interaction on the pinned Bar/Beat Ruler synced to `h_scroll_x`.
        if let Some(response) = tempo_response {
            let changed = self.tempo_lane.draw(
                ui,
                &response,
                tempo_lane::LaneLayout {
                    origin_x: ruler_viewport_rect.left() - h_scroll_x,
                    px_per_tick,
                    snap_step,
                    end_tick: canvas_ticks,
                },
                project,
            );
            out.tempo_changed |= changed;
            out.discrete_edited |= changed;
        }
        if let Some(ruler_resp) = ruler_resp_opt {
            let ruler_origin_x = ruler_viewport_rect.left() - h_scroll_x;
            self.zoom_anchor = Some((
                ruler_viewport_rect.union(lanes_viewport),
                ruler_viewport_rect.left(),
                h_scroll_x,
            ));
            let first_tick = (h_scroll_x / px_per_tick).round() as u64;
            self.viewport_ticks = Some((
                first_tick,
                first_tick
                    .saturating_add((ruler_viewport_rect.width() / px_per_tick).ceil() as u64),
            ));
            ruler_resp.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::Role::Button,
                    true,
                    format!(
                        "Arrangement ruler · {}",
                        daw_core::tick_to_musical_position(playhead_tick, sig)
                    ),
                )
            });
            if ruler_resp.has_focus() && crate::editor_shortcuts_allowed(ui.ctx()) {
                let interval = snap_step.max(ticks_per_beat);
                if crate::key_pressed_once(ui, egui::Key::ArrowLeft) {
                    out.seek_tick = Some(playhead_tick.saturating_sub(interval));
                }
                if crate::key_pressed_once(ui, egui::Key::ArrowRight) {
                    out.seek_tick = Some(playhead_tick.saturating_add(interval).min(canvas_ticks));
                }
            }
            if ruler_resp.hovered() || ruler_resp.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let ruler_tick_at = |x: f32| {
                snap_tick(
                    ((x - ruler_origin_x).max(0.0) / px_per_tick) as u64,
                    snap_step,
                )
                .min(canvas_ticks)
            };
            // Marker flags along the ruler's bottom edge.
            let marker_font = egui::FontId::proportional(10.5);
            let marker_flags: Vec<(u64, egui::Rect)> = project
                .markers
                .iter()
                .map(|m| {
                    let x = ruler_origin_x + m.tick as f32 * px_per_tick;
                    let w = ui
                        .painter()
                        .layout_no_wrap(m.name.clone(), marker_font.clone(), egui::Color32::WHITE)
                        .size()
                        .x
                        + 10.0;
                    (
                        m.id,
                        egui::Rect::from_min_size(
                            egui::pos2(x, ruler_viewport_rect.bottom() - 13.0),
                            egui::vec2(w.min(160.0), 12.0),
                        ),
                    )
                })
                .collect();
            let marker_at = |pos: egui::Pos2| {
                marker_flags
                    .iter()
                    .rev()
                    .find(|(_, r)| r.expand2(egui::vec2(3.0, 1.0)).contains(pos))
                    .map(|(id, _)| *id)
            };
            if ruler_resp.secondary_clicked()
                && let Some(pos) = ruler_resp.interact_pointer_pos()
            {
                self.ruler_menu = (marker_at(pos), ruler_tick_at(pos.x));
            }
            egui::Popup::context_menu(&ruler_resp).show(|ui| {
                let (target, tick) = self.ruler_menu;
                if let Some(id) = target {
                    if ui.button("Rename Marker").clicked() {
                        let name = project
                            .markers
                            .iter()
                            .find(|m| m.id == id)
                            .map(|m| m.name.clone());
                        self.marker_renaming = name.map(|n| (id, n, false));
                        ui.close();
                    }
                    if ui.button("Delete Marker").clicked() {
                        out.discrete_edited |= project.delete_marker(id);
                        ui.close();
                    }
                } else if ui.button("Add Marker Here").clicked() {
                    project.add_marker(tick);
                    out.discrete_edited = true;
                    ui.close();
                }
                if ui
                    .add(egui::Button::new("Add Marker at Playhead").shortcut_text("M"))
                    .clicked()
                {
                    project.add_marker(playhead_tick);
                    out.discrete_edited = true;
                    ui.close();
                }
                let loop_region = project.transport.loop_region;
                if loop_region.enabled && loop_region.is_valid() {
                    ui.separator();
                    for (label, section) in [
                        ("Insert Loop Length as Silence", ClipAction::InsertSilence),
                        ("Delete Loop Time (Ripple)", ClipAction::DeleteTime),
                        ("Duplicate Loop Section", ClipAction::DuplicateTime),
                    ] {
                        if ui.button(label).clicked() {
                            actions.push(section);
                            ui.close();
                        }
                    }
                }
            });
            let press_marker = ui
                .input(|i| i.pointer.press_origin())
                .and_then(marker_at)
                .filter(|_| !ui.input(|i| i.modifiers.shift));
            if ruler_resp.drag_started()
                && let Some(id) = press_marker
            {
                self.drag = TimelineDrag::Marker { id };
                *editor_focus = EditorFocus::Timeline;
            } else if ruler_resp.drag_started() && ui.input(|i| i.modifiers.shift) {
                if let Some(pos) = ui.input(|input| input.pointer.press_origin()) {
                    self.drag = TimelineDrag::LoopNew {
                        anchor: ruler_tick_at(pos.x),
                    };
                }
                *editor_focus = EditorFocus::Timeline;
            } else if ruler_resp.drag_started() {
                self.drag = ui
                    .input(|input| input.pointer.press_origin())
                    .and_then(|pos| {
                        let region = project.transport.loop_region;
                        if !region.enabled {
                            return None;
                        }
                        [region.start_tick, region.end_tick]
                            .into_iter()
                            .enumerate()
                            .map(|(index, tick)| {
                                (
                                    index,
                                    (ruler_origin_x + tick as f32 * px_per_tick - pos.x).abs(),
                                )
                            })
                            .min_by(|a, b| a.1.total_cmp(&b.1))
                            .filter(|&(_, distance)| distance <= 7.0)
                            .map(|(index, _)| TimelineDrag::LoopEdge { start: index == 0 })
                    })
                    .unwrap_or(TimelineDrag::ScrubbingRuler);
                *editor_focus = EditorFocus::Timeline;
            }
            let mut loop_edge_preview_x: Option<f32> = None;
            if let TimelineDrag::LoopEdge { start } = self.drag
                && let Some(pos) = ui.input(|input| input.pointer.interact_pos())
            {
                let tick = snap_tick(
                    ((pos.x - ruler_origin_x).max(0.0) / px_per_tick) as u64,
                    snap_step,
                )
                .min(canvas_ticks);
                let region = &mut project.transport.loop_region;
                let next = if start {
                    tick.min(region.end_tick.saturating_sub(1))
                } else {
                    tick.max(region.start_tick.saturating_add(1))
                };
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                if release {
                    let endpoint = if start {
                        &mut region.start_tick
                    } else {
                        &mut region.end_tick
                    };
                    if *endpoint != next {
                        *endpoint = next;
                        out.loop_changed = true;
                        out.discrete_edited = true;
                    }
                } else {
                    // Painted after the ruler background below, or it would be covered.
                    loop_edge_preview_x = Some(ruler_origin_x + next as f32 * px_per_tick);
                }
            }
            let mut loop_new_preview: Option<(f32, f32)> = None;
            if let TimelineDrag::LoopNew { anchor } = self.drag
                && let Some(pos) = ui.input(|input| input.pointer.interact_pos())
            {
                let tick = ruler_tick_at(pos.x);
                let min_len = snap_step.max(1);
                let (mut start, mut end) = (anchor.min(tick), anchor.max(tick));
                if end - start < min_len {
                    end = (start + min_len).min(canvas_ticks.max(min_len));
                    start = end.saturating_sub(min_len);
                }
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                if release {
                    let region = &mut project.transport.loop_region;
                    if (region.start_tick, region.end_tick, region.enabled) != (start, end, true) {
                        region.start_tick = start;
                        region.end_tick = end;
                        region.enabled = true;
                        out.loop_changed = true;
                        out.discrete_edited = true;
                    }
                } else {
                    loop_new_preview = Some((
                        ruler_origin_x + start as f32 * px_per_tick,
                        ruler_origin_x + end as f32 * px_per_tick,
                    ));
                }
            }
            if let TimelineDrag::Marker { id } = self.drag
                && let Some(pos) = ui.input(|input| input.pointer.interact_pos())
            {
                project.move_marker(id, ruler_tick_at(pos.x));
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                if release {
                    out.discrete_edited = true;
                } else {
                    out.gesture_active = true;
                }
            }
            let clicked_marker = ruler_resp
                .interact_pointer_pos()
                .filter(|_| ruler_resp.clicked() || ruler_resp.double_clicked())
                .and_then(marker_at);
            if (ruler_resp.clicked()
                || (ruler_resp.dragged() && self.drag == TimelineDrag::ScrubbingRuler))
                && let Some(pos) = ruler_resp.interact_pointer_pos()
            {
                *editor_focus = EditorFocus::Timeline;
                let tick = (((pos.x - ruler_origin_x).max(0.0) / px_per_tick).round() as u64)
                    .min(canvas_ticks);
                if ruler_resp.clicked()
                    || ruler_resp.drag_started()
                    || self.last_ruler_seek != Some(tick)
                {
                    self.last_ruler_seek = Some(tick);
                    out.seek_tick = Some(tick);
                }
            }

            // A click on a flag jumps exactly to its marker; a double-click renames it.
            if let Some(id) = clicked_marker
                && let Some(marker) = project.markers.iter().find(|m| m.id == id)
            {
                out.seek_tick = Some(marker.tick);
                self.last_ruler_seek = Some(marker.tick);
                if ruler_resp.double_clicked() {
                    self.marker_renaming = Some((id, marker.name.clone(), false));
                }
            }

            let rp = ui.painter_at(ruler_viewport_rect);
            rp.rect_filled(
                ruler_viewport_rect,
                0.0,
                egui::Color32::from_rgb(24, 28, 36),
            );
            if ruler_resp.has_focus() {
                rp.rect_stroke(
                    ruler_viewport_rect,
                    2.0,
                    egui::Stroke::new(2.0, theme::role::FOCUS),
                    egui::StrokeKind::Inside,
                );
            }

            let loop_region = project.transport.loop_region;
            if loop_region.enabled && loop_region.is_valid() {
                let lx0 = ruler_origin_x + (loop_region.start_tick as f32) * px_per_tick;
                let lx1 = ruler_origin_x + (loop_region.end_tick as f32) * px_per_tick;
                let bracket = egui::Rect::from_min_max(
                    egui::pos2(lx0, ruler_viewport_rect.top()),
                    egui::pos2(lx1, ruler_viewport_rect.bottom()),
                );
                rp.rect_filled(
                    bracket,
                    0.0,
                    egui::Color32::from_rgba_unmultiplied(250, 194, 72, 42),
                );
                rp.line_segment(
                    [
                        egui::pos2(lx0, ruler_viewport_rect.top() + 1.0),
                        egui::pos2(lx1, ruler_viewport_rect.top() + 1.0),
                    ],
                    egui::Stroke::new(3.0, egui::Color32::from_rgb(250, 194, 72)),
                );
                for x in [lx0, lx1] {
                    rp.vline(
                        x,
                        ruler_viewport_rect.y_range(),
                        egui::Stroke::new(2.0, theme::role::LOOP),
                    );
                }
            }

            let punch = project.transport.punch_region;
            if (punch.punch_in || punch.punch_out) && punch.is_valid() {
                let px0 = ruler_origin_x + (punch.start_tick as f32) * px_per_tick;
                let px1 = ruler_origin_x + (punch.end_tick as f32) * px_per_tick;
                let bar = egui::Rect::from_min_max(
                    egui::pos2(px0, ruler_viewport_rect.bottom() - 5.0),
                    egui::pos2(px1, ruler_viewport_rect.bottom() - 1.0),
                );
                rp.rect_filled(bar, 1.0, theme::role::RECORD.gamma_multiply(0.85));
                for x in [px0, px1] {
                    rp.vline(
                        x,
                        (ruler_viewport_rect.bottom() - 8.0)..=ruler_viewport_rect.bottom(),
                        egui::Stroke::new(2.0, theme::role::RECORD),
                    );
                }
            }

            if let Some((x0, x1)) = loop_new_preview {
                let band = egui::Rect::from_x_y_ranges(x0..=x1, ruler_viewport_rect.y_range());
                rp.rect_filled(
                    band,
                    0.0,
                    egui::Color32::from_rgba_unmultiplied(250, 194, 72, 60),
                );
                for x in [x0, x1] {
                    rp.vline(
                        x,
                        ruler_viewport_rect.y_range(),
                        egui::Stroke::new(2.0, theme::role::LOOP),
                    );
                }
            }
            if let Some(x) = loop_edge_preview_x {
                rp.vline(
                    x,
                    ruler_viewport_rect.y_range(),
                    egui::Stroke::new(2.0, theme::role::LOOP),
                );
            }

            for beat in visible_beats(
                ruler_origin_x,
                ruler_viewport_rect,
                self.pixels_per_beat,
                canvas_beats,
                beat_stride,
            ) {
                let x = ruler_origin_x + (beat as f32) * self.pixels_per_beat;
                let is_bar = beat.is_multiple_of(beats_per_bar);
                let tick_top = if is_bar {
                    ruler_viewport_rect.top()
                } else {
                    ruler_viewport_rect.center().y
                };
                rp.line_segment(
                    [
                        egui::pos2(x, tick_top),
                        egui::pos2(x, ruler_viewport_rect.bottom()),
                    ],
                    egui::Stroke::new(
                        if is_bar { 1.5 } else { 1.0 },
                        if is_bar {
                            egui::Color32::from_rgb(108, 122, 144)
                        } else {
                            egui::Color32::from_rgb(56, 64, 78)
                        },
                    ),
                );
                if is_bar
                    && beat < canvas_beats
                    && (beat / beats_per_bar).is_multiple_of(label_stride)
                {
                    let bar_num = (beat / beats_per_bar) + 1;
                    rp.text(
                        egui::pos2(x + 4.0, ruler_viewport_rect.top() + 4.0),
                        egui::Align2::LEFT_TOP,
                        format!("{bar_num}"),
                        egui::FontId::monospace(11.0),
                        egui::Color32::from_rgb(192, 204, 220),
                    );
                }
            }

            let mut marker_rename_rect = None;
            for (id, flag) in &marker_flags {
                let Some(marker) = project.markers.iter().find(|m| m.id == *id) else {
                    continue;
                };
                let x = flag.left();
                rp.vline(
                    x,
                    ruler_viewport_rect.y_range(),
                    egui::Stroke::new(1.5, MARKER_COLOR),
                );
                rp.rect_filled(
                    *flag,
                    egui::CornerRadius {
                        nw: 0,
                        ne: 3,
                        sw: 0,
                        se: 3,
                    },
                    MARKER_COLOR,
                );
                rp.with_clip_rect(flag.intersect(ruler_viewport_rect)).text(
                    egui::pos2(x + 4.0, flag.center().y),
                    egui::Align2::LEFT_CENTER,
                    &marker.name,
                    marker_font.clone(),
                    egui::Color32::from_rgb(28, 22, 20),
                );
                ui.painter().with_clip_rect(lanes_viewport).vline(
                    x,
                    lanes_viewport.y_range(),
                    egui::Stroke::new(1.0, MARKER_COLOR.gamma_multiply(0.35)),
                );
                if self.marker_renaming.as_ref().is_some_and(|r| r.0 == *id) {
                    marker_rename_rect = Some(*flag);
                }
            }
            self.show_marker_rename(ui, project, marker_rename_rect, &mut out);

            tempo_lane::ruler_marks(
                &rp,
                ruler_viewport_rect,
                ruler_origin_x,
                px_per_tick,
                &project.tempo_points,
            );
            let ruler_playhead_x = ruler_origin_x + (playhead_tick as f32) * px_per_tick;
            if ruler_playhead_x >= ruler_viewport_rect.left()
                && ruler_playhead_x <= ruler_viewport_rect.right()
            {
                rp.line_segment(
                    [
                        egui::pos2(ruler_playhead_x, ruler_viewport_rect.top()),
                        egui::pos2(ruler_playhead_x, ruler_viewport_rect.bottom()),
                    ],
                    egui::Stroke::new(2.0, egui::Color32::from_rgb(110, 232, 255)),
                );
            }
        }

        // Delete selected MIDI or audio clip on Delete/Backspace when timeline has exclusive focus.
        let owns_shortcuts = *editor_focus == EditorFocus::Timeline
            && crate::editor_shortcuts_allowed(ui.ctx())
            && (clip_has_focus || !ui.ctx().text_edit_focused());
        if owns_shortcuts {
            if ui.input_mut(|i| {
                i.consume_key(
                    egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                    egui::Key::D,
                )
            }) && let Some(track) = *selected_track_id
            {
                out.duplicate_track_id = Some(track);
            }
            if crate::key_pressed_once(ui, egui::Key::M) && ui.input(|i| i.modifiers.is_none()) {
                project.add_marker(playhead_tick);
                out.discrete_edited = true;
                out.status =
                    Some("Added a marker at the playhead (drag its flag to move it)".to_owned());
            }
            for (key, forward) in [(egui::Key::ArrowLeft, false), (egui::Key::ArrowRight, true)] {
                if !theme::slider_has_focus(ui.ctx())
                    && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, key))
                    && let Some(marker) = project.adjacent_marker(playhead_tick, forward)
                {
                    out.seek_tick = Some(marker.tick);
                }
            }
            let edit = crate::clipboard::edit_shortcuts(ui);
            let delete = crate::key_pressed_once(ui, egui::Key::Delete)
                || crate::key_pressed_once(ui, egui::Key::Backspace);
            let has_selection = !self.selection.is_empty();
            if edit.select_all {
                actions.push(ClipAction::SelectAll);
            } else if has_selection && edit.cut {
                actions.push(ClipAction::Cut);
            } else if has_selection && edit.copy {
                actions.push(ClipAction::Copy);
            } else if has_selection && delete {
                actions.push(ClipAction::Delete);
            } else if has_selection && edit.duplicate {
                actions.push(ClipAction::Duplicate);
            } else if has_selection && edit.loop_selection {
                actions.push(ClipAction::LoopSelection);
            } else if self.selection.len() == 1 && edit.split {
                actions.push(ClipAction::Split);
            } else if self.selection.len() > 1
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::J))
            {
                actions.push(ClipAction::Join);
            } else if has_selection
                && crate::key_pressed_once(ui, egui::Key::Num0)
                && ui.input(|i| i.modifiers.is_none())
            {
                actions.push(ClipAction::ToggleMute);
            } else if crate::key_pressed_once(ui, egui::Key::F2) {
                // F2 renames the one selected clip, otherwise the selected track.
                if self.selection.len() == 1 {
                    actions.push(ClipAction::Rename);
                } else if let Some(track) =
                    selected_track_id.and_then(|id| project.tracks.iter().find(|t| t.id == id))
                {
                    self.renaming = Some((track.id, track.name.clone(), false));
                }
            }
            if let (Some(item), Some(track)) = (edit.paste, *selected_track_id) {
                actions.push(ClipAction::Paste {
                    track,
                    tick: snap_tick_floor(playhead_tick, snap_step),
                    item,
                });
            }
        }
        for action in actions {
            self.apply_clip_action(
                ui,
                project,
                action,
                selected_track_id,
                selected_clip,
                playhead_tick,
                &mut out,
            );
        }
        if owns_shortcuts && !theme::slider_has_focus(ui.ctx()) {
            if selected_clip.is_some() && crate::key_pressed_once(ui, egui::Key::Enter) {
                out.open_clip_editor = true;
            }
            self.navigate_clips(
                ui,
                project,
                selected_track_id,
                selected_clip,
                playhead_tick,
                snap_step.max(1),
                &mut out,
            );
        }

        // Clip moves and trims only change the project on release. Holding them as a gesture
        // takes the undo snapshot once at the start instead of cloning the project every
        // frame of the drag.
        if !release
            && matches!(
                self.drag,
                TimelineDrag::Moving { .. }
                    | TimelineDrag::Trimming { .. }
                    | TimelineDrag::Slip { .. }
            )
        {
            out.gesture_active = true;
        }
        if release {
            self.drag = TimelineDrag::None;
        }

        self.take_pill_rects = std::mem::take(&mut self.take_pill_rects_next);
        self.show_take_menu(ui, project, &mut out);
        self.show_clip_rename(ui, project, rename_rect, &mut out);
        theme::pane_focus_frame(ui, pane_top, *editor_focus == EditorFocus::Timeline);
        out
    }

    /// Height of one track row (lane and header).
    pub(crate) fn row_height(&self) -> f32 {
        ROW_HEIGHTS[self.row_height_index]
    }

    /// Inline name field over a marker flag. Enter or clicking away keeps the name;
    /// Escape cancels.
    fn show_marker_rename(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        rect: Option<egui::Rect>,
        out: &mut TimelineOutput,
    ) {
        let Some((id, draft, focused)) = self.marker_renaming.as_mut() else {
            return;
        };
        let Some(rect) = rect else {
            if *focused {
                self.marker_renaming = None;
            }
            return;
        };
        let id = *id;
        let response = egui::Area::new(egui::Id::unique("timeline_marker_rename"))
            .order(egui::Order::Foreground)
            .fixed_pos(rect.left_top() - egui::vec2(1.0, 4.0))
            .show(ui.ctx(), |ui| {
                ui.add(
                    egui::TextEdit::singleline(draft)
                        .desired_width(rect.width().max(120.0))
                        .font(egui::TextStyle::Small)
                        .hint_text("Marker name"),
                )
            })
            .inner;
        let cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
        if !*focused {
            response.request_focus();
            *focused = true;
            return;
        }
        if response.lost_focus() || !response.has_focus() || cancel {
            let name = draft.clone();
            self.marker_renaming = None;
            if !cancel && project.rename_marker(id, &name) {
                out.discrete_edited = true;
            }
        }
    }

    fn start_clip_rename(&mut self, project: &Project, track: u64, clip: SelectedClip) {
        let name = match clip {
            SelectedClip::Midi(id) => project.clip(track, id).map(|c| c.name.clone()),
            SelectedClip::Audio(id) => project.audio_clip(track, id).map(|c| c.name.clone()),
        };
        if let Some(name) = name {
            self.clip_renaming = Some((track, clip, name, false));
        }
    }

    /// Inline name field over the renamed clip's header. Enter or clicking away keeps
    /// the name; Escape cancels. Scrolled out of view, the rename is dropped.
    /// Floating take switcher opened from a clip's "Take N/M ▾" pill.
    fn show_take_menu(&mut self, ui: &egui::Ui, project: &mut Project, out: &mut TimelineOutput) {
        let Some((track_id, clip)) = self.take_menu else {
            return;
        };
        let Some(rect) = self
            .take_pill_rects
            .iter()
            .find(|(track, selected, _)| *track == track_id && *selected == clip)
            .map(|(_, _, rect)| *rect)
        else {
            self.take_menu = None;
            return;
        };
        let (take_count, active) = match clip {
            SelectedClip::Midi(id) => project
                .clip(track_id, id)
                .map_or((0, 0), |c| (c.takes.len(), c.active_take)),
            SelectedClip::Audio(id) => project
                .audio_clip(track_id, id)
                .map_or((0, 0), |c| (c.takes.len(), c.active_take)),
        };
        if take_count == 0 {
            self.take_menu = None;
            return;
        }
        // Dismiss on a press outside the pill and its menu footprint.
        let menu_rect = egui::Rect::from_min_size(
            rect.left_bottom(),
            egui::vec2(140.0, take_count as f32 * 26.0 + 12.0),
        );
        if ui.input(|i| i.pointer.primary_pressed())
            && let Some(pos) = ui.input(|i| i.pointer.press_origin())
            && !rect.contains(pos)
            && !menu_rect.contains(pos)
        {
            self.take_menu = None;
            return;
        }
        let mut chosen: Option<usize> = None;
        egui::Area::new(egui::Id::unique("timeline_take_menu"))
            .order(egui::Order::Foreground)
            .fixed_pos(rect.left_bottom())
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_width(130.0);
                    for index in 0..take_count {
                        let label = format!(
                            "Take {} {}",
                            index + 1,
                            if index == active { "✓" } else { "" }
                        );
                        if ui.button(label).clicked() {
                            chosen = Some(index);
                        }
                    }
                });
            });
        if let Some(index) = chosen {
            self.take_menu = None;
            let changed = match clip {
                SelectedClip::Midi(id) => project.set_midi_clip_take(track_id, id, index),
                SelectedClip::Audio(id) => project.set_audio_clip_take(track_id, id, index),
            };
            if changed {
                mark_clip_edit(out, clip);
            }
        }
    }

    fn show_clip_rename(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        rect: Option<egui::Rect>,
        out: &mut TimelineOutput,
    ) {
        let Some((track, clip, draft, focused)) = self.clip_renaming.as_mut() else {
            return;
        };
        let Some(rect) = rect.filter(|r| r.width() > 24.0) else {
            // A rename started by a menu or F2 runs after painting, so the header isn't
            // known until next frame. Drop it only once it has actually been shown.
            if *focused {
                self.clip_renaming = None;
            } else {
                ui.ctx().request_repaint();
            }
            return;
        };
        let (track, clip) = (*track, *clip);
        let width = rect.width().max(140.0);
        let response = egui::Area::new(egui::Id::unique("timeline_clip_rename"))
            .order(egui::Order::Foreground)
            .fixed_pos(rect.left_top() - egui::vec2(1.0, 3.0))
            .show(ui.ctx(), |ui| {
                ui.add(
                    egui::TextEdit::singleline(draft)
                        .desired_width(width)
                        .font(egui::TextStyle::Small)
                        .hint_text("Clip name"),
                )
            })
            .inner;
        let cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
        if !*focused {
            response.request_focus();
            *focused = true;
            return;
        }
        if !(response.lost_focus() || !response.has_focus() || cancel) {
            return;
        }
        let name = draft.trim().to_owned();
        self.clip_renaming = None;
        if cancel || name.is_empty() {
            return;
        }
        let slot = match clip {
            SelectedClip::Midi(id) => project.clip_mut(track, id).map(|c| &mut c.name),
            SelectedClip::Audio(id) => project.audio_clip_mut(track, id).map(|c| &mut c.name),
        };
        if let Some(slot) = slot
            && *slot != name
        {
            out.status = Some(format!("Renamed clip “{slot}” to “{name}”"));
            *slot = name;
            out.discrete_edited = true;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn navigate_clips(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        selected_track: &mut Option<u64>,
        selected_clip: &mut Option<SelectedClip>,
        playhead: u64,
        step: u64,
        out: &mut TimelineOutput,
    ) {
        let Some(key) = [
            egui::Key::ArrowLeft,
            egui::Key::ArrowRight,
            egui::Key::ArrowUp,
            egui::Key::ArrowDown,
        ]
        .into_iter()
        .find(|&key| crate::key_pressed_once(ui, key)) else {
            return;
        };
        let Some(track) = *selected_track else {
            return;
        };
        let index = project
            .tracks
            .iter()
            .position(|row| row.id == track)
            .unwrap_or_default();
        let visible: Vec<usize> = (0..project.tracks.len())
            .filter(|&i| !self.track_hidden(project, i))
            .collect();
        let target = match key {
            egui::Key::ArrowUp | egui::Key::ArrowDown => {
                let pos = visible.iter().position(|&i| i == index).unwrap_or_default();
                let next_pos = if key == egui::Key::ArrowUp {
                    pos.saturating_sub(1)
                } else {
                    (pos + 1).min(visible.len().saturating_sub(1))
                };
                visible.get(next_pos).copied().unwrap_or(index)
            }
            _ => index,
        };
        let target_id = project.tracks[target].id;
        let current = selected_clip
            .and_then(|clip| clip.bounds(project, track))
            .map_or(playhead, |(tick, _)| tick);
        let alt_down = ui.input(|input| {
            input.modifiers.alt
                || input.events.iter().any(|event| {
                    matches!(
                        event,
                        egui::Event::Key {
                            key: event_key,
                            pressed: true,
                            repeat: false,
                            modifiers,
                            ..
                        } if *event_key == key && modifiers.alt
                    )
                })
        });
        if alt_down && self.selection.len() > 1 {
            let ticks = match key {
                egui::Key::ArrowLeft => -(step as i64),
                egui::Key::ArrowRight => step as i64,
                _ => 0,
            };
            let tracks = target as i64 - index as i64;
            let group = self.selection.clone();
            if let Some(moved) =
                clipboard::move_clips(project, &group, ticks, tracks, self.auto_follow)
            {
                mark_group_edit(out, &moved);
                if let Some(&(t, c)) = moved.iter().find(|(_, c)| Some(*c) == *selected_clip) {
                    *selected_track = Some(t);
                    self.reveal_clip(ui, project, t, c);
                }
                self.selection = moved;
            }
            return;
        }
        if alt_down {
            if let Some(clip) = *selected_clip {
                let tick = match key {
                    egui::Key::ArrowLeft => current.saturating_sub(step),
                    egui::Key::ArrowRight => current.saturating_add(step),
                    _ => current,
                };
                if clip.move_to(project, track, target_id, tick) {
                    if self.auto_follow
                        && let Some((_, len)) = clip.bounds(project, target_id)
                    {
                        project.carry_automation_on_move(
                            track,
                            target_id,
                            current,
                            current + len,
                            tick as i64 - current as i64,
                        );
                    }
                    mark_clip_edit(out, clip);
                    *selected_track = Some(target_id);
                    self.pending_scroll_tick = Some(tick);
                }
            }
            return;
        }
        let row = &project.tracks[target];
        if row.is_frozen() {
            *selected_clip = None;
            return;
        }
        let mut clips = row
            .clips
            .iter()
            .map(|clip| (clip.start_tick, SelectedClip::Midi(clip.id)))
            .chain(
                row.audio_clips
                    .iter()
                    .map(|clip| (clip.start_tick, SelectedClip::Audio(clip.id))),
            )
            .collect::<Vec<_>>();
        clips.sort_by_key(|&(tick, _)| tick);
        let next = match key {
            egui::Key::ArrowLeft | egui::Key::ArrowRight => {
                let index = clips
                    .iter()
                    .position(|&(_, clip)| Some(clip) == *selected_clip);
                match (key, index) {
                    (egui::Key::ArrowLeft, Some(index)) => clips.get(index.saturating_sub(1)),
                    (egui::Key::ArrowRight, Some(index)) => {
                        clips.get(index + 1).or_else(|| clips.last())
                    }
                    _ => clips.first(),
                }
            }
            _ => clips
                .iter()
                .min_by_key(|&&(tick, _)| tick.abs_diff(current)),
        };
        *selected_track = Some(target_id);
        *selected_clip = next.map(|&(_, clip)| clip);
        if let Some(&(tick, clip)) = next {
            if self
                .viewport_ticks
                .is_none_or(|(start, end)| tick < start || tick >= end)
            {
                self.pending_scroll_tick = Some(tick);
            }
            ui.memory_mut(|memory| memory.request_focus(clip_widget_id(clip)));
        }
    }

    /// Ctrl+wheel (or trackpad pinch) zooms time around the mouse position.
    fn apply_wheel_zoom(&mut self, ui: &egui::Ui, ticks_per_beat: u64) {
        let Some((area, left, scroll_x)) = self.zoom_anchor else {
            return;
        };
        let (zoom, pointer, alt, wheel) = ui.input(|i| {
            let wheel = i
                .raw
                .events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::MouseWheel { delta, .. } => Some(delta.y),
                    _ => None,
                })
                .sum::<f32>();
            (
                i.zoom_delta(),
                i.pointer.hover_pos(),
                i.modifiers.alt,
                wheel,
            )
        });
        let Some(pointer) = pointer.filter(|p| area.contains(*p)) else {
            return;
        };
        // Alt+wheel steps the track height.
        if alt && wheel != 0.0 {
            self.row_height_index = if wheel > 0.0 {
                (self.row_height_index + 1).min(ROW_HEIGHTS.len() - 1)
            } else {
                self.row_height_index.saturating_sub(1)
            };
            return;
        }
        if (zoom - 1.0).abs() < 1e-4 {
            return;
        }
        let local_x = pointer.x - left;
        let tick_at = |ppb: f32, px: f32| px / (ppb / ticks_per_beat as f32);
        let anchor_tick = tick_at(self.pixels_per_beat, scroll_x + local_x);
        self.pixels_per_beat = (self.pixels_per_beat * zoom).clamp(0.01, 160.0);
        let left_tick = anchor_tick - tick_at(self.pixels_per_beat, local_x);
        self.pending_scroll_tick = Some(left_tick.max(0.0).round() as u64);
    }

    pub(crate) fn scroll_to(&mut self, tick: u64) {
        self.pending_scroll_tick = Some(tick);
    }

    /// Scrolls `clip` into view (if needed) and gives it keyboard focus.
    fn reveal_clip(&mut self, ui: &egui::Ui, project: &Project, track: u64, clip: SelectedClip) {
        if let Some((tick, length)) = clip.bounds(project, track)
            && self
                .viewport_ticks
                .is_none_or(|(start, end)| tick < start || tick.saturating_add(length) > end)
        {
            self.pending_scroll_tick = Some(tick);
        }
        ui.memory_mut(|memory| memory.request_focus(clip_widget_id(clip)));
    }

    /// Keeps the multi-selection consistent with the primary selection owned by the app
    /// (which undo, recording, and other panes may change).
    fn sync_selection(
        &mut self,
        project: &Project,
        track: Option<u64>,
        clip: Option<SelectedClip>,
    ) {
        self.selection
            .retain(|&(t, c)| c.bounds(project, t).is_some());
        match (track, clip) {
            (Some(t), Some(c)) if !self.selection.contains(&(t, c)) => {
                self.selection = vec![(t, c)];
            }
            (_, None) => self.selection.clear(),
            _ => {}
        }
    }

    /// Selects `clips` (the first becomes primary), marks them edited, and scrolls to them.
    fn select_edited(
        &mut self,
        ui: &egui::Ui,
        project: &Project,
        clips: Vec<ClipRef>,
        selected_track: &mut Option<u64>,
        selected_clip: &mut Option<SelectedClip>,
        out: &mut TimelineOutput,
    ) {
        let Some(&(track, clip)) = clips.first() else {
            return;
        };
        mark_group_edit(out, &clips);
        *selected_track = Some(track);
        *selected_clip = Some(clip);
        self.selection = clips;
        self.reveal_clip(ui, project, track, clip);
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_clip_action(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        action: ClipAction,
        selected_track: &mut Option<u64>,
        selected_clip: &mut Option<SelectedClip>,
        playhead: u64,
        out: &mut TimelineOutput,
    ) {
        let sig = project.transport.time_signature;
        let group = self.selection.clone();
        match action {
            ClipAction::Edit => out.open_clip_editor = true,
            ClipAction::Rename => {
                let target = match self.selection.as_slice() {
                    [only] => Some(*only),
                    _ => selected_track.zip(*selected_clip),
                };
                if let Some((track, clip)) = target {
                    self.start_clip_rename(project, track, clip);
                }
            }
            ClipAction::Copy | ClipAction::Cut => {
                let Some(item) = ClipboardItem::from_clips(project, &group) else {
                    out.status = Some("Select clips to copy".to_owned());
                    return;
                };
                let label = clipboard::clips_label(project, &group);
                clipboard::store(ui.ctx(), item);
                if matches!(action, ClipAction::Cut) {
                    mark_group_edit(out, &group);
                    clipboard::delete_clips(project, &group, self.auto_follow);
                    self.selection.clear();
                    *selected_clip = None;
                    out.status = Some(format!("Cut {label}"));
                } else {
                    out.status = Some(format!("Copied {label}"));
                }
            }
            ClipAction::Delete => {
                let label = clipboard::clips_label(project, &group);
                mark_group_edit(out, &group);
                clipboard::delete_clips(project, &group, self.auto_follow);
                self.selection.clear();
                *selected_clip = None;
                out.status = Some(format!("Deleted {label}"));
            }
            ClipAction::Paste { track, tick, item } => {
                if project.track(track).is_some_and(daw_core::Track::is_frozen) {
                    out.status = Some("Unfreeze the track before pasting clips".to_owned());
                    return;
                }
                let ClipboardItem::Clips(clips) = item else {
                    out.status =
                        Some("The clipboard holds notes: paste them in the piano roll".to_owned());
                    return;
                };
                let pasted = clipboard::paste_clips(project, track, tick, &clips);
                out.status = Some(format!(
                    "Pasted {} at {}",
                    clipboard::clips_label(project, &pasted),
                    daw_core::tick_to_musical_position(tick, sig)
                ));
                self.select_edited(ui, project, pasted, selected_track, selected_clip, out);
            }
            ClipAction::LoopSelection => {
                if let Some((start, end)) = clipboard::group_span(project, &group) {
                    let region = &mut project.transport.loop_region;
                    region.start_tick = start;
                    region.end_tick = end.max(start + 1);
                    region.enabled = true;
                    out.loop_changed = true;
                    out.discrete_edited = true;
                    out.status = Some(format!(
                        "Looping {} to {}",
                        daw_core::tick_to_musical_position(start, sig),
                        daw_core::tick_to_musical_position(end, sig)
                    ));
                }
            }
            ClipAction::Duplicate => {
                let copies = clipboard::duplicate_clips(project, &group, self.auto_follow);
                out.status = Some(format!(
                    "Duplicated {}",
                    clipboard::clips_label(project, &copies)
                ));
                self.select_edited(ui, project, copies, selected_track, selected_clip, out);
            }
            ClipAction::Split => {
                if let (Some(track), Some(clip)) = (*selected_track, *selected_clip)
                    && let Some(right) = clip.split(project, track, playhead)
                {
                    mark_clip_edit(out, clip);
                    *selected_clip = Some(right);
                    self.selection = vec![(track, right)];
                } else {
                    out.status = Some("Move the playhead inside the clip to split it".to_owned());
                }
            }
            ClipAction::Join => {
                if let Some((track, ids)) = joinable_midi_clips(&self.selection)
                    && let Some(joined) = project.join_clips(track, &ids)
                {
                    let clip = SelectedClip::Midi(joined);
                    mark_clip_edit(out, clip);
                    *selected_track = Some(track);
                    *selected_clip = Some(clip);
                    self.selection = vec![(track, clip)];
                    out.status = Some(format!("Joined {} clips", ids.len()));
                } else {
                    out.status = Some(
                        "Select two or more MIDI clips on the same track to join them".to_owned(),
                    );
                }
            }
            ClipAction::Locate(path) => out.relink_path = Some(path),
            ClipAction::FollowTempo(enabled) => {
                let tempo = project.tempo_map();
                let targets = audio_targets(&group, *selected_track, *selected_clip);
                for &(track, id) in &targets {
                    if let Some(clip) = project.audio_clip_mut(track, id) {
                        clip.set_follow_tempo(enabled, &tempo);
                    }
                }
                out.audio_clips_dirty = true;
                out.discrete_edited = true;
                let noun = clipboard::count_label(targets.len(), "audio clip");
                out.status = Some(if enabled {
                    format!("{noun} now follow the project tempo")
                } else {
                    format!("{noun} now keep their original speed")
                });
            }
            ClipAction::ToggleMute => {
                let targets: Vec<ClipRef> = if group.is_empty() {
                    selected_track
                        .zip(*selected_clip)
                        .map(|pair| vec![pair])
                        .unwrap_or_default()
                } else {
                    group.clone()
                };
                let mut changed = false;
                for (track_id, clip_ref) in &targets {
                    match clip_ref {
                        SelectedClip::Midi(id) => {
                            if let Some(clip) = project.clip_mut(*track_id, *id) {
                                clip.muted = !clip.muted;
                                changed = true;
                            }
                        }
                        SelectedClip::Audio(id) => {
                            if let Some(clip) = project.audio_clip_mut(*track_id, *id) {
                                clip.muted = !clip.muted;
                                changed = true;
                            }
                        }
                    }
                }
                if changed {
                    if targets
                        .iter()
                        .any(|(_, c)| matches!(c, SelectedClip::Audio(_)))
                    {
                        out.audio_clips_dirty = true;
                    }
                    if targets
                        .iter()
                        .any(|(_, c)| matches!(c, SelectedClip::Midi(_)))
                    {
                        out.sequence_dirty = true;
                    }
                    out.discrete_edited = true;
                    out.status = Some("Toggled clip mute (0)".to_owned());
                }
            }
            ClipAction::SetClipColor(color) => {
                let targets: Vec<ClipRef> = if group.is_empty() {
                    selected_track
                        .zip(*selected_clip)
                        .map(|pair| vec![pair])
                        .unwrap_or_default()
                } else {
                    group.clone()
                };
                for (track_id, clip_ref) in &targets {
                    match clip_ref {
                        SelectedClip::Midi(id) => {
                            if let Some(clip) = project.clip_mut(*track_id, *id) {
                                clip.color = color;
                            }
                        }
                        SelectedClip::Audio(id) => {
                            if let Some(clip) = project.audio_clip_mut(*track_id, *id) {
                                clip.color = color;
                            }
                        }
                    }
                }
                out.discrete_edited = true;
            }
            ClipAction::LoopClip(enabled) => {
                let changed = match *selected_clip {
                    Some(SelectedClip::Midi(id)) => (*selected_track)
                        .is_some_and(|track| project.set_clip_looped(track, id, enabled)),
                    Some(SelectedClip::Audio(id)) => (*selected_track)
                        .is_some_and(|track| project.set_audio_clip_looped(track, id, enabled)),
                    None => false,
                };
                if changed && let Some(clip) = *selected_clip {
                    mark_clip_edit(out, clip);
                }
            }
            ClipAction::ExpandTakes => {
                let Some(track) = *selected_track else {
                    return;
                };
                match *selected_clip {
                    Some(SelectedClip::Midi(id)) => {
                        let Some(source) = project.clip(track, id).cloned() else {
                            return;
                        };
                        for (position, index) in (0..source.takes.len())
                            .filter(|&i| i != source.active_take)
                            .enumerate()
                        {
                            let mut copy = source.clone();
                            copy.id = project.allocate_id();
                            copy.start_tick =
                                source.start_tick + (position as u64 + 1) * source.length_ticks;
                            copy.name = format!("{} (Take {})", source.name, index + 1);
                            copy.reassign_note_ids(|| project.allocate_id());
                            let new_id = copy.id;
                            project.track_mut(track).unwrap().clips.push(copy);
                            project.set_midi_clip_take(track, new_id, index);
                            // The copy materialises one take; it must not keep
                            // the source's take lane (stale mirror + dup ids).
                            if let Some(clip) = project.clip_mut(track, new_id) {
                                clip.takes.clear();
                                clip.active_take = 0;
                            }
                        }
                    }
                    Some(SelectedClip::Audio(id)) => {
                        let Some(source) = project.audio_clip(track, id).cloned() else {
                            return;
                        };
                        for (position, index) in (0..source.takes.len())
                            .filter(|&i| i != source.active_take)
                            .enumerate()
                        {
                            let mut copy = source.clone();
                            copy.id = project.allocate_id();
                            copy.start_tick =
                                source.start_tick + (position as u64 + 1) * source.length_ticks;
                            copy.name = format!("{} (Take {})", source.name, index + 1);
                            let new_id = copy.id;
                            project.track_mut(track).unwrap().audio_clips.push(copy);
                            project.set_audio_clip_take(track, new_id, index);
                            if let Some(clip) = project.audio_clip_mut(track, new_id) {
                                clip.takes.clear();
                                clip.active_take = 0;
                            }
                        }
                    }
                    None => return,
                }
                if let Some(clip) = *selected_clip {
                    mark_clip_edit(out, clip);
                }
                out.status = Some("Expanded takes into clips".to_owned());
            }
            ClipAction::FlattenTake => {
                let Some(track) = *selected_track else {
                    return;
                };
                let changed = match *selected_clip {
                    Some(SelectedClip::Midi(id)) => {
                        project.clip_mut(track, id).is_some_and(|clip| {
                            let changed = !clip.takes.is_empty();
                            clip.takes.clear();
                            clip.active_take = 0;
                            changed
                        })
                    }
                    Some(SelectedClip::Audio(id)) => {
                        project.audio_clip_mut(track, id).is_some_and(|clip| {
                            let changed = !clip.takes.is_empty();
                            clip.takes.clear();
                            clip.active_take = 0;
                            changed
                        })
                    }
                    None => false,
                };
                if changed && let Some(clip) = *selected_clip {
                    mark_clip_edit(out, clip);
                }
            }
            ClipAction::InsertSilence | ClipAction::DeleteTime | ClipAction::DuplicateTime => {
                let region = project.transport.loop_region;
                if region.enabled && region.is_valid() {
                    match action {
                        ClipAction::InsertSilence => {
                            project.insert_time(region.start_tick, region.length_ticks())
                        }
                        ClipAction::DeleteTime => {
                            project.delete_time(region.start_tick, region.end_tick)
                        }
                        _ => project.duplicate_time(region.start_tick, region.end_tick),
                    }
                    out.sequence_dirty = true;
                    out.audio_clips_dirty = true;
                    out.full_engine_sync = true;
                    out.discrete_edited = true;
                    out.status = Some(match action {
                        ClipAction::InsertSilence => "Inserted loop length of silence".to_owned(),
                        ClipAction::DeleteTime => "Deleted loop time (ripple)".to_owned(),
                        _ => "Duplicated loop section".to_owned(),
                    });
                }
            }
            ClipAction::Process(process) => {
                out.clip_process = Some((
                    process,
                    audio_targets(&group, *selected_track, *selected_clip),
                ));
            }
            ClipAction::NewClip { track, tick } => {
                let number = project.track(track).map_or(0, |t| t.clips.len()) + 1;
                if let Some(id) = project.add_clip(
                    track,
                    format!("Clip {number}"),
                    tick,
                    2 * sig.ticks_per_bar(),
                ) {
                    let clip = SelectedClip::Midi(id);
                    self.select_edited(
                        ui,
                        project,
                        vec![(track, clip)],
                        selected_track,
                        selected_clip,
                        out,
                    );
                }
            }
            ClipAction::SelectAll => {
                self.selection = project
                    .tracks
                    .iter()
                    .filter(|track| !track.is_frozen())
                    .flat_map(|t| {
                        t.clips
                            .iter()
                            .map(move |c| (t.id, SelectedClip::Midi(c.id)))
                            .chain(
                                t.audio_clips
                                    .iter()
                                    .map(move |c| (t.id, SelectedClip::Audio(c.id))),
                            )
                    })
                    .collect();
                if let Some(&(track, clip)) = self
                    .selection
                    .iter()
                    .find(|e| Some(e.1) == *selected_clip)
                    .or(self.selection.first())
                {
                    *selected_track = Some(track);
                    *selected_clip = Some(clip);
                }
                out.status = Some(format!(
                    "Selected {}",
                    clipboard::count_label(self.selection.len(), "clip")
                ));
            }
        }
    }
}

/// An arrangement edit requested from a menu or shortcut, applied to the selection.
enum ClipAction {
    Edit,
    Rename,
    Copy,
    Cut,
    Paste {
        track: u64,
        tick: u64,
        item: ClipboardItem,
    },
    Duplicate,
    LoopSelection,
    Split,
    Join,
    Delete,
    ToggleMute,
    SetClipColor(Option<u8>),
    Locate(std::path::PathBuf),
    FollowTempo(bool),
    LoopClip(bool),
    ExpandTakes,
    FlattenTake,
    InsertSilence,
    DeleteTime,
    DuplicateTime,
    Process(crate::clip_process::ClipProcess),
    NewClip {
        track: u64,
        tick: u64,
    },
    SelectAll,
}

/// The audio clips an audio-only action applies to: the selection, else the selected clip.
fn audio_targets(
    group: &[ClipRef],
    track: Option<u64>,
    clip: Option<SelectedClip>,
) -> Vec<(u64, u64)> {
    let fallback = track.zip(clip);
    let refs = if group.is_empty() {
        fallback.as_slice()
    } else {
        group
    };
    refs.iter()
        .filter_map(|&(track, clip)| match clip {
            SelectedClip::Audio(id) => Some((track, id)),
            SelectedClip::Midi(_) => None,
        })
        .collect()
}

/// The shared track and clip IDs when `group` is two or more MIDI clips on one track.
fn joinable_midi_clips(group: &[ClipRef]) -> Option<(u64, Vec<u64>)> {
    let (track, _) = *group.first()?;
    let ids = group
        .iter()
        .map(|&(owner, clip)| match clip {
            SelectedClip::Midi(id) if owner == track => Some(id),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    (ids.len() >= 2).then_some((track, ids))
}

fn mark_group_edit(out: &mut TimelineOutput, clips: &[ClipRef]) {
    for &(_, clip) in clips {
        mark_clip_edit(out, clip);
    }
}

/// "Paste" entry backed by the in-app clipboard (menus can't read the OS clipboard).
fn paste_menu_item(ui: &mut egui::Ui, track: u64, tick: u64, label: &str) -> Option<ClipAction> {
    let item = clipboard::in_app(ui.ctx()).filter(|item| matches!(item, ClipboardItem::Clips(_)));
    let button =
        egui::Button::new(label).shortcut_text(clipboard::shortcut_text(ui.ctx(), egui::Key::V));
    let clicked = ui
        .add_enabled(item.is_some(), button)
        .on_disabled_hover_text("Copy a clip first")
        .clicked();
    clicked
        .then_some(item)
        .flatten()
        .map(|item| ClipAction::Paste { track, tick, item })
}

/// Renders downsampled min/max waveform peak columns inside `rect` without scanning PCM samples.
pub fn draw_waveform_peaks(
    painter: &egui::Painter,
    rect: egui::Rect,
    peaks: &[(f32, f32)],
    start_frac: f64,
    span_frac: f64,
    gain: f32,
    color: egui::Color32,
) {
    draw_waveform(painter, rect, peaks, gain, color, |u| {
        start_frac + u * span_frac
    });
}

fn draw_arranged_waveform(
    painter: &egui::Painter,
    rect: egui::Rect,
    audio: &daw_core::DecodedAudio,
    clip: &daw_core::AudioClip,
    tempo: &daw_core::TempoMap,
    color: egui::Color32,
) {
    let source_secs = audio.duration_secs().max(1e-6);
    if clip.looped {
        // Repeat the source window once per loop cycle across the clip.
        let cycle = clip.loop_cycle_ticks().max(1);
        let len = clip.length_ticks.max(1);
        let window = clip.source_duration_secs(tempo);
        let mut seg_start = 0_u64;
        let mut painted = 0_u64;
        while seg_start < len && painted < daw_core::MAX_LOOP_ITERATIONS_PER_CLIP {
            let seg_end = (seg_start + cycle).min(len);
            let x0 = rect.left() + rect.width() * (seg_start as f32 / len as f32);
            let x1 = rect.left() + rect.width() * (seg_end as f32 / len as f32);
            let sub = egui::Rect::from_min_max(
                egui::pos2(x0, rect.top()),
                egui::pos2(x1.max(x0 + 1.0), rect.bottom()),
            );
            // Every loop segment replays the same source window from the
            // clip offset (matching engine playback), scaled if the final
            // segment is partial.
            let src_start = clip.offset_secs;
            let src_len = ((seg_end - seg_start) as f64 / cycle as f64) * window;
            draw_waveform_peaks(
                painter,
                sub,
                &audio.peaks,
                src_start / source_secs,
                src_len / source_secs,
                clip.gain,
                color,
            );
            seg_start = seg_end;
            painted += 1;
        }
        return;
    }
    let start = tempo.tick_to_seconds(clip.start_tick);
    if clip.follow_tempo {
        // Stretched audio spreads its source window evenly over the clip's beats.
        let duration = clip.source_duration_secs(tempo);
        draw_waveform_peaks(
            painter,
            rect,
            &audio.peaks,
            clip.offset_secs / source_secs,
            duration / source_secs,
            clip.gain,
            color,
        );
    } else if tempo.is_constant() {
        let duration = tempo.tick_to_seconds(clip.end_tick()) - start;
        draw_waveform_peaks(
            painter,
            rect,
            &audio.peaks,
            clip.offset_secs / source_secs,
            duration / source_secs,
            clip.gain,
            color,
        );
    } else {
        draw_waveform(painter, rect, &audio.peaks, clip.gain, color, |u| {
            let tick = clip.start_tick as f64 + u * clip.length_ticks as f64;
            (tempo.tick_to_seconds_f64(tick) - start + clip.offset_secs) / source_secs
        });
    }
}

pub(crate) fn draw_waveform(
    painter: &egui::Painter,
    rect: egui::Rect,
    peaks: &[(f32, f32)],
    gain: f32,
    color: egui::Color32,
    source_fraction: impl Fn(f64) -> f64,
) {
    if peaks.is_empty() || rect.width() < 2.0 || rect.height() < 2.0 {
        return;
    }

    let mid_y = rect.center().y;
    let half_h = (rect.height() * 0.48).max(1.0);
    let cols = (rect.width() / 2.0).round().clamp(4.0, 512.0) as usize;
    let dx = rect.width() / (cols as f32);
    let n_bins = peaks.len();
    let gain_scale = gain.clamp(0.0, 2.0);

    painter.line_segment(
        [
            egui::pos2(rect.left(), mid_y),
            egui::pos2(rect.right(), mid_y),
        ],
        egui::Stroke::new(0.6, color.linear_multiply(0.35)),
    );

    for col in 0..cols {
        let u0 = (col as f64) / (cols as f64);
        let u1 = ((col + 1) as f64) / (cols as f64);
        let f0 = source_fraction(u0);
        let f1 = source_fraction(u1);
        if f0 >= 1.0 {
            continue;
        }
        let b0 = ((f0 * n_bins as f64).floor() as usize).min(n_bins - 1);
        let b1 = ((f1.min(1.0) * n_bins as f64).ceil() as usize)
            .max(b0 + 1)
            .min(n_bins);

        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for &(bin_lo, bin_hi) in &peaks[b0..b1] {
            lo = lo.min(bin_lo);
            hi = hi.max(bin_hi);
        }
        if !lo.is_finite() || !hi.is_finite() {
            continue;
        }
        let y_top =
            (mid_y - (hi * gain_scale).clamp(-1.0, 1.0) * half_h).clamp(rect.top(), rect.bottom());
        let y_bot =
            (mid_y - (lo * gain_scale).clamp(-1.0, 1.0) * half_h).clamp(rect.top(), rect.bottom());
        let x = rect.left() + (col as f32 + 0.5) * dx;
        painter.line_segment(
            [egui::pos2(x, y_top), egui::pos2(x, y_bot.max(y_top + 1.0))],
            egui::Stroke::new(1.5, color),
        );
    }
}

/// Linear blend from `a` (t = 0) to `b` (t = 1).
fn lerp_color(a: egui::Color32, b: egui::Color32, t: f32) -> egui::Color32 {
    let mix = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    egui::Color32::from_rgb(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()))
}

/// Clip body tinted with its track's accent color.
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
const MARKER_COLOR: egui::Color32 = egui::Color32::from_rgb(255, 150, 110);

/// Height of a clip's name strip (double-click it to rename).
const CLIP_HEADER_HEIGHT: f32 = 15.0;

/// Clip headers round only the top corners, matching the clip body's 4 px radius.
const CLIP_HEADER_RADIUS: egui::CornerRadius = egui::CornerRadius {
    nw: 4,
    ne: 4,
    sw: 0,
    se: 0,
};

/// Unselected lane background (recessed below `palette::BG1`).
const LANE_BG: egui::Color32 = egui::Color32::from_rgb(15, 18, 25);

/// Clip bodies stay dark so their note previews and labels carry the contrast.
fn clip_fill(accent: egui::Color32, selected: bool) -> egui::Color32 {
    lerp_color(LANE_BG, accent, if selected { 0.46 } else { 0.30 })
}

fn clip_outline(accent: egui::Color32, selected: bool) -> egui::Color32 {
    if selected {
        lerp_color(accent, egui::Color32::WHITE, 0.6)
    } else {
        accent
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

fn visible_beats(
    origin: f32,
    viewport: egui::Rect,
    pixels_per_beat: f32,
    last_beat: u32,
    stride: u32,
) -> impl Iterator<Item = u32> {
    let first = ((viewport.left() - origin - 40.0) / pixels_per_beat).floor() as u32;
    let last = ((viewport.right() - origin) / pixels_per_beat).ceil() as u32;
    (first / stride * stride..=last.min(last_beat)).step_by(stride as usize)
}

fn clip_rect(
    lane_rect: egui::Rect,
    start_tick: u64,
    length_ticks: u64,
    px_per_tick: f32,
) -> egui::Rect {
    let x0 = lane_rect.left() + (start_tick as f32) * px_per_tick;
    let w = ((length_ticks as f32) * px_per_tick).max(10.0);
    egui::Rect::from_min_max(
        egui::pos2(x0, lane_rect.top() + 3.0),
        egui::pos2(x0 + w, lane_rect.bottom() - 3.0),
    )
}

fn find_any_clip_hit(
    track: &daw_core::Track,
    lane_rect: egui::Rect,
    px_per_tick: f32,
    pos: egui::Pos2,
) -> Option<(SelectedClip, u64, Option<bool>)> {
    // Match visual z-order: Audio clips draw above MIDI clips.
    for ac in track.audio_clips.iter().rev() {
        let cr = clip_rect(lane_rect, ac.start_tick, ac.length_ticks, px_per_tick);
        if cr.contains(pos) {
            let is_resize = clip_trim_edge(cr, pos);
            return Some((SelectedClip::Audio(ac.id), ac.start_tick, is_resize));
        }
    }
    for clip in track.clips.iter().rev() {
        let cr = clip_rect(lane_rect, clip.start_tick, clip.length_ticks, px_per_tick);
        if cr.contains(pos) {
            let is_resize = clip_trim_edge(cr, pos);
            return Some((SelectedClip::Midi(clip.id), clip.start_tick, is_resize));
        }
    }
    None
}

impl TimelineView {
    /// A track's volume or pan automation, drawn over its (dimmed) clips and edited with the
    /// mouse: click adds a point, drag moves it, Alt+drag a segment bends it, double-click
    /// deletes a point, right-click for more. The chip at the left switches the parameter
    /// and turns the lane between Read and Off.
    #[allow(clippy::too_many_arguments)]
    fn automation_lane(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        target: LaneTarget,
        param: AutoParam,
        lane_rect: egui::Rect,
        lane_resp: &egui::Response,
        px_per_tick: f32,
        snap_step: u64,
        out: &mut TimelineOutput,
    ) {
        let track_id = target.id();
        if !lane_exists(project, target, param) {
            self.close_target_lane(target, param);
            return;
        }
        let title = lane_title(project, target, param);
        let range = lane_range(project, target, param);
        let visible = lane_rect.intersect(ui.clip_rect());
        if !visible.is_positive() {
            return;
        }
        let painter = ui.painter_at(lane_rect);
        let inner = lane_rect.shrink2(egui::vec2(0.0, 6.0));
        let y_of = |value: f32| inner.bottom() - inner.height() * param.norm_of(value);
        let value_at_y =
            |y: f32| param.value_from_norm((inner.bottom() - y) / inner.height().max(1.0));
        let x_of = |tick: u64| lane_rect.left() + tick as f32 * px_per_tick;
        let tick_at_x = |x: f32| ((x - lane_rect.left()).max(0.0) / px_per_tick).round() as u64;
        let point_hit = |lane: &daw_core::AutomationLane, pos: egui::Pos2| {
            lane.points
                .iter()
                .position(|p| egui::pos2(x_of(p.tick), y_of(p.value)).distance(pos) <= 7.0)
        };

        // Parameter / mode chip at the visible left edge.
        let chip = egui::Rect::from_min_size(
            egui::pos2(visible.left() + 6.0, lane_rect.top() + 4.0),
            egui::vec2(132.0, 18.0),
        );
        let (name_rect, mode_rect) = chip.split_left_right_at_x(chip.left() + 84.0);
        let id = ui
            .scope_id()
            .with(("automation_chip", track_id, format!("{param:?}")));
        let name_resp = ui
            .interact(name_rect, id.with("param"), egui::Sense::click())
            .on_hover_text(if matches!(param, AutoParam::Plugin { .. }) {
                format!("{title}: click for the next automation lane")
            } else {
                "Switch to the next automation lane (volume, pan, plug-in parameters)".to_owned()
            });
        let mode_resp = ui
            .interact(mode_rect, id.with("mode"), egui::Sense::click())
            .on_hover_text("Read: the lane drives the track · Off: the fader / knob does");
        name_resp.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{title} automation"))
        });
        let enabled = lane_ref(project, target, param).is_some_and(|lane| lane.enabled);
        mode_resp.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Button, true, enabled, "Read automation")
        });
        if name_resp.clicked() {
            // Cycle this lane to the next parameter (closing it if that lane
            // is already open below).
            let all = target_all(project, target);
            let next = all
                .iter()
                .position(|p| *p == param)
                .map_or(all.first().copied().unwrap_or(param), |at| {
                    all[(at + 1) % all.len()]
                });
            match target {
                LaneTarget::Track(id) => {
                    let mut remove_track = false;
                    if let Some(params) = self.automation_lanes.get_mut(&id) {
                        if params.contains(&next) {
                            params.retain(|p| *p != param);
                        } else if let Some(slot) = params.iter_mut().find(|p| **p == param) {
                            *slot = next;
                        }
                        remove_track = params.is_empty();
                    }
                    if remove_track {
                        self.automation_lanes.remove(&id);
                    }
                }
                LaneTarget::Master => {
                    if self.master_auto_lanes.contains(&next) {
                        self.master_auto_lanes.retain(|p| *p != param);
                    } else if let Some(slot) =
                        self.master_auto_lanes.iter_mut().find(|p| **p == param)
                    {
                        *slot = next;
                    }
                    if self.master_auto_lanes.is_empty() {
                        self.show_master_automation = false;
                    }
                }
            }
        }
        if mode_resp.clicked()
            && let Some(lane) = lane_mut(project, target, param)
        {
            lane.enabled = !lane.enabled;
            out.sequence_dirty = true;
            out.discrete_edited = true;
        }
        let pos = lane_resp
            .interact_pointer_pos()
            .or_else(|| lane_resp.hover_pos());
        let press_origin = ui.input(|i| i.pointer.press_origin());
        let on_chip = name_resp.hovered()
            || mode_resp.hovered()
            || pos.is_some_and(|p| chip.contains(p))
            || press_origin.is_some_and(|p| chip.contains(p));

        // Editing.
        let lane = lane_ref(project, target, param).unwrap_or(&EMPTY_AUTOMATION_LANE);
        let hovered_point = pos.filter(|_| !on_chip).and_then(|p| point_hit(lane, p));
        if hovered_point.is_some()
            || self
                .auto_drag
                .is_some_and(|d| d.track_id == track_id && d.bend.is_none())
        {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        } else if lane_resp.hovered() && !on_chip {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        let mut changed = false;
        if !on_chip && lane_resp.double_clicked() {
            if let Some(index) = hovered_point {
                if let Some(lane) = lane_mut(project, target, param) {
                    lane.points.remove(index);
                }
                changed = true;
            }
        } else if !on_chip
            && lane_resp.drag_started()
            && let Some(press) = press_origin
        {
            let alt = ui.input(|i| i.modifiers.alt);
            let lane = lane_mut(project, target, param).expect("lane exists and is mutable");
            let tick = tick_at_x(press.x);
            if let Some(index) = point_hit(lane, press) {
                self.auto_drag = Some(AutoDrag {
                    track_id,
                    param,
                    index,
                    bend: None,
                });
            } else if alt {
                let index = lane.points.partition_point(|p| p.tick <= tick);
                if index > 0 && index < lane.points.len() {
                    let curve = lane.points[index - 1].curve;
                    self.auto_drag = Some(AutoDrag {
                        track_id,
                        param,
                        index: index - 1,
                        bend: Some((curve, press.y)),
                    });
                }
            } else {
                if lane.points.is_empty() {
                    lane.enabled = true;
                }
                // The drag that follows records the new point as one undo step.
                let index = lane.insert_point(snap_tick(tick, snap_step), value_at_y(press.y));
                self.auto_drag = Some(AutoDrag {
                    track_id,
                    param,
                    index,
                    bend: None,
                });
                out.sequence_dirty = true;
            }
        } else if !on_chip
            && lane_resp.clicked()
            && hovered_point.is_none()
            && let Some(pos) = pos
        {
            let lane = lane_mut(project, target, param).expect("lane exists and is mutable");
            if lane.points.is_empty() {
                lane.enabled = true;
            }
            lane.insert_point(snap_tick(tick_at_x(pos.x), snap_step), value_at_y(pos.y));
            changed = true;
        } else if !on_chip && lane_resp.secondary_clicked() {
            self.auto_menu = Some((track_id, param, hovered_point));
        }

        if let Some(drag) = self
            .auto_drag
            .filter(|d| d.track_id == track_id && d.param == param)
        {
            let lane = lane_mut(project, target, param).expect("lane exists and is mutable");
            if let Some(pointer) = ui.input(|i| i.pointer.interact_pos())
                && drag.index < lane.points.len()
            {
                match drag.bend {
                    Some((start_curve, start_y)) => {
                        if let Some(next) = lane.points.get(drag.index + 1).copied() {
                            let rising = next.value >= lane.points[drag.index].value;
                            let up = (start_y - pointer.y) / 50.0;
                            let curve =
                                (start_curve + if rising { -up } else { up }).clamp(-1.0, 1.0);
                            lane.points[drag.index].curve = curve;
                            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
                            egui::Tooltip::always_open(
                                ui.ctx().clone(),
                                ui.layer_id(),
                                egui::Id::unique("automation_drag_tip"),
                                egui::PopupAnchor::Pointer,
                            )
                            .show(|ui| {
                                let label = if curve.abs() < 0.01 {
                                    "Linear".to_owned()
                                } else {
                                    format!("Curve {:+.0}%", curve * 100.0)
                                };
                                ui.label(label);
                            });
                        }
                    }
                    None => {
                        let low = if drag.index == 0 {
                            0
                        } else {
                            lane.points[drag.index - 1].tick + 1
                        };
                        let high = lane
                            .points
                            .get(drag.index + 1)
                            .map_or(u64::MAX, |p| p.tick.saturating_sub(1));
                        let tick =
                            snap_tick(tick_at_x(pointer.x), snap_step).clamp(low, high.max(low));
                        let value = value_at_y(pointer.y.clamp(inner.top(), inner.bottom()));
                        let point = &mut lane.points[drag.index];
                        point.tick = tick;
                        point.value = value;
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                        egui::Tooltip::always_open(
                            ui.ctx().clone(),
                            ui.layer_id(),
                            egui::Id::unique("automation_drag_tip"),
                            egui::PopupAnchor::Pointer,
                        )
                        .show(|ui| {
                            ui.label(format!("{title} {}", param.format(value, range)));
                        });
                    }
                }
                out.sequence_dirty = true;
            }
            if ui.input(|i| i.pointer.primary_down()) {
                out.gesture_active = true;
            } else {
                self.auto_drag = None;
                out.discrete_edited = true;
            }
        }

        if self
            .auto_menu
            .is_some_and(|(t, p, _)| t == track_id && p == param)
        {
            let point = self.auto_menu.and_then(|(_, _, p)| p);
            lane_resp.context_menu(|ui| {
                if let Some(lane) = lane_mut(project, target, param) {
                    if let Some(index) = point.filter(|&i| i < lane.points.len()) {
                        if ui.button("Delete Point").clicked() {
                            lane.points.remove(index);
                            changed = true;
                            ui.close();
                        }
                        let bent = lane.points.get(index).is_some_and(|p| p.curve != 0.0);
                        if ui
                            .add_enabled(bent, egui::Button::new("Straighten Curve"))
                            .clicked()
                        {
                            lane.points[index].curve = 0.0;
                            changed = true;
                            ui.close();
                        }
                        ui.separator();
                    }
                    let mut read = lane.enabled;
                    if ui
                        .checkbox(&mut read, "Read (the lane drives the parameter)")
                        .changed()
                    {
                        lane.enabled = read;
                        changed = true;
                    }
                    if ui
                        .add_enabled(
                            !lane.points.is_empty(),
                            egui::Button::new(format!("Clear {title} Automation")),
                        )
                        .clicked()
                    {
                        lane.points.clear();
                        // Clearing the points also clears Read, so an emptied lane
                        // does not keep driving the parameter.
                        lane.enabled = false;
                        changed = true;
                        ui.close();
                    }
                }
                ui.separator();
                let others: Vec<(AutoParam, String)> = target_all(project, target)
                    .into_iter()
                    .filter(|p| *p != param)
                    .map(|p| (p, lane_title(project, target, p)))
                    .collect();
                for (other, other_title) in others {
                    if ui
                        .button(format!("Show {other_title} Automation"))
                        .clicked()
                    {
                        match target {
                            LaneTarget::Track(id) => {
                                let lanes = self.automation_lanes.entry(id).or_default();
                                if !lanes.contains(&other) {
                                    lanes.push(other);
                                }
                            }
                            LaneTarget::Master => {
                                self.show_master_automation = true;
                                if !self.master_auto_lanes.contains(&other) {
                                    self.master_auto_lanes.push(other);
                                }
                            }
                        }
                        ui.close();
                    }
                }
                if let AutoParam::Plugin { slot, param_id } = param
                    && ui.button(format!("Remove {title} Lane")).clicked()
                {
                    // Stable (slot, param_id) keys: sibling open lanes need
                    // no index remapping after this removal.
                    match target {
                        LaneTarget::Track(id) => {
                            if let Some(track) = project.track_mut(id)
                                && let Some(at) = track
                                    .param_automation
                                    .iter()
                                    .position(|p| p.slot == slot && p.param_id == param_id)
                            {
                                track.param_automation.remove(at);
                            }
                        }
                        LaneTarget::Master => {
                            if let Some(at) = project
                                .master_param_automation
                                .iter()
                                .position(|p| p.slot == slot && p.param_id == param_id)
                            {
                                project.master_param_automation.remove(at);
                            }
                        }
                    }
                    self.close_target_lane(target, param);
                    match target {
                        LaneTarget::Track(id) => {
                            let lanes = self.automation_lanes.entry(id).or_default();
                            if !lanes.contains(&AutoParam::Volume) {
                                lanes.push(AutoParam::Volume);
                            }
                        }
                        LaneTarget::Master => {
                            if self.master_auto_lanes.is_empty() {
                                self.master_auto_lanes.push(AutoParam::Volume);
                            }
                        }
                    }
                    self.auto_drag = None;
                    out.sequence_dirty = true;
                    out.discrete_edited = true;
                    ui.close();
                    return;
                }
                if ui.button("Hide Automation").clicked() {
                    self.close_target_lane(target, param);
                    ui.close();
                }
            });
            if !lane_resp.context_menu_opened() {
                self.auto_menu = None;
            }
        }
        if changed {
            out.sequence_dirty = true;
            out.discrete_edited = true;
        }

        // The lane menu can remove this lane.
        if !lane_exists(project, target, param) {
            return;
        }

        // Painting: dim the clips, then the curve on top.
        let lane = lane_ref(project, target, param).unwrap_or(&EMPTY_AUTOMATION_LANE);
        let color = if lane.enabled {
            param.color()
        } else {
            theme::palette::TEXT_FAINT
        };
        painter.rect_filled(lane_rect, 0.0, egui::Color32::from_black_alpha(120));
        let reference = match param {
            AutoParam::Volume => 1.0,
            AutoParam::Pan => 0.0,
            AutoParam::Send { .. } => 0.0,
            AutoParam::Plugin { .. } => 0.5,
        };
        painter.hline(
            visible.x_range(),
            y_of(reference),
            egui::Stroke::new(1.0, egui::Color32::from_white_alpha(28)),
        );
        if lane.points.is_empty() {
            let y = y_of(lane_static_value(project, target, param));
            let mut x = visible.left();
            while x < visible.right() {
                painter.hline(
                    x..=(x + 6.0).min(visible.right()),
                    y,
                    egui::Stroke::new(1.5, color.gamma_multiply(0.6)),
                );
                x += 12.0;
            }
            if lane_rect.height() >= 30.0 {
                painter.text(
                    egui::pos2(chip.right() + 10.0, chip.center().y),
                    egui::Align2::LEFT_CENTER,
                    format!(
                        "Click to add {} points · Alt+drag bends a segment",
                        title.to_lowercase()
                    ),
                    egui::FontId::proportional(11.0),
                    theme::palette::TEXT_MUTED,
                );
            }
        } else {
            let mut line = Vec::with_capacity(lane.points.len() * 8 + 2);
            line.push(egui::pos2(
                visible.left().min(x_of(lane.points[0].tick)),
                y_of(lane.points[0].value),
            ));
            for (index, point) in lane.points.iter().enumerate() {
                let start = egui::pos2(x_of(point.tick), y_of(point.value));
                line.push(start);
                if let Some(next) = lane.points.get(index + 1) {
                    let end_x = x_of(next.tick);
                    if point.curve != 0.0 && end_x > visible.left() && start.x < visible.right() {
                        let steps = ((end_x - start.x) / 4.0).clamp(2.0, 48.0) as usize;
                        for step in 1..steps {
                            let t = step as f32 / steps as f32;
                            let value = point.value
                                + (next.value - point.value)
                                    * daw_core::automation_curve(t, point.curve);
                            line.push(egui::pos2(start.x + (end_x - start.x) * t, y_of(value)));
                        }
                    }
                }
            }
            let last = lane.points[lane.points.len() - 1];
            line.push(egui::pos2(
                visible.right().max(x_of(last.tick)),
                y_of(last.value),
            ));
            painter.add(egui::Shape::line(line, egui::Stroke::new(2.0, color)));
            if let Some(drag) = self
                .auto_drag
                .filter(|d| d.track_id == track_id && d.param == param && d.bend.is_some())
                && let (Some(a), Some(b)) =
                    (lane.points.get(drag.index), lane.points.get(drag.index + 1))
            {
                let (x0, x1) = (x_of(a.tick), x_of(b.tick));
                let seg_steps = ((x1 - x0) / 4.0).clamp(2.0, 48.0) as usize;
                let seg: Vec<egui::Pos2> = (0..=seg_steps)
                    .map(|step| {
                        let t = step as f32 / seg_steps as f32;
                        let value =
                            a.value + (b.value - a.value) * daw_core::automation_curve(t, a.curve);
                        egui::pos2(x0 + (x1 - x0) * t, y_of(value))
                    })
                    .collect();
                painter.add(egui::Shape::line(
                    seg,
                    egui::Stroke::new(3.0, egui::Color32::WHITE),
                ));
            }
            let active = self
                .auto_drag
                .filter(|d| d.track_id == track_id && d.param == param && d.bend.is_none())
                .map(|d| d.index);
            for (index, point) in lane.points.iter().enumerate() {
                let center = egui::pos2(x_of(point.tick), y_of(point.value));
                if !visible.expand(6.0).contains(center) {
                    continue;
                }
                let hot = hovered_point == Some(index) || active == Some(index);
                painter.circle(
                    center,
                    if hot { 5.0 } else { 3.5 },
                    if hot { egui::Color32::WHITE } else { color },
                    egui::Stroke::new(1.0, egui::Color32::from_black_alpha(180)),
                );
            }
            if let Some(index) = hovered_point.filter(|_| self.auto_drag.is_none()) {
                let point = lane.points[index];
                let center = egui::pos2(x_of(point.tick), y_of(point.value));
                painter.text(
                    center + egui::vec2(8.0, -8.0),
                    egui::Align2::LEFT_BOTTOM,
                    param.format(point.value, range),
                    egui::FontId::monospace(10.5),
                    egui::Color32::WHITE,
                );
            }
        }

        // Chip on top of everything.
        let chip_painter = ui.painter();
        chip_painter.rect(
            chip,
            4.0,
            theme::palette::BG2,
            egui::Stroke::new(1.0, theme::palette::BORDER),
            egui::StrokeKind::Inside,
        );
        if name_resp.hovered() {
            chip_painter.rect_filled(name_rect.shrink(1.0), 3.0, theme::palette::BG4);
        }
        chip_painter.text(
            name_rect.center(),
            egui::Align2::CENTER_CENTER,
            format!("{} ▾", chip_name(&title)),
            egui::FontId::proportional(11.0),
            param.color(),
        );
        let mode_fill = if lane.enabled {
            param.color().gamma_multiply(0.85)
        } else {
            theme::palette::BG3
        };
        chip_painter.rect_filled(mode_rect.shrink(2.0), 3.0, mode_fill);
        chip_painter.text(
            mode_rect.center(),
            egui::Align2::CENTER_CENTER,
            if lane.enabled { "Read" } else { "Off" },
            egui::FontId::proportional(11.0),
            if lane.enabled {
                theme::palette::TEXT_ON_LIGHT
            } else {
                theme::palette::TEXT_MUTED
            },
        );
    }
}

/// Centers of an audio clip's fade-in and fade-out handles, just under the name strip:
/// `[(false, fade-in), (true, fade-out)]`.
fn fade_handle_centers(
    cr: egui::Rect,
    ac: &daw_core::AudioClip,
    px_per_tick: f32,
) -> [(bool, egui::Pos2); 2] {
    let y = (cr.top() + CLIP_HEADER_HEIGHT + 5.0).min(cr.bottom() - 4.0);
    let inner = (cr.left() + 6.0)..=(cr.right() - 6.0).max(cr.left() + 6.0);
    [
        (
            false,
            egui::pos2(
                (cr.left() + ac.fade_in_ticks as f32 * px_per_tick)
                    .clamp(*inner.start(), *inner.end()),
                y,
            ),
        ),
        (
            true,
            egui::pos2(
                (cr.right() - ac.fade_out_ticks as f32 * px_per_tick)
                    .clamp(*inner.start(), *inner.end()),
                y,
            ),
        ),
    ]
}

/// The fade handle under `pos`: `(audio clip id, is the fade-out handle)`.
fn fade_handle_hit(
    track: &daw_core::Track,
    lane_rect: egui::Rect,
    px_per_tick: f32,
    pos: egui::Pos2,
) -> Option<(u64, bool)> {
    track.audio_clips.iter().rev().find_map(|ac| {
        let cr = clip_rect(lane_rect, ac.start_tick, ac.length_ticks, px_per_tick);
        if cr.width() < 24.0 {
            return None;
        }
        fade_handle_centers(cr, ac, px_per_tick)
            .into_iter()
            .find(|(_, center)| center.distance(pos) <= 7.0)
            .map(|(fade_out, _)| (ac.id, fade_out))
    })
}

/// Dashed vertical dividers at every loop-cycle boundary inside a looped clip.
fn paint_loop_dividers(
    painter: &egui::Painter,
    cr: egui::Rect,
    length_ticks: u64,
    cycle_ticks: u64,
) {
    if cycle_ticks == 0 || length_ticks <= cycle_ticks {
        return;
    }
    let stroke = egui::Stroke::new(1.0, egui::Color32::from_white_alpha(80));
    let mut boundary = cycle_ticks;
    // Cap at the playback iteration budget: a crafted/huge length must
    // never turn painting into an unbounded loop.
    let mut painted = 0_u64;
    while boundary < length_ticks && painted < daw_core::MAX_LOOP_ITERATIONS_PER_CLIP {
        let x = cr.left() + cr.width() * (boundary as f32 / length_ticks as f32);
        let mut y = cr.top() + 2.0;
        while y < cr.bottom() - 2.0 {
            let seg_end = (y + 4.0).min(cr.bottom() - 2.0);
            painter.line_segment([egui::pos2(x, y), egui::pos2(x, seg_end)], stroke);
            y += 7.0;
        }
        boundary = boundary.saturating_add(cycle_ticks);
        painted += 1;
    }
}

/// Shades the faded part of an audio clip and draws its fade curve over it
/// (the clip's own curve, as the engine renders it).
fn paint_fades(
    painter: &egui::Painter,
    cr: egui::Rect,
    ac: &daw_core::AudioClip,
    px_per_tick: f32,
) {
    let top = (cr.top() + CLIP_HEADER_HEIGHT).min(cr.bottom());
    let height = cr.bottom() - top;
    if height < 4.0 {
        return;
    }
    for (fade_out, ticks) in [(false, ac.fade_in_ticks), (true, ac.fade_out_ticks)] {
        let width = (ticks as f32 * px_per_tick).min(cr.width());
        if width < 1.0 {
            continue;
        }
        let edge = if fade_out { cr.right() } else { cr.left() };
        let dir = if fade_out { -1.0 } else { 1.0 };
        let curve = if fade_out {
            ac.fade_out_curve
        } else {
            ac.fade_in_curve
        };
        let y_at = |t: f32| cr.bottom() - height * curve.eval(t);
        let steps = (width / 3.0).ceil().max(1.0) as usize;
        for i in 0..steps {
            let t0 = i as f32 / steps as f32;
            let t1 = (i + 1) as f32 / steps as f32;
            let (x0, x1) = (edge + dir * width * t0, edge + dir * width * t1);
            painter.rect_filled(
                egui::Rect::from_x_y_ranges(x0.min(x1)..=x0.max(x1), top..=y_at((t0 + t1) / 2.0)),
                0.0,
                egui::Color32::from_black_alpha(90),
            );
        }
        let curve: Vec<egui::Pos2> = (0..=24)
            .map(|i| {
                let t = i as f32 / 24.0;
                egui::pos2(edge + dir * width * t, y_at(t))
            })
            .collect();
        painter.add(egui::Shape::line(
            curve,
            egui::Stroke::new(1.5, egui::Color32::from_white_alpha(210)),
        ));
    }
}

fn clip_trim_edge(clip: egui::Rect, pos: egui::Pos2) -> Option<bool> {
    let width = (clip.width() * 0.22).clamp(2.0, 8.0);
    if pos.x < clip.left() + width {
        Some(true)
    } else if pos.x >= clip.right() - width {
        Some(false)
    } else {
        None
    }
}

/// Rect of a clip header's take pill (`Take N/M ▾`), if the clip fits one.
fn take_pill_rect(cr: egui::Rect) -> egui::Rect {
    egui::Rect::from_min_max(
        egui::pos2(cr.right() - 68.0, cr.top() + 1.0),
        egui::pos2(
            cr.right() - 2.0,
            (cr.top() + CLIP_HEADER_HEIGHT - 1.0).min(cr.bottom()),
        ),
    )
}

/// Paints the take pill and returns its rect (recorded for click handling).
fn paint_take_pill(
    painter: &egui::Painter,
    cr: egui::Rect,
    take_count: usize,
    active_take: usize,
) -> egui::Rect {
    let rect = take_pill_rect(cr);
    painter.rect_filled(
        rect,
        3.0,
        egui::Color32::from_rgba_unmultiplied(0, 0, 0, 110),
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        format!("Take {}/{} ▾", active_take + 1, take_count),
        egui::FontId::proportional(10.0),
        egui::Color32::WHITE,
    );
    rect
}

fn paint_clip_trim_handle(painter: &egui::Painter, clip: egui::Rect) {
    let inset = (clip.width() * 0.11).clamp(1.0, 4.0);
    for x in [clip.left() + inset, clip.right() - inset] {
        let grip =
            egui::Rect::from_center_size(egui::pos2(x, clip.bottom() - 9.0), egui::vec2(2.0, 9.0));
        painter.rect_filled(grip, 1.0, egui::Color32::from_white_alpha(190));
    }
}

fn pointer_tick(pos: egui::Pos2, lane: egui::Rect, pixels_per_tick: f32) -> u64 {
    ((pos.x - lane.left()).max(0.0) / pixels_per_tick).round() as u64
}

/// Dashed vertical boundary (6 px on, 4 px off) spanning `top..=bottom`.
fn paint_dashed_vline(
    painter: &egui::Painter,
    x: f32,
    top: f32,
    bottom: f32,
    color: egui::Color32,
) {
    let mut y = top;
    while y < bottom {
        let end = (y + 6.0).min(bottom);
        painter.line_segment(
            [egui::pos2(x, y), egui::pos2(x, end)],
            egui::Stroke::new(1.5, color),
        );
        y += 10.0;
    }
}

/// Clip length for drag badges: whole bars as "2 Bars", otherwise beats.
pub(crate) fn format_clip_length(
    length_ticks: u64,
    ticks_per_bar: u64,
    ticks_per_beat: u64,
) -> String {
    let tpb = ticks_per_bar.max(1);
    if length_ticks.is_multiple_of(tpb) {
        let bars = length_ticks / tpb;
        return if bars == 1 {
            "1 Bar".to_owned()
        } else {
            format!("{bars} Bars")
        };
    }
    let beats = length_ticks as f64 / ticks_per_beat.max(1) as f64;
    if (beats - beats.round()).abs() < 0.01 {
        let whole = beats.round() as u64;
        if whole == 1 {
            "1 Beat".to_owned()
        } else {
            format!("{whole} Beats")
        }
    } else {
        format!("{beats:.1} Beats")
    }
}

fn paint_placement(ui: &egui::Ui, rect: egui::Rect, label: &str) {
    ui.painter().vline(
        rect.left(),
        ui.clip_rect().y_range(),
        egui::Stroke::new(1.0, theme::role::ACCENT),
    );
    let painter = ui.painter_at(rect.intersect(ui.clip_rect()));
    painter.rect_filled(
        rect,
        4.0,
        egui::Color32::from_rgba_unmultiplied(90, 180, 214, 95),
    );
    painter.rect_stroke(
        rect,
        4.0,
        egui::Stroke::new(1.0, theme::role::ACCENT_HOVER),
        egui::StrokeKind::Inside,
    );
    ui.painter().text(
        rect.min + egui::vec2(5.0, 4.0),
        egui::Align2::LEFT_TOP,
        label,
        egui::FontId::proportional(11.0),
        egui::Color32::WHITE,
    );
    // Floating drag badge pill, bottom-right of the placement rect.
    if !label.is_empty() && rect.is_positive() {
        let painter = ui.painter_at(rect.intersect(ui.clip_rect()));
        let galley = painter.layout_no_wrap(
            label.to_owned(),
            egui::FontId::proportional(11.0),
            egui::Color32::WHITE,
        );
        let badge_size = egui::vec2(galley.size().x + 16.0, 18.0);
        let badge = egui::Rect::from_min_size(
            egui::pos2(
                (rect.right() - badge_size.x - 4.0).max(rect.left() + 2.0),
                (rect.bottom() - badge_size.y - 4.0).max(rect.top() + 2.0),
            ),
            badge_size,
        )
        .intersect(rect);
        if badge.is_positive() {
            painter.rect_filled(
                badge,
                9.0,
                egui::Color32::from_rgba_unmultiplied(10, 14, 20, 200),
            );
            painter.rect_stroke(
                badge,
                9.0,
                egui::Stroke::new(1.0, theme::role::ACCENT_HOVER.gamma_multiply(0.7)),
                egui::StrokeKind::Inside,
            );
            painter.galley(
                badge.center() - galley.size() * 0.5,
                galley,
                egui::Color32::WHITE,
            );
        }
    }
}

fn mark_clip_edit(out: &mut TimelineOutput, clip: SelectedClip) {
    match clip {
        SelectedClip::Midi(_) => out.sequence_dirty = true,
        SelectedClip::Audio(_) => out.audio_clips_dirty = true,
    }
    out.discrete_edited = true;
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

#[allow(clippy::too_many_arguments)]
fn clip_menu(
    ui: &mut egui::Ui,
    project: &Project,
    cache: &AudioBufferCache,
    track: u64,
    clip: SelectedClip,
    playhead: u64,
    snap_step: u64,
    group: &[ClipRef],
) -> Option<ClipAction> {
    let group_len = group.len();
    let ctx = ui.ctx().clone();
    let shortcut = |key| clipboard::shortcut_text(&ctx, key);
    let label = |verb: &str| {
        if group_len > 1 {
            format!("{verb} {group_len} Clips")
        } else {
            verb.to_owned()
        }
    };
    let mut action = None;
    if group_len <= 1
        && ui
            .add(egui::Button::new("Edit Clip").shortcut_text("Enter"))
            .clicked()
    {
        action = Some(ClipAction::Edit);
    }
    if group_len <= 1
        && ui
            .add(egui::Button::new("Rename Clip").shortcut_text("F2"))
            .on_hover_text("Or double-click the clip's name")
            .clicked()
    {
        action = Some(ClipAction::Rename);
    }
    ui.separator();
    if ui
        .add(egui::Button::new(label("Copy")).shortcut_text(shortcut(egui::Key::C)))
        .clicked()
    {
        action = Some(ClipAction::Copy);
    }
    if ui
        .add(egui::Button::new(label("Cut")).shortcut_text(shortcut(egui::Key::X)))
        .clicked()
    {
        action = Some(ClipAction::Cut);
    }
    if let Some(paste) = paste_menu_item(
        ui,
        track,
        snap_tick_floor(playhead, snap_step),
        "Paste at Playhead",
    ) {
        action = Some(paste);
    }
    ui.separator();
    if ui
        .add(egui::Button::new(label("Duplicate")).shortcut_text(shortcut(egui::Key::D)))
        .clicked()
    {
        action = Some(ClipAction::Duplicate);
    }
    if ui
        .add(egui::Button::new(label("Loop")).shortcut_text(shortcut(egui::Key::L)))
        .on_hover_text("Loop playback over the selected clips")
        .clicked()
    {
        action = Some(ClipAction::LoopSelection);
    }
    if group_len <= 1 {
        let mut looped = match clip {
            SelectedClip::Midi(id) => project.clip(track, id).is_some_and(|c| c.looped),
            SelectedClip::Audio(id) => project.audio_clip(track, id).is_some_and(|c| c.looped),
        };
        if ui
            .checkbox(&mut looped, "Loop Clip")
            .on_hover_text("Repeat this clip's pattern across its full length")
            .changed()
        {
            action = Some(ClipAction::LoopClip(looped));
        }
        let take_count = match clip {
            SelectedClip::Midi(id) => project.clip(track, id).map_or(0, |c| c.takes.len()),
            SelectedClip::Audio(id) => project.audio_clip(track, id).map_or(0, |c| c.takes.len()),
        };
        if take_count > 1
            && ui
                .button("Expand Takes")
                .on_hover_text("Place a copy of the clip per take, side by side")
                .clicked()
        {
            action = Some(ClipAction::ExpandTakes);
        }
        if take_count > 0
            && ui
                .button("Flatten Active Take")
                .on_hover_text("Discard alternate takes, keeping the active one")
                .clicked()
        {
            action = Some(ClipAction::FlattenTake);
        }
    }
    {
        let currently_muted = match clip {
            SelectedClip::Midi(id) => project.clip(track, id).is_some_and(|c| c.muted),
            SelectedClip::Audio(id) => project.audio_clip(track, id).is_some_and(|c| c.muted),
        };
        let verb = if currently_muted {
            "Unmute Clip"
        } else {
            "Mute Clip"
        };
        if ui
            .add(egui::Button::new(label(verb)).shortcut_text("0"))
            .on_hover_text("Muted clips produce no playback")
            .clicked()
        {
            action = Some(ClipAction::ToggleMute);
            ui.close();
        }
        if group_len <= 1 {
            ui.label(
                egui::RichText::new("Color")
                    .size(11.0)
                    .color(theme::palette::TEXT_MUTED),
            );
            let current = match clip {
                SelectedClip::Midi(id) => project.clip(track, id).and_then(|c| c.color),
                SelectedClip::Audio(id) => project.audio_clip(track, id).and_then(|c| c.color),
            };
            if let Some(color) = crate::color_swatches(ui, current) {
                action = Some(ClipAction::SetClipColor(Some(color)));
                ui.close();
            }
            if current.is_some() && ui.button("Reset Color (Track)").clicked() {
                action = Some(ClipAction::SetClipColor(None));
                ui.close();
            }
        }
    }
    let can_split = group_len <= 1
        && clip.bounds(project, track).is_some_and(|(start, length)| {
            playhead > start && playhead < start.saturating_add(length)
        });
    if ui
        .add_enabled(
            can_split,
            egui::Button::new("Split at Playhead").shortcut_text(shortcut(egui::Key::E)),
        )
        .clicked()
    {
        action = Some(ClipAction::Split);
    }
    if group_len > 1 {
        let joinable = joinable_midi_clips(group).is_some();
        if ui
            .add_enabled(
                joinable,
                egui::Button::new(format!("Join {group_len} Clips"))
                    .shortcut_text(shortcut(egui::Key::J)),
            )
            .on_hover_text("Merge the selected MIDI clips into one clip")
            .on_disabled_hover_text("Select two or more MIDI clips on the same track to join them")
            .clicked()
        {
            action = Some(ClipAction::Join);
        }
    }
    let audio = audio_targets(group, Some(track), Some(clip));
    if !audio.is_empty() {
        ui.separator();
        let mut follow = audio.iter().all(|&(track, id)| {
            project
                .audio_clip(track, id)
                .is_some_and(|c| c.follow_tempo)
        });
        if ui
            .checkbox(&mut follow, "Follow Project Tempo")
            .on_hover_text(
                "Stretch the audio so it keeps its length in beats when the tempo changes",
            )
            .changed()
        {
            action = Some(ClipAction::FollowTempo(follow));
        }
        ui.menu_button("Process Audio", |ui| {
            use crate::clip_process::ClipProcess;
            ui.set_min_width(190.0);
            let mut pick = |ui: &mut egui::Ui, text: &str, hint: &str, process| {
                if ui.button(text).on_hover_text(hint).clicked() {
                    action = Some(ClipAction::Process(process));
                    ui.close();
                }
            };
            pick(
                ui,
                "Reverse",
                "Play the clip backwards",
                ClipProcess::Reverse,
            );
            pick(
                ui,
                "Normalize",
                "Raise the level so the loudest peak reaches 0 dBFS",
                ClipProcess::Normalize,
            );
            ui.separator();
            for (text, semitones) in [
                ("Pitch Up an Octave", 12),
                ("Pitch Up a Semitone", 1),
                ("Pitch Down a Semitone", -1),
                ("Pitch Down an Octave", -12),
            ] {
                pick(
                    ui,
                    text,
                    "Shift the pitch without changing the length",
                    ClipProcess::Pitch(semitones),
                );
            }
            ui.separator();
            for (text, percent) in [
                ("Time-Stretch 50%", 50_u16),
                ("Time-Stretch 75%", 75),
                ("Time-Stretch 150%", 150),
                ("Time-Stretch 200%", 200),
            ] {
                pick(
                    ui,
                    text,
                    "Keep the pitch, change the length",
                    ClipProcess::Stretch(percent),
                );
            }
        });
    }
    if let SelectedClip::Audio(id) = clip
        && let Some(audio) = project.audio_clip(track, id)
        && cache.cached_failure(Path::new(&audio.file_path)).is_some()
        && ui.button("Locate File…").clicked()
    {
        action = Some(ClipAction::Locate(audio.file_path.clone().into()));
    }
    ui.separator();
    if ui
        .add(egui::Button::new(label("Delete")).shortcut_text("Del"))
        .clicked()
    {
        action = Some(ClipAction::Delete);
    }
    if action.is_some() {
        ui.close();
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_timeline_frame(
        ctx: &egui::Context,
        view: &mut TimelineView,
        project: &mut Project,
        selected_track: &mut Option<u64>,
        selected_clip: &mut Option<SelectedClip>,
        focus: &mut EditorFocus,
        events: Vec<egui::Event>,
    ) -> (TimelineOutput, egui::FullOutput) {
        let cache = AudioBufferCache::default();
        let mut out = TimelineOutput::default();
        let mut frame = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(960.0, 320.0),
                )),
                focused: true,
                events,
                ..Default::default()
            },
            |ui| {
                out = view.ui(
                    ui,
                    project,
                    &cache,
                    selected_track,
                    selected_clip,
                    focus,
                    0,
                    8,
                    None,
                );
            },
        );
        frame.textures_delta.clear();
        (out, frame)
    }

    #[test]
    fn plugin_lane_key_stays_stable_after_earlier_lane_removal() {
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let t = project.track_mut(track).unwrap();
        for (slot, param_id, name) in [(1_u8, 5_u32, "First"), (2, 9, "Second")] {
            t.param_automation.push(daw_core::ParamLane {
                plugin_uid: 0,
                slot,
                param_id,
                name: name.to_owned(),
                min: 0.0,
                max: 1.0,
                stepped: false,
                lane: daw_core::AutomationLane::default(),
            });
        }
        let second = AutoParam::Plugin {
            slot: 2,
            param_id: 9,
        };
        // Removing the earlier lane shifts vector indices; the stable key
        // must still resolve to "Second".
        let t = project.track_mut(track).unwrap();
        t.param_automation.remove(0);
        assert_eq!(
            second
                .param_lane(project.track(track).unwrap())
                .unwrap()
                .name,
            "Second"
        );
        assert!(second.exists(&project, project.track(track).unwrap()));
    }

    #[test]
    fn ctrl_j_joins_selected_midi_clips_on_one_track() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let a = project.add_clip(t1, "A", 0, 1_920).unwrap();
        let b = project.add_clip(t1, "B", 3_840, 1_920).unwrap();
        project.add_note(t1, b, 62, 100, 0, 480).unwrap();
        let mut selected_track = Some(t1);
        let mut selected_clip = Some(SelectedClip::Midi(a));
        let mut focus = EditorFocus::Timeline;
        let chord = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        };
        let mut frame = |project: &mut Project, events| {
            let out = run_timeline_frame(
                &ctx,
                &mut view,
                project,
                &mut selected_track,
                &mut selected_clip,
                &mut focus,
                events,
            )
            .0;
            (out, selected_clip)
        };

        frame(&mut project, vec![]);
        frame(&mut project, vec![chord(egui::Key::A)]);
        let (out, selected) = frame(&mut project, vec![chord(egui::Key::J)]);
        assert!(out.sequence_dirty && out.discrete_edited);
        assert_eq!(project.tracks[0].clips.len(), 1);
        let joined = &project.tracks[0].clips[0];
        assert_eq!(
            (joined.id, joined.start_tick, joined.length_ticks),
            (a, 0, 5_760)
        );
        assert_eq!(joined.notes[0].start_tick, 3_840);
        assert_eq!(selected, Some(SelectedClip::Midi(a)));

        // Clips on different tracks can't be joined.
        let t2 = project.add_track("Bass").unwrap();
        project.add_clip(t2, "C", 0, 1_920).unwrap();
        frame(&mut project, vec![chord(egui::Key::A)]);
        frame(&mut project, vec![chord(egui::Key::J)]);
        assert_eq!(
            project.tracks[0].clips.len() + project.tracks[1].clips.len(),
            2
        );
    }

    #[test]
    fn held_delete_repeat_removes_only_one_clip() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let c1 = project.add_clip(t1, "A", 0, 1_920).unwrap();
        let _c2 = project.add_clip(t1, "B", 1_920, 1_920).unwrap();
        let _c3 = project.add_clip(t1, "C", 3_840, 1_920).unwrap();
        let mut selected_track = Some(t1);
        let mut selected_clip = Some(SelectedClip::Midi(c1));
        let mut focus = EditorFocus::Timeline;

        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![],
        );

        let key_del = |repeat| egui::Event::Key {
            key: egui::Key::Delete,
            physical_key: None,
            pressed: true,
            repeat,
            modifiers: egui::Modifiers::NONE,
        };
        // Initial Delete press removes only clip A and clears selection.
        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![key_del(false)],
        );
        assert_eq!(project.tracks[0].clips.len(), 2);
        assert_eq!(selected_clip, None);

        // Key-repeat events while held must not delete additional clips.
        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![key_del(true)],
        );
        assert_eq!(project.tracks[0].clips.len(), 2);
    }

    #[test]
    fn ctrl_l_loops_the_selection_and_ctrl_t_adds_a_track() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let clip = SelectedClip::Midi(project.add_clip(t1, "A", 1_920, 3_840).unwrap());
        project.transport.loop_region.enabled = false;
        view.selection = vec![(t1, clip)];
        let mut selected_track = Some(t1);
        let mut selected_clip = Some(clip);
        let mut focus = EditorFocus::Timeline;
        let ctrl = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        };
        for events in [vec![], vec![ctrl(egui::Key::L)]] {
            let (out, _) = run_timeline_frame(
                &ctx,
                &mut view,
                &mut project,
                &mut selected_track,
                &mut selected_clip,
                &mut focus,
                events,
            );
            if out.loop_changed {
                assert!(out.discrete_edited);
            }
        }
        let region = project.transport.loop_region;
        assert!(region.enabled);
        assert_eq!((region.start_tick, region.end_tick), (1_920, 5_760));

        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![ctrl(egui::Key::T)],
        );
        assert_eq!(project.tracks.len(), 2);
        assert_eq!(selected_track, Some(project.tracks[1].id));

        // Ctrl+E with the playhead (tick 0) outside the clip explains instead of failing silently.
        view.selection = vec![(t1, clip)];
        selected_track = Some(t1);
        selected_clip = Some(clip);
        let (out, _) = run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![ctrl(egui::Key::E)],
        );
        assert!(out.status.is_some_and(|s| s.contains("playhead")));
        assert_eq!(project.tracks[0].clips.len(), 1);
    }

    #[test]
    fn clip_rename_commits_on_enter_and_cancels_on_escape() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let id = project.add_clip(t1, "A", 0, 3_840).unwrap();
        let clip = SelectedClip::Midi(id);
        let mut selected_track = Some(t1);
        let mut selected_clip = Some(clip);
        let mut focus = EditorFocus::Timeline;
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let tap = |k| {
            let mut release = key(k);
            if let egui::Event::Key { pressed, .. } = &mut release {
                *pressed = false;
            }
            vec![key(k), release]
        };
        // F2 with one clip selected opens the clip's name field.
        view.selection = vec![(t1, clip)];
        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            tap(egui::Key::F2),
        );
        assert!(
            view.clip_renaming
                .as_ref()
                .is_some_and(|r| (r.0, r.1) == (t1, clip))
        );
        view.clip_renaming = None;
        // With no clip selected, F2 renames the track instead.
        view.selection.clear();
        selected_clip = None;
        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            tap(egui::Key::F2),
        );
        assert!(view.renaming.as_ref().is_some_and(|r| r.0 == t1));
        view.renaming = None;
        selected_clip = Some(clip);

        let mut rename = |view: &mut TimelineView, project: &mut Project, draft: &str, end| {
            view.start_clip_rename(project, t1, clip);
            let mut last = TimelineOutput::default();
            for step in 0..3 {
                if step == 2 {
                    view.clip_renaming.as_mut().unwrap().2 = draft.to_owned();
                }
                let events = if step == 2 { tap(end) } else { vec![] };
                (last, _) = run_timeline_frame(
                    &ctx,
                    view,
                    project,
                    &mut selected_track,
                    &mut selected_clip,
                    &mut focus,
                    events,
                );
            }
            assert!(view.clip_renaming.is_none());
            last
        };
        let out = rename(&mut view, &mut project, "  Verse ", egui::Key::Enter);
        assert!(out.discrete_edited);
        assert_eq!(project.clip(t1, id).unwrap().name, "Verse");
        let out = rename(&mut view, &mut project, "Chorus", egui::Key::Escape);
        assert!(!out.discrete_edited);
        assert_eq!(project.clip(t1, id).unwrap().name, "Verse");
    }

    #[test]
    fn m_adds_a_marker_and_ctrl_arrows_jump_between_markers() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let mut selected_track = Some(t1);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let key = |key, modifiers| {
            vec![
                egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                },
                egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: false,
                    repeat: false,
                    modifiers,
                },
            ]
        };
        let (out, _) = run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            key(egui::Key::M, egui::Modifiers::NONE),
        );
        assert!(out.discrete_edited);
        assert_eq!(project.markers.len(), 1);
        assert_eq!(project.markers[0].tick, 0);
        project.add_marker(3_840);
        let (out, _) = run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            key(egui::Key::ArrowRight, egui::Modifiers::COMMAND),
        );
        assert_eq!(out.seek_tick, Some(3_840));
    }

    #[test]
    fn drag_badge_length_formatting() {
        // 4/4 at 960 PPQ: bar = 3840 ticks, beat = 960.
        assert_eq!(format_clip_length(7_680, 3_840, 960), "2 Bars");
        assert_eq!(format_clip_length(3_840, 3_840, 960), "1 Bar");
        assert_eq!(format_clip_length(1_920, 3_840, 960), "2 Beats");
        assert_eq!(format_clip_length(960, 3_840, 960), "1 Beat");
        assert_eq!(format_clip_length(1_440, 3_840, 960), "1.5 Beats");
    }

    #[test]
    fn fade_handles_hit_at_the_fade_edges_and_stay_inside_the_clip() {
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let id = project
            .add_audio_clip(t1, "Loop", "loop.wav", 0, 1_920)
            .unwrap();
        let px_per_tick = 0.1; // 192 px wide clip
        let lane = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 56.0));
        let track = project.track(t1).unwrap().clone();
        let cr = clip_rect(lane, 0, 1_920, px_per_tick);
        let [(_, fade_in), (_, fade_out)] =
            fade_handle_centers(cr, &track.audio_clips[0], px_per_tick);
        assert_eq!(
            fade_handle_hit(&track, lane, px_per_tick, fade_in),
            Some((id, false))
        );
        assert_eq!(
            fade_handle_hit(&track, lane, px_per_tick, fade_out),
            Some((id, true))
        );
        assert_eq!(
            fade_handle_hit(&track, lane, px_per_tick, cr.center()),
            None
        );

        let clip = project.audio_clip_mut(t1, id).unwrap();
        clip.fade_in_ticks = 1_500;
        clip.fade_out_ticks = 1_500;
        clip.clamp_fades();
        assert_eq!((clip.fade_in_ticks, clip.fade_out_ticks), (1_500, 420));
        assert!(project.resize_audio_clip(t1, id, 960));
        let clip = project.audio_clip(t1, id).unwrap();
        assert_eq!((clip.fade_in_ticks, clip.fade_out_ticks), (960, 0));
    }

    #[test]
    fn ctrl_shift_d_asks_to_duplicate_the_selected_track() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let mut selected_track = Some(t1);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let (out, _) = run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![egui::Event::Key {
                key: egui::Key::D,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
            }],
        );
        assert_eq!(out.duplicate_track_id, Some(t1));
        assert_eq!(view.row_height(), TRACK_ROW_HEIGHT);
    }

    #[test]
    fn clip_duplicate_copy_and_paste_shortcuts() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let c1 = project.add_clip(t1, "Hook", 0, 1_920).unwrap();
        project.add_note(t1, c1, 60, 100, 0, 480).unwrap();
        let mut selected_track = Some(t1);
        let mut selected_clip = Some(SelectedClip::Midi(c1));
        let mut focus = EditorFocus::Timeline;
        let mut run = |view: &mut TimelineView,
                       project: &mut Project,
                       selected_clip: &mut Option<SelectedClip>,
                       events| {
            run_timeline_frame(
                &ctx,
                view,
                project,
                &mut selected_track,
                selected_clip,
                &mut focus,
                events,
            )
        };

        run(&mut view, &mut project, &mut selected_clip, vec![]);

        let ctrl_d = egui::Event::Key {
            key: egui::Key::D,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        };
        let out = run(&mut view, &mut project, &mut selected_clip, vec![ctrl_d]).0;
        assert!(out.sequence_dirty && out.discrete_edited);
        assert_eq!(project.tracks[0].clips.len(), 2);
        assert_eq!(project.tracks[0].clips[1].start_tick, 1_920);
        assert_eq!(
            selected_clip,
            Some(SelectedClip::Midi(project.tracks[0].clips[1].id))
        );

        let copied = run(
            &mut view,
            &mut project,
            &mut selected_clip,
            vec![egui::Event::Copy],
        )
        .1;
        let copied = crate::clipboard::copied_text(&copied).expect("copy writes the clipboard");
        let out = run(
            &mut view,
            &mut project,
            &mut selected_clip,
            vec![egui::Event::Paste("from another app".to_owned())],
        )
        .0;
        assert!(!out.sequence_dirty, "foreign clipboard text must not paste");
        let out = run(
            &mut view,
            &mut project,
            &mut selected_clip,
            vec![egui::Event::Paste(copied)],
        )
        .0;
        assert!(out.sequence_dirty);
        assert_eq!(project.tracks[0].clips.len(), 3);
        // Pasted at the playhead (tick 0) with its own clip and note ids.
        let pasted = &project.tracks[0].clips[2];
        assert_eq!(pasted.start_tick, 0);
        assert_eq!(pasted.notes.len(), 1);
        assert_ne!(pasted.notes[0].id, project.tracks[0].clips[0].notes[0].id);

        run(
            &mut view,
            &mut project,
            &mut selected_clip,
            vec![egui::Event::Cut],
        );
        assert_eq!(project.tracks[0].clips.len(), 2);
        assert_eq!(selected_clip, None);
    }

    #[test]
    fn ctrl_wheel_zooms_the_arrangement_over_the_lanes() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let mut selected_track = project.tracks.first().map(|t| t.id);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let mut frame = |view: &mut TimelineView, events| {
            run_timeline_frame(
                &ctx,
                view,
                &mut project,
                &mut selected_track,
                &mut selected_clip,
                &mut focus,
                events,
            );
        };
        frame(&mut view, vec![]);
        frame(
            &mut view,
            vec![egui::Event::PointerMoved(egui::pos2(600.0, 70.0))],
        );
        let before = view.pixels_per_beat;
        frame(
            &mut view,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: egui::vec2(0.0, -3.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::COMMAND,
            }],
        );
        for _ in 0..30 {
            frame(&mut view, vec![]);
        }
        assert!(
            view.pixels_per_beat < before * 0.8,
            "{}",
            view.pixels_per_beat
        );
    }

    #[test]
    fn select_all_and_group_delete_and_duplicate() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let t2 = project.add_track("Bass").unwrap();
        let a = project.add_clip(t1, "A", 0, 1_920).unwrap();
        let _b = project.add_clip(t2, "B", 1_920, 1_920).unwrap();
        let mut selected_track = Some(t1);
        let mut selected_clip = Some(SelectedClip::Midi(a));
        let mut focus = EditorFocus::Timeline;
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        };
        let mut run = |view: &mut TimelineView,
                       project: &mut Project,
                       selected_clip: &mut Option<SelectedClip>,
                       events| {
            run_timeline_frame(
                &ctx,
                view,
                project,
                &mut selected_track,
                selected_clip,
                &mut focus,
                events,
            )
            .0
        };
        run(&mut view, &mut project, &mut selected_clip, vec![]);
        let out = run(
            &mut view,
            &mut project,
            &mut selected_clip,
            vec![key(egui::Key::A)],
        );
        assert_eq!(view.selection.len(), 2);
        assert_eq!(out.status.as_deref(), Some("Selected 2 clips"));

        // Duplicate shifts the two-clip group by its 3840-tick span on the same tracks.
        let out = run(
            &mut view,
            &mut project,
            &mut selected_clip,
            vec![key(egui::Key::D)],
        );
        assert_eq!(out.status.as_deref(), Some("Duplicated 2 clips"));
        assert_eq!(project.tracks[0].clips[1].start_tick, 3_840);
        assert_eq!(project.tracks[1].clips[1].start_tick, 5_760);
        assert_eq!(view.selection.len(), 2);

        // Delete removes the whole (duplicated) selection and nothing else.
        let out = run(
            &mut view,
            &mut project,
            &mut selected_clip,
            vec![egui::Event::Key {
                key: egui::Key::Delete,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(out.status.as_deref(), Some("Deleted 2 clips"));
        assert_eq!(project.tracks[0].clips.len(), 1);
        assert_eq!(project.tracks[1].clips.len(), 1);
        assert!(view.selection.is_empty() && selected_clip.is_none());
    }

    #[test]
    fn ctrl_click_toggles_clips_in_the_selection() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let t2 = project.add_track("Bass").unwrap();
        let a = SelectedClip::Midi(project.add_clip(t1, "A", 0, 1_920).unwrap());
        let b = SelectedClip::Midi(project.add_clip(t2, "B", 1_920, 1_920).unwrap());
        let mut selected_track = Some(t1);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let mut click = |view: &mut TimelineView,
                         selected_track: &mut Option<u64>,
                         selected_clip: &mut Option<SelectedClip>,
                         pos: egui::Pos2,
                         modifiers: egui::Modifiers| {
            for events in [
                vec![egui::Event::PointerMoved(pos)],
                vec![egui::Event::PointerButton {
                    pos,
                    pressed: true,
                    button: egui::PointerButton::Primary,
                    modifiers,
                }],
                vec![egui::Event::PointerButton {
                    pos,
                    pressed: false,
                    button: egui::PointerButton::Primary,
                    modifiers,
                }],
            ] {
                let mut raw_events = vec![egui::Event::ModifiersChanged(modifiers)];
                raw_events.extend(events);
                run_timeline_frame(
                    &ctx,
                    view,
                    &mut project,
                    selected_track,
                    selected_clip,
                    &mut focus,
                    raw_events,
                );
            }
        };
        click(
            &mut view,
            &mut selected_track,
            &mut selected_clip,
            egui::pos2(0.0, 0.0),
            egui::Modifiers::NONE,
        );
        // Lane rects: find where the clips are drawn from the view's layout.
        let lane_x = |tick: u64| 190.0 + tick as f32 * (48.0 / 960.0) + 20.0;
        let row_y = |row: usize| 85.0 + row as f32 * TRACK_ROW_HEIGHT;
        click(
            &mut view,
            &mut selected_track,
            &mut selected_clip,
            egui::pos2(lane_x(0), row_y(0)),
            egui::Modifiers::NONE,
        );
        assert_eq!(view.selection, vec![(t1, a)]);
        click(
            &mut view,
            &mut selected_track,
            &mut selected_clip,
            egui::pos2(lane_x(1_920), row_y(1)),
            egui::Modifiers::COMMAND,
        );
        assert_eq!(view.selection, vec![(t1, a), (t2, b)]);
        assert_eq!((selected_track, selected_clip), (Some(t2), Some(b)));
        click(
            &mut view,
            &mut selected_track,
            &mut selected_clip,
            egui::pos2(lane_x(0), row_y(0)),
            egui::Modifiers::COMMAND,
        );
        assert_eq!(view.selection, vec![(t2, b)]);
        assert_eq!((selected_track, selected_clip), (Some(t2), Some(b)));
    }

    #[test]
    fn clip_drag_released_below_the_lanes_lands_on_the_nearest_lane() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let t2 = project.add_track("Bass").unwrap();
        let clip = project.add_clip(t1, "A", 0, 1_920).unwrap();
        let mut selected_track = Some(t1);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let lane_x = |tick: u64| 190.0 + tick as f32 * (48.0 / 960.0) + 20.0;
        let row_y = |row: usize| 85.0 + row as f32 * TRACK_ROW_HEIGHT;
        let start = egui::pos2(lane_x(0), row_y(0));
        // Well below the last lane, where the move used to be refused and dropped.
        let below = egui::pos2(lane_x(0), row_y(1) + TRACK_ROW_HEIGHT * 1.5);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        for events in [
            vec![egui::Event::PointerMoved(start)],
            vec![button(start, true)],
            vec![egui::Event::PointerMoved(start + egui::vec2(0.0, 12.0))],
            vec![egui::Event::PointerMoved(egui::pos2(start.x, row_y(1)))],
            vec![egui::Event::PointerMoved(below)],
            vec![button(below, false)],
        ] {
            run_timeline_frame(
                &ctx,
                &mut view,
                &mut project,
                &mut selected_track,
                &mut selected_clip,
                &mut focus,
                events,
            );
        }
        assert!(
            project.clip(t1, clip).is_none(),
            "the clip should have left track 1"
        );
        assert_eq!(project.tracks[1].clips.len(), 1);
        assert_eq!(project.tracks[1].id, t2);
    }

    #[test]
    fn double_click_track_header_renames_inline() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let mut selected_track = project.tracks.first().map(|t| t.id);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let mut frame = |view: &mut TimelineView, project: &mut Project, events| {
            run_timeline_frame(
                &ctx,
                view,
                project,
                &mut selected_track,
                &mut selected_clip,
                &mut focus,
                events,
            )
            .0
        };
        frame(&mut view, &mut project, vec![]);
        let header = view
            .last_track_header_rect
            .expect("the first track header is laid out")
            .left_top()
            + egui::vec2(70.0, 12.0);
        let button = |pressed| egui::Event::PointerButton {
            pos: header,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        frame(
            &mut view,
            &mut project,
            vec![egui::Event::PointerMoved(header)],
        );
        frame(&mut view, &mut project, vec![button(true), button(false)]);
        frame(&mut view, &mut project, vec![button(true), button(false)]);
        assert!(
            view.renaming.is_some(),
            "double-click starts an inline rename"
        );
        frame(&mut view, &mut project, vec![]);
        let key = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        frame(
            &mut view,
            &mut project,
            vec![
                key(egui::Key::A, egui::Modifiers::COMMAND),
                egui::Event::Text("Bass".to_owned()),
            ],
        );
        let out = frame(
            &mut view,
            &mut project,
            vec![key(egui::Key::Enter, egui::Modifiers::NONE)],
        );
        frame(&mut view, &mut project, vec![]);
        assert_eq!(project.tracks[0].name, "Bass");
        assert!(view.renaming.is_none());
        assert!(out.discrete_edited || project.tracks[0].name == "Bass");
    }

    #[test]
    fn right_click_on_empty_lane_offers_new_clip_and_paste() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let mut selected_track = project.tracks.first().map(|t| t.id);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let mut frame = |view: &mut TimelineView, events| {
            run_timeline_frame(
                &ctx,
                view,
                &mut project,
                &mut selected_track,
                &mut selected_clip,
                &mut focus,
                events,
            )
            .1
        };
        frame(&mut view, vec![]);
        let pos = egui::pos2(600.0, 85.0);
        let button = |pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Secondary,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&mut view, vec![egui::Event::PointerMoved(pos)]);
        // Press and release in one frame, like a fast OS right-click.
        frame(&mut view, vec![button(true), button(false)]);
        assert!(
            view.menu_lane.is_some(),
            "right-click should target the lane"
        );
        let out = frame(&mut view, vec![]);
        let update = out.platform_output.accesskit_update.unwrap();
        let labels: Vec<_> = update.nodes.iter().filter_map(|(_, n)| n.label()).collect();
        assert!(labels.contains(&"New MIDI Clip Here"), "{labels:?}");
    }

    #[test]
    fn timeline_exposes_clips_and_ruler_in_accesskit_and_moves_via_keyboard() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let t2 = project.add_track("Bass").unwrap();
        let c1 = project.add_clip(t1, "Hook", 0, 1_920).unwrap();
        let mut selected_track = Some(t1);
        let mut selected_clip = Some(SelectedClip::Midi(c1));
        let mut focus = EditorFocus::Timeline;

        let (_, frame) = run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![],
        );
        let update = frame.platform_output.accesskit_update.unwrap();
        let names: Vec<_> = update
            .nodes
            .iter()
            .filter_map(|(_, node)| node.label())
            .collect();
        assert!(names.contains(&"Hook"));
        assert!(
            names
                .iter()
                .any(|label| label.starts_with("Arrangement ruler"))
        );

        // Alt+ArrowDown moves the selected clip onto Track 2.
        let (out, _) = run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![egui::Event::Key {
                key: egui::Key::ArrowDown,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::ALT,
            }],
        );
        assert!(out.sequence_dirty && out.discrete_edited);
        assert_eq!(selected_track, Some(t2));
        assert!(project.clip(t2, c1).is_some());
    }

    #[test]
    fn track_headers_align_with_their_clip_lanes() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.enable_accesskit();
        let mut project = crate::empty_project();
        for index in 0..3 {
            let track = project.add_track(format!("Track {index} check")).unwrap();
            project
                .add_clip(track, format!("Clip {index} check"), 0, 1_920)
                .unwrap();
        }
        let (_, frame) = run_timeline_frame(
            &ctx,
            &mut TimelineView::default(),
            &mut project,
            &mut None,
            &mut None,
            &mut EditorFocus::Timeline,
            vec![],
        );
        let nodes = frame.platform_output.accesskit_update.unwrap().nodes;
        let row_center = |label: &str| {
            let bounds = nodes
                .iter()
                .find_map(|(_, node)| {
                    (node.role() == egui::Role::Button && node.label() == Some(label))
                        .then(|| node.bounds())
                        .flatten()
                })
                .unwrap_or_else(|| panic!("Missing bounds for {label}"));
            (bounds.y0 + bounds.y1) * 0.5
        };
        for index in 0..3 {
            let header = row_center(&format!("Track {index} check"));
            let clip = row_center(&format!("Clip {index} check"));
            assert!(
                (header - clip).abs() < 1.0,
                "Track {index}: header={header}, clip={clip}"
            );
        }
    }

    #[test]
    fn send_automation_lanes_are_offered_and_created_on_first_edit() {
        let mut project = Project::demo_4bar();
        let track_id = project.tracks[0].id;
        let ret = project.add_return_track("Delay").unwrap();
        let track = project.track(track_id).unwrap();
        let lanes = AutoParam::all(&project, track);
        assert!(lanes.contains(&AutoParam::Send { return_id: ret }));
        let return_track = project.track(ret).unwrap();
        assert!(
            !AutoParam::all(&project, return_track)
                .iter()
                .any(|p| matches!(p, AutoParam::Send { .. })),
            "return tracks cannot send to themselves"
        );

        let param = AutoParam::Send { return_id: ret };
        let lane = lane_mut(&mut project, LaneTarget::Track(track_id), param).unwrap();
        lane.insert_point(0, 0.75);
        lane.enabled = true;
        let track = project.track(track_id).unwrap();
        let saved = &track.send_automation[0];
        assert_eq!(saved.return_id, ret);
        assert_eq!(saved.lane.points[0].value, 0.75);
        assert_eq!(
            project.compile_sequence().automation[0].sends[0].return_id,
            ret
        );

        // A return that outputs into a group must not offer that group a send
        // automation lane: it would close Return -> Group -> Return.
        let group = project.add_group_track("Bus").unwrap();
        assert!(project.set_output_bus(ret, Some(group)));
        let group_track = project.track(group).unwrap();
        assert!(
            !AutoParam::all(&project, group_track).contains(&AutoParam::Send { return_id: ret }),
            "cycle-forming send automation must not be offered"
        );
        assert!(
            lane_mut(
                &mut project,
                LaneTarget::Track(group),
                AutoParam::Send { return_id: ret }
            )
            .is_none(),
            "cycle-forming send automation must not be creatable"
        );
    }

    #[test]
    fn automation_lane_ui_adds_drags_switches_and_deletes_points() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.enable_accesskit();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let mut selected_track = Some(t1);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let mut frame = |view: &mut TimelineView, project: &mut Project, events| {
            run_timeline_frame(
                &ctx,
                view,
                project,
                &mut selected_track,
                &mut selected_clip,
                &mut focus,
                events,
            )
        };

        // Click the "A" automation toggle in the track header to reveal the Volume lane.
        let (_, output) = frame(&mut view, &mut project, vec![]);
        let nodes = output.platform_output.accesskit_update.unwrap().nodes;
        let a_bounds = nodes
            .iter()
            .find_map(|(_, node)| {
                node.label()
                    .filter(|l| l.starts_with("Automation:"))
                    .and_then(|_| node.bounds())
            })
            .expect("Automation button should exist in AccessKit");
        let a_pos = egui::pos2(
            ((a_bounds.x0 + a_bounds.x1) * 0.5) as f32,
            ((a_bounds.y0 + a_bounds.y1) * 0.5) as f32,
        );
        let tap = |pos| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    pressed: true,
                    button: egui::PointerButton::Primary,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos,
                    pressed: false,
                    button: egui::PointerButton::Primary,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };
        frame(&mut view, &mut project, tap(a_pos));
        assert_eq!(
            view.automation_lanes.get(&t1).cloned(),
            Some(vec![AutoParam::Volume])
        );

        // Clicking inside the lane adds the first point and switches Read on.
        let (_, output) = frame(&mut view, &mut project, vec![]);
        let nodes = output.platform_output.accesskit_update.unwrap().nodes;
        let chip_bounds = nodes
            .iter()
            .find_map(|(_, node)| {
                (node.label() == Some("Volume automation"))
                    .then(|| node.bounds())
                    .flatten()
            })
            .expect("Volume automation chip should be exposed");
        let add_pos = egui::pos2(chip_bounds.x1 as f32 + 120.0, chip_bounds.y1 as f32 + 14.0);
        let (out, _) = frame(&mut view, &mut project, tap(add_pos));
        assert!(out.sequence_dirty && out.discrete_edited);
        assert!(project.tracks[0].volume_automation.enabled);
        assert_eq!(project.tracks[0].volume_automation.points.len(), 1);

        // Clicking the parameter chip switches to Pan without dropping a Volume point behind it.
        let chip_pos = egui::pos2(
            ((chip_bounds.x0 + chip_bounds.x1) * 0.5) as f32,
            ((chip_bounds.y0 + chip_bounds.y1) * 0.5) as f32,
        );
        frame(&mut view, &mut project, tap(chip_pos));
        assert_eq!(
            view.automation_lanes.get(&t1).cloned(),
            Some(vec![AutoParam::Pan])
        );
        assert_eq!(project.tracks[0].volume_automation.points.len(), 1);

        // Switch back to Volume, drag the point, then double-click to delete it.
        frame(&mut view, &mut project, vec![]);
        frame(&mut view, &mut project, tap(chip_pos));
        assert_eq!(
            view.automation_lanes.get(&t1).cloned(),
            Some(vec![AutoParam::Volume])
        );
        // The Volume lane now lives in a 44px sub-row under the clip lane;
        // derive its geometry from the chip (lane top + 4, lane left + 6).
        let px_per_tick = view.pixels_per_beat / 960.0;
        let inner_top = chip_bounds.y0 as f32 + 2.0;
        let inner_h = AUTO_LANE_HEIGHT - 12.0;
        let lane_left = chip_bounds.x0 as f32 - 6.0;
        let point_pos = |pt: daw_core::AutomationPoint| {
            egui::pos2(
                lane_left + pt.tick as f32 * px_per_tick,
                (inner_top + inner_h) - inner_h * AutoParam::Volume.norm_of(pt.value),
            )
        };
        let pt = project.tracks[0].volume_automation.points[0];
        let start_pos = point_pos(pt);
        let moved_pos = egui::pos2(start_pos.x + 48.0, inner_top + 4.0);
        frame(
            &mut view,
            &mut project,
            vec![egui::Event::PointerMoved(start_pos)],
        );
        frame(
            &mut view,
            &mut project,
            vec![egui::Event::PointerButton {
                pos: start_pos,
                pressed: true,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        let (out, _) = frame(
            &mut view,
            &mut project,
            vec![egui::Event::PointerMoved(moved_pos)],
        );
        assert!(out.gesture_active && out.sequence_dirty);
        let (out, _) = frame(
            &mut view,
            &mut project,
            vec![egui::Event::PointerButton {
                pos: moved_pos,
                pressed: false,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(out.discrete_edited && !out.gesture_active);
        let moved_pt = project.tracks[0].volume_automation.points[0];
        assert!(moved_pt.tick > pt.tick && moved_pt.value > pt.value);

        let pt_pos = point_pos(moved_pt);
        let press_at = |pos, pressed| {
            vec![egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            }]
        };
        // Pause past egui's double-click window after the drag before double-clicking to delete.
        for _ in 0..35 {
            frame(&mut view, &mut project, vec![]);
        }
        frame(
            &mut view,
            &mut project,
            vec![egui::Event::PointerMoved(pt_pos)],
        );
        frame(&mut view, &mut project, press_at(pt_pos, true));
        frame(&mut view, &mut project, press_at(pt_pos, false));
        frame(&mut view, &mut project, press_at(pt_pos, true));
        let (out, _) = frame(&mut view, &mut project, press_at(pt_pos, false));
        assert!(out.sequence_dirty && out.discrete_edited);
        assert!(project.tracks[0].volume_automation.points.is_empty());

        // Clicking the Read/Off portion of the chip toggles automation Read off.
        let mode_bounds = nodes
            .iter()
            .find_map(|(_, node)| {
                (node.label() == Some("Read automation"))
                    .then(|| node.bounds())
                    .flatten()
            })
            .expect("Read automation chip should be exposed");
        let mode_pos = egui::pos2(
            ((mode_bounds.x0 + mode_bounds.x1) * 0.5) as f32,
            ((mode_bounds.y0 + mode_bounds.y1) * 0.5) as f32,
        );
        let (out, _) = frame(&mut view, &mut project, tap(mode_pos));
        assert!(out.sequence_dirty && out.discrete_edited);
        assert!(!project.tracks[0].volume_automation.enabled);
    }

    #[test]
    fn compact_row_header_buttons_fit_inside_gutter() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.enable_accesskit();
        let mut view = TimelineView {
            row_height_index: 0,
            ..Default::default()
        };
        let mut project = crate::empty_project();
        let mut selected_track = Some(project.tracks[0].id);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let (_, output) = run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![],
        );
        let nodes = output.platform_output.accesskit_update.unwrap().nodes;
        let a_bounds = nodes
            .iter()
            .find_map(|(_, node)| {
                node.label()
                    .filter(|l| l.starts_with("Automation:"))
                    .and_then(|_| node.bounds())
            })
            .expect("Automation button should exist in compact rows");
        assert!(
            a_bounds.x1 <= 190.0,
            "compact header A button overflowed gutter: x1={}",
            a_bounds.x1
        );
    }

    #[test]
    fn marquee_drag_selects_clips_across_tracks() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        ctx.enable_accesskit();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let t2 = project.add_track("Bass").unwrap();
        let c1 = project.add_clip(t1, "First Clip", 0, 1_920).unwrap();
        let c2 = project.add_clip(t2, "Second Clip", 0, 1_920).unwrap();
        let mut selected_track = Some(t1);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let mut run = |view: &mut TimelineView,
                       project: &mut Project,
                       events: Vec<egui::Event>|
         -> egui::FullOutput {
            run_timeline_frame(
                &ctx,
                view,
                project,
                &mut selected_track,
                &mut selected_clip,
                &mut focus,
                events,
            )
            .1
        };
        let frame = run(&mut view, &mut project, vec![]);
        let bounds_of = |frame: &egui::FullOutput, label: &str| -> egui::Rect {
            let node = frame
                .platform_output
                .accesskit_update
                .as_ref()
                .unwrap()
                .nodes
                .iter()
                .find_map(|(_, node)| {
                    (node.label() == Some(label))
                        .then(|| node.bounds())
                        .flatten()
                })
                .unwrap_or_else(|| panic!("Missing bounds for {label}"));
            egui::Rect::from_min_max(
                egui::pos2(node.x0 as f32, node.y0 as f32),
                egui::pos2(node.x1 as f32, node.y1 as f32),
            )
        };
        let clip1 = bounds_of(&frame, "First Clip");
        let clip2 = bounds_of(&frame, "Second Clip");
        // Start in empty lane space right of clip 1, drag to cover clip 2 too.
        let origin = egui::pos2(clip1.right() + 16.0, clip1.center().y);
        let current = egui::pos2(clip2.left() + 6.0, clip2.center().y);
        let button = |pos: egui::Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        run(
            &mut view,
            &mut project,
            vec![egui::Event::PointerMoved(origin), button(origin, true)],
        );
        run(
            &mut view,
            &mut project,
            vec![egui::Event::PointerMoved(origin + egui::vec2(8.0, 0.0))],
        );
        run(
            &mut view,
            &mut project,
            vec![egui::Event::PointerMoved(current)],
        );
        run(&mut view, &mut project, vec![button(current, false)]);

        assert!(
            view.selection.contains(&(t1, SelectedClip::Midi(c1))),
            "selection {:?}",
            view.selection
        );
        assert!(
            view.selection.contains(&(t2, SelectedClip::Midi(c2))),
            "selection {:?}",
            view.selection
        );
    }

    #[test]
    fn open_sub_lanes_stack_below_clips_and_clips_stay_clickable() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        ctx.enable_accesskit();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let clip = project.add_clip(t1, "StackClip", 0, 1_920).unwrap();
        let mut selected_track = Some(t1);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let mut run = |view: &mut TimelineView,
                       project: &mut Project,
                       events: Vec<egui::Event>|
         -> (TimelineOutput, egui::FullOutput) {
            run_timeline_frame(
                &ctx,
                view,
                project,
                &mut selected_track,
                &mut selected_clip,
                &mut focus,
                events,
            )
        };
        let bounds_of = |frame: &egui::FullOutput, label: &str| -> egui::Rect {
            let node = frame
                .platform_output
                .accesskit_update
                .as_ref()
                .unwrap()
                .nodes
                .iter()
                .find_map(|(_, node)| {
                    (node.label() == Some(label))
                        .then(|| node.bounds())
                        .flatten()
                })
                .unwrap_or_else(|| panic!("Missing bounds for {label}"));
            egui::Rect::from_min_max(
                egui::pos2(node.x0 as f32, node.y0 as f32),
                egui::pos2(node.x1 as f32, node.y1 as f32),
            )
        };
        let tap = |pos: egui::Pos2| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    pressed: true,
                    button: egui::PointerButton::Primary,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos,
                    pressed: false,
                    button: egui::PointerButton::Primary,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };

        // Open Volume + Pan sub-lanes directly, then render.
        view.automation_lanes
            .insert(t1, vec![AutoParam::Volume, AutoParam::Pan]);
        let (_, frame) = run(&mut view, &mut project, vec![]);
        let clip_bounds = bounds_of(&frame, "StackClip");
        let volume_chip = bounds_of(&frame, "Volume automation");
        let pan_chip = bounds_of(&frame, "Pan automation");
        assert!(
            volume_chip.top() >= clip_bounds.bottom() - 2.0,
            "volume sub-lane not below clip lane: chip {} clip {}",
            volume_chip.top(),
            clip_bounds.bottom()
        );
        assert!(
            pan_chip.top() > volume_chip.top(),
            "pan sub-lane not stacked below volume"
        );

        // Clips remain clickable while sub-lanes are open.
        run(&mut view, &mut project, tap(clip_bounds.center()));
        assert_eq!(selected_clip, Some(SelectedClip::Midi(clip)));
        assert!(view.selection.contains(&(t1, SelectedClip::Midi(clip))));
    }

    #[test]
    fn zero_key_mutes_selected_midi_clip_and_marks_sequence_dirty() {
        // Regression test (audit #4 / test #4): muting a MIDI clip changes
        // the compiled sequence, so the engine must be resynced.
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let a = project.add_clip(t1, "A", 0, 1_920).unwrap();
        let mut selected_track = Some(t1);
        let mut selected_clip = Some(SelectedClip::Midi(a));
        let mut focus = EditorFocus::Timeline;
        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![],
        );
        let (out, _) = run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![egui::Event::Key {
                key: egui::Key::Num0,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(project.clip(t1, a).unwrap().muted, "0 key must mute");
        assert!(
            out.sequence_dirty,
            "MIDI clip mute must sync the engine sequence"
        );
    }

    #[test]
    fn open_sub_lanes_do_not_shift_the_next_track_header_or_lane() {
        // Regression test (audit P0-5 / test #3): gutter sub-headers used
        // to allocate AUTO_LANE_HEIGHT twice, pushing track 2's header
        // 44px per open lane below its clip lane.
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let t2 = project.add_track("Second").unwrap();
        project.add_clip(t1, "A", 0, 1_920).unwrap();
        project.add_clip(t2, "B", 0, 1_920).unwrap();
        let mut selected_track = Some(t1);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        view.automation_lanes
            .insert(t1, vec![AutoParam::Volume, AutoParam::Pan]);

        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![],
        );

        let header2 = view
            .last_track_header_rects
            .iter()
            .find(|(id, _)| *id == t2)
            .map(|(_, rect)| *rect)
            .expect("track 2 header rect captured");
        let lane2 = view
            .last_lane_rects
            .iter()
            .find(|(id, _)| *id == t2)
            .map(|(_, rect)| *rect)
            .expect("track 2 lane rect captured");
        assert!(
            (header2.center().y - lane2.center().y).abs() < 1.0,
            "track 2 header center {} vs lane center {}",
            header2.center().y,
            lane2.center().y
        );
    }

    #[test]
    fn collapsed_group_hides_member_rows_and_expanding_restores_them() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let member = project.tracks[0].id;
        let group = project.add_group_track("Bus").unwrap();
        assert!(project.set_output_bus(member, Some(group)));
        let mut selected_track = Some(member);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;

        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![],
        );
        assert!(
            view.last_track_header_rects
                .iter()
                .any(|(id, _)| *id == member),
            "member header visible before collapse"
        );

        view.collapsed_groups.insert(group);
        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![],
        );
        assert!(
            view.last_track_header_rects
                .iter()
                .any(|(id, _)| *id == group),
            "group header stays visible when collapsed"
        );
        assert!(
            !view
                .last_track_header_rects
                .iter()
                .any(|(id, _)| *id == member),
            "member header hidden when group collapsed"
        );
        assert!(
            !view.last_lane_rects.iter().any(|(id, _)| *id == member),
            "member lane hidden when group collapsed"
        );

        view.collapsed_groups.remove(&group);
        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![],
        );
        assert!(
            view.last_track_header_rects
                .iter()
                .any(|(id, _)| *id == member),
            "member header restored after expanding"
        );
    }
}
