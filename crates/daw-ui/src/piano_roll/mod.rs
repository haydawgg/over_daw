//! Editable Piano Roll view rendered with `egui::Painter`.
//!
//! Features a pitch-key gutter with live auditioning, snap grid (`1/4`..`1/32` / `Off`),
//! viewport-culled grid drawing, multi-note selection, interval-preserving multi-note drags,
//! edge resizing, right-click & Delete-key deletion, clip transpose, and a velocity stem lane.

use std::time::Duration;

use daw_core::{GridDivision, MidiControlKind, MidiNote, Project, snap_tick_with_swing};
use eframe::egui;

use crate::clipboard::{self, ClipboardItem};
use crate::theme::{self, Button, Icon, Kind, OnStyle, role};
use crate::{CommandId as Id, EditorFocus};

mod actions;
mod geometry;
mod gestures;
mod lanes;
mod menus;
mod paint;
mod pitch;
mod shape;
#[cfg(test)]
mod tests;
mod view;

use actions::*;
use geometry::*;
use gestures::*;
#[cfg(test)]
use lanes::velocity_ramp;
use paint::*;
pub(crate) use pitch::ScaleKind;
use pitch::*;

const MIN_PITCH: u8 = 0;
const MAX_PITCH: u8 = 127;
const CLICK_AUDITION_SECS: f64 = 0.12;

/// Audition and sequence-change output returned by [`PianoRollView::ui`].
#[derive(Debug, Default)]
pub struct PianoRollOutput {
    pub sequence_dirty: bool,
    pub gesture_active: bool,
    pub discrete_edited: bool,
    /// Live audition events `(track_id, is_note_on, pitch, velocity)` emitted for the synth.
    pub audition_events: Vec<(u64, bool, u8, u8)>,
    /// Short confirmation for the status bar (e.g. "Copied 4 notes").
    pub status: Option<String>,
    /// Song tick to move the playhead to (ruler click or drag).
    pub seek_tick: Option<u64>,
    /// `project.transport.loop_region` was redrawn on the ruler (Shift+drag).
    pub loop_changed: bool,
    /// The Help button was clicked: open the Keyboard Shortcuts window.
    pub open_shortcuts: bool,
    /// A ghost note was double-clicked: switch editing to `(track, clip)`.
    pub switch_clip: Option<(u64, u64)>,
}

/// Which pitch rows the piano roll shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PitchViewMode {
    #[default]
    Piano,
    FoldScale,
    FoldUsed,
    DrumKit,
}

impl PitchViewMode {
    pub const ALL: [Self; 4] = [Self::Piano, Self::FoldScale, Self::FoldUsed, Self::DrumKit];

    /// Toolbar label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Piano => "Piano",
            Self::FoldScale => "Fold Scale",
            Self::FoldUsed => "Fold Used",
            Self::DrumKit => "Drums",
        }
    }
}

/// General MIDI drum-map pitches shown in DrumKit mode, highest to lowest.
pub const GM_DRUM_PITCHES: [u8; 19] = [
    59, 57, 56, 51, 50, 49, 48, 47, 46, 45, 43, 42, 41, 40, 39, 38, 37, 36, 35,
];

/// Gutter pad name for a GM drum pitch (empty for non-kit pitches).
#[must_use]
pub const fn drum_pad_name(pitch: u8) -> &'static str {
    match pitch {
        59 => "Ride 2",
        57 => "Crash 2",
        56 => "Cowbell",
        51 => "Ride",
        50 => "Hi Tom",
        49 => "Crash",
        48 => "Hi-Mid Tom",
        47 => "Lo-Mid Tom",
        46 => "Open Hat",
        45 => "Low Tom",
        44 => "Pedal Hat",
        43 => "Hi Flr Tom",
        42 => "Closed Hat",
        41 => "Lo Flr Tom",
        40 => "Elec Snare",
        39 => "Clap",
        38 => "Snare",
        37 => "Rim",
        36 => "Kick",
        35 => "Ac Kick",
        _ => "",
    }
}

/// Bottom lane content: velocity stems or one editable MIDI controller lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ControllerLane {
    #[default]
    Velocity,
    Sustain,
    ModWheel,
    PitchBend,
    Expression,
    /// Channel pressure (mono aftertouch).
    Aftertouch,
    Slide,
    KeyPressure,
}

impl ControllerLane {
    pub const ALL: [Self; 8] = [
        Self::Velocity,
        Self::Sustain,
        Self::ModWheel,
        Self::PitchBend,
        Self::Expression,
        Self::Aftertouch,
        Self::Slide,
        Self::KeyPressure,
    ];

    /// Full name for the lane-picker menu.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Velocity => "Velocity",
            Self::Sustain => "Sustain (CC 64)",
            Self::ModWheel => "Mod Wheel (CC 1)",
            Self::PitchBend => "Pitch Bend",
            Self::Expression => "Expression (CC 11)",
            Self::Aftertouch => "Aftertouch (Channel Pressure)",
            Self::Slide => "Slide (CC 74)",
            Self::KeyPressure => "Key pressure · selected note",
        }
    }

    /// Compact gutter label.
    #[must_use]
    pub const fn short(self) -> &'static str {
        match self {
            Self::Velocity => "Vel",
            Self::Sustain => "CC64",
            Self::ModWheel => "Mod",
            Self::PitchBend => "Bend",
            Self::Expression => "Expr",
            Self::Aftertouch => "AT",
            Self::Slide => "Slide",
            Self::KeyPressure => "Key AT",
        }
    }

    /// The persisted controller kind edited by this lane (`None` = velocity stems).
    #[must_use]
    pub const fn kind(self) -> Option<MidiControlKind> {
        match self {
            Self::Velocity => None,
            Self::Sustain => Some(MidiControlKind::ControlChange(64)),
            Self::ModWheel => Some(MidiControlKind::ControlChange(1)),
            Self::PitchBend => Some(MidiControlKind::PitchBend),
            Self::Expression => Some(MidiControlKind::ControlChange(11)),
            Self::Aftertouch => Some(MidiControlKind::ChannelPressure),
            Self::Slide => Some(MidiControlKind::ControlChange(74)),
            Self::KeyPressure => Some(MidiControlKind::PolyPressure(60)),
        }
    }

    /// Normalized `0.0..=1.0` lane position of a controller value (pitch bend is bipolar).
    #[must_use]
    pub fn fraction_of(self, value: i16) -> f32 {
        match self.kind() {
            Some(MidiControlKind::PitchBend) => {
                (f32::from(value.clamp(-8192, 8191)) + 8192.0) / 16383.0
            }
            _ => f32::from(value.clamp(0, 127)) / 127.0,
        }
    }

    /// Controller value at a normalized lane position (sustain is stepped at mid-height).
    #[must_use]
    pub fn value_at_fraction(self, fraction: f32) -> i16 {
        let fraction = fraction.clamp(0.0, 1.0);
        match self {
            Self::PitchBend => {
                ((fraction * 16383.0).round() as i32 - 8192).clamp(-8192, 8191) as i16
            }
            Self::Sustain => {
                if fraction >= 0.5 {
                    127
                } else {
                    0
                }
            }
            _ => (fraction * 127.0).round() as i16,
        }
    }
}

/// What a plain click or drag on the note grid does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteTool {
    /// Click empty grid to add a note, drag empty grid to box-select, drag notes to move.
    Edit,
    /// Click or drag on empty grid draws a note; dragging sets its length.
    Draw,
    /// Click or drag across notes to delete them.
    Erase,
}

/// Draw-only changes for the reviewed clip. These never become hit targets.
#[derive(Default)]
pub(crate) struct NoteReview {
    pub id: String,
    pub clip: Option<(u64, u64)>,
    pub removed: Vec<MidiNote>,
    pub proposed: Vec<MidiNote>,
    pub changed: Vec<MidiNote>,
}

/// Interactive Piano Roll editor state.
pub struct PianoRollView {
    pub(crate) review: NoteReview,
    pub snap: GridDivision,
    /// Quantize swing (`0.0` straight .. `1.0` triplet 2:1) for 1/8 and 1/16 grids.
    pub swing: f32,
    /// Signed sixteenth offsets, repeated each bar across clips.
    pub(crate) groove: Vec<i64>,
    pub(crate) groove_strength: f32,
    /// Grooves saved on this computer, by name (persisted in app settings).
    pub(crate) saved_grooves: std::collections::BTreeMap<String, Vec<i64>>,
    /// Name typed for the next saved groove.
    groove_name: String,
    pub(crate) reveal: Option<((u64, u64), u64)>,
    pub(crate) link_seeks: bool,
    fit_time: bool,
    pub pixels_per_beat: f32,
    pub row_height: f32,
    last_duration_ticks: u64,
    selected_notes: Vec<u64>,
    /// The first click of an Edit double-click deselects before the second draws.
    deselected_channel: Option<u8>,
    /// Advances on every Humanize so repeating it gives fresh variation.
    humanize_seed: u64,
    active_clip_key: Option<(u64, u64)>,
    /// Last fitted viewport height, cleared when the user takes control of the view.
    fitted_height: Option<f32>,
    pending_center_scroll: Option<f32>,
    show_note_editor: bool,
    /// Live chord and feel controls under the toolbar.
    pub(crate) show_shape: bool,
    shape: Option<shape::Shape>,
    show_raw_values: bool,
    handled_press_as_drag: bool,
    handled_vel_press_as_drag: bool,
    pending_click_audition: Option<(u64, u8, f64)>,
    drag: PianoDrag,
    /// Shift+drag on the ruler: the loop's anchor as a song tick.
    pub(crate) timing_locked: bool,
    ruler_loop_anchor: Option<u64>,
    /// Absolute `(x, y)` scroll offsets to apply next frame (pointer-anchored zoom).
    pending_scroll: (Option<f32>, Option<f32>),
    /// Grid viewport and scroll offset from the previous frame, for zoom anchoring.
    pub(crate) last_viewport: Option<(egui::Rect, egui::Vec2)>,
    /// Active grid tool (keys 1, 2, 3).
    pub tool: NoteTool,
    /// Highlighted scale as `(root pitch class, kind)`; `None` shows plain keys.
    pub scale: Option<(u8, ScaleKind)>,
    /// Snap created/moved/nudged pitches into the highlighted scale.
    pub scale_lock: bool,
    /// Root pitch class (0 = C) for the Insert Chord menu.
    pub chord_root: u8,
    /// Quality for the Insert Chord menu.
    pub chord_kind: ChordKind,
    /// DrumKit step mode: single-click toggles hits, vertical drag sets velocity.
    pub drum_step_mode: bool,
    /// Draw notes from other clips that play at the same time as faint outlines.
    pub show_ghosts: bool,
    /// Bottom lane content (velocity stems or a controller lane).
    pub controller_lane: ControllerLane,
    follow_note_channel: bool,
    /// Which pitch rows are shown (Piano / folded / drum kit).
    pub pitch_view_mode: PitchViewMode,
    /// Row-major visible pitches (highest first), rebuilt each frame for the open clip.
    visible_pitches: Vec<u8>,
    /// Per-pitch flash from selected-track telemetry (set by the app shell).
    pub pitch_flash: [f32; 128],
    /// Drum hits on the grid's left edge, repainted over the pitch gutter so
    /// a hit on the first beat shows whole. Rebuilt every frame.
    edge_hits: Vec<egui::Shape>,
    /// Contextual hint for the status bar while hovering the grid.
    pub hover_hint: Option<&'static str>,
}

impl Default for PianoRollView {
    fn default() -> Self {
        Self {
            review: Default::default(),
            snap: GridDivision::Sixteenth,
            swing: 0.0,
            groove: vec![],
            groove_strength: 0.,
            saved_grooves: std::collections::BTreeMap::new(),
            groove_name: String::new(),
            reveal: None,
            link_seeks: true,
            fit_time: false,
            pixels_per_beat: 88.0,
            row_height: 15.0,
            last_duration_ticks: 240,
            humanize_seed: 0,
            selected_notes: Vec::new(),
            deselected_channel: None,
            active_clip_key: None,
            fitted_height: None,
            pending_center_scroll: None,
            show_note_editor: false,
            show_shape: false,
            shape: None,
            show_raw_values: false,
            handled_press_as_drag: false,
            handled_vel_press_as_drag: false,
            pending_click_audition: None,
            drag: PianoDrag::None,
            timing_locked: false,
            ruler_loop_anchor: None,
            pending_scroll: (None, None),
            last_viewport: None,
            tool: NoteTool::Edit,
            scale: None,
            scale_lock: false,
            chord_root: 0,
            chord_kind: ChordKind::Major,
            drum_step_mode: false,
            show_ghosts: false,
            controller_lane: ControllerLane::Velocity,
            follow_note_channel: false,
            pitch_view_mode: PitchViewMode::Piano,
            visible_pitches: (MIN_PITCH..=MAX_PITCH).rev().collect(),
            pitch_flash: [0.0; 128],
            edge_hits: Vec::new(),
            hover_hint: None,
        }
    }
}

impl PianoRollView {
    /// Forget the open clip while preserving editor preferences for the next clip.
    pub(crate) fn close_clip(&mut self) -> Option<(u64, u8)> {
        self.active_clip_key = None;
        self.selected_notes.clear();
        self.cancel_active_drag()
    }

    fn follows_channel(&self, project: &Project, track_id: u64) -> bool {
        self.follow_note_channel
            || project
                .track(track_id)
                .is_some_and(|t| t.patch.mpe.members > 0)
    }

    /// Both the expression lane and note creation use the same selection.
    fn expression_note<'a>(
        &self,
        project: &'a Project,
        track_id: u64,
        clip_id: u64,
    ) -> Option<&'a MidiNote> {
        let id = *self.selected_notes.first()?;
        project
            .clip(track_id, clip_id)?
            .notes
            .iter()
            .find(|n| n.id == id)
    }

    fn draw_channel(&self, project: &Project, track_id: u64, clip_id: u64) -> Option<u8> {
        if self.follows_channel(project, track_id) {
            self.expression_note(project, track_id, clip_id)?.channel
        } else {
            None
        }
    }

    /// Pitch snapped into the scale when Scale Lock is on (identity otherwise).
    fn locked_pitch(&self, pitch: u8) -> u8 {
        if self.scale_lock
            && let Some((root, kind)) = self.scale
        {
            self.constrain_visible_pitch(nearest_scale_pitch(pitch, root, kind))
        } else {
            pitch
        }
    }

    /// In FoldUsed/DrumKit with Scale Lock on, a snapped pitch must stay on
    /// a visible row — never jump to a hidden pitch the user cannot see.
    fn constrain_visible_pitch(&self, pitch: u8) -> u8 {
        if !self.scale_lock
            || !matches!(
                self.pitch_view_mode,
                PitchViewMode::FoldUsed | PitchViewMode::DrumKit
            )
            || self.visible_pitches.contains(&pitch)
        {
            return pitch;
        }
        constrain_to_visible(pitch, &self.visible_pitches)
    }

    /// Status-bar summary of the selected notes, e.g. "3 notes · C3–G4".
    pub(crate) fn selection_summary(&self, project: &Project) -> Option<String> {
        let (track_id, clip_id) = self.active_clip_key?;
        let clip = project.clip(track_id, clip_id)?;
        let pitches: Vec<u8> = clip
            .notes
            .iter()
            .filter(|n| self.selected_notes.contains(&n.id))
            .map(|n| n.pitch)
            .collect();
        let (low, high) = (*pitches.iter().min()?, *pitches.iter().max()?);
        let count = pitches.len();
        let noun = if count == 1 { "note" } else { "notes" };
        Some(if low == high {
            format!("{count} {noun} · {}", pitch_name(low))
        } else {
            format!("{count} {noun} · {}–{}", pitch_name(low), pitch_name(high))
        })
    }

    /// Visible pitch rows (highest first) for the open clip in the current mode.
    /// Folded modes always keep pitches already used in the clip so no note vanishes.
    fn compute_visible_pitches(&self, project: &Project, track_id: u64, clip_id: u64) -> Vec<u8> {
        let clip_pitches: Vec<u8> = project
            .clip(track_id, clip_id)
            .map(|clip| clip.notes.iter().map(|n| n.pitch.min(MAX_PITCH)).collect())
            .unwrap_or_default();
        let sorted_desc = |mut pitches: Vec<u8>| -> Vec<u8> {
            pitches.sort_unstable_by(|a, b| b.cmp(a));
            pitches.dedup();
            pitches
        };
        match self.pitch_view_mode {
            PitchViewMode::Piano => (MIN_PITCH..=MAX_PITCH).rev().collect(),
            PitchViewMode::FoldScale => match self.scale {
                Some((root, kind)) => {
                    let mut pitches: Vec<u8> = (MIN_PITCH..=MAX_PITCH)
                        .filter(|&pitch| scale_degree(pitch, root, kind).is_some())
                        .collect();
                    pitches.extend(clip_pitches);
                    sorted_desc(pitches)
                }
                // Without a scale there is nothing to fold against.
                None => (MIN_PITCH..=MAX_PITCH).rev().collect(),
            },
            PitchViewMode::FoldUsed => {
                if clip_pitches.is_empty() {
                    // Fall back to the C4 octave so the editor stays usable.
                    (60..=71).rev().collect()
                } else {
                    sorted_desc(clip_pitches)
                }
            }
            PitchViewMode::DrumKit => {
                let mut pitches = GM_DRUM_PITCHES.to_vec();
                pitches.extend(clip_pitches);
                sorted_desc(pitches)
            }
        }
    }

    /// Row index of `pitch` in the visible rows, if shown.
    fn row_of_pitch(&self, pitch: u8) -> Option<usize> {
        self.visible_pitches.iter().position(|&p| p == pitch)
    }

    /// Cancels any active drag or pending click audition and returns the held `(track_id, pitch)`.
    pub fn cancel_active_drag(&mut self) -> Option<(u64, u8)> {
        self.handled_press_as_drag = false;
        self.handled_vel_press_as_drag = false;
        let drag_audition = match std::mem::replace(&mut self.drag, PianoDrag::None) {
            PianoDrag::AuditioningKey { track_id, pitch }
            | PianoDrag::Creating {
                track_id, pitch, ..
            }
            | PianoDrag::Moving {
                track_id,
                auditioned_pitch: pitch,
                ..
            }
            | PianoDrag::StepVelocity {
                track_id, pitch, ..
            } => Some((track_id, pitch)),
            PianoDrag::DrumPaint {
                track_id,
                pitch,
                erase,
                ..
            } => (!erase).then_some((track_id, pitch)),
            PianoDrag::None
            | PianoDrag::Resizing { .. }
            | PianoDrag::EditingVelocity
            | PianoDrag::EditingController { .. }
            | PianoDrag::Marquee { .. }
            | PianoDrag::Erasing { .. }
            | PianoDrag::VelocityLine { .. }
            | PianoDrag::ControllerRamp { .. } => None,
        };
        let click_audition = self
            .pending_click_audition
            .take()
            .map(|(track_id, pitch, _)| (track_id, pitch));
        drag_audition.or(click_audition)
    }
}

/// Gives the piano roll exclusive shortcut focus and clears any lingering widget text focus
/// (e.g. from a `TextEdit`, `DragValue`, or timeline clip before a marquee drag).
fn focus_piano_roll(ui: &egui::Ui, editor_focus: &mut EditorFocus) {
    *editor_focus = EditorFocus::PianoRoll;
    ui.ctx().memory_mut(|m| m.stop_text_input());
}

/// Match against the original positions, once per gesture update. Updating
/// pressure in the note loop could move it twice when keys swap or cross.
fn move_poly_pressure(
    clip: &mut daw_core::Clip,
    moves: &[(MidiNote, MidiNote)],
    track_channel: u8,
) {
    if moves.is_empty() {
        return;
    }
    for point in &mut clip.control_events {
        let MidiControlKind::PolyPressure(pitch) = point.kind else {
            continue;
        };
        let point_channel = point.channel.unwrap_or(track_channel);
        let matches = |n: &MidiNote| {
            n.pitch == pitch
                && n.channel.unwrap_or(track_channel) == point_channel
                && (n.start_tick..n.end_tick()).contains(&point.tick)
        };
        let mut owners = moves.iter().filter(|(old, _)| matches(old));
        let Some((old, new)) = owners.next() else {
            continue;
        };
        // Per-key pressure shared with an unmoved note is ambiguous. Avoid
        // stealing it from that note or assigning it to an arbitrary owner.
        if owners.next().is_some()
            || clip.notes.iter().any(|note| {
                matches(note) && !moves.iter().any(|(original, _)| original.id == note.id)
            })
        {
            continue;
        }
        point.channel = new.channel;
        point.kind = MidiControlKind::PolyPressure(new.pitch);
        point.tick = new.start_tick.saturating_add(point.tick - old.start_tick);
    }
    clip.control_events.sort_by_key(|p| p.dispatch_key());
}
