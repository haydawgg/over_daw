//! Editable Piano Roll view rendered with `egui::Painter`.
//!
//! Features a pitch-key gutter with live auditioning, snap grid (`1/4`..`1/32` / `Off`),
//! viewport-culled grid drawing, multi-note selection, interval-preserving multi-note drags,
//! edge resizing, right-click & Delete-key deletion, clip transpose, and a velocity stem lane.

use std::time::Duration;

use daw_core::{
    GridDivision, MidiControlKind, MidiNote, Project, snap_tick, snap_tick_floor,
    snap_tick_with_swing, tick_to_musical_position,
};
use eframe::egui;

use crate::EditorFocus;
use crate::clipboard::{self, ClipboardItem};
use crate::theme::{self, Button, Icon, Kind, OnStyle, role};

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

#[derive(Debug, Clone)]
enum PianoDrag {
    None,
    AuditioningKey {
        track_id: u64,
        pitch: u8,
    },
    Creating {
        track_id: u64,
        note_id: u64,
        anchor_tick: u64,
        pitch: u8,
    },
    Moving {
        track_id: u64,
        anchor_tick: u64,
        anchor_pitch: u8,
        initial_positions: Vec<(u64, u64, u8)>,
        min_start: u64,
        min_pitch: u8,
        max_pitch: u8,
        last_delta_ticks: i64,
        last_delta_pitch: i16,
        auditioned_pitch: u8,
    },
    /// Resizes every selected note by the grabbed note's length change.
    Resizing {
        note_id: u64,
        /// `(note_id, start_tick, original duration)` for each selected note.
        initial: Vec<(u64, u64, u64)>,
    },
    EditingVelocity,
    /// Dragging (or pressing) a point in a controller lane.
    EditingController {
        point_id: u64,
    },
    /// Rubber-band selection; positions are relative to the grid's top-left corner.
    Marquee {
        origin: egui::Vec2,
        current: egui::Vec2,
        base: Vec<u64>,
    },
    /// Erase tool held down; `erased` is set once a note was deleted.
    Erasing {
        erased: bool,
    },
    /// Shift+drag in the velocity lane: a straight ramp between two lane points.
    VelocityLine {
        from: egui::Pos2,
        to: egui::Pos2,
    },
    /// Shift+drag in a smooth controller lane: draw a linear ramp of points.
    ControllerRamp {
        from: egui::Pos2,
        to: egui::Pos2,
    },
    /// DrumKit Draw-mode paint drag: horizontal drag paints new hits
    /// (`erase == false`) or erases existing ones along one pitch row.
    DrumPaint {
        track_id: u64,
        pitch: u8,
        erase: bool,
        last_tick: u64,
        changed: bool,
    },
    /// DrumKit step mode: vertical drag adjusts a hit's velocity.
    /// `track_id`/`pitch` identify the auditioned note released on pointer-up.
    StepVelocity {
        track_id: u64,
        pitch: u8,
        note_id: u64,
        origin_y: f32,
        start_vel: u8,
    },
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
}

impl ControllerLane {
    pub const ALL: [Self; 5] = [
        Self::Velocity,
        Self::Sustain,
        Self::ModWheel,
        Self::PitchBend,
        Self::Expression,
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

/// Scale used to highlight piano-roll rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScaleKind {
    Major,
    NaturalMinor,
    HarmonicMinor,
    Dorian,
    Mixolydian,
    MajorPentatonic,
    MinorPentatonic,
}

impl ScaleKind {
    pub const ALL: [Self; 7] = [
        Self::Major,
        Self::NaturalMinor,
        Self::HarmonicMinor,
        Self::Dorian,
        Self::Mixolydian,
        Self::MajorPentatonic,
        Self::MinorPentatonic,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Major => "Major",
            Self::NaturalMinor => "Minor",
            Self::HarmonicMinor => "Harmonic Minor",
            Self::Dorian => "Dorian",
            Self::Mixolydian => "Mixolydian",
            Self::MajorPentatonic => "Major Pentatonic",
            Self::MinorPentatonic => "Minor Pentatonic",
        }
    }

    /// Semitones above the root that belong to the scale.
    fn degrees(self) -> &'static [u8] {
        match self {
            Self::Major => &[0, 2, 4, 5, 7, 9, 11],
            Self::NaturalMinor => &[0, 2, 3, 5, 7, 8, 10],
            Self::HarmonicMinor => &[0, 2, 3, 5, 7, 8, 11],
            Self::Dorian => &[0, 2, 3, 5, 7, 9, 10],
            Self::Mixolydian => &[0, 2, 4, 5, 7, 9, 10],
            Self::MajorPentatonic => &[0, 2, 4, 7, 9],
            Self::MinorPentatonic => &[0, 3, 5, 7, 10],
        }
    }
}

/// Chord quality that can be inserted at the playhead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChordKind {
    Major,
    Minor,
    Major7,
    Minor7,
    Dominant7,
    CustomDim,
    Augmented,
    Sus4,
    Sus2,
}

impl ChordKind {
    pub const ALL: [Self; 9] = [
        Self::Major,
        Self::Minor,
        Self::Major7,
        Self::Minor7,
        Self::Dominant7,
        Self::CustomDim,
        Self::Augmented,
        Self::Sus4,
        Self::Sus2,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Major => "Major",
            Self::Minor => "Minor",
            Self::Major7 => "Major 7",
            Self::Minor7 => "Minor 7",
            Self::Dominant7 => "Dominant 7",
            Self::CustomDim => "Diminished",
            Self::Augmented => "Augmented",
            Self::Sus4 => "Sus4",
            Self::Sus2 => "Sus2",
        }
    }

    /// Semitones above the root that make up the chord.
    #[must_use]
    pub const fn intervals(self) -> &'static [u8] {
        match self {
            Self::Major => &[0, 4, 7],
            Self::Minor => &[0, 3, 7],
            Self::Major7 => &[0, 4, 7, 11],
            Self::Minor7 => &[0, 3, 7, 10],
            Self::Dominant7 => &[0, 4, 7, 10],
            Self::CustomDim => &[0, 3, 6],
            Self::Augmented => &[0, 4, 8],
            Self::Sus4 => &[0, 5, 7],
            Self::Sus2 => &[0, 2, 7],
        }
    }
}

/// Chord tones for `kind` built around middle C (MIDI 60).
///
/// `root_pitch_class` is normalized modulo 12, so pitches wrap into the
/// octave above middle C (e.g. B major is B4, D#5, F#5). Any pitch above
/// 127 is dropped defensively, though the middle-C voicing cannot reach it.
fn chord_pitches(root_pitch_class: u8, kind: ChordKind) -> Vec<u8> {
    let base = 60u16 + u16::from(root_pitch_class % 12);
    kind.intervals()
        .iter()
        .filter_map(|&interval| {
            let pitch = base + u16::from(interval);
            (pitch <= 127).then_some(pitch as u8)
        })
        .collect()
}

/// The editable tick bound of a clip: for a looped clip, only its first
/// loop cycle is editable — later repeats are playback copies, and notes
/// authored there would never sound (compilation expands only the first
/// cycle). Unlooped clips edit across their full length.
fn editable_clip_ticks(clip: &daw_core::Clip) -> u64 {
    if clip.looped {
        clip.loop_cycle_ticks().min(clip.length_ticks.max(1))
    } else {
        clip.length_ticks
    }
}

/// Inserts every tone of the chord at `start_tick` (clip-local), truncated
/// to the clip end, and returns the new note IDs.
///
/// Returns an empty vec without modifying the project when the clip is
/// missing, `start_tick` is at/past the clip end, or `duration_ticks` is 0.
/// Frozen tracks are left alone because [`Project::add_note`] goes through
/// `clip_mut`, which refuses frozen tracks.
fn insert_chord(
    project: &mut Project,
    track_id: u64,
    clip_id: u64,
    root_pc: u8,
    kind: ChordKind,
    start_tick: u64,
    duration_ticks: u64,
) -> Vec<u64> {
    if duration_ticks == 0 {
        return Vec::new();
    }
    let Some(clip_length) = project.clip(track_id, clip_id).map(editable_clip_ticks) else {
        return Vec::new();
    };
    if start_tick >= clip_length {
        return Vec::new();
    }
    let duration = duration_ticks.min(clip_length - start_tick);
    if duration == 0 {
        return Vec::new();
    }
    let mut ids = Vec::new();
    for pitch in chord_pitches(root_pc, kind) {
        if let Some(id) = project.add_note(track_id, clip_id, pitch, 100, start_tick, duration) {
            ids.push(id);
        }
    }
    ids
}

const KEY_NAMES: [&str; 12] = [
    "C", "C♯", "D", "D♯", "E", "F", "F♯", "G", "G♯", "A", "A♯", "B",
];

/// Where `pitch` sits in a scale: `None` outside it, `Some(true)` on the root.
fn scale_degree(pitch: u8, root: u8, kind: ScaleKind) -> Option<bool> {
    let degree = (pitch % 12 + 12 - root % 12) % 12;
    kind.degrees().contains(&degree).then_some(degree == 0)
}

/// Nearest pitch to `pitch` that lies in the scale (ties resolve upward).
/// Nearest pitch in `visible` (semitone distance, ties to the lower pitch).
fn constrain_to_visible(pitch: u8, visible: &[u8]) -> u8 {
    if visible.contains(&pitch) {
        return pitch;
    }
    visible
        .iter()
        .min_by_key(|&&p| ((i16::from(pitch) - i16::from(p)).abs(), i16::from(p)))
        .copied()
        .unwrap_or(pitch)
}

fn nearest_scale_pitch(pitch: u8, root: u8, kind: ScaleKind) -> u8 {
    if scale_degree(pitch, root, kind).is_some() {
        return pitch;
    }
    for distance in 1..=12_i16 {
        let up = i16::from(pitch) + distance;
        if up <= 127 && scale_degree(up as u8, root, kind).is_some() {
            return up as u8;
        }
        let down = i16::from(pitch) - distance;
        if down >= 0 && scale_degree(down as u8, root, kind).is_some() {
            return down as u8;
        }
    }
    pitch
}

/// Next in-scale pitch strictly above (`up`) or below `pitch`.
fn next_scale_pitch(pitch: u8, root: u8, kind: ScaleKind, up: bool) -> u8 {
    if up {
        ((i16::from(pitch) + 1)..=127)
            .find(|&p| scale_degree(p as u8, root, kind).is_some())
            .unwrap_or(127) as u8
    } else {
        (0..i16::from(pitch))
            .rev()
            .find(|&p| scale_degree(p as u8, root, kind).is_some())
            .unwrap_or(0) as u8
    }
}

/// Interactive Piano Roll editor state.
pub struct PianoRollView {
    pub snap: GridDivision,
    /// Quantize swing (`0.0` straight .. `1.0` triplet 2:1) for 1/8 and 1/16 grids.
    pub swing: f32,
    pub pixels_per_beat: f32,
    pub row_height: f32,
    last_duration_ticks: u64,
    selected_notes: Vec<u64>,
    /// Advances on every Humanize so repeating it gives fresh variation.
    humanize_seed: u64,
    active_clip_key: Option<(u64, u64)>,
    /// Last fitted viewport height, cleared when the user takes control of the view.
    fitted_height: Option<f32>,
    pending_center_scroll: Option<f32>,
    show_note_editor: bool,
    show_raw_values: bool,
    handled_press_as_drag: bool,
    handled_vel_press_as_drag: bool,
    pending_click_audition: Option<(u64, u8, f64)>,
    drag: PianoDrag,
    /// Shift+drag on the ruler: the loop's anchor as a song tick.
    ruler_loop_anchor: Option<u64>,
    /// Absolute `(x, y)` scroll offsets to apply next frame (pointer-anchored zoom).
    pending_scroll: (Option<f32>, Option<f32>),
    /// Grid viewport and scroll offset from the previous frame, for zoom anchoring.
    last_viewport: Option<(egui::Rect, egui::Vec2)>,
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
    /// Which pitch rows are shown (Piano / folded / drum kit).
    pub pitch_view_mode: PitchViewMode,
    /// Row-major visible pitches (highest first), rebuilt each frame for the open clip.
    visible_pitches: Vec<u8>,
    /// Per-pitch flash from selected-track telemetry (set by the app shell).
    pub pitch_flash: [f32; 128],
    /// Contextual hint for the status bar while hovering the grid.
    pub hover_hint: Option<&'static str>,
}

impl Default for PianoRollView {
    fn default() -> Self {
        Self {
            snap: GridDivision::Sixteenth,
            swing: 0.0,
            pixels_per_beat: 88.0,
            row_height: 15.0,
            last_duration_ticks: 240,
            humanize_seed: 0,
            selected_notes: Vec::new(),
            active_clip_key: None,
            fitted_height: None,
            pending_center_scroll: None,
            show_note_editor: false,
            show_raw_values: false,
            handled_press_as_drag: false,
            handled_vel_press_as_drag: false,
            pending_click_audition: None,
            drag: PianoDrag::None,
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
            pitch_view_mode: PitchViewMode::Piano,
            visible_pitches: (MIN_PITCH..=MAX_PITCH).rev().collect(),
            pitch_flash: [0.0; 128],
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

    /// Renders the Piano Roll toolbar, vertical key gutter, note grid, and bottom velocity lane.
    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        project: &mut Project,
        selected_track_id: Option<u64>,
        selected_clip_id: Option<u64>,
        editor_focus: &mut EditorFocus,
        playhead_tick: u64,
    ) -> PianoRollOutput {
        let mut out = PianoRollOutput::default();
        self.hover_hint = None;
        let pane_top = ui.cursor().top();
        let sig = project.transport.time_signature;
        let ticks_per_beat = sig.ticks_per_beat().max(1);
        let ticks_per_bar = sig.ticks_per_bar().max(1);
        let snap_step = self.snap.ticks(sig);
        let ui_time = ui.input(|i| i.time);

        // Expire brief auto-off audition notes triggered by pure single clicks.
        if let Some((tid, pitch, release_at)) = self.pending_click_audition {
            if ui_time >= release_at {
                out.audition_events.push((tid, false, pitch, 0));
                self.pending_click_audition = None;
            } else {
                ui.ctx().request_repaint_after(Duration::from_millis(16));
            }
        }

        // Release active drag / audition note when pointer is released.
        if !ui.input(|i| i.pointer.primary_down()) {
            match std::mem::replace(&mut self.drag, PianoDrag::None) {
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
                } => {
                    out.audition_events.push((track_id, false, pitch, 0));
                }
                PianoDrag::DrumPaint {
                    track_id,
                    pitch,
                    erase,
                    changed,
                    ..
                } => {
                    if !erase {
                        out.audition_events.push((track_id, false, pitch, 0));
                    }
                    out.discrete_edited |= changed;
                }
                PianoDrag::Erasing { erased } => out.discrete_edited |= erased,
                // The velocity/controller lanes apply their ramps on release.
                line @ PianoDrag::VelocityLine { .. } => self.drag = line,
                ramp @ PianoDrag::ControllerRamp { .. } => self.drag = ramp,
                PianoDrag::None
                | PianoDrag::Resizing { .. }
                | PianoDrag::EditingVelocity
                | PianoDrag::EditingController { .. }
                | PianoDrag::Marquee { .. } => {}
            }
        }

        // Detect clip change to clear selection and center vertical scroll near notes or C4.
        let clip_key = selected_track_id.zip(selected_clip_id);
        let clip_changed = clip_key != self.active_clip_key;
        if clip_changed {
            if let Some((tid, pitch)) = self.cancel_active_drag() {
                out.audition_events.push((tid, false, pitch, 0));
            }
            self.active_clip_key = clip_key;
            self.selected_notes.clear();
            self.pending_center_scroll = None;
            self.pending_scroll = (None, None);
            // Drum tracks open in DrumKit rows (still manually switchable).
            if let Some((tid, _)) = clip_key
                && project
                    .track(tid)
                    .and_then(|track| track.clap_instrument.as_ref())
                    .is_some_and(|cfg| {
                        cfg.plugin_id == "org.overdaw.drums"
                            || cfg.plugin_id == daw_plugins::DRUM_RACK_ID
                    })
            {
                self.pitch_view_mode = PitchViewMode::DrumKit;
            }
        }

        let Some((track_id, clip_id)) = clip_key else {
            ui.centered_and_justified(|ui| {
                ui.label(
                    egui::RichText::new(
                        "Select or double-click a clip in the Arrangement view to edit MIDI notes.",
                    )
                    .color(egui::Color32::from_rgb(155, 168, 185)),
                );
            });
            return out;
        };

        let Some(track_name) = project.track(track_id).map(|t| t.name.clone()) else {
            return out;
        };
        let Some((clip_name, clip_start_tick, clip_length_ticks, clip_editable_ticks, _has_notes)) =
            project.clip(track_id, clip_id).map(|c| {
                (
                    c.name.clone(),
                    c.start_tick,
                    c.length_ticks,
                    editable_clip_ticks(c),
                    !c.notes.is_empty(),
                )
            })
        else {
            ui.centered_and_justified(|ui| {
                ui.label("Selected clip no longer exists.");
            });
            return out;
        };

        // Refresh visible rows for this clip/mode before any pointer math.
        self.visible_pitches = self.compute_visible_pitches(project, track_id, clip_id);

        // Live chord-name sources (Feature 2): selected notes, else notes
        // sounding at the playhead during playback, else flashed pitches.
        let chord_pitches: Vec<u8> = {
            let mut pitches: Vec<u8> = Vec::new();
            if let Some(clip) = project.clip(track_id, clip_id) {
                let selected: Vec<u8> = clip
                    .notes
                    .iter()
                    .filter(|n| self.selected_notes.contains(&n.id))
                    .map(|n| n.pitch)
                    .collect();
                if selected.len() >= 2 {
                    pitches = selected;
                } else if project.transport.playing {
                    let local = playhead_tick.saturating_sub(clip_start_tick);
                    pitches = clip
                        .notes
                        .iter()
                        .filter(|n| {
                            n.start_tick <= local && local < n.start_tick + n.duration_ticks
                        })
                        .map(|n| n.pitch)
                        .collect();
                }
            }
            if pitches.len() < 2 {
                pitches = (0..128_u8)
                    .filter(|&p| self.pitch_flash[usize::from(p)] > 0.35)
                    .collect();
            }
            pitches
        };

        // On narrow editors (small windows, large display scaling) drop the captions so the
        // toolbar stays on one row and the grid keeps its height.
        let narrow = ui.available_width() < 980.0;
        ui.horizontal_wrapped(|ui| {
            if theme::editor_heading(ui, &clip_name, *editor_focus == EditorFocus::PianoRoll)
                .on_hover_text(format!("{track_name} / {clip_name}"))
                .clicked()
            {
                *editor_focus = EditorFocus::PianoRoll;
            }
            ui.add_space(6.0);
            if let Some(chord) = crate::chord_detect::detect_chord(
                &chord_pitches,
                self.scale.is_some_and(|(_, k)| scale_uses_flats(k)),
            ) {
                theme::badge(ui, &chord, role::ACCENT);
                ui.add_space(6.0);
            }
            if theme::segmented_with_tips(
                ui,
                "piano_roll_tool",
                &mut self.tool,
                &[
                    (NoteTool::Edit, "Edit"),
                    (NoteTool::Draw, "Draw"),
                    (NoteTool::Erase, "Erase"),
                ],
                &[
                    "Edit (1): click adds a note, drag empty grid to select, drag notes to move",
                    "Draw (2): click or drag on empty grid draws a note; the drag sets its length",
                    "Erase (3): click or drag across notes to delete them",
                ],
                theme::Size::Small,
            ) {
                *editor_focus = EditorFocus::PianoRoll;
            }
            ui.add_space(10.0);
            theme::Dropdown::new("piano_roll_snap", self.snap.label())
                .small()
                .width(72.0)
                .tooltip("Snap notes to the grid")
                .show(ui, |ui| {
                    for div in [
                        GridDivision::Beat,
                        GridDivision::Eighth,
                        GridDivision::EighthTriplet,
                        GridDivision::Sixteenth,
                        GridDivision::SixteenthTriplet,
                        GridDivision::ThirtySecond,
                        GridDivision::Off,
                    ] {
                        let resp = ui.selectable_value(&mut self.snap, div, div.label());
                        if resp.changed() {
                            *editor_focus = EditorFocus::PianoRoll;
                        }
                        if resp.clicked() {
                            ui.close();
                        }
                    }
                });
            ui.add_space(6.0);
            theme::Dropdown::new("piano_roll_pitch_view", self.pitch_view_mode.label())
                .small()
                .width(92.0)
                .tooltip("Pitch rows: full piano, folded to scale/used notes, or the GM drum kit")
                .show(ui, |ui| {
                    for mode in PitchViewMode::ALL {
                        let resp =
                            ui.selectable_value(&mut self.pitch_view_mode, mode, mode.label());
                        if resp.changed() {
                            *editor_focus = EditorFocus::PianoRoll;
                        }
                        if resp.clicked() {
                            ui.close();
                        }
                    }
                });
            ui.add_space(10.0);
            if ui
                .add(Button::icon(Icon::Minus).small().kind(Kind::Ghost).tooltip("Zoom out (Ctrl+scroll; add Shift for pitch)"))
                .clicked()
            {
                self.pixels_per_beat = (self.pixels_per_beat / 1.25).clamp(32.0, 240.0);
            }
            if ui
                .add(Button::icon(Icon::Plus).small().kind(Kind::Ghost).tooltip("Zoom in (Ctrl+scroll; add Shift for pitch)"))
                .clicked()
            {
                self.pixels_per_beat = (self.pixels_per_beat * 1.25).clamp(32.0, 240.0);
            }
            if ui
                .add(Button::icon(Icon::Fit).small().kind(Kind::Ghost).tooltip("Reset zoom"))
                .clicked()
            {
                self.pixels_per_beat = 88.0;
                self.row_height = 15.0;
            }
            ui.add_space(10.0);
            let scale_text = self.scale.map_or_else(
                || "Scale: Off".to_owned(),
                |(root, kind)| format!("{} {}", KEY_NAMES[usize::from(root % 12)], kind.label()),
            );
            theme::Dropdown::new("piano_roll_scale", scale_text)
                .small()
                .width(if narrow { 92.0 } else { 132.0 })
                .tooltip("Highlight the rows of a scale; the root is marked on the keys")
                .show(ui, |ui| {
                    ui.set_min_width(220.0);
                    if ui.selectable_label(self.scale.is_none(), "Off").clicked() {
                        self.scale = None;
                        ui.close();
                    }
                    ui.separator();
                    let (root, kind) = self.scale.unwrap_or((0, ScaleKind::Major));
                    theme::caption(ui, "Root");
                    egui::Grid::new("piano_roll_scale_roots")
                        .spacing([2.0, 2.0])
                        .show(ui, |ui| {
                            for (index, name) in KEY_NAMES.iter().enumerate() {
                                let pitch_class = index as u8;
                                let on = self.scale.is_some() && root == pitch_class;
                                if ui
                                    .add_sized([30.0, 22.0], egui::Button::selectable(on, *name))
                                    .clicked()
                                {
                                    self.scale = Some((pitch_class, kind));
                                }
                                if index == 5 {
                                    ui.end_row();
                                }
                            }
                        });
                    ui.separator();
                    for option in ScaleKind::ALL {
                        let on = self.scale.is_some_and(|(_, current)| current == option);
                        if ui.selectable_label(on, option.label()).clicked() {
                            self.scale = Some((root, option));
                        }
                    }
                });
            theme::Dropdown::new("piano_roll_chord", "Insert Chord")
                .small()
                .tooltip("Insert a chord at the playhead")
                .show(ui, |ui| {
                    ui.set_min_width(220.0);
                    theme::caption(ui, "Root");
                    egui::Grid::new("piano_roll_chord_roots")
                        .spacing([2.0, 2.0])
                        .show(ui, |ui| {
                            for (index, name) in KEY_NAMES.iter().enumerate() {
                                let pitch_class = index as u8;
                                let on = self.chord_root % 12 == pitch_class;
                                if ui
                                    .add_sized([30.0, 22.0], egui::Button::selectable(on, *name))
                                    .clicked()
                                {
                                    self.chord_root = pitch_class;
                                }
                                if index == 5 {
                                    ui.end_row();
                                }
                            }
                        });
                    ui.separator();
                    for option in ChordKind::ALL {
                        let on = self.chord_kind == option;
                        if ui.selectable_label(on, option.label()).clicked() {
                            self.chord_kind = option;
                            let root_pc = self.chord_root % 12;
                            let local_tick = playhead_tick.saturating_sub(clip_start_tick);
                            if local_tick >= clip_editable_ticks {
                                out.status = Some(
                                    "Playhead is past the editable area (loop cycle)"
                                        .to_owned(),
                                );
                            } else {
                                let start_tick = if self.snap == GridDivision::Off {
                                    local_tick
                                } else {
                                    snap_tick_floor(local_tick, snap_step)
                                };
                                let ids = insert_chord(
                                    project,
                                    track_id,
                                    clip_id,
                                    root_pc,
                                    option,
                                    start_tick,
                                    ticks_per_bar,
                                );
                                if ids.is_empty() {
                                    out.status = Some(
                                        "Could not insert chord (clip is frozen or missing)"
                                            .to_owned(),
                                    );
                                } else {
                                    let count = ids.len();
                                    self.selected_notes = ids;
                                    out.sequence_dirty = true;
                                    out.discrete_edited = true;
                                    out.status = Some(format!(
                                        "Inserted {} {} ({count} notes)",
                                        KEY_NAMES[usize::from(root_pc)],
                                        option.label()
                                    ));
                                }
                            }
                            *editor_focus = EditorFocus::PianoRoll;
                            ui.close();
                        }
                    }
                });
            if ui
                .add(
                    Button::new("Lock")
                        .small()
                        .toggled(self.scale_lock && self.scale.is_some(), role::ACCENT, OnStyle::Tint)
                        .tooltip("Scale Lock: snap new, moved, and nudged notes into the highlighted scale"),
                )
                .clicked()
            {
                self.scale_lock = !self.scale_lock;
            }
            if self.pitch_view_mode == PitchViewMode::DrumKit
                && ui
                    .add(
                        Button::new("Steps")
                            .small()
                            .toggled(self.drum_step_mode, role::ACCENT, OnStyle::Tint)
                            .tooltip("Drum step mode: click toggles a hit, drag vertically for velocity"),
                    )
                    .clicked()
            {
                self.drum_step_mode = !self.drum_step_mode;
            }
            if ui
                .add(
                    Button::new("Ghosts")
                        .small()
                        .toggled(self.show_ghosts, role::ACCENT, OnStyle::Tint)
                        .tooltip("Show notes from other clips that play at the same time as faint outlines"),
                )
                .clicked()
            {
                self.show_ghosts = !self.show_ghosts;
            }
            ui.add_space(if narrow { 4.0 } else { 10.0 });
            if ui
                .add(
                    Button::new("Note Editor")
                        .small()
                        .toggled(self.show_note_editor, role::ACCENT, OnStyle::Tint)
                        .tooltip("Edit the selected note's pitch, position, length, and velocity as numbers"),
                )
                .clicked()
            {
                self.show_note_editor = !self.show_note_editor;
            }
            ui.add_space(6.0);
            theme::menu_button(ui, Button::new("Notes").small(), |ui| {
                self.draw_notes_menu(
                    ui, project, track_id, clip_id, editor_focus, playhead_tick, snap_step,
                    &mut out,
                );
            });
        });

        if self.show_note_editor {
            self.draw_note_editor(ui, project, track_id, clip_id, editor_focus, &mut out);
        }
        ui.add_space(4.0);

        self.apply_wheel_zoom(ui, ticks_per_beat);
        self.apply_edge_autoscroll(ui);

        // 2. Grid Dimensions & Layout.
        let px_per_tick = self.pixels_per_beat / (ticks_per_beat as f32);
        // Fill the visible width even for short clips; the shading past the clip end
        // shows where it stops.
        let view_ticks = ((ui.available_width() - 64.0).max(0.0) / px_per_tick) as u64;
        let display_ticks = clip_length_ticks
            .max(ticks_per_bar)
            .saturating_add(ticks_per_beat)
            .max(view_ticks);
        let canvas_width = ((display_ticks as f32) * px_per_tick).max(400.0);

        let gutter_width = if self.pitch_view_mode == PitchViewMode::DrumKit {
            86.0
        } else {
            52.0
        };
        let avail_h = ui.available_height();
        let velocity_height = (avail_h * 0.18).clamp(20.0, 64.0);
        let (ruler, _) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 20.0), egui::Sense::hover());
        let mut active_ruler = ruler;
        active_ruler.min.x = (active_ruler.min.x + gutter_width).min(active_ruler.max.x);
        let ruler_resp = ui
            .interact(
                active_ruler,
                ui.scope_id().with("piano_time_ruler"),
                egui::Sense::click_and_drag(),
            )
            .on_hover_text("Click or drag to move the playhead · Shift+drag to draw a loop");
        let grid_viewport_h = (ui.available_height() - velocity_height - 9.0).max(48.0);

        let editing_view = ui.input(|input| {
            let over_editor = input
                .pointer
                .hover_pos()
                .is_some_and(|p| ui.max_rect().contains(p));
            over_editor
                && (input.pointer.any_pressed()
                    || input
                        .events
                        .iter()
                        .any(|e| matches!(e, egui::Event::MouseWheel { .. })))
                || *editor_focus == EditorFocus::PianoRoll
                    && input
                        .events
                        .iter()
                        .any(|e| matches!(e, egui::Event::Key { pressed: true, .. }))
        });
        if !clip_changed && editing_view {
            self.fitted_height = None;
        }
        let resize_before_edit = self
            .fitted_height
            .is_some_and(|height| (height - grid_viewport_h).abs() > 0.5);
        if (clip_changed || resize_before_edit)
            && let Some(clip) = project.clip(track_id, clip_id)
        {
            self.fitted_height = Some(grid_viewport_h);
            let mut pitches = clip.notes.iter().map(|note| note.pitch);
            let first = pitches.next().unwrap_or(60);
            let (low, high) = pitches.fold((first, first), |(lo, hi), p| (lo.min(p), hi.max(p)));
            let padded_rows = f32::from(high - low) + 3.0;
            self.row_height = 15.0_f32.min(grid_viewport_h / padded_rows);
            // Centre in *visible row* space on the mean pitch of the clip's
            // notes (C4 when empty): fold/drum views have far fewer rows
            // than the full piano range, so MAX_PITCH-based math scrolled
            // drum clips far past their canvas.
            let mid_row = center_scroll_row(&clip.notes, &self.visible_pitches);
            self.pending_center_scroll = Some(mid_row * self.row_height);
        }
        let canvas_height = (self.visible_pitches.len().max(1) as f32) * self.row_height;

        let mut note_has_focus = false;
        let mut gutter_rect = egui::Rect::NOTHING;
        let mut gutter_resp_opt = None;
        let mut scroll_offset = egui::Vec2::ZERO;
        let mut grid_viewport_rect = egui::Rect::NOTHING;

        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let (g_rect, g_resp) = ui.allocate_exact_size(
                egui::vec2(gutter_width, grid_viewport_h),
                egui::Sense::click_and_drag(),
            );
            gutter_rect = g_rect;
            gutter_resp_opt = Some(g_resp);

            ui.vertical(|ui| {
                ui.set_height(grid_viewport_h);
                let mut scroll_area = egui::ScrollArea::both()
                    .id_salt("piano_roll_grid_scroll")
                    .auto_shrink([false, false]);
                if let Some(target_y) = self.pending_center_scroll.take() {
                    scroll_area = scroll_area
                        .vertical_scroll_offset((target_y - grid_viewport_h * 0.5).max(0.0));
                }
                let (scroll_x, scroll_y) = std::mem::take(&mut self.pending_scroll);
                if let Some(x) = scroll_x {
                    scroll_area = scroll_area.horizontal_scroll_offset(x.max(0.0));
                }
                if let Some(y) = scroll_y {
                    scroll_area = scroll_area.vertical_scroll_offset(y.max(0.0));
                }

                let scroll_out = scroll_area.show(ui, |ui| {
                    let (grid_rect, grid_resp) = ui.allocate_exact_size(
                        egui::vec2(canvas_width, canvas_height),
                        egui::Sense::click_and_drag(),
                    );
                    if grid_resp.hovered() {
                        self.hover_hint = Some(
                            "Click: draw · Drag: move · Edges: resize · Right-click: delete · Ctrl+U: Chop",
                        );
                    }

                    self.handle_grid_interactions(
                        ui,
                        project,
                        track_id,
                        clip_id,
                        editor_focus,
                        grid_rect,
                        &grid_resp,
                        px_per_tick,
                        snap_step,
                        playhead_tick,
                        ui_time,
                        &mut out,
                    );

                    note_has_focus = self.paint_grid(
                        ui,
                        project,
                        track_id,
                        clip_id,
                        grid_rect,
                        px_per_tick,
                        clip_start_tick,
                        clip_length_ticks,
                        display_ticks,
                        playhead_tick,
                        sig,
                    );
                    if note_has_focus {
                        *editor_focus = EditorFocus::PianoRoll;
                    }
                });

                scroll_offset = scroll_out.state.clamped_offset();
                grid_viewport_rect = scroll_out.inner_rect;
                self.last_viewport = Some((grid_viewport_rect, scroll_offset));
            });
        });
        let loop_preview = self.handle_ruler(
            ui,
            &ruler_resp,
            project,
            grid_viewport_rect,
            scroll_offset.x,
            px_per_tick,
            clip_start_tick,
            display_ticks,
            snap_step,
            &mut out,
        );
        let region = project.transport.loop_region;
        let loop_band = loop_preview.or_else(|| {
            (region.enabled && region.is_valid()).then_some((region.start_tick, region.end_tick))
        });
        paint_piano_ruler(
            ui,
            ruler,
            grid_viewport_rect,
            scroll_offset.x,
            px_per_tick,
            ticks_per_bar,
            loop_band.map(|(start, end)| {
                (
                    start as f32 - clip_start_tick as f32,
                    end as f32 - clip_start_tick as f32,
                )
            }),
        );

        // Reset `handled_press_as_drag` AFTER `handle_grid_interactions` ran for this frame.
        if !ui.input(|i| i.pointer.primary_down()) {
            self.handled_press_as_drag = false;
        }

        if let Some(gutter_resp) = gutter_resp_opt {
            let drum_names: Vec<String> = if self.pitch_view_mode == PitchViewMode::DrumKit {
                project
                    .track(track_id)
                    .and_then(|track| track.clap_instrument.as_ref())
                    .filter(|cfg| cfg.plugin_id == daw_plugins::DRUM_RACK_ID)
                    .map(|cfg| {
                        daw_engine::sample_refs::pad_metas(&cfg.state_blob)
                            .iter()
                            .map(|meta| meta.name.clone())
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            self.paint_and_handle_pitch_gutter(
                ui,
                track_id,
                editor_focus,
                gutter_rect,
                &gutter_resp,
                scroll_offset.y,
                &drum_names,
                &mut out,
            );
        }

        ui.add_space(4.0);

        // 3. Bottom lane (velocity stems or a MIDI controller lane) aligned
        // horizontally with `grid_viewport_rect` & `scroll_offset.x`.
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let label_rect = egui::Rect::from_min_size(
                ui.cursor().min,
                egui::vec2(gutter_width, velocity_height),
            );
            let lp = ui.painter_at(label_rect);
            lp.rect_filled(label_rect, 0.0, egui::Color32::from_rgb(24, 28, 35));
            ui.allocate_ui_with_layout(
                egui::vec2(gutter_width, velocity_height),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    theme::Dropdown::new(
                        "piano_roll_controller_lane",
                        self.controller_lane.short(),
                    )
                    .small()
                    .width(gutter_width)
                    .tooltip("Bottom lane: velocity stems or an editable MIDI controller lane")
                    .show(ui, |ui| {
                        ui.set_min_width(190.0);
                        for lane in ControllerLane::ALL {
                            if ui
                                .selectable_label(self.controller_lane == lane, lane.label())
                                .clicked()
                            {
                                self.controller_lane = lane;
                                *editor_focus = EditorFocus::PianoRoll;
                                ui.close();
                            }
                        }
                    });
                },
            );

            let vel_w = grid_viewport_rect
                .width()
                .max(ui.available_width())
                .max(100.0);
            let (vel_rect, vel_resp) = ui.allocate_exact_size(
                egui::vec2(vel_w, velocity_height),
                egui::Sense::click_and_drag(),
            );
            if self.controller_lane == ControllerLane::Velocity {
                self.paint_and_handle_velocity_lane(
                    ui,
                    project,
                    track_id,
                    clip_id,
                    editor_focus,
                    vel_rect,
                    &vel_resp,
                    scroll_offset.x,
                    px_per_tick,
                    clip_length_ticks,
                    &mut out,
                );
            } else {
                self.paint_and_handle_controller_lane(
                    ui,
                    project,
                    track_id,
                    clip_id,
                    editor_focus,
                    vel_rect,
                    &vel_resp,
                    scroll_offset.x,
                    px_per_tick,
                    snap_step,
                    &mut out,
                );
            }
        });

        // Editing shortcuts when the piano roll has exclusive keyboard focus.
        if *editor_focus == EditorFocus::PianoRoll
            && crate::editor_shortcuts_allowed(ui.ctx())
            && (note_has_focus || !ui.ctx().text_edit_focused())
        {
            if ui.input(|i| i.modifiers.is_none()) {
                for (key, tool) in [
                    (egui::Key::Num1, NoteTool::Edit),
                    (egui::Key::Num2, NoteTool::Draw),
                    (egui::Key::Num3, NoteTool::Erase),
                ] {
                    if crate::key_pressed_once(ui, key) {
                        self.tool = tool;
                    }
                }
            }
            let modifiers = ui.input(|i| i.modifiers);
            if !self.selected_notes.is_empty()
                && (modifiers.is_none() || modifiers == egui::Modifiers::SHIFT)
                && !theme::slider_has_focus(ui.ctx())
                && let Some(key) = [
                    egui::Key::ArrowUp,
                    egui::Key::ArrowDown,
                    egui::Key::ArrowLeft,
                    egui::Key::ArrowRight,
                ]
                .into_iter()
                .find(|&key| ui.input_mut(|i| i.consume_key(modifiers, key)))
                && let Some(clip) = project.clip_mut(track_id, clip_id)
            {
                self.flush_pending_click_audition(&mut out);
                let editable_len = editable_clip_ticks(clip);
                let mut preview = None;
                for note in clip
                    .notes
                    .iter_mut()
                    .filter(|n| self.selected_notes.contains(&n.id))
                {
                    let old = *note;
                    let step = if modifiers.shift { 12 } else { 1 };
                    match key {
                        egui::Key::ArrowUp => {
                            note.pitch = if self.scale_lock && step == 1 {
                                match self.scale {
                                    Some((root, kind)) => {
                                        next_scale_pitch(note.pitch, root, kind, true)
                                    }
                                    None => note.pitch.saturating_add(step).min(127),
                                }
                            } else {
                                self.locked_pitch(note.pitch.saturating_add(step).min(127))
                            };
                        }
                        egui::Key::ArrowDown => {
                            note.pitch = if self.scale_lock && step == 1 {
                                match self.scale {
                                    Some((root, kind)) => {
                                        next_scale_pitch(note.pitch, root, kind, false)
                                    }
                                    None => note.pitch.saturating_sub(step),
                                }
                            } else {
                                self.locked_pitch(note.pitch.saturating_sub(step))
                            };
                        }
                        egui::Key::ArrowLeft => {
                            note.start_tick = note.start_tick.saturating_sub(snap_step.max(1))
                        }
                        _ => {
                            // Notes at least as long as the editable area
                            // (the loop cycle for looped clips) clamp to
                            // the last tick instead of jumping back to 0.
                            let limit = if note.duration_ticks >= editable_len {
                                editable_len.saturating_sub(1)
                            } else {
                                editable_len.saturating_sub(note.duration_ticks)
                            };
                            let before = note.start_tick;
                            note.start_tick = before
                                .saturating_add(snap_step.max(1))
                                .min(limit.max(before));
                        }
                    }
                    if old.pitch != note.pitch {
                        // Arrow-stepped pitches under Scale Lock stay on
                        // visible rows in folded/drum views.
                        note.pitch = self.constrain_visible_pitch(note.pitch);
                    }
                    if old.pitch != note.pitch {
                        preview = Some((note.pitch, note.velocity));
                    }
                    out.sequence_dirty |= old != *note;
                }
                if let Some((pitch, vel)) = preview {
                    out.audition_events.push((track_id, true, pitch, vel));
                    self.pending_click_audition = Some((track_id, pitch, ui_time + 0.15));
                    ui.ctx().request_repaint_after(Duration::from_millis(150));
                }
                out.discrete_edited |= out.sequence_dirty;
            }
            let edit = clipboard::edit_shortcuts(ui);
            let delete = crate::key_pressed_once(ui, egui::Key::Delete)
                || crate::key_pressed_once(ui, egui::Key::Backspace);
            let action = if edit.select_all {
                Some(NoteAction::SelectAll)
            } else if edit.cut {
                Some(NoteAction::Cut)
            } else if edit.copy {
                Some(NoteAction::Copy)
            } else if delete {
                Some(NoteAction::Delete)
            } else if edit.duplicate {
                Some(NoteAction::Duplicate)
            } else if crate::key_pressed_once(ui, egui::Key::Q)
                && ui.input(|i| i.modifiers.is_none())
            {
                Some(NoteAction::Quantize)
            } else if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::U)) {
                Some(NoteAction::Chop)
            } else {
                edit.paste.map(NoteAction::Paste)
            };
            if let Some(action) = action {
                let paste_at = paste_anchor(
                    playhead_tick,
                    clip_start_tick,
                    clip_editable_ticks,
                    snap_step,
                );
                self.apply_note_action(
                    ui.ctx(),
                    project,
                    track_id,
                    clip_id,
                    action,
                    paste_at,
                    snap_step,
                    &mut out,
                );
            }
        }

        out.gesture_active |= matches!(
            self.drag,
            PianoDrag::Creating { .. }
                | PianoDrag::Moving { .. }
                | PianoDrag::Resizing { .. }
                | PianoDrag::EditingVelocity
                | PianoDrag::EditingController { .. }
                | PianoDrag::Erasing { .. }
                | PianoDrag::DrumPaint { .. }
                | PianoDrag::StepVelocity { .. }
        );

        theme::pane_focus_frame(ui, pane_top, *editor_focus == EditorFocus::PianoRoll);
        out
    }

    fn draw_note_editor(
        &mut self,
        ui: &mut egui::Ui,
        project: &mut Project,
        track_id: u64,
        clip_id: u64,
        editor_focus: &mut EditorFocus,
        out: &mut PianoRollOutput,
    ) {
        let sig = project.transport.time_signature;
        let ticks_per_beat = sig.ticks_per_beat().max(1);
        let ticks_per_bar = sig.ticks_per_bar().max(1);
        let Some(clip) = project.clip(track_id, clip_id) else {
            return;
        };
        // Edits clamp to the loop cycle on looped clips (see
        // `editable_clip_ticks`): positions/lengths past it never sound.
        let length = editable_clip_ticks(clip);
        let mut index = clip
            .notes
            .iter()
            .position(|note| self.selected_notes.contains(&note.id))
            .unwrap_or(0);
        let mut edit = None;
        let mut remove = None;
        let mut add = false;
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut self.show_raw_values, "Raw ticks/MIDI");
            if !clip.notes.is_empty() {
                let label_of = |index: usize| {
                    let note = &clip.notes[index];
                    if self.show_raw_values {
                        format!(
                            "{} · MIDI {} · tick {}",
                            index + 1,
                            note.pitch,
                            note.start_tick
                        )
                    } else {
                        format!(
                            "{} · {} · {}",
                            index + 1,
                            pitch_name(note.pitch),
                            tick_to_musical_position(note.start_tick, sig)
                        )
                    }
                };
                let selected_label = label_of(index);
                let mut note_changed = false;
                theme::Dropdown::new("note_editor_note", selected_label)
                    .small()
                    .width(156.0)
                    .accessible_label("Note")
                    .show(ui, |ui| {
                        ui.set_min_width(220.0);
                        for i in 0..clip.notes.len() {
                            if ui.selectable_label(i == index, label_of(i)).clicked() {
                                if i != index {
                                    index = i;
                                    note_changed = true;
                                }
                                ui.close();
                            }
                        }
                    });
                let note = clip.notes[index];
                if note_changed {
                    focus_piano_roll(ui, editor_focus);
                    self.selected_notes.clear();
                    self.selected_notes.push(note.id);
                    self.pending_center_scroll = Some(pitch_to_y(
                        0.0,
                        note.pitch,
                        self.row_height,
                        &self.visible_pitches,
                    ));
                }
                let mut value = note;
                let mut responses = Vec::with_capacity(6);
                if self.show_raw_values {
                    let pitch = ui.label("Pitch (MIDI)");
                    responses.push(
                        ui.add(egui::DragValue::new(&mut value.pitch).range(0..=127))
                            .labelled_by(pitch.id),
                    );
                    let start = ui.label("Start (ticks)");
                    responses.push(
                        ui.add(
                            egui::DragValue::new(&mut value.start_tick)
                                .range(0..=length.saturating_sub(1)),
                        )
                        .labelled_by(start.id),
                    );
                    let duration = ui.label("Length (ticks)");
                    responses.push(
                        ui.add(
                            egui::DragValue::new(&mut value.duration_ticks)
                                .range(1..=length.saturating_sub(value.start_tick).max(1)),
                        )
                        .labelled_by(duration.id),
                    );
                } else {
                    let pitch = ui.label("Pitch");
                    let scale = self.scale;
                    responses.push(
                        ui.add(
                            egui::DragValue::new(&mut value.pitch)
                                .range(0..=127)
                                .custom_formatter(move |v, _| {
                                    pitch_name_for_scale(v.round().clamp(0.0, 127.0) as u8, scale)
                                })
                                .custom_parser(|text| parse_pitch_name(text).map(f64::from)),
                        )
                        .labelled_by(pitch.id),
                    );
                    let pos = tick_to_musical_position(value.start_tick, sig);
                    let max_bars = ((length.saturating_sub(1)) / ticks_per_bar) as u32 + 1;
                    let mut bar = pos.bar;
                    let mut beat = pos.beat;
                    let mut sub = pos.tick;
                    let bar_lbl = ui.label("Bar");
                    let bar_resp = ui
                        .add(egui::DragValue::new(&mut bar).range(1..=max_bars))
                        .labelled_by(bar_lbl.id);
                    let beat_lbl = ui.label("Beat");
                    let beat_resp = ui
                        .add(
                            egui::DragValue::new(&mut beat)
                                .range(1..=u32::from(sig.numerator.max(1))),
                        )
                        .labelled_by(beat_lbl.id);
                    let sub_lbl = ui.label("Tick");
                    let sub_resp = ui
                        .add(
                            egui::DragValue::new(&mut sub)
                                .range(0..=(ticks_per_beat.saturating_sub(1) as u32)),
                        )
                        .labelled_by(sub_lbl.id);
                    if bar_resp.changed() || beat_resp.changed() || sub_resp.changed() {
                        let new_tick = u64::from(bar.saturating_sub(1)) * ticks_per_bar
                            + u64::from(beat.saturating_sub(1)) * ticks_per_beat
                            + u64::from(sub);
                        value.start_tick = new_tick.min(length.saturating_sub(1));
                    }
                    responses.push(bar_resp);
                    responses.push(beat_resp);
                    responses.push(sub_resp);

                    let max_dur = length.saturating_sub(value.start_tick).max(1);
                    let mut beats = value.duration_ticks as f64 / ticks_per_beat as f64;
                    let max_beats = max_dur as f64 / ticks_per_beat as f64;
                    let len_lbl = ui.label("Length (beats)");
                    let len_resp = ui
                        .add(
                            egui::DragValue::new(&mut beats)
                                .range((1.0 / ticks_per_beat as f64)..=max_beats)
                                .speed(0.05)
                                .fixed_decimals(2),
                        )
                        .labelled_by(len_lbl.id);
                    if len_resp.changed() {
                        value.duration_ticks =
                            ((beats * ticks_per_beat as f64).round() as u64).clamp(1, max_dur);
                    }
                    responses.push(len_resp);
                }
                let velocity = ui.label("Velocity");
                responses.push(
                    ui.add(egui::DragValue::new(&mut value.velocity).range(1..=127))
                        .labelled_by(velocity.id),
                );
                for response in responses {
                    out.gesture_active |=
                        response.dragged() || response.is_pointer_button_down_on();
                    if response.changed() {
                        out.discrete_edited = true;
                        edit = Some(value);
                    }
                }
                if ui.add(Button::danger("Delete Note").small()).clicked() {
                    remove = Some(note.id);
                }
            }
            add = ui
                .add(Button::new("Add Note").with_icon(Icon::Plus).small())
                .clicked();
        });
        if let Some(value) = edit {
            *editor_focus = EditorFocus::PianoRoll;
            self.selected_notes.clear();
            self.selected_notes.push(value.id);
            out.sequence_dirty |=
                project.move_note(track_id, clip_id, value.id, value.start_tick, value.pitch);
            out.sequence_dirty |= project.resize_note(
                track_id,
                clip_id,
                value.id,
                value
                    .duration_ticks
                    .min(length.saturating_sub(value.start_tick).max(1)),
            );
            out.sequence_dirty |=
                project.set_note_velocity(track_id, clip_id, value.id, value.velocity);
        }
        if let Some(id) = remove {
            focus_piano_roll(ui, editor_focus);
            out.sequence_dirty |= project.delete_notes(track_id, clip_id, &[id]) > 0;
            self.selected_notes.clear();
            out.discrete_edited = true;
        }
        if add
            && let Some(id) = project.add_note(
                track_id,
                clip_id,
                60,
                100,
                0,
                self.last_duration_ticks.min(length),
            )
        {
            focus_piano_roll(ui, editor_focus);
            self.selected_notes.clear();
            self.selected_notes.push(id);
            self.pending_center_scroll =
                Some(pitch_to_y(0.0, 60, self.row_height, &self.visible_pitches));
            out.sequence_dirty = true;
            out.discrete_edited = true;
        }
    }

    /// Ctrl+wheel zooms time and Ctrl+Shift+wheel zooms pitch rows, keeping the
    /// point under the mouse fixed.
    fn apply_wheel_zoom(&mut self, ui: &egui::Ui, ticks_per_beat: u64) {
        let Some((viewport, offset)) = self.last_viewport else {
            return;
        };
        let (zoom, pointer, shift) =
            ui.input(|i| (i.zoom_delta(), i.pointer.hover_pos(), i.modifiers.shift));
        let Some(pointer) = pointer.filter(|p| viewport.contains(*p)) else {
            return;
        };
        if (zoom - 1.0).abs() < 1e-4 {
            return;
        }
        let local = pointer - viewport.min;
        if shift {
            let row = (offset.y + local.y) / self.row_height;
            self.row_height = (self.row_height * zoom).clamp(10.0, 26.0);
            self.pending_scroll.1 = Some(row * self.row_height - local.y);
        } else {
            let tick = (offset.x + local.x) / (self.pixels_per_beat / ticks_per_beat as f32);
            self.pixels_per_beat = (self.pixels_per_beat * zoom).clamp(32.0, 240.0);
            let px_per_tick = self.pixels_per_beat / ticks_per_beat as f32;
            self.pending_scroll.0 = Some(tick * px_per_tick - local.x);
        }
    }

    /// Scrolls the grid while a selection box or note drag is held near its edges.
    fn apply_edge_autoscroll(&mut self, ui: &egui::Ui) {
        let dragging = matches!(
            self.drag,
            PianoDrag::Marquee { .. }
                | PianoDrag::Moving { .. }
                | PianoDrag::Creating { .. }
                | PianoDrag::Resizing { .. }
        );
        let Some((viewport, offset)) = self.last_viewport.filter(|_| dragging) else {
            return;
        };
        let Some(pointer) = ui.input(|i| i.pointer.interact_pos()) else {
            return;
        };
        let dt = ui.input(|i| i.stable_dt).clamp(0.0, 0.05);
        const EDGE: f32 = 28.0;
        const SPEED: f32 = 900.0; // points per second at (and beyond) the edge
        let push = |pos: f32, low: f32, high: f32| -> f32 {
            if pos < low + EDGE {
                -((low + EDGE - pos) / EDGE).min(2.0)
            } else if pos > high - EDGE {
                ((pos - (high - EDGE)) / EDGE).min(2.0)
            } else {
                0.0
            }
        };
        let dx = push(pointer.x, viewport.left(), viewport.right()) * SPEED * dt;
        let dy = push(pointer.y, viewport.top(), viewport.bottom()) * SPEED * dt;
        if dx != 0.0 {
            self.pending_scroll.0 = Some((offset.x + dx).max(0.0));
        }
        if dy != 0.0 {
            self.pending_scroll.1 = Some((offset.y + dy).max(0.0));
        }
        if dx != 0.0 || dy != 0.0 {
            ui.ctx().request_repaint();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_notes_menu(
        &mut self,
        ui: &mut egui::Ui,
        project: &mut Project,
        track_id: u64,
        clip_id: u64,
        editor_focus: &mut EditorFocus,
        playhead_tick: u64,
        snap_step: u64,
        out: &mut PianoRollOutput,
    ) {
        let (clip_start_tick, clip_editable_ticks, has_notes) =
            project.clip(track_id, clip_id).map_or((0, 0, false), |c| {
                (c.start_tick, editable_clip_ticks(c), !c.notes.is_empty())
            });
        ui.set_min_width(240.0);
        let has_selection = !self.selected_notes.is_empty();
        if has_selection {
            ui.weak(format!(
                "Selection ({} selected)",
                self.selected_notes.len()
            ));
            for (label, semitones) in [
                ("Transpose Selected Down 1 Semitone", -1),
                ("Transpose Selected Up 1 Semitone", 1),
            ] {
                if ui.button(label).clicked() {
                    *editor_focus = EditorFocus::PianoRoll;
                    out.sequence_dirty |=
                        project.transpose_notes(track_id, clip_id, &self.selected_notes, semitones);
                    out.discrete_edited |= out.sequence_dirty;
                    ui.close();
                }
            }
            ui.separator();
            ui.weak("Whole Clip");
        }
        for (label, semitones) in [
            (
                if has_selection {
                    "Transpose Whole Clip Down 1 Semitone"
                } else {
                    "Transpose Clip Down 1 Semitone"
                },
                -1,
            ),
            (
                if has_selection {
                    "Transpose Whole Clip Up 1 Semitone"
                } else {
                    "Transpose Clip Up 1 Semitone"
                },
                1,
            ),
        ] {
            if ui.button(label).clicked() {
                *editor_focus = EditorFocus::PianoRoll;
                out.sequence_dirty |= project.transpose_clip(track_id, clip_id, semitones);
                out.discrete_edited |= out.sequence_dirty;
                ui.close();
            }
        }
        ui.separator();
        // Swing amount for Quantize on straight 1/8 and 1/16 grids.
        if !self.swing.is_finite() {
            self.swing = 0.0;
        }
        self.swing = self.swing.clamp(0.0, 1.0);
        ui.horizontal(|ui| {
            theme::caption_fixed(ui, "Swing");
            let percent = (self.swing * 100.0).round();
            let resp = ui
                .add(
                    theme::Slider::new(&mut self.swing, 0.0..=1.0)
                        .width(120.0)
                        .label("Swing")
                        .reset(0.0),
                )
                .on_hover_text("Swing applied by Quantize (Q) on 1/8 and 1/16 grids");
            if resp.changed() {
                *editor_focus = EditorFocus::PianoRoll;
            }
            ui.weak(format!("{percent:.0}%"));
        });
        let ctx = ui.ctx().clone();
        let shortcut = |key| clipboard::shortcut_text(&ctx, key);
        let pasteable =
            clipboard::in_app(&ctx).filter(|item| matches!(item, ClipboardItem::Notes(_)));
        let entries = [
            ("Select All", shortcut(egui::Key::A), has_notes),
            ("Copy", shortcut(egui::Key::C), has_selection),
            ("Cut", shortcut(egui::Key::X), has_selection),
            ("Paste", shortcut(egui::Key::V), pasteable.is_some()),
            ("Duplicate", shortcut(egui::Key::D), has_selection),
            (
                if has_selection {
                    "Quantize Selected"
                } else {
                    "Quantize Clip"
                },
                "Q".to_owned(),
                has_notes,
            ),
            (
                if has_selection {
                    "Legato Selected"
                } else {
                    "Legato Clip"
                },
                String::new(),
                has_notes,
            ),
            (
                if has_selection {
                    "Humanize Selected"
                } else {
                    "Humanize Clip"
                },
                String::new(),
                has_notes,
            ),
            ("Delete Selected", "Del".to_owned(), has_selection),
        ];
        for (label, keys, enabled) in [
            ("Chop Notes (Ctrl+U)", "Ctrl+U", has_notes),
            ("Strum Down", "", has_notes),
            ("Strum Up", "", has_notes),
            ("Double Speed", "", has_notes),
            ("Half Speed", "", has_notes),
            ("Reverse Notes", "", has_notes),
            ("Invert Pitches", "", has_notes),
        ] {
            if ui
                .add_enabled(enabled, egui::Button::new(label).shortcut_text(keys))
                .clicked()
            {
                *editor_focus = EditorFocus::PianoRoll;
                let action = match label {
                    "Chop Notes (Ctrl+U)" => NoteAction::Chop,
                    "Strum Down" => NoteAction::StrumDown,
                    "Strum Up" => NoteAction::StrumUp,
                    "Double Speed" => NoteAction::DoubleSpeed,
                    "Half Speed" => NoteAction::HalfSpeed,
                    "Reverse Notes" => NoteAction::Reverse,
                    _ => NoteAction::Invert,
                };
                self.apply_note_action(
                    &ctx,
                    project,
                    track_id,
                    clip_id,
                    action,
                    playhead_tick,
                    snap_step,
                    out,
                );
                ui.close();
            }
        }
        for (label, keys, enabled) in entries {
            if ui
                .add_enabled(enabled, egui::Button::new(label).shortcut_text(keys))
                .clicked()
            {
                *editor_focus = EditorFocus::PianoRoll;
                let action = match label {
                    "Select All" => NoteAction::SelectAll,
                    "Copy" => NoteAction::Copy,
                    "Cut" => NoteAction::Cut,
                    "Duplicate" => NoteAction::Duplicate,
                    "Quantize Selected" | "Quantize Clip" => NoteAction::Quantize,
                    "Legato Selected" | "Legato Clip" => NoteAction::Legato,
                    "Humanize Selected" | "Humanize Clip" => NoteAction::Humanize,
                    "Delete Selected" => NoteAction::Delete,
                    _ => match pasteable.clone() {
                        Some(item) => NoteAction::Paste(item),
                        None => continue,
                    },
                };
                let paste_at = paste_anchor(
                    playhead_tick,
                    clip_start_tick,
                    clip_editable_ticks,
                    snap_step,
                );
                self.apply_note_action(
                    &ctx, project, track_id, clip_id, action, paste_at, snap_step, out,
                );
                ui.close();
            }
        }
        if ui
            .add_enabled(has_notes, egui::Button::new("Clear Clip"))
            .clicked()
        {
            *editor_focus = EditorFocus::PianoRoll;
            let cleared = project.clear_clip(track_id, clip_id);
            out.sequence_dirty |= cleared;
            if cleared {
                out.status = Some("Cleared clip".to_owned());
            }
            out.discrete_edited |= out.sequence_dirty;
            self.selected_notes.clear();
            ui.close();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_note_action(
        &mut self,
        ctx: &egui::Context,
        project: &mut Project,
        track_id: u64,
        clip_id: u64,
        action: NoteAction,
        paste_at: u64,
        snap_step: u64,
        out: &mut PianoRollOutput,
    ) {
        match action {
            NoteAction::SelectAll => {
                self.selected_notes = project
                    .clip(track_id, clip_id)
                    .map(|clip| clip.notes.iter().map(|note| note.id).collect())
                    .unwrap_or_default();
            }
            NoteAction::Copy | NoteAction::Cut => {
                if let Some(item) =
                    ClipboardItem::from_notes(project, track_id, clip_id, &self.selected_notes)
                {
                    let count = clipboard::count_label(self.selected_notes.len(), "note");
                    clipboard::store(ctx, item);
                    if matches!(action, NoteAction::Cut) {
                        self.delete_selected(project, track_id, clip_id, out);
                        out.status = Some(format!("Cut {count}"));
                    } else {
                        out.status = Some(format!("Copied {count}"));
                    }
                } else {
                    out.status = Some("Select notes to copy".to_owned());
                }
            }
            NoteAction::Delete => self.delete_selected(project, track_id, clip_id, out),
            NoteAction::Quantize => {
                // With snap off, quantize to 1/16 so the command still does something useful.
                let effective_step = if snap_step > 1 {
                    snap_step
                } else {
                    GridDivision::Sixteenth.ticks(project.transport.time_signature)
                };
                // Swing only applies to straight 1/8 and 1/16 grids (with snap
                // off, quantize falls back to 1/16, so swing applies there too);
                // triplet, bar, and beat grids snap straight.
                let use_swing = snap_step <= 1
                    || matches!(self.snap, GridDivision::Eighth | GridDivision::Sixteenth);
                let step = effective_step;
                let Some(clip) = project.clip(track_id, clip_id) else {
                    return;
                };
                let length = clip.length_ticks;
                let targets: Vec<(u64, u64, u8)> = clip
                    .notes
                    .iter()
                    .filter(|n| {
                        self.selected_notes.is_empty() || self.selected_notes.contains(&n.id)
                    })
                    .map(|n| (n.id, n.start_tick, n.pitch))
                    .collect();
                let mut moved = 0;
                for (id, start, pitch) in &targets {
                    let raw_snapped = if use_swing {
                        snap_tick_with_swing(*start, step, self.swing)
                    } else {
                        snap_tick(*start, step)
                    };
                    let snapped = raw_snapped.min(length.saturating_sub(1));
                    if project.move_note(track_id, clip_id, *id, snapped, *pitch) {
                        moved += 1;
                    }
                }
                let scope = if self.selected_notes.is_empty() {
                    "clip"
                } else {
                    "selection"
                };
                out.status = Some(if moved == 0 {
                    format!("Notes in the {scope} are already on the grid")
                } else {
                    format!(
                        "Quantized {} in the {scope}",
                        clipboard::count_label(moved, "note")
                    )
                });
                if moved > 0 {
                    out.sequence_dirty = true;
                    out.discrete_edited = true;
                }
            }
            NoteAction::Legato | NoteAction::Humanize => {
                let scope = if self.selected_notes.is_empty() {
                    "clip"
                } else {
                    "selection"
                };
                let (changed, verb) = if matches!(action, NoteAction::Legato) {
                    let changed = project.legato_notes(track_id, clip_id, &self.selected_notes);
                    (changed, "Legato")
                } else {
                    self.humanize_seed = self.humanize_seed.wrapping_add(1);
                    // About ±10 ms at 120 BPM, and a gentle velocity spread.
                    let changed = project.humanize_notes(
                        track_id,
                        clip_id,
                        &self.selected_notes,
                        HUMANIZE_TIMING_TICKS,
                        HUMANIZE_VELOCITY,
                        self.humanize_seed,
                    );
                    (changed, "Humanized")
                };
                out.status = Some(if changed == 0 {
                    format!("Nothing to change in the {scope}")
                } else {
                    format!(
                        "{verb}: {} in the {scope}",
                        clipboard::count_label(changed, "note")
                    )
                });
                if changed > 0 {
                    out.sequence_dirty = true;
                    out.discrete_edited = true;
                }
            }
            NoteAction::Chop
            | NoteAction::StrumDown
            | NoteAction::StrumUp
            | NoteAction::DoubleSpeed
            | NoteAction::HalfSpeed
            | NoteAction::Reverse
            | NoteAction::Invert => {
                let chop_step = if snap_step > 1 {
                    snap_step
                } else {
                    GridDivision::Eighth.ticks(project.transport.time_signature)
                };
                let (changed, verb) = match action {
                    NoteAction::Chop => (
                        project.chop_notes(track_id, clip_id, &self.selected_notes, chop_step),
                        "Chopped",
                    ),
                    NoteAction::StrumDown => (
                        project.strum_notes(
                            track_id,
                            clip_id,
                            &self.selected_notes,
                            GridDivision::Sixteenth.ticks(project.transport.time_signature) as i64,
                        ),
                        "Strummed down",
                    ),
                    NoteAction::StrumUp => (
                        project.strum_notes(
                            track_id,
                            clip_id,
                            &self.selected_notes,
                            -(GridDivision::Sixteenth.ticks(project.transport.time_signature)
                                as i64),
                        ),
                        "Strummed up",
                    ),
                    NoteAction::DoubleSpeed => (
                        // Double speed = half the durations (scale is num/den).
                        project.scale_notes_time(track_id, clip_id, &self.selected_notes, 1, 2),
                        "Doubled speed of",
                    ),
                    NoteAction::HalfSpeed => (
                        project.scale_notes_time(track_id, clip_id, &self.selected_notes, 2, 1),
                        "Halved speed of",
                    ),
                    NoteAction::Reverse => (
                        project.reverse_notes(track_id, clip_id, &self.selected_notes),
                        "Reversed",
                    ),
                    _ => (
                        project.invert_notes(track_id, clip_id, &self.selected_notes),
                        "Inverted",
                    ),
                };
                out.status = Some(if changed == 0 {
                    "Nothing to transform".to_owned()
                } else {
                    format!("{verb} {}", clipboard::count_label(changed, "note"))
                });
                if changed > 0 {
                    out.sequence_dirty = true;
                    out.discrete_edited = true;
                }
            }
            NoteAction::Duplicate => {
                let Some(clip) = project.clip(track_id, clip_id) else {
                    return;
                };
                let picked = clip
                    .notes
                    .iter()
                    .filter(|note| self.selected_notes.contains(&note.id));
                let (start, end) = picked.fold((u64::MAX, 0), |(lo, hi), note| {
                    (lo.min(note.start_tick), hi.max(note.end_tick()))
                });
                if start == u64::MAX {
                    return;
                }
                let step = snap_step.max(1);
                let offset = (end - start).div_ceil(step) * step;
                if let Some(ClipboardItem::Notes(notes)) =
                    ClipboardItem::from_notes(project, track_id, clip_id, &self.selected_notes)
                {
                    self.place_notes(
                        project,
                        track_id,
                        clip_id,
                        start + offset,
                        &notes,
                        "Duplicated",
                        out,
                    );
                }
            }
            NoteAction::Paste(ClipboardItem::Notes(notes)) => {
                self.place_notes(project, track_id, clip_id, paste_at, &notes, "Pasted", out);
            }
            NoteAction::Paste(_) => {
                out.status =
                    Some("The clipboard holds a clip; paste it in the arrangement".to_owned());
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn place_notes(
        &mut self,
        project: &mut Project,
        track_id: u64,
        clip_id: u64,
        tick: u64,
        notes: &[MidiNote],
        verb: &str,
        out: &mut PianoRollOutput,
    ) {
        let pasted = clipboard::paste_notes(project, track_id, clip_id, tick, notes);
        if pasted.ids.is_empty() {
            return;
        }
        let mut message = format!(
            "{verb} {}",
            clipboard::count_label(pasted.ids.len(), "note")
        );
        if let Some(length) = pasted.extended_to {
            let bars = length / project.transport.time_signature.ticks_per_bar().max(1);
            message.push_str(&format!(
                " · clip extended to {}",
                clipboard::count_label(bars as usize, "bar")
            ));
        }
        self.selected_notes = pasted.ids;
        out.status = Some(message);
        out.sequence_dirty = true;
        out.discrete_edited = true;
    }

    fn delete_selected(
        &mut self,
        project: &mut Project,
        track_id: u64,
        clip_id: u64,
        out: &mut PianoRollOutput,
    ) {
        if project.delete_notes(track_id, clip_id, &self.selected_notes) > 0 {
            out.sequence_dirty = true;
            out.discrete_edited = true;
        }
        self.selected_notes.clear();
    }

    fn flush_pending_click_audition(&mut self, out: &mut PianoRollOutput) {
        if let Some((tid, pitch, _)) = self.pending_click_audition.take() {
            out.audition_events.push((tid, false, pitch, 0));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_grid_interactions(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        track_id: u64,
        clip_id: u64,
        editor_focus: &mut EditorFocus,
        grid_rect: egui::Rect,
        grid_resp: &egui::Response,
        px_per_tick: f32,
        snap_step: u64,
        playhead_tick: u64,
        ui_time: f64,
        out: &mut PianoRollOutput,
    ) {
        let min_note_len = snap_step.max(60);
        // All creation/move/resize clamps below use the editable bound:
        // on looped clips that is the first cycle, not the full length.
        let clip_len = project
            .clip(track_id, clip_id)
            .map_or(0, editable_clip_ticks);

        // Hover feedback: the tool's cursor, and the note's name and velocity after a short rest.
        if let Some(hover_pos) = grid_resp.hover_pos()
            && let Some(clip) = project.clip(track_id, clip_id)
        {
            let hit = find_note_hit(
                &clip.notes,
                grid_rect,
                px_per_tick,
                self.row_height,
                &self.visible_pitches,
                self.pitch_view_mode == PitchViewMode::DrumKit,
                hover_pos,
            );
            let cursor = match (self.tool, hit) {
                (NoteTool::Erase, _) => Some(egui::CursorIcon::NotAllowed),
                (_, Some((_, true))) => Some(egui::CursorIcon::ResizeHorizontal),
                (_, Some((_, false))) => Some(egui::CursorIcon::Grab),
                (NoteTool::Draw, None) => Some(egui::CursorIcon::Crosshair),
                (NoteTool::Edit, None) => None,
            };
            if let Some(cursor) = cursor {
                ui.ctx().set_cursor_icon(cursor);
            }
            if let Some((note, _)) = hit
                && matches!(self.drag, PianoDrag::None)
                && !ui.input(|i| i.pointer.any_down())
            {
                if ui.input(|i| i.pointer.time_since_last_movement()) >= NOTE_TIP_DELAY {
                    egui::Tooltip::always_open(
                        ui.ctx().clone(),
                        ui.layer_id(),
                        egui::Id::unique("piano_note_hover_tip"),
                        egui::PopupAnchor::Pointer,
                    )
                    .show(|ui| {
                        ui.label(format!(
                            "{}  ·  velocity {}",
                            pitch_name(note.pitch),
                            note.velocity
                        ));
                    });
                } else {
                    ui.ctx()
                        .request_repaint_after(Duration::from_secs_f32(NOTE_TIP_DELAY));
                }
            }
        }

        // Right-click selects the note and opens its editing menu.
        if grid_resp.secondary_clicked()
            && let Some(pos) = grid_resp.interact_pointer_pos()
        {
            focus_piano_roll(ui, editor_focus);
            if let Some(note_id) = project
                .clip(track_id, clip_id)
                .and_then(|c| {
                    find_note_hit(
                        &c.notes,
                        grid_rect,
                        px_per_tick,
                        self.row_height,
                        &self.visible_pitches,
                        self.pitch_view_mode == PitchViewMode::DrumKit,
                        pos,
                    )
                })
                .map(|(n, _)| n.id)
                && !self.selected_notes.contains(&note_id)
            {
                self.selected_notes.clear();
                self.selected_notes.push(note_id);
            }
        }
        grid_resp.context_menu(|ui| {
            self.draw_notes_menu(
                ui,
                project,
                track_id,
                clip_id,
                editor_focus,
                playhead_tick,
                snap_step,
                out,
            );
        });

        // Erase tool: every note the pointer touches while the button is held is deleted.
        if self.tool == NoteTool::Erase {
            let erasing = matches!(self.drag, PianoDrag::Erasing { .. });
            let held = ui.input(|i| i.pointer.primary_down())
                && (erasing || grid_resp.is_pointer_button_down_on());
            if held && let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                focus_piano_roll(ui, editor_focus);
                if !erasing {
                    self.flush_pending_click_audition(out);
                    self.selected_notes.clear();
                    self.drag = PianoDrag::Erasing { erased: false };
                }
                let hit = project
                    .clip(track_id, clip_id)
                    .and_then(|c| {
                        find_note_hit(
                            &c.notes,
                            grid_rect,
                            px_per_tick,
                            self.row_height,
                            &self.visible_pitches,
                            self.pitch_view_mode == PitchViewMode::DrumKit,
                            pos,
                        )
                    })
                    .map(|(note, _)| note.id);
                if let Some(id) = hit
                    && project.delete_notes(track_id, clip_id, &[id]) > 0
                {
                    out.sequence_dirty = true;
                    self.drag = PianoDrag::Erasing { erased: true };
                }
            }
            return;
        }

        // Start click/drag gesture on drag start (skip subsequent clicked() on same press).
        if grid_resp.drag_started()
            && let Some(pos) = ui
                .input(|i| i.pointer.press_origin())
                .or_else(|| grid_resp.interact_pointer_pos())
        {
            self.handled_press_as_drag = true;
            focus_piano_roll(ui, editor_focus);
            self.flush_pending_click_audition(out);

            let shift = ui.input(|i| i.modifiers.shift);
            let hit = project.clip(track_id, clip_id).and_then(|c| {
                find_note_hit(
                    &c.notes,
                    grid_rect,
                    px_per_tick,
                    self.row_height,
                    &self.visible_pitches,
                    self.pitch_view_mode == PitchViewMode::DrumKit,
                    pos,
                )
                .map(|(n, is_resize)| (*n, is_resize))
            });

            if let Some((note, is_resize)) = hit {
                let drum_draw =
                    self.tool == NoteTool::Draw && self.pitch_view_mode == PitchViewMode::DrumKit;
                let mut drum_handled = false;
                if drum_draw && shift && !is_resize {
                    // Drum-mode Shift+click cycles velocity 61→104→125,
                    // with an audio preview of the new velocity.
                    let next = cycle_drum_velocity(note.velocity);
                    if project.set_note_velocity(track_id, clip_id, note.id, next) {
                        out.sequence_dirty = true;
                        out.discrete_edited = true;
                        out.audition_events.push((track_id, true, note.pitch, next));
                        self.pending_click_audition =
                            Some((track_id, note.pitch, ui_time + CLICK_AUDITION_SECS));
                        ui.ctx().request_repaint_after(Duration::from_millis(16));
                        self.selected_notes = vec![note.id];
                    }
                    drum_handled = true;
                } else if drum_draw && !self.drum_step_mode && !is_resize {
                    // Drum Draw paint drag starting on a hit erases along
                    // the row as one undo gesture (discrete on release).
                    if project.delete_notes(track_id, clip_id, &[note.id]) > 0 {
                        out.sequence_dirty = true;
                    }
                    self.selected_notes.clear();
                    self.drag = PianoDrag::DrumPaint {
                        track_id,
                        pitch: note.pitch,
                        erase: true,
                        last_tick: note.start_tick,
                        changed: true,
                    };
                    drum_handled = true;
                } else if self.drum_step_mode
                    && self.pitch_view_mode == PitchViewMode::DrumKit
                    && !is_resize
                {
                    self.selected_notes = vec![note.id];
                    self.drag = PianoDrag::StepVelocity {
                        track_id,
                        pitch: note.pitch,
                        note_id: note.id,
                        origin_y: pos.y,
                        start_vel: note.velocity,
                    };
                } else if shift {
                    if let Some(idx) = self.selected_notes.iter().position(|&id| id == note.id) {
                        self.selected_notes.remove(idx);
                    } else {
                        self.selected_notes.push(note.id);
                    }
                } else if !self.selected_notes.contains(&note.id) {
                    self.selected_notes.clear();
                    self.selected_notes.push(note.id);
                }

                // Step-velocity / drum paint-cycle own this press: never fall
                // through to the resize/move setup below (it would overwrite
                // the drag).
                let step_velocity_active =
                    drum_handled || matches!(self.drag, PianoDrag::StepVelocity { .. });
                if !step_velocity_active && is_resize && self.selected_notes.contains(&note.id) {
                    let initial = project
                        .clip(track_id, clip_id)
                        .map(|c| {
                            c.notes
                                .iter()
                                .filter(|n| self.selected_notes.contains(&n.id))
                                .map(|n| (n.id, n.start_tick, n.duration_ticks))
                                .collect()
                        })
                        .unwrap_or_default();
                    self.drag = PianoDrag::Resizing {
                        note_id: note.id,
                        initial,
                    };
                } else if !step_velocity_active && self.selected_notes.contains(&note.id) {
                    let initial_positions: Vec<(u64, u64, u8)> = project
                        .clip(track_id, clip_id)
                        .map(|c| {
                            c.notes
                                .iter()
                                .filter(|n| self.selected_notes.contains(&n.id))
                                .map(|n| (n.id, n.start_tick, n.pitch))
                                .collect()
                        })
                        .unwrap_or_default();

                    if !initial_positions.is_empty() {
                        let min_start = initial_positions.iter().map(|p| p.1).min().unwrap_or(0);
                        let min_pitch = initial_positions
                            .iter()
                            .map(|p| p.2)
                            .min()
                            .unwrap_or(MIN_PITCH);
                        let max_pitch = initial_positions
                            .iter()
                            .map(|p| p.2)
                            .max()
                            .unwrap_or(MAX_PITCH);

                        let anchor_tick = x_to_tick(grid_rect.left(), pos.x, px_per_tick);
                        let anchor_pitch = y_to_pitch(
                            grid_rect.top(),
                            pos.y,
                            self.row_height,
                            &self.visible_pitches,
                        );
                        out.audition_events
                            .push((track_id, true, note.pitch, note.velocity));
                        self.drag = PianoDrag::Moving {
                            track_id,
                            anchor_tick,
                            anchor_pitch,
                            initial_positions,
                            min_start,
                            min_pitch,
                            max_pitch,
                            last_delta_ticks: 0,
                            last_delta_pitch: 0,
                            auditioned_pitch: note.pitch,
                        };
                    }
                }
            } else if self.drum_step_mode && self.pitch_view_mode == PitchViewMode::DrumKit {
                // Step mode: a press on an empty cell inserts a hit at once;
                // dragging vertically then adjusts its velocity.
                self.selected_notes.clear();
                let raw_tick = x_to_tick(grid_rect.left(), pos.x, px_per_tick);
                if raw_tick < clip_len {
                    let start_tick = snap_tick_floor(raw_tick, snap_step);
                    let pitch = y_to_pitch(
                        grid_rect.top(),
                        pos.y,
                        self.row_height,
                        &self.visible_pitches,
                    );
                    let dur = self
                        .last_duration_ticks
                        .max(min_note_len)
                        .min(clip_len - start_tick);
                    if let Some(new_id) =
                        project.add_note(track_id, clip_id, pitch, 100, start_tick, dur)
                    {
                        self.selected_notes.push(new_id);
                        out.sequence_dirty = true;
                        // No discrete snapshot here: StepVelocity reports
                        // gesture_active, so creation + velocity drags
                        // coalesce into one undo step on release.
                        out.audition_events.push((track_id, true, pitch, 100));
                        self.drag = PianoDrag::StepVelocity {
                            track_id,
                            pitch,
                            note_id: new_id,
                            origin_y: pos.y,
                            start_vel: 100,
                        };
                    }
                }
            } else if self.tool == NoteTool::Draw
                && self.pitch_view_mode == PitchViewMode::DrumKit
                && !self.drum_step_mode
            {
                // Drum Draw paint: a press on an empty cell paints a hit;
                // dragging horizontally paints more along the same row.
                self.selected_notes.clear();
                let raw_tick = x_to_tick(grid_rect.left(), pos.x, px_per_tick);
                if raw_tick < clip_len {
                    let start_tick = snap_tick_floor(raw_tick, snap_step);
                    let pitch = y_to_pitch(
                        grid_rect.top(),
                        pos.y,
                        self.row_height,
                        &self.visible_pitches,
                    );
                    let dur = self
                        .last_duration_ticks
                        .max(min_note_len)
                        .min(clip_len - start_tick);
                    if let Some(new_id) =
                        project.add_note(track_id, clip_id, pitch, 100, start_tick, dur)
                    {
                        self.selected_notes.push(new_id);
                        out.sequence_dirty = true;
                        out.audition_events.push((track_id, true, pitch, 100));
                        self.drag = PianoDrag::DrumPaint {
                            track_id,
                            pitch,
                            erase: false,
                            last_tick: start_tick,
                            changed: true,
                        };
                    }
                }
            } else if !ui.input(|i| i.modifiers.alt) && self.tool != NoteTool::Draw {
                // Drag on empty space draws a selection box (Shift adds to the selection).
                let base = if shift {
                    self.selected_notes.clone()
                } else {
                    self.selected_notes.clear();
                    Vec::new()
                };
                let origin = pos - grid_rect.min;
                self.drag = PianoDrag::Marquee {
                    origin,
                    current: origin,
                    base,
                };
            } else {
                // Alt+drag (or the Draw tool) on empty space draws a snapped note with its length.
                self.selected_notes.clear();
                let raw_tick = x_to_tick(grid_rect.left(), pos.x, px_per_tick);
                if raw_tick >= clip_len {
                    return;
                }
                let start_tick = snap_tick_floor(raw_tick, snap_step);
                let pitch = self.locked_pitch(y_to_pitch(
                    grid_rect.top(),
                    pos.y,
                    self.row_height,
                    &self.visible_pitches,
                ));
                let default_dur = self
                    .last_duration_ticks
                    .max(min_note_len)
                    .min(clip_len - start_tick);
                if let Some(new_id) =
                    project.add_note(track_id, clip_id, pitch, 100, start_tick, default_dur)
                {
                    self.selected_notes.push(new_id);
                    out.sequence_dirty = true;
                    out.audition_events.push((track_id, true, pitch, 100));
                    self.drag = PianoDrag::Creating {
                        track_id,
                        note_id: new_id,
                        anchor_tick: start_tick,
                        pitch,
                    };
                }
            }
            return;
        }

        // Pure single click without drag (guard against drag_started double-fire).
        if grid_resp.clicked()
            && !self.handled_press_as_drag
            && let Some(pos) = grid_resp.interact_pointer_pos()
        {
            focus_piano_roll(ui, editor_focus);
            self.flush_pending_click_audition(out);
            let shift = ui.input(|i| i.modifiers.shift);
            let hit = project.clip(track_id, clip_id).and_then(|c| {
                find_note_hit(
                    &c.notes,
                    grid_rect,
                    px_per_tick,
                    self.row_height,
                    &self.visible_pitches,
                    self.pitch_view_mode == PitchViewMode::DrumKit,
                    pos,
                )
                .map(|(n, _)| *n)
            });

            if hit.is_none()
                && self.show_ghosts
                && grid_resp.double_clicked()
                && let Some(active) = project.clip(track_id, clip_id)
            {
                // No active-clip note hit: a double-click on a ghost note
                // switches editing to that clip.
                let abs_tick = active.start_tick + x_to_tick(grid_rect.left(), pos.x, px_per_tick);
                let pitch = y_to_pitch(
                    grid_rect.top(),
                    pos.y,
                    self.row_height,
                    &self.visible_pitches,
                );
                for track in &project.tracks {
                    if track.is_frozen() {
                        continue;
                    }
                    for clip in &track.clips {
                        if track.id == track_id && clip.id == clip_id || clip.muted {
                            continue;
                        }
                        if clip.effective_note_occurrences().iter().any(
                            |(n, occ_start, occ_end)| {
                                n.pitch == pitch
                                    && clip.start_tick + occ_start <= abs_tick
                                    && abs_tick < clip.start_tick + occ_end
                            },
                        ) {
                            out.switch_clip = Some((track.id, clip.id));
                            // Handled: don't fall through to draw a note here.
                            return;
                        }
                    }
                }
            }
            if let Some(note) = hit {
                if shift
                    && self.tool == NoteTool::Draw
                    && self.pitch_view_mode == PitchViewMode::DrumKit
                {
                    // Drum-mode Shift+click cycles velocity with preview.
                    let next = cycle_drum_velocity(note.velocity);
                    if project.set_note_velocity(track_id, clip_id, note.id, next) {
                        out.sequence_dirty = true;
                        out.discrete_edited = true;
                        out.audition_events.push((track_id, true, note.pitch, next));
                        self.pending_click_audition =
                            Some((track_id, note.pitch, ui_time + CLICK_AUDITION_SECS));
                        ui.ctx().request_repaint_after(Duration::from_millis(16));
                        self.selected_notes = vec![note.id];
                    }
                } else if self.drum_step_mode && self.pitch_view_mode == PitchViewMode::DrumKit {
                    // Step mode: a plain click on a hit removes it.
                    if project.delete_notes(track_id, clip_id, &[note.id]) > 0 {
                        out.sequence_dirty = true;
                        out.discrete_edited = true;
                        self.selected_notes.retain(|&id| id != note.id);
                    }
                } else if shift {
                    if let Some(idx) = self.selected_notes.iter().position(|&id| id == note.id) {
                        self.selected_notes.remove(idx);
                    } else {
                        self.selected_notes.push(note.id);
                    }
                } else {
                    self.selected_notes.clear();
                    self.selected_notes.push(note.id);
                }
            } else if shift {
                // Shift-click on empty grid deselects without drawing.
                self.selected_notes.clear();
            } else if self.drum_step_mode && self.pitch_view_mode == PitchViewMode::DrumKit {
                // Plain single-click on an empty drum cell adds a hit.
                self.selected_notes.clear();
                let raw_tick = x_to_tick(grid_rect.left(), pos.x, px_per_tick);
                if raw_tick < clip_len {
                    let start_tick = snap_tick_floor(raw_tick, snap_step);
                    let pitch = y_to_pitch(
                        grid_rect.top(),
                        pos.y,
                        self.row_height,
                        &self.visible_pitches,
                    );
                    let dur = self
                        .last_duration_ticks
                        .max(min_note_len)
                        .min(clip_len - start_tick);
                    if let Some(new_id) =
                        project.add_note(track_id, clip_id, pitch, 100, start_tick, dur)
                    {
                        self.selected_notes.push(new_id);
                        out.sequence_dirty = true;
                        out.discrete_edited = true;
                        out.audition_events.push((track_id, true, pitch, 100));
                        self.drag = PianoDrag::StepVelocity {
                            track_id,
                            pitch,
                            note_id: new_id,
                            origin_y: pos.y,
                            start_vel: 100,
                        };
                    }
                }
            } else if self.tool == NoteTool::Draw || grid_resp.double_clicked() {
                // The Draw tool draws on a plain click; in Edit a double-click
                // draws (a plain click only deselects, below). The new note
                // replaces the selection. Drag on empty grid to box-select.
                self.selected_notes.clear();
                let raw_tick = x_to_tick(grid_rect.left(), pos.x, px_per_tick);
                if raw_tick >= clip_len {
                    return;
                }
                let start_tick = snap_tick_floor(raw_tick, snap_step);
                let pitch = self.locked_pitch(y_to_pitch(
                    grid_rect.top(),
                    pos.y,
                    self.row_height,
                    &self.visible_pitches,
                ));
                let default_dur = self
                    .last_duration_ticks
                    .max(min_note_len)
                    .min(clip_len - start_tick);
                if let Some(new_id) =
                    project.add_note(track_id, clip_id, pitch, 100, start_tick, default_dur)
                {
                    self.selected_notes.push(new_id);
                    out.sequence_dirty = true;
                    out.discrete_edited = true;
                    out.audition_events.push((track_id, true, pitch, 100));
                    self.pending_click_audition =
                        Some((track_id, pitch, ui_time + CLICK_AUDITION_SECS));
                    ui.ctx().request_repaint_after(Duration::from_millis(16));
                }
            } else {
                // Edit tool: a plain click on empty grid deselects.
                self.selected_notes.clear();
            }
            return;
        }

        // Active drag updates.
        if grid_resp.dragged()
            && let Some(pos) = grid_resp.interact_pointer_pos()
        {
            let pointer_tick = x_to_tick(grid_rect.left(), pos.x, px_per_tick);
            let pointer_pitch = self.locked_pitch(y_to_pitch(
                grid_rect.top(),
                pos.y,
                self.row_height,
                &self.visible_pitches,
            ));
            // Captured before the drag borrow: Scale Lock snapping for
            // moved notes inside the `Moving` arm below.
            let scale_lock = if self.scale_lock { self.scale } else { None };

            match &mut self.drag {
                PianoDrag::Creating {
                    note_id,
                    anchor_tick,
                    ..
                } => {
                    let raw_dur = pointer_tick.saturating_sub(*anchor_tick);
                    // Alt held while sizing bypasses snap entirely (step 1), so
                    // the minimum length follows the effective step as well.
                    let bypass = ui.input(|i| i.modifiers.alt);
                    let step = if bypass { 1 } else { snap_step };
                    let min_len = if bypass { step } else { min_note_len };
                    let new_dur = snap_tick(raw_dur, step)
                        .max(min_len)
                        .min(clip_len.saturating_sub(*anchor_tick).max(1));
                    if project.resize_note(track_id, clip_id, *note_id, new_dur) {
                        self.last_duration_ticks = new_dur;
                        out.sequence_dirty = true;
                    }
                }
                PianoDrag::DrumPaint {
                    pitch,
                    erase,
                    last_tick,
                    changed,
                    ..
                } => {
                    // Horizontal paint along the press row: every snapped
                    // cell between the last painted tick and the pointer
                    // gets a hit (or loses its hit when erasing).
                    let target =
                        snap_tick_floor(pointer_tick, snap_step).min(clip_len.saturating_sub(1));
                    let step = snap_step.max(1);
                    let dur = self.last_duration_ticks.max(min_note_len);
                    let mut tick = *last_tick;
                    loop {
                        if *erase {
                            let existing = project.clip(track_id, clip_id).and_then(|clip| {
                                clip.notes
                                    .iter()
                                    .find(|note| note.pitch == *pitch && note.start_tick == tick)
                                    .map(|note| note.id)
                            });
                            if let Some(id) = existing
                                && project.delete_notes(track_id, clip_id, &[id]) > 0
                            {
                                out.sequence_dirty = true;
                                *changed = true;
                                self.selected_notes.retain(|&selected| selected != id);
                            }
                        } else {
                            let occupied = project.clip(track_id, clip_id).is_some_and(|clip| {
                                clip.notes
                                    .iter()
                                    .any(|note| note.pitch == *pitch && note.start_tick == tick)
                            });
                            if !occupied && tick < clip_len {
                                let dur = dur.min(clip_len - tick);
                                if let Some(new_id) =
                                    project.add_note(track_id, clip_id, *pitch, 100, tick, dur)
                                {
                                    out.sequence_dirty = true;
                                    *changed = true;
                                    out.audition_events.push((track_id, true, *pitch, 100));
                                    self.selected_notes.push(new_id);
                                }
                            }
                        }
                        if tick == target {
                            break;
                        }
                        tick = if tick < target {
                            (tick + step).min(target)
                        } else {
                            tick.saturating_sub(step).max(target)
                        };
                    }
                    *last_tick = target;
                    if *changed {
                        out.gesture_active = true;
                    }
                }
                PianoDrag::StepVelocity {
                    note_id,
                    origin_y,
                    start_vel,
                    ..
                } => {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
                    let vel = (*start_vel as i32 + ((*origin_y - pos.y) * 0.5) as i32).clamp(1, 127)
                        as u8;
                    if project.set_note_velocity(track_id, clip_id, *note_id, vel) {
                        out.sequence_dirty = true;
                        out.gesture_active = true;
                    }
                }
                PianoDrag::Resizing { note_id, initial } => {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                    if let Some(&(_, note_start, original)) =
                        initial.iter().find(|(id, _, _)| id == note_id)
                    {
                        let raw_dur = pointer_tick.saturating_sub(note_start);
                        let new_dur = snap_tick(raw_dur, snap_step)
                            .max(min_note_len)
                            .min(clip_len.saturating_sub(note_start).max(1));
                        let delta = new_dur as i64 - original as i64;
                        for &(id, start, duration) in initial.iter() {
                            let resized = (duration as i64 + delta).max(min_note_len as i64) as u64;
                            let resized = resized.min(clip_len.saturating_sub(start).max(1));
                            if project.resize_note(track_id, clip_id, id, resized) {
                                out.sequence_dirty = true;
                            }
                        }
                        self.last_duration_ticks = new_dur;
                    }
                }
                PianoDrag::Moving {
                    track_id: drag_tid,
                    anchor_tick,
                    anchor_pitch,
                    initial_positions,
                    min_start,
                    min_pitch,
                    max_pitch,
                    last_delta_ticks,
                    last_delta_pitch,
                    auditioned_pitch,
                } => {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                    let raw_delta_ticks = pointer_tick as i64 - *anchor_tick as i64;
                    let rightmost = initial_positions
                        .iter()
                        .map(|(_, start, _)| *start)
                        .max()
                        .unwrap_or(*min_start);
                    let max_start = clip_len
                        .saturating_sub(rightmost.saturating_sub(*min_start))
                        .saturating_sub(1);
                    let target_min_start = snap_tick(
                        (*min_start as i64 + raw_delta_ticks).max(0) as u64,
                        snap_step,
                    );
                    let target_min_start = target_min_start.min(max_start);
                    let delta_ticks =
                        (target_min_start as i64 - *min_start as i64).max(-(*min_start as i64));

                    // Vertical movement is in visible-row space: in Fold /
                    // DrumKit views a semitone delta could land a note on an
                    // invisible pitch (it would vanish mid-drag). Row deltas
                    // step through `visible_pitches` and clamp to its range;
                    // in the full piano view this is identical to pitch deltas.
                    let _ = (*min_pitch, *max_pitch);
                    let anchor_row = pitch_row(*anchor_pitch, &self.visible_pitches) as i32;
                    let pointer_row = pitch_row(pointer_pitch, &self.visible_pitches) as i32;
                    let delta_rows = anchor_row - pointer_row;
                    let delta_pitch =
                        delta_rows.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
                    let row_count = self.visible_pitches.len().max(1);

                    if delta_ticks != *last_delta_ticks || delta_pitch != *last_delta_pitch {
                        *last_delta_ticks = delta_ticks;
                        *last_delta_pitch = delta_pitch;

                        let audition_row =
                            (anchor_row - delta_rows).clamp(0, row_count as i32 - 1) as usize;
                        let next_audition_pitch = self.visible_pitches[audition_row];
                        if next_audition_pitch != *auditioned_pitch {
                            out.audition_events
                                .push((*drag_tid, false, *auditioned_pitch, 0));
                            out.audition_events
                                .push((*drag_tid, true, next_audition_pitch, 100));
                            *auditioned_pitch = next_audition_pitch;
                        }

                        for &(nid, orig_start, orig_pitch) in initial_positions.iter() {
                            let new_start = (orig_start as i64 + delta_ticks).max(0) as u64;
                            let orig_row = pitch_row(orig_pitch, &self.visible_pitches) as i32;
                            let target_row =
                                (orig_row - delta_rows).clamp(0, row_count as i32 - 1) as usize;
                            // Scale Lock snaps every moved note, not just
                            // the pointer's row (identity when unlocked).
                            let raw_pitch = self.visible_pitches[target_row];
                            let new_pitch = match scale_lock {
                                Some((root, kind)) => {
                                    let snapped = nearest_scale_pitch(raw_pitch, root, kind);
                                    if matches!(
                                        self.pitch_view_mode,
                                        PitchViewMode::FoldUsed | PitchViewMode::DrumKit
                                    ) {
                                        constrain_to_visible(snapped, &self.visible_pitches)
                                    } else {
                                        snapped
                                    }
                                }
                                None => raw_pitch,
                            };
                            if project.move_note(track_id, clip_id, nid, new_start, new_pitch) {
                                out.sequence_dirty = true;
                            }
                        }
                    }
                }
                PianoDrag::ControllerRamp { .. } => {
                    // Handled by the controller lane, not the grid.
                }
                PianoDrag::Marquee {
                    origin,
                    current,
                    base,
                } => {
                    *current = pos - grid_rect.min;
                    let band =
                        egui::Rect::from_two_pos(grid_rect.min + *origin, grid_rect.min + *current);
                    let mut selection = base.clone();
                    if let Some(clip) = project.clip(track_id, clip_id) {
                        for note in &clip.notes {
                            let hit = note_rect(
                                note,
                                grid_rect,
                                px_per_tick,
                                self.row_height,
                                &self.visible_pitches,
                            )
                            .intersects(band);
                            if hit && !selection.contains(&note.id) {
                                selection.push(note.id);
                            }
                        }
                    }
                    self.selected_notes = selection;
                }
                PianoDrag::None
                | PianoDrag::AuditioningKey { .. }
                | PianoDrag::EditingVelocity
                | PianoDrag::EditingController { .. }
                | PianoDrag::Erasing { .. }
                | PianoDrag::VelocityLine { .. } => {}
            }
        }
    }

    /// Ruler input: click or drag moves the playhead; Shift+drag draws a new loop.
    /// Returns the in-progress loop (song ticks) to preview. It never takes editor
    /// focus, so note shortcuts keep working after a seek.
    #[allow(clippy::too_many_arguments)]
    fn handle_ruler(
        &mut self,
        ui: &egui::Ui,
        resp: &egui::Response,
        project: &mut Project,
        viewport: egui::Rect,
        scroll_x: f32,
        px_per_tick: f32,
        clip_start_tick: u64,
        display_ticks: u64,
        snap_step: u64,
        out: &mut PianoRollOutput,
    ) -> Option<(u64, u64)> {
        let song_tick = |x: f32| {
            let local = ((x - viewport.left() + scroll_x).max(0.0) / px_per_tick).round() as u64;
            clip_start_tick + local.min(display_ticks)
        };
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.drag_started() && ui.input(|i| i.modifiers.shift) {
            self.ruler_loop_anchor = ui
                .input(|i| i.pointer.press_origin())
                .map(|pos| snap_tick(song_tick(pos.x), snap_step));
        }
        if let Some(anchor) = self.ruler_loop_anchor {
            let pos = ui.input(|i| i.pointer.interact_pos())?;
            let tick = snap_tick(song_tick(pos.x), snap_step);
            let min_len = snap_step.max(1);
            let (start, mut end) = (anchor.min(tick), anchor.max(tick));
            if end - start < min_len {
                end = start + min_len;
            }
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            if resp.drag_stopped() || !ui.input(|i| i.pointer.primary_down()) {
                self.ruler_loop_anchor = None;
                let region = &mut project.transport.loop_region;
                if (region.start_tick, region.end_tick, region.enabled) != (start, end, true) {
                    region.start_tick = start;
                    region.end_tick = end;
                    region.enabled = true;
                    out.loop_changed = true;
                    out.discrete_edited = true;
                }
                return None;
            }
            return Some((start, end));
        }
        if (resp.clicked() || resp.dragged())
            && let Some(pos) = resp.interact_pointer_pos()
        {
            out.seek_tick = Some(song_tick(pos.x));
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_grid(
        &mut self,
        ui: &egui::Ui,
        project: &Project,
        track_id: u64,
        clip_id: u64,
        grid_rect: egui::Rect,
        px_per_tick: f32,
        clip_start_tick: u64,
        clip_length_ticks: u64,
        display_ticks: u64,
        playhead_tick: u64,
        sig: daw_core::TimeSignature,
    ) -> bool {
        let vis = ui.clip_rect().intersect(grid_rect);
        if !vis.is_positive() {
            return false;
        }

        let mut note_has_focus = false;
        let painter = ui.painter_at(grid_rect);
        let snap_step = self.snap.ticks(sig);
        let ticks_per_beat = sig.ticks_per_beat().max(1);
        let ticks_per_bar = sig.ticks_per_bar().max(1);
        // Looped clips: only the first cycle is editable/sounding; the
        // repeats past it are shaded below and notes there are tinted
        // out-of-bounds.
        let (editable_ticks, loop_cycle) =
            project
                .clip(track_id, clip_id)
                .map_or((clip_length_ticks, None), |c| {
                    let editable = editable_clip_ticks(c);
                    (editable, c.looped.then_some(editable))
                });

        // Viewport-culled visible rows (piano / folded / drum kit).
        let row_count = self.visible_pitches.len();
        let vis_first_row = y_to_row(grid_rect.top(), vis.top(), self.row_height, row_count);
        let vis_last_row = y_to_row(
            grid_rect.top(),
            (vis.bottom() - 0.5).max(vis.top()),
            self.row_height,
            row_count,
        );
        for row in vis_first_row..=vis_last_row {
            let Some(&pitch) = self.visible_pitches.get(row) else {
                break;
            };
            let y0 = grid_rect.top() + row as f32 * self.row_height;
            let row_rect = egui::Rect::from_min_max(
                egui::pos2(vis.left(), y0),
                egui::pos2(vis.right(), y0 + self.row_height),
            );
            let is_black = matches!(pitch % 12, 1 | 3 | 6 | 8 | 10);
            let row_color = match self
                .scale
                .map(|(root, kind)| scale_degree(pitch, root, kind))
            {
                Some(Some(true)) => egui::Color32::from_rgb(33, 42, 58),
                Some(Some(false)) => egui::Color32::from_rgb(23, 28, 37),
                Some(None) => egui::Color32::from_rgb(11, 13, 18),
                None if is_black => egui::Color32::from_rgb(14, 17, 23),
                None if pitch % 12 == 0 => egui::Color32::from_rgb(24, 29, 38),
                None => egui::Color32::from_rgb(20, 24, 31),
            };
            painter.rect_filled(row_rect, 0.0, row_color);
            painter.line_segment(
                [
                    egui::pos2(row_rect.left(), row_rect.bottom()),
                    egui::pos2(row_rect.right(), row_rect.bottom()),
                ],
                egui::Stroke::new(
                    0.5,
                    if pitch % 12 == 0 {
                        egui::Color32::from_rgb(48, 56, 70)
                    } else {
                        egui::Color32::from_rgb(31, 36, 46)
                    },
                ),
            );
        }

        // Viewport-culled vertical grid lines (bar, beat, snap subdivision).
        let line_step = if snap_step > 1 {
            snap_step
        } else {
            ticks_per_beat
        };
        let vis_start_tick = snap_tick_floor(
            x_to_tick(grid_rect.left(), vis.left(), px_per_tick),
            line_step,
        );
        let vis_end_tick = x_to_tick(grid_rect.left(), vis.right(), px_per_tick).min(display_ticks);
        let mut tick = vis_start_tick;
        while tick <= vis_end_tick {
            let x = grid_rect.left() + (tick as f32) * px_per_tick;
            if tick.is_multiple_of(ticks_per_bar) {
                // Zebra bar shading (theme tokens), translucent over row colors.
                let bar_idx = tick / ticks_per_bar.max(1);
                let x1 = x + ticks_per_bar as f32 * px_per_tick;
                painter.rect_filled(
                    egui::Rect::from_min_max(
                        egui::pos2(x, vis.top()),
                        egui::pos2(x1.min(vis.right()), vis.bottom()),
                    ),
                    0.0,
                    if bar_idx.is_multiple_of(2) {
                        theme::palette::CANVAS.gamma_multiply(0.45)
                    } else {
                        theme::palette::CANVAS_ALT.gamma_multiply(0.45)
                    },
                );
            }
            let (width, color) = if tick.is_multiple_of(ticks_per_bar) {
                (1.0, egui::Color32::from_rgb(84, 96, 118))
            } else if tick.is_multiple_of(ticks_per_beat) {
                (1.0, egui::Color32::from_rgb(52, 60, 74))
            } else {
                (0.7, egui::Color32::from_rgb(34, 40, 50))
            };
            painter.line_segment(
                [egui::pos2(x, vis.top()), egui::pos2(x, vis.bottom())],
                egui::Stroke::new(width, color),
            );
            tick = tick.saturating_add(line_step);
        }

        // Shade out-of-bounds area past `clip_length_ticks`.
        let clip_end_x = grid_rect.left() + (clip_length_ticks as f32) * px_per_tick;
        if clip_end_x < vis.right() {
            let oob_rect = egui::Rect::from_min_max(
                egui::pos2(clip_end_x.max(vis.left()), vis.top()),
                vis.max,
            );
            if oob_rect.is_positive() {
                painter.rect_filled(
                    oob_rect,
                    0.0,
                    egui::Color32::from_rgba_unmultiplied(8, 10, 14, 130),
                );
            }
            if clip_end_x >= vis.left() {
                painter.line_segment(
                    [
                        egui::pos2(clip_end_x, vis.top()),
                        egui::pos2(clip_end_x, vis.bottom()),
                    ],
                    egui::Stroke::new(1.5, egui::Color32::from_rgb(200, 120, 80)),
                );
            }
        }

        // Shade the looped-repeat zone (first cycle .. clip end): those
        // ticks are playback copies of the editable cycle, so authoring
        // there would create notes that never sound.
        if let Some(cycle) = loop_cycle
            && cycle < clip_length_ticks
        {
            let cycle_x = grid_rect.left() + (cycle as f32) * px_per_tick;
            let repeat_rect = egui::Rect::from_min_max(
                egui::pos2(cycle_x.max(vis.left()), vis.top()),
                egui::pos2(clip_end_x.min(vis.right()), vis.bottom()),
            );
            if repeat_rect.is_positive() {
                painter.rect_filled(
                    repeat_rect,
                    0.0,
                    egui::Color32::from_rgba_unmultiplied(200, 120, 80, 36),
                );
                let mut boundary = cycle;
                while boundary < clip_length_ticks {
                    let x = grid_rect.left() + boundary as f32 * px_per_tick;
                    if x >= vis.left() && x <= vis.right() {
                        painter.line_segment(
                            [egui::pos2(x, vis.top()), egui::pos2(x, vis.bottom())],
                            egui::Stroke::new(
                                1.0,
                                egui::Color32::from_rgba_unmultiplied(200, 120, 80, 120),
                            ),
                        );
                    }
                    boundary = boundary.saturating_add(cycle);
                }
            }
        }

        if self.show_ghosts {
            paint_ghost_notes(
                &painter,
                project,
                (track_id, clip_id),
                grid_rect,
                vis,
                px_per_tick,
                self.row_height,
                &self.visible_pitches,
                clip_start_tick,
                display_ticks,
            );
        }

        // Paint visible MIDI notes, tinted with the track's color.
        let note_accent = project
            .track(track_id)
            .map_or(theme::role::ACCENT_HOVER, crate::track_accent_color);
        if let Some(clip) = project.clip(track_id, clip_id) {
            // Pitch-bend ribbon source points (Feature 2), sorted once.
            let mut bend_points: Vec<&daw_core::MidiControlPoint> = clip
                .control_events
                .iter()
                .filter(|e| e.kind == MidiControlKind::PitchBend)
                .collect();
            bend_points.sort_by_key(|e| e.tick);
            let has_bend = bend_points.iter().any(|e| e.value.abs() > 120);
            for note in &clip.notes {
                let Some(row) = self.row_of_pitch(note.pitch) else {
                    continue;
                };
                if row < vis_first_row || row > vis_last_row {
                    continue;
                }
                let nr = note_rect(
                    note,
                    grid_rect,
                    px_per_tick,
                    self.row_height,
                    &self.visible_pitches,
                );
                if nr.right() < vis.left() || nr.left() > vis.right() {
                    continue;
                }
                let id = ui.scope_id().with(("piano_note", note.id));
                let note_response = ui.interact(
                    nr.intersect(vis),
                    id,
                    egui::Sense::focusable_noninteractive(),
                );
                note_has_focus |= note_response.has_focus();
                if note_response.gained_focus()
                    || ui.input(|input| {
                        input.has_accesskit_action_request(id, egui::accesskit::Action::Click)
                    })
                {
                    note_has_focus = true;
                    if !self.selected_notes.contains(&note.id) {
                        self.selected_notes.clear();
                        self.selected_notes.push(note.id);
                    }
                    self.show_note_editor = true;
                }
                let selected = self.selected_notes.contains(&note.id);
                note_response.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::Role::Button,
                        true,
                        selected,
                        format!(
                            "{} at tick {}, length {}, velocity {}",
                            pitch_name(note.pitch),
                            note.start_tick,
                            note.duration_ticks,
                            note.velocity
                        ),
                    )
                });
                ui.ctx().accesskit_node_builder(id, |node| {
                    node.add_action(egui::accesskit::Action::Click)
                });
                let out_of_bounds = note.start_tick >= editable_ticks;

                let vel_t = (f32::from(note.velocity) / 127.0).clamp(0.15, 1.0);
                let fill = if out_of_bounds {
                    egui::Color32::from_rgb(76, 82, 92)
                } else if selected {
                    note_accent.lerp_to_gamma(egui::Color32::WHITE, 0.55)
                } else {
                    theme::mix(note_accent.gamma_multiply(0.55), note_accent, vel_t)
                };

                if self.pitch_view_mode == PitchViewMode::DrumKit {
                    // Drum hits are diamonds centered on the start tick,
                    // colored by velocity; the bar rect above still hit-tests.
                    let center = egui::pos2(nr.left(), nr.center().y);
                    let half_w = 7.0;
                    let half_h = (self.row_height * 0.38).max(2.5);
                    painter.add(egui::Shape::convex_polygon(
                        vec![
                            egui::pos2(center.x, center.y - half_h),
                            egui::pos2(center.x + half_w, center.y),
                            egui::pos2(center.x, center.y + half_h),
                            egui::pos2(center.x - half_w, center.y),
                        ],
                        fill,
                        egui::Stroke::new(
                            if selected { 1.5 } else { 1.0 },
                            if selected {
                                egui::Color32::WHITE
                            } else {
                                egui::Color32::from_rgb(24, 58, 86)
                            },
                        ),
                    ));
                    if selected {
                        let grip_x = nr.right() - 3.0;
                        painter.line_segment(
                            [
                                egui::pos2(grip_x, nr.top() + 3.0),
                                egui::pos2(grip_x, nr.bottom() - 3.0),
                            ],
                            egui::Stroke::new(1.0, egui::Color32::from_rgb(24, 58, 86)),
                        );
                    }
                    continue;
                }

                if nr.height() < 5.0 {
                    painter.rect_filled(nr, 0.0, fill);
                    continue;
                }
                painter.rect_filled(nr, 2.5, fill);
                painter.rect_stroke(
                    nr,
                    2.5,
                    egui::Stroke::new(
                        if selected { 1.5 } else { 1.0 },
                        if selected {
                            egui::Color32::WHITE
                        } else {
                            egui::Color32::from_rgb(24, 58, 86)
                        },
                    ),
                    egui::StrokeKind::Inside,
                );
                if nr.height() >= 13.0 && nr.width() >= 26.0 {
                    painter
                        .with_clip_rect(nr.shrink2(egui::vec2(3.0, 0.0)).intersect(vis))
                        .text(
                            egui::pos2(nr.left() + 3.0, nr.center().y),
                            egui::Align2::LEFT_CENTER,
                            pitch_name_for_scale(note.pitch, self.scale),
                            egui::FontId::proportional(10.0),
                            theme::text_on(fill),
                        );
                }
                // Pitch-bend ribbon curving across the note when the clip
                // carries bends beyond a deadband (Feature 2).
                if has_bend {
                    let end_tick = note.start_tick + note.duration_ticks;
                    let bend_at = |tick: u64| {
                        bend_points
                            .iter()
                            .rev()
                            .find(|e| e.tick <= tick)
                            .map_or(0, |e| e.value)
                    };
                    let mut samples: Vec<(u64, i16)> =
                        vec![(note.start_tick, bend_at(note.start_tick))];
                    for e in &bend_points {
                        if e.tick > note.start_tick && e.tick < end_tick {
                            samples.push((e.tick, e.value));
                        }
                    }
                    samples.push((end_tick, bend_at(end_tick)));
                    if samples.iter().any(|&(_, b)| b.abs() > 120) {
                        let pts: Vec<egui::Pos2> = samples
                            .iter()
                            .map(|&(tick, bend)| {
                                let x = (nr.left()
                                    + ((tick - note.start_tick) as f32) * px_per_tick)
                                    .clamp(nr.left(), nr.right());
                                let y = (nr.center().y
                                    - (f32::from(bend) / 8192.0) * 2.0 * self.row_height)
                                    .clamp(nr.top() + 1.0, nr.bottom() - 1.0);
                                egui::pos2(x, y)
                            })
                            .collect();
                        painter.add(egui::Shape::line(
                            pts.clone(),
                            egui::Stroke::new(3.5, role::PLAYHEAD.gamma_multiply(0.35)),
                        ));
                        painter.add(egui::Shape::line(
                            pts,
                            egui::Stroke::new(1.5, role::PLAYHEAD),
                        ));
                    }
                }
                if selected {
                    let grip_x = nr.right() - 3.0;
                    painter.line_segment(
                        [
                            egui::pos2(grip_x, nr.top() + 3.0),
                            egui::pos2(grip_x, nr.bottom() - 3.0),
                        ],
                        egui::Stroke::new(1.0, egui::Color32::from_rgb(24, 58, 86)),
                    );
                }
            }
        }

        if let PianoDrag::Marquee {
            origin, current, ..
        } = &self.drag
        {
            let band = egui::Rect::from_two_pos(grid_rect.min + *origin, grid_rect.min + *current);
            painter.rect_filled(
                band,
                1.0,
                egui::Color32::from_rgba_unmultiplied(122, 224, 255, 28),
            );
            painter.rect_stroke(
                band,
                1.0,
                egui::Stroke::new(1.0, egui::Color32::from_rgb(122, 224, 255)),
                egui::StrokeKind::Inside,
            );
        }

        // Live playhead needle when inside clip range.
        let clip_end_abs = clip_start_tick.saturating_add(clip_length_ticks);
        if playhead_tick >= clip_start_tick && playhead_tick <= clip_end_abs {
            let local_tick = playhead_tick - clip_start_tick;
            let px = grid_rect.left() + (local_tick as f32) * px_per_tick;
            if px >= vis.left() && px <= vis.right() {
                painter.line_segment(
                    [egui::pos2(px, vis.top()), egui::pos2(px, vis.bottom())],
                    egui::Stroke::new(1.8, egui::Color32::from_rgb(110, 232, 255)),
                );
            }
        }
        note_has_focus
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_and_handle_pitch_gutter(
        &mut self,
        ui: &egui::Ui,
        track_id: u64,
        editor_focus: &mut EditorFocus,
        gutter_rect: egui::Rect,
        gutter_resp: &egui::Response,
        scroll_y: f32,
        drum_names: &[String],
        out: &mut PianoRollOutput,
    ) {
        let gp = ui.painter_at(gutter_rect);
        gp.rect_filled(gutter_rect, 0.0, egui::Color32::from_rgb(24, 28, 36));

        let grid_top = gutter_rect.top() - scroll_y;

        let pointer_down = gutter_resp.is_pointer_button_down_on()
            || (gutter_resp.dragged() && ui.input(|i| i.pointer.primary_down()));
        if pointer_down && let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
            focus_piano_roll(ui, editor_focus);
            self.flush_pending_click_audition(out);
            let pitch = y_to_pitch(grid_top, pos.y, self.row_height, &self.visible_pitches);
            match self.drag {
                PianoDrag::AuditioningKey {
                    track_id: prev_tid,
                    pitch: prev,
                } if prev_tid == track_id && prev == pitch => {}
                PianoDrag::AuditioningKey {
                    track_id: prev_tid,
                    pitch: prev,
                } => {
                    out.audition_events.push((prev_tid, false, prev, 0));
                    out.audition_events.push((track_id, true, pitch, 105));
                    self.drag = PianoDrag::AuditioningKey { track_id, pitch };
                }
                _ => {
                    out.audition_events.push((track_id, true, pitch, 105));
                    self.drag = PianoDrag::AuditioningKey { track_id, pitch };
                }
            }
        }

        let active_key = match self.drag {
            PianoDrag::AuditioningKey { pitch, .. }
            | PianoDrag::Creating { pitch, .. }
            | PianoDrag::Moving {
                auditioned_pitch: pitch,
                ..
            } => Some(pitch),
            _ => self.pending_click_audition.map(|(_, p, _)| p),
        };

        for (row, &pitch) in self.visible_pitches.iter().enumerate() {
            let y0 = grid_top + row as f32 * self.row_height;
            let y1 = y0 + self.row_height;
            if y1 < gutter_rect.top() || y0 > gutter_rect.bottom() {
                continue;
            }
            let key_rect = egui::Rect::from_min_max(
                egui::pos2(gutter_rect.left(), y0),
                egui::pos2(gutter_rect.right() - 1.0, y1),
            );
            let is_black = matches!(pitch % 12, 1 | 3 | 6 | 8 | 10);
            let is_active = active_key == Some(pitch);
            let mut fill = if is_active {
                theme::role::ACCENT
            } else if self.pitch_view_mode == PitchViewMode::DrumKit {
                egui::Color32::from_rgb(32, 38, 48)
            } else if is_black {
                egui::Color32::from_rgb(26, 31, 40)
            } else {
                egui::Color32::from_rgb(203, 210, 222)
            };
            if !is_active {
                let flash = self
                    .pitch_flash
                    .get(usize::from(pitch))
                    .copied()
                    .unwrap_or(0.0)
                    .clamp(0.0, 1.0);
                if flash > 0.0 {
                    fill = theme::mix(fill, theme::role::ACCENT, flash * 0.75);
                }
            }
            gp.rect_filled(key_rect, 1.0, fill);
            if self.pitch_view_mode == PitchViewMode::DrumKit {
                let rack_pad = pitch
                    .checked_sub(daw_plugins::RACK_BASE_KEY)
                    .filter(|pad| usize::from(*pad) < drum_names.len());
                let loaded = rack_pad
                    .and_then(|pad| drum_names.get(usize::from(pad)))
                    .filter(|name| !name.is_empty());
                let name = drum_pad_name(pitch);
                let label = if let Some(name) = loaded {
                    name.clone()
                } else if name.is_empty() {
                    pitch_name(pitch)
                } else {
                    name.to_owned()
                };
                gp.with_clip_rect(key_rect).text(
                    egui::pos2(key_rect.left() + 5.0, key_rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    label,
                    egui::FontId::proportional(11.0),
                    if is_active {
                        egui::Color32::WHITE
                    } else {
                        egui::Color32::from_rgb(203, 210, 222)
                    },
                );
            }
            gp.line_segment(
                [
                    egui::pos2(key_rect.left(), key_rect.bottom()),
                    egui::pos2(key_rect.right(), key_rect.bottom()),
                ],
                egui::Stroke::new(0.6, egui::Color32::from_rgb(66, 74, 88)),
            );
            if let Some((root, kind)) = self.scale
                && let Some(is_root) = scale_degree(pitch, root, kind)
            {
                let width = if is_root { 5.0 } else { 3.0 };
                gp.rect_filled(
                    egui::Rect::from_min_max(
                        key_rect.left_top(),
                        egui::pos2(key_rect.left() + width, key_rect.bottom()),
                    ),
                    0.0,
                    if is_root {
                        theme::role::ACCENT
                    } else {
                        theme::role::ACCENT.gamma_multiply(0.45)
                    },
                );
                // Scale-key dot on the bar (larger/brighter on the root).
                gp.circle_filled(
                    egui::pos2(key_rect.left() + width * 0.5, key_rect.center().y),
                    if is_root { 2.2 } else { 1.4 },
                    if is_root {
                        egui::Color32::WHITE
                    } else {
                        theme::palette::BG0
                    },
                );
            }
            // Only C octaves carry a badge (drawn below); other rows stay clean.
        }
        // Keep octave labels readable even when several pitch rows fit under one label.
        // DrumKit rows carry pad names instead of octave badges.
        if self.pitch_view_mode != PitchViewMode::DrumKit {
            for (row, &pitch) in self.visible_pitches.iter().enumerate() {
                if !pitch.is_multiple_of(12) {
                    continue;
                }
                let y = grid_top + row as f32 * self.row_height + self.row_height * 0.5;
                if y < gutter_rect.top()
                    || y > gutter_rect.bottom()
                    || self.row_height * 12.0 < 13.0
                {
                    continue;
                }
                let center = egui::pos2(gutter_rect.right() - 15.0, y);
                gp.rect_filled(
                    egui::Rect::from_center_size(center, egui::vec2(27.0, 13.0)),
                    2.0,
                    theme::palette::BG2,
                );
                gp.text(
                    center,
                    egui::Align2::CENTER_CENTER,
                    format!("C{}", pitch as i8 / 12 - 1),
                    egui::FontId::monospace(11.0),
                    theme::palette::TEXT,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_and_handle_velocity_lane(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        track_id: u64,
        clip_id: u64,
        editor_focus: &mut EditorFocus,
        vel_rect: egui::Rect,
        vel_resp: &egui::Response,
        scroll_x: f32,
        px_per_tick: f32,
        clip_length_ticks: u64,
        out: &mut PianoRollOutput,
    ) {
        let vp = ui.painter_at(vel_rect);
        vp.rect_filled(vel_rect, 2.0, egui::Color32::from_rgb(18, 22, 28));
        vp.rect_stroke(
            vel_rect,
            2.0,
            egui::Stroke::new(1.0, egui::Color32::from_rgb(42, 48, 60)),
            egui::StrokeKind::Inside,
        );

        let origin_x = vel_rect.left() - scroll_x;

        if vel_resp.drag_started() {
            self.handled_vel_press_as_drag = true;
            focus_piano_roll(ui, editor_focus);
            self.drag = match ui.input(|i| (i.modifiers.shift, i.pointer.press_origin())) {
                (true, Some(from)) => PianoDrag::VelocityLine { from, to: from },
                _ => PianoDrag::EditingVelocity,
            };
        }
        if let PianoDrag::VelocityLine { from, to } = &mut self.drag {
            if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                *to = egui::pos2(pos.x, pos.y.clamp(vel_rect.top(), vel_rect.bottom()));
            }
            if !ui.input(|i| i.pointer.primary_down()) {
                let (from, to) = (*from, *to);
                self.drag = PianoDrag::None;
                let ramp = velocity_ramp(
                    project
                        .clip(track_id, clip_id)
                        .map_or(&[][..], |c| &c.notes[..]),
                    &self.selected_notes,
                    origin_x,
                    px_per_tick,
                    vel_rect,
                    from,
                    to,
                );
                for (id, velocity) in ramp {
                    if project.set_note_velocity(track_id, clip_id, id, velocity) {
                        out.sequence_dirty = true;
                        out.discrete_edited = true;
                    }
                }
            }
        }
        let pure_vel_click = vel_resp.clicked() && !self.handled_vel_press_as_drag;
        if (pure_vel_click
            || (vel_resp.dragged() && matches!(self.drag, PianoDrag::EditingVelocity)))
            && let Some(pos) = vel_resp.interact_pointer_pos()
        {
            focus_piano_roll(ui, editor_focus);
            let norm =
                (1.0 - (pos.y - vel_rect.top()) / vel_rect.height().max(1.0)).clamp(0.0, 1.0);
            let target_vel = (norm * 126.0).round() as u8 + 1;

            if let Some(clip) = project.clip(track_id, clip_id) {
                let mut best: Option<(f32, u64)> = None;
                for n in &clip.notes {
                    let nx = origin_x + (n.start_tick as f32) * px_per_tick;
                    let dist = (nx - pos.x).abs();
                    if dist <= 14.0 && best.is_none_or(|(bd, _)| dist < bd) {
                        best = Some((dist, n.start_tick));
                    }
                }

                if let Some((_, target_tick)) = best {
                    let selected_at_tick: Vec<u64> = clip
                        .notes
                        .iter()
                        .filter(|n| {
                            n.start_tick == target_tick && self.selected_notes.contains(&n.id)
                        })
                        .map(|n| n.id)
                        .collect();
                    let ids_to_edit: Vec<u64> = if selected_at_tick.is_empty() {
                        clip.notes
                            .iter()
                            .filter(|n| n.start_tick == target_tick)
                            .map(|n| n.id)
                            .collect()
                    } else {
                        selected_at_tick
                    };

                    for nid in ids_to_edit {
                        if project.set_note_velocity(track_id, clip_id, nid, target_vel) {
                            out.sequence_dirty = true;
                            if pure_vel_click {
                                out.discrete_edited = true;
                            }
                        }
                    }
                }
            }
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            self.handled_vel_press_as_drag = false;
        }

        let accent = project
            .track(track_id)
            .map_or(theme::role::ACCENT_HOVER, crate::track_accent_color);
        if let Some(clip) = project.clip(track_id, clip_id) {
            for note in &clip.notes {
                let x = origin_x + (note.start_tick as f32) * px_per_tick;
                if x < vel_rect.left() - 8.0 || x > vel_rect.right() + 8.0 {
                    continue;
                }
                let norm = f32::from(note.velocity.clamp(1, 127)) / 127.0;
                let top_y = vel_rect.bottom() - 4.0 - norm * (vel_rect.height() - 10.0);
                let selected = self.selected_notes.contains(&note.id);
                let out_of_bounds = note.start_tick >= clip_length_ticks;
                let color = if out_of_bounds {
                    egui::Color32::from_rgb(80, 86, 96)
                } else if selected {
                    accent.lerp_to_gamma(egui::Color32::WHITE, 0.55)
                } else {
                    accent
                };

                vp.line_segment(
                    [egui::pos2(x, vel_rect.bottom() - 2.0), egui::pos2(x, top_y)],
                    egui::Stroke::new(2.0, color),
                );
                vp.circle_filled(egui::pos2(x, top_y), 3.5, color);
            }
        }
        if let PianoDrag::VelocityLine { from, to } = self.drag {
            vp.line_segment([from, to], egui::Stroke::new(2.0, egui::Color32::WHITE));
            for point in [from, to] {
                vp.circle_filled(point, 3.0, egui::Color32::WHITE);
            }
        }
    }

    /// Editable controller lane: sustain steps, mod/expression breakpoints, or
    /// a bipolar pitch-bend curve. Click empty lane to add a point, drag a
    /// point to move it, right-click a point to delete it.
    #[allow(clippy::too_many_arguments)]
    fn paint_and_handle_controller_lane(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        track_id: u64,
        clip_id: u64,
        editor_focus: &mut EditorFocus,
        lane_rect: egui::Rect,
        lane_resp: &egui::Response,
        scroll_x: f32,
        px_per_tick: f32,
        snap_step: u64,
        out: &mut PianoRollOutput,
    ) {
        let lane = self.controller_lane;
        let Some(kind) = lane.kind() else {
            return;
        };
        let vp = ui.painter_at(lane_rect);
        vp.rect_filled(lane_rect, 2.0, egui::Color32::from_rgb(18, 22, 28));
        vp.rect_stroke(
            lane_rect,
            2.0,
            egui::Stroke::new(1.0, egui::Color32::from_rgb(42, 48, 60)),
            egui::StrokeKind::Inside,
        );

        let origin_x = lane_rect.left() - scroll_x;
        let y_of = |value: i16| {
            lane_rect.bottom()
                - 4.0
                - lane.fraction_of(value) * (lane_rect.height() - 10.0).max(1.0)
        };
        let value_at = |pos: egui::Pos2| {
            let fraction =
                (lane_rect.bottom() - 4.0 - pos.y) / (lane_rect.height() - 10.0).max(1.0);
            lane.value_at_fraction(fraction)
        };
        let tick_at =
            |pos: egui::Pos2| snap_tick_floor(x_to_tick(origin_x, pos.x, px_per_tick), snap_step);
        let x_of = |tick: u64| origin_x + tick as f32 * px_per_tick;
        let nearest_point = |project: &Project, pos: egui::Pos2| -> Option<u64> {
            let clip = project.clip(track_id, clip_id)?;
            clip.control_events
                .iter()
                .filter(|p| p.kind == kind)
                .map(|p| ((x_of(p.tick) - pos.x).abs(), p.id))
                .filter(|(dist, _)| *dist <= 10.0)
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, id)| id)
        };

        // `drag_started` misses pure clicks (press+release without moving),
        // so pressed-or-clicked both count as a press, mirroring the velocity lane.
        let press_pos = if lane_resp.drag_started()
            || (lane_resp.clicked() && !matches!(self.drag, PianoDrag::EditingController { .. }))
        {
            lane_resp.interact_pointer_pos()
        } else {
            None
        };
        if let Some(pos) = press_pos {
            focus_piano_roll(ui, editor_focus);
            let smooth_lane = matches!(
                lane,
                ControllerLane::ModWheel | ControllerLane::PitchBend | ControllerLane::Expression
            );
            if smooth_lane && ui.input(|i| i.modifiers.shift) {
                self.drag = PianoDrag::ControllerRamp { from: pos, to: pos };
            } else if let Some(point_id) = nearest_point(project, pos) {
                self.drag = PianoDrag::EditingController { point_id };
            } else if let Some(point_id) =
                project.add_control_point(track_id, clip_id, kind, tick_at(pos), value_at(pos))
            {
                self.drag = PianoDrag::EditingController { point_id };
                out.sequence_dirty = true;
                out.discrete_edited = true;
            }
        }
        if let PianoDrag::ControllerRamp { from, to } = &mut self.drag {
            if let Some(pos) = lane_resp.interact_pointer_pos() {
                *to = pos;
            }
            if ui.input(|i| i.pointer.primary_down()) {
                // Live preview of the ramp being drawn.
                vp.line_segment([*from, *to], egui::Stroke::new(2.0, egui::Color32::WHITE));
                for point in [*from, *to] {
                    vp.circle_filled(point, 3.0, egui::Color32::WHITE);
                }
            }
            if !ui.input(|i| i.pointer.primary_down()) {
                let (from, to) = (*from, *to);
                self.drag = PianoDrag::None;
                let (t0, t1) = (tick_at(from), tick_at(to));
                let (v0, v1) = (value_at(from), value_at(to));
                let (lo, hi) = (t0.min(t1), t0.max(t1));
                // Minimum 30-tick spacing: with GridDivision::Off the snap
                // step is 1 tick and per-tick inserts would freeze the UI
                // on long drags. Batch-insert, then sort once.
                let step = snap_step.max(30);
                let doomed: Vec<u64> = project
                    .clip(track_id, clip_id)
                    .map(|clip| {
                        clip.control_events
                            .iter()
                            .filter(|p| p.kind == kind && p.tick >= lo && p.tick <= hi)
                            .map(|p| p.id)
                            .collect()
                    })
                    .unwrap_or_default();
                if !doomed.is_empty() {
                    project.delete_control_points(track_id, clip_id, &doomed);
                }
                let mut batch: Vec<daw_core::MidiControlPoint> = Vec::new();
                let mut tick = lo;
                loop {
                    let frac = if hi > lo {
                        (tick - lo) as f32 / (hi - lo) as f32
                    } else {
                        0.0
                    };
                    let value = if t0 <= t1 {
                        v0 + ((v1 - v0) as f32 * frac) as i16
                    } else {
                        // Right-to-left: frac runs lo(=t1) -> hi(=t0), so
                        // the value travels v1 -> v0 along it.
                        v1 + ((v0 - v1) as f32 * frac) as i16
                    };
                    batch.push(daw_core::MidiControlPoint {
                        id: project.allocate_id(),
                        tick,
                        kind,
                        value: kind.clamp_value(value),
                    });
                    if tick >= hi {
                        break;
                    }
                    tick = (tick + step).min(hi);
                }
                let inserted = batch.len();
                if let Some(clip) = project.clip_mut(track_id, clip_id) {
                    clip.control_events.extend(batch);
                    clip.control_events
                        .sort_by_key(|p| (p.tick, p.kind.order_key()));
                }
                if inserted > 0 || !doomed.is_empty() {
                    out.sequence_dirty = true;
                    out.discrete_edited = true;
                }
            }
        }
        if lane_resp.secondary_clicked()
            && let Some(pos) = lane_resp.interact_pointer_pos()
            && let Some(point_id) = nearest_point(project, pos)
            && project.delete_control_points(track_id, clip_id, &[point_id]) > 0
        {
            out.sequence_dirty = true;
            out.discrete_edited = true;
        }
        if matches!(self.drag, PianoDrag::EditingController { .. })
            && lane_resp.dragged()
            && let Some(pos) = lane_resp.interact_pointer_pos()
            && let PianoDrag::EditingController { point_id } = self.drag
            && project.move_control_point(track_id, clip_id, point_id, tick_at(pos), value_at(pos))
        {
            out.sequence_dirty = true;
            out.gesture_active = true;
        }

        let accent = project
            .track(track_id)
            .map_or(theme::role::ACCENT_HOVER, crate::track_accent_color);
        if lane == ControllerLane::PitchBend {
            // Center-zero line.
            let center_y = y_of(0);
            vp.line_segment(
                [
                    egui::pos2(lane_rect.left(), center_y),
                    egui::pos2(lane_rect.right(), center_y),
                ],
                egui::Stroke::new(1.0, egui::Color32::from_rgb(64, 72, 86)),
            );
        }
        if let Some(clip) = project.clip(track_id, clip_id) {
            let points: Vec<&daw_core::MidiControlPoint> = clip
                .control_events
                .iter()
                .filter(|p| p.kind == kind)
                .collect();
            // Sustain draws step blocks; smooth lanes (mod wheel, pitch bend,
            // expression) draw diagonal linear ramps between points.
            let smooth_lane = matches!(
                lane,
                ControllerLane::ModWheel | ControllerLane::PitchBend | ControllerLane::Expression
            );
            for pair in points.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                let (ax, bx, ay) = (x_of(a.tick), x_of(b.tick), y_of(a.value));
                if bx < lane_rect.left() - 8.0 || ax > lane_rect.right() + 8.0 {
                    continue;
                }
                if smooth_lane {
                    let by = y_of(b.value);
                    vp.line_segment(
                        [egui::pos2(ax, ay), egui::pos2(bx.max(ax), by)],
                        egui::Stroke::new(1.5, accent.gamma_multiply(0.55)),
                    );
                } else {
                    vp.line_segment(
                        [egui::pos2(ax, ay), egui::pos2(bx.max(ax), ay)],
                        egui::Stroke::new(1.5, accent.gamma_multiply(0.55)),
                    );
                }
            }
            let baseline = if lane == ControllerLane::PitchBend {
                y_of(0)
            } else {
                lane_rect.bottom() - 2.0
            };
            for point in points {
                let x = x_of(point.tick);
                if x < lane_rect.left() - 8.0 || x > lane_rect.right() + 8.0 {
                    continue;
                }
                let y = y_of(point.value);
                let grabbed = matches!(
                    self.drag,
                    PianoDrag::EditingController { point_id } if point_id == point.id
                );
                let color = if grabbed {
                    accent.lerp_to_gamma(egui::Color32::WHITE, 0.55)
                } else {
                    accent
                };
                vp.line_segment(
                    [egui::pos2(x, baseline), egui::pos2(x, y)],
                    egui::Stroke::new(2.0, color),
                );
                vp.circle_filled(egui::pos2(x, y), 3.5, color);
            }
        }
    }
}

/// Gives the piano roll exclusive shortcut focus and clears any lingering widget text focus
/// (e.g. from a `TextEdit`, `DragValue`, or timeline clip before a marquee drag).
fn focus_piano_roll(ui: &egui::Ui, editor_focus: &mut EditorFocus) {
    *editor_focus = EditorFocus::PianoRoll;
    ui.ctx().memory_mut(|m| m.stop_text_input());
}

/// Seconds the pointer must rest on a note before its name and velocity appear.
const NOTE_TIP_DELAY: f32 = 0.35;

/// New velocities for a ramp drawn in the velocity lane from `from` to `to` (screen points).
/// Only selected notes change when any selected note lies under the ramp.
fn velocity_ramp(
    notes: &[MidiNote],
    selected: &[u64],
    origin_x: f32,
    px_per_tick: f32,
    lane: egui::Rect,
    from: egui::Pos2,
    to: egui::Pos2,
) -> Vec<(u64, u8)> {
    let (a, b) = if from.x <= to.x {
        (from, to)
    } else {
        (to, from)
    };
    let x_of = |note: &MidiNote| origin_x + note.start_tick as f32 * px_per_tick;
    let under: Vec<&MidiNote> = notes
        .iter()
        .filter(|note| (a.x - 0.5..=b.x + 0.5).contains(&x_of(note)))
        .collect();
    let only_selected = under.iter().any(|note| selected.contains(&note.id));
    under
        .into_iter()
        .filter(|note| !only_selected || selected.contains(&note.id))
        .map(|note| {
            let t = if b.x - a.x < 1.0 {
                1.0
            } else {
                ((x_of(note) - a.x) / (b.x - a.x)).clamp(0.0, 1.0)
            };
            let y = a.y + (b.y - a.y) * t;
            let norm = (1.0 - (y - lane.top()) / lane.height().max(1.0)).clamp(0.0, 1.0);
            (note.id, (norm * 126.0).round() as u8 + 1)
        })
        .collect()
}

/// Draws notes of every other clip that overlaps the open clip's visible span as faint
/// outlines in their track colors.
#[allow(clippy::too_many_arguments)]
fn paint_ghost_notes(
    painter: &egui::Painter,
    project: &Project,
    (track_id, clip_id): (u64, u64),
    grid_rect: egui::Rect,
    vis: egui::Rect,
    px_per_tick: f32,
    row_height: f32,
    visible: &[u8],
    clip_start_tick: u64,
    display_ticks: u64,
) {
    let window_end = clip_start_tick.saturating_add(display_ticks);
    let x_at = |tick: u64| grid_rect.left() + (tick as f32 - clip_start_tick as f32) * px_per_tick;
    for track in &project.tracks {
        if track.is_frozen() {
            continue;
        }
        let color = crate::track_accent_color(track);
        for clip in &track.clips {
            if clip.muted {
                continue;
            }
            let clip_end = clip.start_tick.saturating_add(clip.length_ticks);
            if (track.id == track_id && clip.id == clip_id)
                || clip_end <= clip_start_tick
                || clip.start_tick >= window_end
            {
                continue;
            }
            for (note, occ_start, occ_end) in clip.effective_note_occurrences() {
                let start = clip.start_tick.saturating_add(occ_start);
                let end = clip.start_tick.saturating_add(occ_end).min(clip_end);
                if end <= clip_start_tick || start >= window_end {
                    continue;
                }
                let Some(row) = visible.iter().position(|&p| p == note.pitch) else {
                    continue;
                };
                let y0 = grid_rect.top() + row as f32 * row_height;
                let rect = egui::Rect::from_min_max(
                    egui::pos2(x_at(start).max(grid_rect.left()), y0 + 1.0),
                    egui::pos2(
                        x_at(end).max(x_at(start) + 4.0),
                        y0 + (row_height - 1.0).max(row_height * 0.8),
                    ),
                );
                if !rect.intersects(vis) {
                    continue;
                }
                painter.rect_filled(rect, 2.0, color.gamma_multiply(0.14));
                painter.rect_stroke(
                    rect,
                    2.0,
                    egui::Stroke::new(1.0, color.gamma_multiply(0.6)),
                    egui::StrokeKind::Inside,
                );
            }
        }
    }
}

const HUMANIZE_TIMING_TICKS: u64 = 20;
const HUMANIZE_VELOCITY: u8 = 8;

/// A note-editing command from the keyboard or the Notes menu.
enum NoteAction {
    SelectAll,
    Copy,
    Cut,
    Delete,
    Duplicate,
    /// Snap note starts to the grid (selected notes, or the whole clip when none are selected).
    Quantize,
    /// Stretch each note to the next one so the line plays without gaps.
    Legato,
    /// Nudge timing and velocity slightly so the part sounds less mechanical.
    Humanize,
    /// Split long notes into grid-step slices (Ctrl+U).
    Chop,
    /// Strum chords down / up.
    StrumDown,
    StrumUp,
    /// Double / half speed about the earliest targeted note.
    DoubleSpeed,
    HalfSpeed,
    /// Mirror positions within their span.
    Reverse,
    /// Mirror pitches about the selection midpoint.
    Invert,
    Paste(ClipboardItem),
}

/// Clip-local paste position: the snapped playhead when it is inside the clip, else the clip start.
fn paste_anchor(playhead: u64, clip_start: u64, clip_length: u64, snap_step: u64) -> u64 {
    playhead
        .checked_sub(clip_start)
        .filter(|&local| local < clip_length)
        .map_or(0, |local| snap_tick_floor(local, snap_step))
}

fn paint_piano_ruler(
    ui: &egui::Ui,
    ruler: egui::Rect,
    viewport: egui::Rect,
    scroll_x: f32,
    px_per_tick: f32,
    ticks_per_bar: u64,
    // Loop range in clip-local ticks (may start before the clip).
    loop_band: Option<(f32, f32)>,
) {
    if !viewport.is_positive() {
        return;
    }
    let ruler = egui::Rect::from_min_max(
        egui::pos2(viewport.left(), ruler.top()),
        egui::pos2(viewport.right(), ruler.bottom()),
    );
    let painter = ui.painter_at(ruler);
    painter.rect_filled(ruler, 3.0, egui::Color32::from_rgb(30, 38, 50));
    if let Some((start, end)) = loop_band {
        let x0 = ruler.left() + start * px_per_tick - scroll_x;
        let x1 = ruler.left() + end * px_per_tick - scroll_x;
        painter.rect_filled(
            egui::Rect::from_x_y_ranges(x0..=x1, ruler.y_range()),
            0.0,
            egui::Color32::from_rgba_unmultiplied(250, 194, 72, 42),
        );
        painter.line_segment(
            [
                egui::pos2(x0, ruler.top() + 1.0),
                egui::pos2(x1, ruler.top() + 1.0),
            ],
            egui::Stroke::new(3.0, egui::Color32::from_rgb(250, 194, 72)),
        );
        for x in [x0, x1] {
            painter.vline(
                x,
                ruler.y_range(),
                egui::Stroke::new(2.0, theme::role::LOOP),
            );
        }
    }
    let left_tick = (scroll_x / px_per_tick) as u64;
    let right_tick = ((scroll_x + ruler.width()) / px_per_tick).ceil() as u64;
    let label_step = (36.0 / (ticks_per_bar as f32 * px_per_tick))
        .ceil()
        .max(1.0) as u64;
    let bar_ticks = ticks_per_bar.saturating_mul(label_step);
    let first = left_tick.div_ceil(bar_ticks).saturating_mul(bar_ticks);
    for tick in (first..=right_tick).step_by(bar_ticks as usize) {
        let x = ruler.left() + tick as f32 * px_per_tick - scroll_x;
        painter.text(
            egui::pos2(x + 4.0, ruler.center().y),
            egui::Align2::LEFT_CENTER,
            (tick / ticks_per_bar + 1).to_string(),
            egui::FontId::monospace(11.0),
            egui::Color32::from_rgb(193, 212, 231),
        );
        painter.vline(
            x,
            ruler.y_range(),
            egui::Stroke::new(1.0, egui::Color32::from_rgb(106, 121, 145)),
        );
    }
}

/// Next velocity in the drum-mode Shift+click cycle `61 → 104 → 125 → 61`
/// (a velocity below a step advances to that step).
fn cycle_drum_velocity(velocity: u8) -> u8 {
    if velocity < 61 {
        61
    } else if velocity < 104 {
        104
    } else if velocity < 125 {
        125
    } else {
        61
    }
}

/// Mean pitch of a clip's notes (`None` when empty) — the auto-center target.
fn mean_pitch(notes: &[daw_core::MidiNote]) -> Option<f32> {
    if notes.is_empty() {
        return None;
    }
    let total: u32 = notes.iter().map(|note| u32::from(note.pitch)).sum();
    Some(total as f32 / notes.len() as f32)
}

/// Visible-row scroll target (row index + 0.5) centring on the notes' mean
/// pitch (C4 when empty). The mean is constrained to the nearest *visible*
/// pitch unconditionally — unlike `constrain_visible_pitch`, which only
/// applies under Scale Lock — so folded views (FoldUsed/FoldScale/DrumKit)
/// never target `pitch_row`'s invisible-pitch fallback past the canvas.
fn center_scroll_row(notes: &[daw_core::MidiNote], visible: &[u8]) -> f32 {
    if visible.is_empty() {
        return 0.5;
    }
    let target = mean_pitch(notes).map_or(60, |mean| mean.round().clamp(0.0, 127.0) as u8);
    let target = constrain_to_visible(target, visible);
    pitch_row(target, visible) as f32 + 0.5
}

/// Whether a scale reads conventionally with flats (minor-family scales).
fn scale_uses_flats(kind: ScaleKind) -> bool {
    matches!(
        kind,
        ScaleKind::NaturalMinor | ScaleKind::HarmonicMinor | ScaleKind::MinorPentatonic
    )
}

/// Pitch name honouring the highlighted scale's conventional spelling:
/// flat names (`B♭`, `E♭`, `A♭`, `D♭`, `G♭`) for flat/minor scales, sharps
/// otherwise. Both spellings parse back via [`parse_pitch_name`].
fn pitch_name_for_scale(pitch: u8, scale: Option<(u8, ScaleKind)>) -> String {
    const SHARP_NAMES: [&str; 12] = [
        "C", "C♯", "D", "D♯", "E", "F", "F♯", "G", "G♯", "A", "A♯", "B",
    ];
    const FLAT_NAMES: [&str; 12] = [
        "C", "D♭", "D", "E♭", "E", "F", "G♭", "G", "A♭", "A", "B♭", "B",
    ];
    let names = match scale {
        Some((_, kind)) if scale_uses_flats(kind) => FLAT_NAMES,
        _ => SHARP_NAMES,
    };
    format!(
        "{}{}",
        names[usize::from(pitch % 12)],
        i16::from(pitch / 12) - 1
    )
}

fn pitch_name(pitch: u8) -> String {
    const NAMES: [&str; 12] = [
        "C", "C♯", "D", "D♯", "E", "F", "F♯", "G", "G♯", "A", "A♯", "B",
    ];
    format!(
        "{}{}",
        NAMES[usize::from(pitch % 12)],
        i16::from(pitch / 12) - 1
    )
}

fn parse_pitch_name(input: &str) -> Option<u8> {
    let trimmed = input.trim();
    if let Ok(midi) = trimmed.parse::<u8>() {
        return (midi <= 127).then_some(midi);
    }
    let mut chars = trimmed.chars();
    let letter = chars.next()?.to_ascii_uppercase();
    let base: i16 = match letter {
        'C' => 0,
        'D' => 2,
        'E' => 4,
        'F' => 5,
        'G' => 7,
        'A' => 9,
        'B' => 11,
        _ => return None,
    };
    let rest = chars.as_str();
    let (accidental, octave_str) =
        if let Some(r) = rest.strip_prefix('#').or_else(|| rest.strip_prefix('♯')) {
            (1_i16, r)
        } else if let Some(r) = rest.strip_prefix('b').or_else(|| rest.strip_prefix('♭')) {
            (-1_i16, r)
        } else {
            (0_i16, rest)
        };
    let octave: i16 = octave_str.trim().parse().ok()?;
    let midi = (octave + 1) * 12 + base + accidental;
    (0..=127).contains(&midi).then_some(midi as u8)
}

/// Row index of `pitch` within `visible` (descending). Invisible pitches fall
/// back to their piano-roll row so scroll targets stay sane.
fn pitch_row(pitch: u8, visible: &[u8]) -> usize {
    let pitch = pitch.clamp(MIN_PITCH, MAX_PITCH);
    visible
        .iter()
        .position(|&p| p == pitch)
        .unwrap_or_else(|| usize::from(MAX_PITCH - pitch))
}

/// Row containing `y` (0 = `visible[0]` at the top), clamped to `row_count`.
fn y_to_row(grid_top: f32, y: f32, row_height: f32, row_count: usize) -> usize {
    if row_count == 0 {
        return 0;
    }
    ((y - grid_top) / row_height.max(f32::EPSILON))
        .floor()
        .clamp(0.0, (row_count - 1) as f32) as usize
}

fn pitch_to_y(grid_top: f32, pitch: u8, row_height: f32, visible: &[u8]) -> f32 {
    grid_top + pitch_row(pitch, visible) as f32 * row_height
}

fn y_to_pitch(grid_top: f32, y: f32, row_height: f32, visible: &[u8]) -> u8 {
    if visible.is_empty() {
        return 60;
    }
    visible[y_to_row(grid_top, y, row_height, visible.len())]
}

fn x_to_tick(grid_left: f32, x: f32, px_per_tick: f32) -> u64 {
    ((x - grid_left).max(0.0) / px_per_tick.max(1e-4)).round() as u64
}

fn note_rect(
    note: &MidiNote,
    grid_rect: egui::Rect,
    px_per_tick: f32,
    row_height: f32,
    visible: &[u8],
) -> egui::Rect {
    let x0 = grid_rect.left() + (note.start_tick as f32) * px_per_tick;
    let w = ((note.duration_ticks as f32) * px_per_tick).max(6.0);
    let y0 = pitch_to_y(grid_rect.top(), note.pitch, row_height, visible);
    egui::Rect::from_min_max(
        egui::pos2(x0, y0 + 1.0),
        egui::pos2(x0 + w, y0 + (row_height - 1.0).max(row_height * 0.8)),
    )
}

fn find_note_hit<'a>(
    notes: &'a [MidiNote],
    grid_rect: egui::Rect,
    px_per_tick: f32,
    row_height: f32,
    visible: &[u8],
    drum_kit: bool,
    pos: egui::Pos2,
) -> Option<(&'a MidiNote, bool)> {
    // Drum-kit rows are short-stroked: widen the hitbox on the left in
    // DrumKit mode so notes are grabbable at their head. The caller passes
    // the view mode explicitly (pitch-list equality misfires).
    for note in notes.iter().rev() {
        if note.pitch > MAX_PITCH || !visible.contains(&note.pitch) {
            continue;
        }
        let nr = note_rect(note, grid_rect, px_per_tick, row_height, visible);
        let hit_rect = if drum_kit {
            egui::Rect::from_min_max(
                egui::pos2((nr.left() - 6.0).max(grid_rect.left()), nr.top()),
                nr.max,
            )
        } else {
            nr
        };
        if hit_rect.contains(pos) {
            let handle_w = (nr.width() * 0.35).clamp(3.0, 8.0);
            let is_resize = pos.x >= nr.right() - handle_w;
            return Some((note, is_resize));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DawApp, SelectedClip};

    struct Editor {
        ctx: egui::Context,
        view: PianoRollView,
        project: Project,
        track: u64,
        clip: u64,
    }

    impl Editor {
        fn new() -> Self {
            let mut project = crate::blank_project();
            let track = project.tracks[0].id;
            let clip = &mut project.tracks[0].clips[0];
            clip.length_ticks = 3840;
            let clip = clip.id;
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            Self {
                ctx,
                view: PianoRollView::default(),
                project,
                track,
                clip,
            }
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> (PianoRollOutput, egui::FullOutput) {
            self.frame_at_height(events, 460.0)
        }

        fn frame_at_height(
            &mut self,
            events: Vec<egui::Event>,
            height: f32,
        ) -> (PianoRollOutput, egui::FullOutput) {
            let mut response = Default::default();
            let mut frame = self.ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(850.0, height),
                    )),
                    focused: true,
                    events,
                    ..Default::default()
                },
                |ui| {
                    response = self.view.ui(
                        ui,
                        &mut self.project,
                        Some(self.track),
                        Some(self.clip),
                        &mut EditorFocus::PianoRoll,
                        0,
                    )
                },
            );
            frame.textures_delta.clear();
            (response, frame)
        }

        fn click(&mut self, pos: egui::Pos2) -> PianoRollOutput {
            self.frame(vec![egui::Event::PointerMoved(pos)]);
            let input = |pressed| {
                vec![egui::Event::PointerButton {
                    pos,
                    pressed,
                    button: egui::PointerButton::Primary,
                    modifiers: egui::Modifiers::NONE,
                }]
            };
            self.frame(input(true));
            self.frame(input(false)).0
        }

        fn double_click(&mut self, pos: egui::Pos2) -> PianoRollOutput {
            self.click(pos);
            self.click(pos)
        }
    }

    #[test]
    fn opening_or_resizing_a_clip_frames_both_extreme_notes() {
        let mut editor = Editor::new();
        for pitch in [24, 96] {
            editor
                .project
                .add_note(editor.track, editor.clip, pitch, 100, 0, 240)
                .unwrap();
        }
        for height in [460.0, 320.0] {
            editor.frame_at_height(vec![], height);
            let (viewport, offset) = editor.view.last_viewport.unwrap();
            let row = editor.view.row_height;
            let top = pitch_to_y(0.0, 96, row, &editor.view.visible_pitches) - offset.y;
            let bottom = pitch_to_y(0.0, 24, row, &editor.view.visible_pitches) + row - offset.y;
            assert!(
                top >= row - 1.0 && bottom <= viewport.height() - row + 1.0,
                "visible height {}, note bounds {top}..{bottom}, row {row}",
                viewport.height()
            );
        }
        let (viewport, _) = editor.view.last_viewport.unwrap();
        editor.click(viewport.center());
        assert!(editor.view.fitted_height.is_none());
    }

    #[test]
    fn erase_tool_deletes_the_clicked_note_as_one_edit_and_keys_switch_tools() {
        let mut editor = Editor::new();
        editor.frame(vec![]);
        let pos = egui::pos2(112.0, 160.0);
        // In Edit, creation takes a double-click (a plain click only deselects).
        editor.double_click(pos);
        assert_eq!(editor.project.tracks[0].clips[0].notes.len(), 1);

        let key = |key| {
            vec![
                egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: false,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };
        editor.frame(key(egui::Key::Num3));
        assert_eq!(editor.view.tool, NoteTool::Erase);
        let released = editor.click(pos);
        assert!(released.discrete_edited);
        assert!(editor.project.tracks[0].clips[0].notes.is_empty());
        // Clicking empty grid with the eraser draws nothing.
        let released = editor.click(pos);
        assert!(!released.discrete_edited);
        assert!(editor.project.tracks[0].clips[0].notes.is_empty());

        editor.frame(key(egui::Key::Num2));
        assert_eq!(editor.view.tool, NoteTool::Draw);
        editor.frame(key(egui::Key::Num1));
        assert_eq!(editor.view.tool, NoteTool::Edit);
    }

    #[test]
    fn scale_degrees_mark_roots_and_skip_outside_notes() {
        // D Dorian: D E F G A B C.
        assert_eq!(scale_degree(62, 2, ScaleKind::Dorian), Some(true));
        assert_eq!(scale_degree(65, 2, ScaleKind::Dorian), Some(false));
        assert_eq!(scale_degree(66, 2, ScaleKind::Dorian), None);
        assert_eq!(scale_degree(0, 0, ScaleKind::Major), Some(true));
        assert_eq!(scale_degree(127, 0, ScaleKind::Major), Some(false)); // G9
        assert_eq!(scale_degree(61, 9, ScaleKind::MinorPentatonic), None); // C# in A minor pent.
    }

    #[test]
    fn chord_pitches_for_every_quality_from_c() {
        let cases: [(ChordKind, &[u8]); 9] = [
            (ChordKind::Major, &[60, 64, 67]),
            (ChordKind::Minor, &[60, 63, 67]),
            (ChordKind::Major7, &[60, 64, 67, 71]),
            (ChordKind::Minor7, &[60, 63, 67, 70]),
            (ChordKind::Dominant7, &[60, 64, 67, 70]),
            (ChordKind::CustomDim, &[60, 63, 66]),
            (ChordKind::Augmented, &[60, 64, 68]),
            (ChordKind::Sus4, &[60, 65, 67]),
            (ChordKind::Sus2, &[60, 62, 67]),
        ];
        for (kind, expected) in cases {
            assert_eq!(chord_pitches(0, kind), expected, "{kind:?} from C");
            assert_eq!(
                &chord_pitches(0, kind)[..],
                kind.intervals()
                    .iter()
                    .map(|interval| 60 + interval)
                    .collect::<Vec<u8>>(),
                "{kind:?} intervals from C"
            );
        }
        assert_eq!(ChordKind::CustomDim.label(), "Diminished");
    }

    #[test]
    fn chord_pitches_wrap_root_pitch_classes() {
        // B major = B, D#, F# (pitch classes 11, 3, 6).
        let pitches = chord_pitches(11, ChordKind::Major);
        assert_eq!(pitches, vec![71, 75, 78]);
        assert_eq!(
            pitches.iter().map(|p| p % 12).collect::<Vec<u8>>(),
            vec![11, 3, 6]
        );
        // Root pitch classes are normalized modulo 12.
        assert_eq!(
            chord_pitches(12, ChordKind::Major),
            chord_pitches(0, ChordKind::Major)
        );
        assert_eq!(chord_pitches(23, ChordKind::Major), pitches);
    }

    #[test]
    fn chord_pitches_are_in_range_and_strictly_ascending() {
        for root in 0..24u8 {
            for kind in ChordKind::ALL {
                let pitches = chord_pitches(root, kind);
                assert_eq!(
                    pitches.len(),
                    kind.intervals().len(),
                    "{kind:?} root {root}"
                );
                assert!(
                    pitches.iter().all(|&p| (0..=127).contains(&p)),
                    "{kind:?} root {root}: {pitches:?}"
                );
                assert!(
                    pitches.windows(2).all(|pair| pair[0] < pair[1]),
                    "{kind:?} root {root} not strictly ascending: {pitches:?}"
                );
            }
        }
    }

    #[test]
    fn insert_chord_creates_notes_with_expected_pitches_and_duration() {
        let mut editor = Editor::new();
        let ids = insert_chord(
            &mut editor.project,
            editor.track,
            editor.clip,
            0,
            ChordKind::Major,
            480,
            960,
        );
        assert_eq!(ids.len(), 3);
        let clip = editor.project.clip(editor.track, editor.clip).unwrap();
        assert_eq!(clip.notes.len(), 3);
        assert_eq!(
            clip.notes.iter().map(|n| n.pitch).collect::<Vec<u8>>(),
            vec![60, 64, 67]
        );
        assert_eq!(clip.notes.iter().map(|n| n.id).collect::<Vec<u64>>(), ids);
        for note in &clip.notes {
            assert_eq!(note.start_tick, 480);
            assert_eq!(note.duration_ticks, 960);
            assert_eq!(note.velocity, 100);
        }
    }

    #[test]
    fn insert_chord_truncates_duration_at_clip_end() {
        let mut editor = Editor::new();
        // Clip is 3840 ticks; a bar starting 240 ticks before the end keeps 240.
        let ids = insert_chord(
            &mut editor.project,
            editor.track,
            editor.clip,
            0,
            ChordKind::Minor7,
            3_600,
            1_920,
        );
        assert_eq!(ids.len(), 4);
        let clip = editor.project.clip(editor.track, editor.clip).unwrap();
        assert_eq!(clip.notes.len(), 4);
        for note in &clip.notes {
            assert_eq!(note.start_tick, 3_600);
            assert_eq!(note.duration_ticks, 240);
        }
    }

    #[test]
    fn insert_chord_on_looped_clip_clamps_to_the_loop_cycle() {
        // A looped clip (3840 ticks, 1920-tick cycle) edits only its
        // first cycle: notes must truncate at the cycle end and never
        // be created in the repeat zone.
        let mut editor = Editor::new();
        {
            let clip = editor.project.clip_mut(editor.track, editor.clip).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(1_920);
        }
        assert_eq!(
            editable_clip_ticks(editor.project.clip(editor.track, editor.clip).unwrap()),
            1_920
        );
        let ids = insert_chord(
            &mut editor.project,
            editor.track,
            editor.clip,
            0,
            ChordKind::Major,
            1_800,
            960,
        );
        assert_eq!(ids.len(), 3);
        let clip = editor.project.clip(editor.track, editor.clip).unwrap();
        for note in &clip.notes {
            assert_eq!(note.start_tick, 1_800);
            assert_eq!(note.duration_ticks, 120, "truncated at the loop cycle");
        }
        assert!(
            insert_chord(
                &mut editor.project,
                editor.track,
                editor.clip,
                0,
                ChordKind::Major,
                1_920,
                480,
            )
            .is_empty(),
            "no creation at the cycle boundary"
        );
        assert!(
            insert_chord(
                &mut editor.project,
                editor.track,
                editor.clip,
                0,
                ChordKind::Major,
                2_400,
                480,
            )
            .is_empty(),
            "no creation in the repeat zone"
        );
        assert_eq!(
            editor
                .project
                .clip(editor.track, editor.clip)
                .unwrap()
                .notes
                .len(),
            3
        );
    }

    #[test]
    fn insert_chord_past_clip_end_or_zero_duration_inserts_nothing() {
        let mut editor = Editor::new();
        assert!(
            insert_chord(
                &mut editor.project,
                editor.track,
                editor.clip,
                0,
                ChordKind::Major,
                3_840,
                480,
            )
            .is_empty()
        );
        assert!(
            insert_chord(
                &mut editor.project,
                editor.track,
                editor.clip,
                0,
                ChordKind::Major,
                4_800,
                480,
            )
            .is_empty()
        );
        assert!(
            insert_chord(
                &mut editor.project,
                editor.track,
                editor.clip,
                0,
                ChordKind::Major,
                0,
                0,
            )
            .is_empty()
        );
        assert!(
            editor
                .project
                .clip(editor.track, editor.clip)
                .unwrap()
                .notes
                .is_empty()
        );
    }

    #[test]
    fn double_speed_halves_and_half_speed_doubles_durations() {
        let mut editor = Editor::new();
        let id = editor
            .project
            .add_note(editor.track, editor.clip, 60, 100, 0, 480)
            .unwrap();
        editor.view.selected_notes = vec![id];
        let mut out = PianoRollOutput::default();
        editor.view.apply_note_action(
            &editor.ctx,
            &mut editor.project,
            editor.track,
            editor.clip,
            NoteAction::DoubleSpeed,
            0,
            240,
            &mut out,
        );
        assert_eq!(
            editor
                .project
                .clip(editor.track, editor.clip)
                .unwrap()
                .notes[0]
                .duration_ticks,
            240,
            "double speed halves durations"
        );
        editor.view.apply_note_action(
            &editor.ctx,
            &mut editor.project,
            editor.track,
            editor.clip,
            NoteAction::HalfSpeed,
            0,
            240,
            &mut out,
        );
        assert_eq!(
            editor
                .project
                .clip(editor.track, editor.clip)
                .unwrap()
                .notes[0]
                .duration_ticks,
            480,
            "half speed doubles durations"
        );
    }

    #[test]
    fn arrow_right_on_clip_long_note_does_not_jump_to_zero() {
        let mut editor = Editor::new();
        editor.frame(vec![]); // establish the active clip (clears selection)
        // Duration spans the whole clip (3840 ticks): the old clamp target
        // was length - duration = 0, teleporting the note to tick 0.
        let id = editor
            .project
            .add_note(editor.track, editor.clip, 60, 100, 480, 3_840)
            .unwrap();
        editor.view.selected_notes = vec![id];
        editor.frame(vec![
            egui::Event::Key {
                key: egui::Key::ArrowRight,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::Key {
                key: egui::Key::ArrowRight,
                physical_key: None,
                pressed: false,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
        let start = editor
            .project
            .clip(editor.track, editor.clip)
            .unwrap()
            .notes[0]
            .start_tick;
        assert!(
            start > 480,
            "note moved right, not back to 0: start={start}"
        );
    }

    #[test]
    fn scale_lock_snaps_and_steps_within_the_scale() {
        // C major: nearest snaps C#->D (tie up), next above C is D, below D is C.
        assert_eq!(nearest_scale_pitch(61, 0, ScaleKind::Major), 62);
        assert_eq!(nearest_scale_pitch(60, 0, ScaleKind::Major), 60);
        assert_eq!(next_scale_pitch(60, 0, ScaleKind::Major, true), 62);
        assert_eq!(next_scale_pitch(62, 0, ScaleKind::Major, false), 60);
        assert_eq!(next_scale_pitch(61, 0, ScaleKind::Major, true), 62);
        assert_eq!(next_scale_pitch(61, 0, ScaleKind::Major, false), 60);
    }

    #[test]
    fn velocity_ramp_interpolates_across_notes_and_prefers_the_selection() {
        let note = |id, start_tick| MidiNote {
            id,
            pitch: 60,
            velocity: 64,
            start_tick,
            duration_ticks: 120,
        };
        let notes = [note(1, 0), note(2, 480), note(3, 960), note(4, 1_920)];
        let lane = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(400.0, 100.0));
        // 0.1 px per tick: notes at x = 0, 48, 96 (and 192, outside the ramp).
        let ramp = velocity_ramp(
            &notes,
            &[],
            0.0,
            0.1,
            lane,
            egui::pos2(96.0, 0.0),
            egui::pos2(0.0, 100.0),
        );
        assert_eq!(ramp, vec![(1, 1), (2, 64), (3, 127)]);
        let ramp = velocity_ramp(
            &notes,
            &[2],
            0.0,
            0.1,
            lane,
            egui::pos2(0.0, 100.0),
            egui::pos2(96.0, 0.0),
        );
        assert_eq!(ramp, vec![(2, 64)]);
    }

    #[test]
    fn click_inside_clip_marks_edit_and_click_outside_creates_no_note() {
        let mut editor = Editor::new();
        editor.frame(vec![]);
        // Edit tool: a plain click inside the clip only deselects/draws nothing.
        let response = editor.click(egui::pos2(112.0, 160.0));
        assert!(!response.sequence_dirty && !response.discrete_edited);
        assert_eq!(editor.project.tracks[0].clips[0].notes.len(), 0);
        // A double-click inside draws the note. (With the frozen test clock
        // the pair's first click already counts as the second click, so
        // creation is asserted via the note count, not the last output.)
        editor.double_click(egui::pos2(112.0, 160.0));
        assert_eq!(editor.project.tracks[0].clips[0].notes.len(), 1);
        editor.view.selected_notes.clear();
        let response = editor.double_click(egui::pos2(435.0, 160.0));
        assert!(!response.sequence_dirty && !response.discrete_edited);
        assert_eq!(editor.project.tracks[0].clips[0].notes.len(), 1);
    }

    #[test]
    fn delete_after_clicking_a_note_preserves_its_clip_and_other_notes() {
        let mut editor = Editor::new();
        let (track, clip) = (editor.track, editor.clip);
        editor
            .project
            .add_note(track, clip, 60, 100, 0, 240)
            .unwrap();
        let keep = editor
            .project
            .add_note(track, clip, 67, 100, 960, 240)
            .unwrap();
        let (_, frame) = editor.frame(vec![]);
        let nodes = frame.platform_output.accesskit_update.unwrap().nodes;
        let bounds = nodes
            .iter()
            .find_map(|(_, n)| {
                n.label()
                    .filter(|label| label.starts_with("C4 at tick 0,"))?;
                n.bounds()
            })
            .unwrap();
        editor.click(egui::pos2(
            ((bounds.x0 + bounds.x1) * 0.5) as f32,
            ((bounds.y0 + bounds.y1) * 0.5) as f32,
        ));
        editor.frame(vec![egui::Event::Key {
            key: egui::Key::Delete,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        let notes = &editor.project.clip(track, clip).unwrap().notes;
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].id, keep);
    }

    #[test]
    fn note_editor_exposes_named_note_operations() {
        let mut editor = Editor::new();
        editor
            .project
            .add_note(editor.track, editor.clip, 108, 100, 0, 240)
            .unwrap();
        editor.view.show_note_editor = true;
        let (_, frame) = editor.frame(vec![]);
        let update = frame.platform_output.accesskit_update.unwrap();
        let names: Vec<_> = update
            .nodes
            .iter()
            .filter_map(|(_, node)| node.label())
            .collect();
        assert!(names.contains(&"Add Note"));
        assert!(names.contains(&"Delete Note"));
        assert!(
            names
                .iter()
                .any(|label| label.contains("length 240, velocity 100"))
        );
    }

    fn key(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        }
    }

    #[test]
    fn drag_on_empty_grid_box_selects_and_plain_click_deselects_but_double_click_draws() {
        let mut editor = Editor::new();
        let (track, clip) = (editor.track, editor.clip);
        let _a = editor
            .project
            .add_note(track, clip, 60, 100, 0, 240)
            .unwrap();
        let b = editor
            .project
            .add_note(track, clip, 60, 100, 2_880, 240)
            .unwrap();
        editor.frame(vec![]);

        let start = egui::pos2(150.0, 100.0);
        let end = egui::pos2(400.0, 330.0);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        editor.frame(vec![egui::Event::PointerMoved(start)]);
        editor.frame(vec![button(start, true)]);
        editor.frame(vec![egui::Event::PointerMoved(egui::pos2(250.0, 200.0))]);
        editor.frame(vec![egui::Event::PointerMoved(end)]);
        let (out, _) = editor.frame(vec![button(end, false)]);
        assert_eq!(editor.view.selected_notes, vec![b]);
        assert!(!out.sequence_dirty, "box selection must not edit notes");
        assert_eq!(editor.project.tracks[0].clips[0].notes.len(), 2);

        // A plain click on empty grid in Edit only deselects; it draws nothing.
        let out = editor.click(egui::pos2(150.0, 100.0));
        assert!(!out.sequence_dirty, "a plain Edit click must not draw");
        assert!(editor.view.selected_notes.is_empty());
        assert_eq!(editor.project.tracks[0].clips[0].notes.len(), 2);

        // A double-click draws straight away (on the pair's first click here,
        // since the plain click just before counts as the first of the pair),
        // and the new note becomes the only selected one.
        let _out = editor.double_click(egui::pos2(150.0, 100.0));
        let notes = &editor.project.tracks[0].clips[0].notes;
        assert_eq!(notes.len(), 3);
        let drawn = notes.iter().find(|n| n.id != b && n.id != _a).unwrap().id;
        assert_eq!(editor.view.selected_notes, vec![drawn]);
    }

    #[test]
    fn delete_works_after_marquee_select_even_when_external_widget_or_text_edit_had_focus() {
        let mut editor = Editor::new();
        let (track, clip) = (editor.track, editor.clip);
        let a = editor
            .project
            .add_note(track, clip, 60, 100, 0, 240)
            .unwrap();
        let b = editor
            .project
            .add_note(track, clip, 60, 100, 2_880, 240)
            .unwrap();
        editor.frame(vec![]);

        // Simulate a non-text widget (like a timeline clip or button) holding egui focus,
        // and verify Ctrl+A + Delete still deletes the selected notes.
        let mut run_with_external = |focus_ext: bool, events: Vec<egui::Event>| {
            let mut frame = editor.ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(850.0, 460.0),
                    )),
                    focused: true,
                    events,
                    ..Default::default()
                },
                |ui| {
                    let (_, ext) = ui.allocate_exact_size(
                        egui::vec2(20.0, 20.0),
                        egui::Sense::focusable_noninteractive().union(egui::Sense::click()),
                    );
                    if focus_ext {
                        ext.request_focus();
                    }
                    let _ = editor.view.ui(
                        ui,
                        &mut editor.project,
                        Some(track),
                        Some(clip),
                        &mut EditorFocus::PianoRoll,
                        0,
                    );
                },
            );
            frame.textures_delta.clear();
        };
        run_with_external(true, vec![]);
        run_with_external(false, vec![]);
        assert!(editor.ctx.egui_wants_keyboard_input());
        run_with_external(false, vec![key(egui::Key::A)]);
        assert_eq!(editor.view.selected_notes, vec![a, b]);

        // Now focus a TextEdit, then marquee-drag over `b` (without clicking) and verify
        // Delete removes `b` while leaving `a`.
        let mut draft = "Track 1".to_owned();
        let mut run_with_text =
            |editor: &mut Editor, focus_text: bool, events: Vec<egui::Event>| {
                let mut frame = editor.ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(850.0, 460.0),
                        )),
                        focused: true,
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        let resp = ui.add(egui::TextEdit::singleline(&mut draft));
                        if focus_text {
                            resp.request_focus();
                        }
                        let _ = editor.view.ui(
                            ui,
                            &mut editor.project,
                            Some(track),
                            Some(clip),
                            &mut EditorFocus::PianoRoll,
                            0,
                        );
                    },
                );
                frame.textures_delta.clear();
            };
        run_with_text(&mut editor, true, vec![]);
        run_with_text(&mut editor, false, vec![]);
        assert!(editor.ctx.text_edit_focused());

        // Pressing Delete while TextEdit is actively focused must NOT delete notes.
        let delete_event = |pressed| egui::Event::Key {
            key: egui::Key::Delete,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        run_with_text(&mut editor, false, vec![delete_event(true)]);
        run_with_text(&mut editor, false, vec![delete_event(false)]);
        assert_eq!(editor.project.clip(track, clip).unwrap().notes.len(), 2);

        // Drag a marquee box over note `b` in the piano roll, then press Delete.
        let start = egui::pos2(150.0, 100.0);
        let end = egui::pos2(400.0, 330.0);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        run_with_text(&mut editor, false, vec![egui::Event::PointerMoved(start)]);
        run_with_text(&mut editor, false, vec![button(start, true)]);
        run_with_text(
            &mut editor,
            false,
            vec![egui::Event::PointerMoved(egui::pos2(250.0, 200.0))],
        );
        run_with_text(&mut editor, false, vec![egui::Event::PointerMoved(end)]);
        run_with_text(&mut editor, false, vec![button(end, false)]);
        assert_eq!(editor.view.selected_notes, vec![b]);
        assert!(!editor.ctx.text_edit_focused());

        run_with_text(&mut editor, false, vec![delete_event(true)]);
        run_with_text(&mut editor, false, vec![delete_event(false)]);
        let notes = &editor.project.clip(track, clip).unwrap().notes;
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].id, a);
    }

    #[test]
    fn select_all_copy_paste_and_duplicate_shortcuts() {
        let mut editor = Editor::new();
        let (track, clip) = (editor.track, editor.clip);
        editor
            .project
            .add_note(track, clip, 60, 100, 0, 240)
            .unwrap();
        editor
            .project
            .add_note(track, clip, 64, 100, 2_880, 240)
            .unwrap();
        editor.frame(vec![]);

        editor.frame(vec![key(egui::Key::A)]);
        assert_eq!(editor.view.selected_notes.len(), 2);

        let (out, frame) = editor.frame(vec![egui::Event::Copy]);
        assert_eq!(out.status.as_deref(), Some("Copied 2 notes"));
        let copied = clipboard::copied_text(&frame).expect("copy writes the system clipboard");

        // Text copied in another app pastes nothing.
        let (out, _) = editor.frame(vec![egui::Event::Paste("not ours".to_owned())]);
        assert!(!out.sequence_dirty);
        assert_eq!(editor.project.tracks[0].clips[0].notes.len(), 2);

        // Our clipboard text pastes at the clip start (playhead 0).
        let (out, _) = editor.frame(vec![egui::Event::Paste(copied)]);
        assert!(out.sequence_dirty && out.discrete_edited);
        assert_eq!(out.status.as_deref(), Some("Pasted 2 notes"));
        assert_eq!(editor.project.tracks[0].clips[0].notes.len(), 4);
        assert_eq!(editor.view.selected_notes.len(), 2);

        // Duplicate shifts by the selection length (3120 ticks, already on the 1/16 grid).
        // The copy at 6000 runs past the 3840-tick clip, so the clip grows to 2 bars.
        let (out, _) = editor.frame(vec![key(egui::Key::D)]);
        let clip = &editor.project.tracks[0].clips[0];
        assert_eq!(clip.notes.len(), 6);
        assert_eq!(clip.length_ticks, 7_680);
        assert!(
            clip.notes
                .iter()
                .any(|n| n.start_tick == 3_120 && n.pitch == 60)
        );
        assert!(
            clip.notes
                .iter()
                .any(|n| n.start_tick == 6_000 && n.pitch == 64)
        );
        assert_eq!(
            out.status.as_deref(),
            Some("Duplicated 2 notes · clip extended to 2 bars")
        );

        editor.frame(vec![egui::Event::Cut]);
        assert_eq!(editor.project.tracks[0].clips[0].notes.len(), 4);
    }

    #[test]
    fn ctrl_wheel_zooms_time_around_the_pointer() {
        let mut editor = Editor::new();
        editor.frame(vec![]);
        let pointer = egui::pos2(300.0, 200.0);
        editor.frame(vec![egui::Event::PointerMoved(pointer)]);
        let before = editor.view.pixels_per_beat;
        editor.frame(vec![egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: egui::vec2(0.0, 3.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: egui::Modifiers::COMMAND,
        }]);
        for _ in 0..30 {
            editor.frame(vec![]);
        }
        assert!(
            editor.view.pixels_per_beat > before * 1.2,
            "{}",
            editor.view.pixels_per_beat
        );
        assert_eq!(
            editor.view.row_height, 15.0,
            "plain Ctrl+wheel must not change row height"
        );
    }

    #[test]
    fn quantize_snaps_selected_note_starts_and_resize_moves_all_selected() {
        let mut editor = Editor::new();
        let (track, clip) = (editor.track, editor.clip);
        let a = editor
            .project
            .add_note(track, clip, 60, 100, 250, 240)
            .unwrap();
        let b = editor
            .project
            .add_note(track, clip, 64, 100, 1_000, 480)
            .unwrap();
        editor.frame(vec![]);

        // Q with nothing selected quantizes the whole clip to the 1/16 grid (240 ticks).
        let (out, _) = editor.frame(vec![egui::Event::Key {
            key: egui::Key::Q,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        assert!(out.sequence_dirty && out.discrete_edited);
        let starts: Vec<_> = editor.project.tracks[0].clips[0]
            .notes
            .iter()
            .map(|n| n.start_tick)
            .collect();
        assert_eq!(starts, vec![240, 960]);

        // A resize drag applies the grabbed note's length change to every selected note.
        editor.view.selected_notes = vec![a, b];
        editor.view.drag = PianoDrag::Resizing {
            note_id: a,
            initial: vec![(a, 240, 240), (b, 960, 480)],
        };
        let px_per_tick = editor.view.pixels_per_beat / 960.0;
        let (grid_left, top) = editor
            .view
            .last_viewport
            .map(|(rect, offset)| (rect.left() - offset.x, rect.top() + 40.0))
            .unwrap();
        // Drag the end of note A from 480 to 960 (+480 ticks).
        let to = egui::pos2(grid_left + 960.0 * px_per_tick, top);
        let from = egui::pos2(grid_left + 470.0 * px_per_tick, top);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        editor.frame(vec![egui::Event::PointerMoved(from), button(from, true)]);
        editor.view.drag = PianoDrag::Resizing {
            note_id: a,
            initial: vec![(a, 240, 240), (b, 960, 480)],
        };
        editor.frame(vec![egui::Event::PointerMoved(egui::pos2(
            from.x + 20.0,
            top,
        ))]);
        editor.view.drag = PianoDrag::Resizing {
            note_id: a,
            initial: vec![(a, 240, 240), (b, 960, 480)],
        };
        editor.frame(vec![egui::Event::PointerMoved(to)]);
        let notes = &editor.project.tracks[0].clips[0].notes;
        let dur = |id| notes.iter().find(|n| n.id == id).unwrap().duration_ticks;
        assert_eq!(dur(a), 720);
        assert_eq!(dur(b), 960);
    }

    #[test]
    fn quantize_applies_swing_on_sixteenth_grids_only() {
        let mut editor = Editor::new();
        let (track, clip) = (editor.track, editor.clip);
        editor.view.snap = GridDivision::Sixteenth;
        editor.view.swing = 1.0;
        editor
            .project
            .add_note(track, clip, 60, 100, 240, 120)
            .unwrap();
        editor
            .project
            .add_note(track, clip, 64, 100, 720, 120)
            .unwrap();
        editor.frame(vec![]);
        let (out, _) = editor.frame(vec![egui::Event::Key {
            key: egui::Key::Q,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        assert!(out.sequence_dirty && out.discrete_edited);
        let starts: Vec<_> = editor.project.tracks[0].clips[0]
            .notes
            .iter()
            .map(|n| n.start_tick)
            .collect();
        // Full swing pushes odd 1/16 slots to the triplet position (+80).
        assert_eq!(starts, vec![320, 800]);

        // Triplet grids ignore swing: 1/8T step is 320 ticks, notes already
        // on that grid stay put.
        editor.view.snap = GridDivision::EighthTriplet;
        let (out, _) = editor.frame(vec![egui::Event::Key {
            key: egui::Key::Q,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        assert!(!out.sequence_dirty, "triplet quantize is a no-op here");
        let starts: Vec<_> = editor.project.tracks[0].clips[0]
            .notes
            .iter()
            .map(|n| n.start_tick)
            .collect();
        assert_eq!(starts, vec![320, 800]);
    }

    #[test]
    fn mean_pitch_centers_on_note_average() {
        let notes: Vec<daw_core::MidiNote> = [60_u8, 64, 67]
            .iter()
            .enumerate()
            .map(|(index, &pitch)| daw_core::MidiNote {
                id: index as u64 + 1,
                pitch,
                velocity: 100,
                start_tick: 0,
                duration_ticks: 120,
            })
            .collect();
        assert_eq!(mean_pitch(&notes), Some(191.0 / 3.0));
        assert_eq!(mean_pitch(&[]), None);
    }

    #[test]
    fn flat_names_for_minor_scales_sharps_otherwise() {
        let minor = Some((9_u8, ScaleKind::NaturalMinor));
        // Bb3 = 58, Eb4 = 63, Ab3 = 56, Db4 = 61, Gb3 = 54.
        assert_eq!(pitch_name_for_scale(58, minor), "B♭3");
        assert_eq!(pitch_name_for_scale(63, minor), "E♭4");
        assert_eq!(pitch_name_for_scale(56, minor), "A♭3");
        assert_eq!(pitch_name_for_scale(61, minor), "D♭4");
        assert_eq!(pitch_name_for_scale(54, minor), "G♭3");
        assert_eq!(pitch_name_for_scale(60, minor), "C4");
        let major = Some((0_u8, ScaleKind::Major));
        assert_eq!(pitch_name_for_scale(58, major), "A♯3");
        assert_eq!(pitch_name_for_scale(58, None), "A♯3");
        // Both spellings parse back to the same pitch.
        assert_eq!(parse_pitch_name("Bb3"), Some(58));
        assert_eq!(parse_pitch_name("A#3"), Some(58));
    }

    #[test]
    fn drum_velocity_cycle_steps_61_104_125() {
        assert_eq!(cycle_drum_velocity(61), 104);
        assert_eq!(cycle_drum_velocity(104), 125);
        assert_eq!(cycle_drum_velocity(125), 61);
        assert_eq!(cycle_drum_velocity(50), 61);
        assert_eq!(cycle_drum_velocity(100), 104);
        assert_eq!(cycle_drum_velocity(127), 61);
    }

    #[test]
    fn pitch_name_parser_handles_musical_names_and_midi_numbers() {
        assert_eq!(parse_pitch_name("C4"), Some(60));
        assert_eq!(parse_pitch_name("F#3"), Some(54));
        assert_eq!(parse_pitch_name("Bb2"), Some(46));
        assert_eq!(parse_pitch_name("60"), Some(60));
        assert_eq!(parse_pitch_name("128"), None);
        assert_eq!(parse_pitch_name("H4"), None);
    }

    #[test]
    fn controller_lane_mappings_round_trip_and_step_sustain() {
        assert_eq!(ControllerLane::Velocity.kind(), None);
        assert_eq!(
            ControllerLane::Sustain.kind(),
            Some(MidiControlKind::ControlChange(64))
        );
        assert_eq!(
            ControllerLane::ModWheel.kind(),
            Some(MidiControlKind::ControlChange(1))
        );
        assert_eq!(
            ControllerLane::PitchBend.kind(),
            Some(MidiControlKind::PitchBend)
        );
        assert_eq!(
            ControllerLane::Expression.kind(),
            Some(MidiControlKind::ControlChange(11))
        );

        for lane in [ControllerLane::ModWheel, ControllerLane::Expression] {
            for value in [0, 1, 64, 127] {
                assert_eq!(lane.value_at_fraction(lane.fraction_of(value)), value);
            }
        }
        // Bipolar bend: center is 0, extremes saturate.
        assert_eq!(ControllerLane::PitchBend.fraction_of(0), 8192.0 / 16383.0);
        assert_eq!(ControllerLane::PitchBend.value_at_fraction(0.5), 0);
        assert_eq!(ControllerLane::PitchBend.value_at_fraction(1.0), 8191);
        assert_eq!(ControllerLane::PitchBend.value_at_fraction(0.0), -8192);
        // Sustain is stepped at mid-height.
        assert_eq!(ControllerLane::Sustain.value_at_fraction(0.49), 0);
        assert_eq!(ControllerLane::Sustain.value_at_fraction(0.5), 127);
    }

    #[test]
    fn clicking_the_sustain_lane_creates_a_pedal_point() {
        let mut editor = Editor::new();
        editor.view.controller_lane = ControllerLane::Sustain;
        editor.view.snap = GridDivision::Sixteenth;
        editor.frame(vec![]);
        let (rect, offset) = editor.view.last_viewport.unwrap();
        let px_per_tick = editor.view.pixels_per_beat / 960.0;
        // Lane top sits 4px below the grid viewport; near its top = pedal down.
        let pos = egui::pos2(
            rect.left() - offset.x + 480.0 * px_per_tick,
            rect.bottom() + 4.0 + 6.0,
        );
        editor.click(pos);
        let points: Vec<_> = editor.project.tracks[0].clips[0]
            .control_events
            .iter()
            .map(|p| (p.tick, p.kind, p.value))
            .collect();
        assert_eq!(points, vec![(480, MidiControlKind::ControlChange(64), 127)]);
    }

    #[test]
    fn folded_views_keep_used_pitches_visible() {
        let mut editor = Editor::new();
        for pitch in [36_u8, 38, 60, 61] {
            editor
                .project
                .add_note(editor.track, editor.clip, pitch, 100, 0, 240)
                .unwrap();
        }
        editor.view.pitch_view_mode = PitchViewMode::FoldUsed;
        editor.frame(vec![]);
        assert_eq!(editor.view.visible_pitches, vec![61, 60, 38, 36]);

        // FoldScale adds the C-major rows but never hides the out-of-scale 61.
        editor.view.scale = Some((0, ScaleKind::Major));
        editor.view.pitch_view_mode = PitchViewMode::FoldScale;
        editor.frame(vec![]);
        assert!(editor.view.visible_pitches.contains(&61));
        assert!(editor.view.visible_pitches.contains(&62)); // D is in C major
        assert!(!editor.view.visible_pitches.contains(&63)); // Eb is not, and unused

        // Empty clip in FoldUsed falls back to the C4 octave.
        let mut empty = Editor::new();
        empty.view.pitch_view_mode = PitchViewMode::FoldUsed;
        empty.frame(vec![]);
        assert_eq!(
            empty.view.visible_pitches,
            (60..=71).rev().collect::<Vec<_>>()
        );
    }

    /// DawApp-level frame runner mirroring main.rs: frame_before is cloned
    /// at frame start, view.ui runs, then commit_frame_undo applies the
    /// frame's gesture/discrete signals (the real undo funnel path).
    fn drum_paint_app() -> (DawApp, egui::Context, u64, u64) {
        let mut app = DawApp::new();
        app.project = crate::blank_project();
        let track = app.project.tracks[0].id;
        let clip = app.project.tracks[0].clips[0].id;
        app.project.tracks[0].clips[0].length_ticks = 3840;
        app.selected_track_id = Some(track);
        app.selected_clip = Some(SelectedClip::Midi(clip));
        app.piano_roll.pitch_view_mode = PitchViewMode::DrumKit;
        app.piano_roll.tool = NoteTool::Draw;
        app.piano_roll.drum_step_mode = false;
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        (app, ctx, track, clip)
    }

    fn drum_frame(
        app: &mut DawApp,
        ctx: &egui::Context,
        track: u64,
        clip: u64,
        events: Vec<egui::Event>,
    ) -> PianoRollOutput {
        let frame_before = app.project.clone();
        let mut out = PianoRollOutput::default();
        let mut frame = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(850.0, 460.0),
                )),
                focused: true,
                events,
                ..Default::default()
            },
            |ui| {
                out = app.piano_roll.ui(
                    ui,
                    &mut app.project,
                    Some(track),
                    Some(clip),
                    &mut app.editor_focus,
                    0,
                );
            },
        );
        frame.textures_delta.clear();
        crate::commit_frame_undo(
            &mut app.history,
            &mut app.gesture_in_progress,
            &app.project,
            Some(&frame_before),
            out.gesture_active,
            out.discrete_edited,
        );
        out
    }

    /// Screen position of the centre of the Kick row (GM index 17) at `tick`.
    fn kick_pos(app: &DawApp, tick: f32) -> egui::Pos2 {
        let (rect, offset) = app.piano_roll.last_viewport.unwrap();
        let px_per_tick = app.piano_roll.pixels_per_beat / 960.0;
        egui::pos2(
            rect.left() - offset.x + tick * px_per_tick,
            rect.top() - offset.y + 17.5 * app.piano_roll.row_height,
        )
    }

    fn paint_drag(
        app: &mut DawApp,
        ctx: &egui::Context,
        track: u64,
        clip: u64,
        from_tick: f32,
        to_tick: f32,
    ) {
        let start = kick_pos(app, from_tick);
        let mid = kick_pos(app, (from_tick + to_tick) / 2.0);
        let end = kick_pos(app, to_tick);
        let button = |pos: egui::Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        drum_frame(
            app,
            ctx,
            track,
            clip,
            vec![egui::Event::PointerMoved(start)],
        );
        drum_frame(app, ctx, track, clip, vec![button(start, true)]);
        drum_frame(app, ctx, track, clip, vec![egui::Event::PointerMoved(mid)]);
        if end != mid {
            drum_frame(app, ctx, track, clip, vec![egui::Event::PointerMoved(end)]);
        }
        drum_frame(app, ctx, track, clip, vec![button(end, false)]);
    }

    fn clip_notes(app: &DawApp, track: u64, clip: u64) -> Vec<daw_core::MidiNote> {
        app.project
            .clip(track, clip)
            .map_or_else(Vec::new, |clip| clip.notes.clone())
    }

    #[test]
    fn drum_paint_drag_is_one_undo_step_restoring_first_cell() {
        // Regression: DrumPaint was missing from the gesture tail in ui(),
        // so the press frame's first painted cell landed before the
        // gesture snapshot and Undo kept it. Multi-cell and single-cell
        // drags must each be exactly one undo step restoring the clip.
        let (mut app, ctx, track, clip) = drum_paint_app();
        drum_frame(&mut app, &ctx, track, clip, vec![]);
        drum_frame(&mut app, &ctx, track, clip, vec![]);
        let original = clip_notes(&app, track, clip);
        assert_eq!(app.history.undo_len(), 0);

        paint_drag(&mut app, &ctx, track, clip, 480.0, 1_440.0);
        let painted: Vec<(u64, u8)> = clip_notes(&app, track, clip)
            .iter()
            .map(|note| (note.start_tick, note.pitch))
            .collect();
        assert_eq!(
            painted,
            vec![(480, 36), (720, 36), (960, 36), (1_200, 36), (1_440, 36)],
            "painted cells along the kick row"
        );
        assert_eq!(
            app.history.undo_len(),
            1,
            "the whole paint drag is one undo step"
        );
        app.perform_undo(0.0);
        assert_eq!(
            clip_notes(&app, track, clip),
            original,
            "Undo removes every painted note including the first cell"
        );

        // Single-cell press-release (with a sub-cell move so the drag
        // starts) is likewise one step.
        paint_drag(&mut app, &ctx, track, clip, 480.0, 481.0);
        assert_eq!(clip_notes(&app, track, clip).len(), 1);
        assert_eq!(app.history.undo_len(), 1, "single-cell paint: one step");
        app.perform_undo(1.0);
        assert_eq!(
            clip_notes(&app, track, clip),
            original,
            "Undo removes the single painted note"
        );
    }

    #[test]
    fn drum_paint_erase_drag_is_one_undo_step_restoring_first_erased_note() {
        let (mut app, ctx, track, clip) = drum_paint_app();
        // Seed a distinctive hit (velocity/duration must survive Undo).
        let seed = app.project.add_note(track, clip, 36, 77, 480, 240).unwrap();
        drum_frame(&mut app, &ctx, track, clip, vec![]);
        drum_frame(&mut app, &ctx, track, clip, vec![]);
        let original = clip_notes(&app, track, clip);
        assert_eq!(app.history.undo_len(), 0);

        paint_drag(&mut app, &ctx, track, clip, 480.0, 960.0);
        assert!(
            clip_notes(&app, track, clip).is_empty(),
            "erase drag removes the seeded hit"
        );
        assert_eq!(app.history.undo_len(), 1, "erase drag is one undo step");
        app.perform_undo(0.0);
        let restored = clip_notes(&app, track, clip);
        assert_eq!(restored, original, "Undo restores the erased hit exactly");
        assert_eq!(restored[0].id, seed);
        assert_eq!(restored[0].velocity, 77);
        assert_eq!(restored[0].duration_ticks, 240);
    }

    #[test]
    fn center_scroll_row_targets_visible_rows_in_folded_views() {
        let note = |id: u64, pitch: u8| daw_core::MidiNote {
            id,
            pitch,
            velocity: 100,
            start_tick: 0,
            duration_ticks: 120,
        };
        // FoldUsed-style visible set {64, 60}: mean 62 is NOT visible; the
        // centre must land on a visible row (60, row 1), never pitch_row's
        // invisible fallback (row 65 in a 2-row canvas).
        let visible = vec![64_u8, 60];
        let row = center_scroll_row(&[note(1, 60), note(2, 64)], &visible);
        assert_eq!(row, pitch_row(60, &visible) as f32 + 0.5);
        assert!(row < visible.len() as f32);

        // DrumKit-style GM set: notes 51+59 mean 55, which is not a GM row;
        // nearest visible is 56 (row 2).
        let notes = [note(1, 51), note(2, 59)];
        let row = center_scroll_row(&notes, &GM_DRUM_PITCHES);
        assert_eq!(row, pitch_row(56, &GM_DRUM_PITCHES) as f32 + 0.5);
        assert!(row < GM_DRUM_PITCHES.len() as f32);

        // FoldScale-style set (C-major rows + clip pitches 61/65): mean 63
        // is invisible; nearest visible (tie -> lower) is 62.
        let mut visible_scale: Vec<u8> = (0..=127_u8)
            .rev()
            .filter(|&pitch| {
                scale_degree(pitch, 0, ScaleKind::Major).is_some() || pitch == 61 || pitch == 65
            })
            .collect();
        visible_scale.sort_unstable_by(|a, b| b.cmp(a));
        let row = center_scroll_row(&[note(1, 61), note(2, 65)], &visible_scale);
        assert_eq!(row, pitch_row(62, &visible_scale) as f32 + 0.5);
        assert!(row < visible_scale.len() as f32);
    }

    #[test]
    fn drumkit_rows_are_the_gm_kit_and_clicks_create_kick_hits() {
        let mut editor = Editor::new();
        editor.view.pitch_view_mode = PitchViewMode::DrumKit;
        editor.frame(vec![]);
        assert_eq!(editor.view.visible_pitches, GM_DRUM_PITCHES.to_vec());
        assert_eq!(drum_pad_name(36), "Kick");
        assert_eq!(drum_pad_name(38), "Snare");
        assert_eq!(drum_pad_name(42), "Closed Hat");
        assert_eq!(drum_pad_name(46), "Open Hat");

        // Double-clicking the Kick row (index 17) draws a note at pitch 36.
        let (rect, offset) = editor.view.last_viewport.unwrap();
        let px_per_tick = editor.view.pixels_per_beat / 960.0;
        let pos = egui::pos2(
            rect.left() - offset.x + 480.0 * px_per_tick,
            rect.top() - offset.y + (17.5 * editor.view.row_height),
        );
        editor.double_click(pos);
        let notes = &editor.project.tracks[0].clips[0].notes;
        assert_eq!(notes.len(), 1);
        assert_eq!((notes[0].start_tick, notes[0].pitch), (480, 36));

        // Non-kit pitches already in the clip stay visible above the kit.
        let mut editor = Editor::new();
        editor
            .project
            .add_note(editor.track, editor.clip, 90, 100, 0, 240)
            .unwrap();
        editor.view.pitch_view_mode = PitchViewMode::DrumKit;
        editor.frame(vec![]);
        assert_eq!(editor.view.visible_pitches[0], 90);
        assert!(editor.view.visible_pitches.contains(&36));
    }

    #[test]
    fn drum_track_clip_switch_defaults_to_drumkit_rows() {
        let mut editor = Editor::new();
        editor.project.tracks[0].clap_instrument = Some(daw_core::ClapPluginConfig {
            bundle_path: "drums.clap".to_owned(),
            plugin_id: "org.overdaw.drums".to_owned(),
            ..Default::default()
        });
        editor.frame(vec![]);
        assert_eq!(editor.view.pitch_view_mode, PitchViewMode::DrumKit);
        assert_eq!(editor.view.visible_pitches, GM_DRUM_PITCHES.to_vec());
    }
}
