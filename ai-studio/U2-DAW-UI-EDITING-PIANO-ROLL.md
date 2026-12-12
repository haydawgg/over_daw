# OverDAW AI Studio context - daw-ui: editing, piano roll, clipboard and commands

Generated: 2026-12-11 21:56
Repository: https://github.com/haydawgg/over_daw.git
Commit: 1fd465d (main)
Working tree: modified tracked files (packs contain the working tree)

Contents (15 files):
- `crates/daw-ui/src/piano_roll.rs` (6002 lines, 234.7 KB)
- `crates/daw-ui/src/audio_clip_editor.rs` (1720 lines, 67.6 KB)
- `crates/daw-ui/src/clip_edit.rs` (451 lines, 16.8 KB)
- `crates/daw-ui/src/clip_process.rs` (699 lines, 26.7 KB)
- `crates/daw-ui/src/clipboard.rs` (793 lines, 29.3 KB)
- `crates/daw-ui/src/edit.rs` (813 lines, 32.2 KB)
- `crates/daw-ui/src/auto_write.rs` (727 lines, 30.1 KB)
- `crates/daw-ui/src/keyboard_input.rs` (485 lines, 18.2 KB)
- `crates/daw-ui/src/command_palette.rs` (677 lines, 28.7 KB)
- `crates/daw-ui/src/midi_learn.rs` (879 lines, 34.1 KB)
- `crates/daw-ui/src/chord_detect.rs` (104 lines, 3.6 KB)
- `crates/daw-ui/src/tempo_lane.rs` (276 lines, 9.2 KB)
- `crates/daw-ui/src/track_templates.rs` (184 lines, 6.4 KB)
- `crates/daw-ui/src/clap_matcher.rs` (253 lines, 9.6 KB)
- `crates/daw-ui/src/track_render.rs` (562 lines, 21.8 KB)

Every file is verbatim. It starts after a `### FILE` heading and a four-backtick fence, and ends at the matching fence.

---

### FILE `crates/daw-ui/src/piano_roll.rs` (6002 lines, 234.7 KB)

````rust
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
    let Some(clip_length) = project
        .clip(track_id, clip_id)
        .map(|clip| clip.length_ticks)
    else {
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
        let Some((clip_name, clip_start_tick, clip_length_ticks, _has_notes)) =
            project.clip(track_id, clip_id).map(|c| {
                (
                    c.name.clone(),
                    c.start_tick,
                    c.length_ticks,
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
                            if local_tick >= clip_length_ticks {
                                out.status =
                                    Some("Playhead is at or past the clip end".to_owned());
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
                            // Notes at least as long as the clip clamp to the
                            // last tick instead of jumping back to 0.
                            let limit = if note.duration_ticks >= clip.length_ticks {
                                clip.length_ticks.saturating_sub(1)
                            } else {
                                clip.length_ticks.saturating_sub(note.duration_ticks)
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
                let paste_at =
                    paste_anchor(playhead_tick, clip_start_tick, clip_length_ticks, snap_step);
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
        let length = clip.length_ticks;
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
        let (clip_start_tick, clip_length_ticks, has_notes) =
            project.clip(track_id, clip_id).map_or((0, 0, false), |c| {
                (c.start_tick, c.length_ticks, !c.notes.is_empty())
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
                let paste_at =
                    paste_anchor(playhead_tick, clip_start_tick, clip_length_ticks, snap_step);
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
        let clip_len = project
            .clip(track_id, clip_id)
            .map_or(0, |clip| clip.length_ticks);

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
                let out_of_bounds = note.start_tick >= clip_length_ticks;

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
````

### FILE `crates/daw-ui/src/audio_clip_editor.rs` (1720 lines, 67.6 KB)

````rust
//! Dedicated audio clip editor panel: gain/fades/process toolbar plus an
//! interactive waveform canvas (seek, fade handles, slip-edit, zoom).
//!
//! Extracted from the inline strip in `main.rs`; edits report back through
//! [`AudioClipEditorOutput`] so the app shell keeps ownership of undo
//! snapshots, engine sync, file picking, and the offline process worker.

use std::path::{Path, PathBuf};

use daw_core::{FadeCurve, Project, tick_to_musical_position};
use daw_engine::AudioBufferCache;
use eframe::egui;

use crate::clip_process::ClipProcess;
use crate::theme::{self, Button, Icon, Kind};
use crate::timeline::draw_waveform;

/// What one frame of the audio clip editor changed.
#[derive(Debug, Default)]
pub struct AudioClipEditorOutput {
    pub audio_clips_dirty: bool,
    pub gesture_active: bool,
    pub discrete_edited: bool,
    pub seek_tick: Option<u64>,
    pub delete_clip: bool,
    /// Locate-file request for this source path.
    pub relink_path: Option<PathBuf>,
    pub retry_path: Option<PathBuf>,
    pub clip_process: Option<ClipProcess>,
    /// "Slice to New Sampler Track" was clicked.
    pub slice_to_sampler: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum AudioEditorDrag {
    #[default]
    None,
    Seek,
    FadeIn,
    FadeOut,
    Slip {
        start_x: f32,
        start_offset: f64,
    },
    /// Dragging warp marker by index into `clip.warp_markers`.
    Warp(usize),
}

/// Interactive audio clip editor state (zoom/scroll/drag survive across frames).
#[derive(Default)]
pub struct AudioClipEditor {
    /// Visible source-audio span in seconds (`None` fits the clip window).
    span_secs: Option<f64>,
    /// Visible start offset within the clip's source window, in seconds.
    scroll_secs: f64,
    drag: AudioEditorDrag,
    /// Warp markers snapshot at slip-drag start; each frame's markers are
    /// recomputed from it (see `daw_core::shifted_warp_markers`), so drag
    /// reversals stay lossless.
    slip_start_warp_markers: Vec<daw_core::WarpMarker>,
    active_clip: Option<(u64, u64)>,
    /// Show detected transient markers on the waveform (UX 3.1).
    show_transients: bool,
    /// Cached transient frames for `(clip_id, file_path)`.
    transient_cache: Option<(u64, String, Vec<usize>)>,
    /// Last drawn canvas rect (test positioning).
    #[cfg(test)]
    pub(crate) canvas_rect: Option<egui::Rect>,
}

impl AudioClipEditor {
    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        project: &mut Project,
        track_id: u64,
        clip_id: u64,
        audio_cache: &AudioBufferCache,
        playhead_tick: u64,
    ) -> AudioClipEditorOutput {
        let mut out = AudioClipEditorOutput::default();
        if self.active_clip != Some((track_id, clip_id)) {
            self.active_clip = Some((track_id, clip_id));
            self.span_secs = None;
            self.transient_cache = None;
            self.scroll_secs = 0.0;
            self.drag = AudioEditorDrag::None;
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            self.drag = AudioEditorDrag::None;
        }

        let Some(track_name) = project.track(track_id).map(|t| t.name.clone()) else {
            return out;
        };
        let Some(snapshot) = project.audio_clip(track_id, clip_id).cloned() else {
            return out;
        };
        let sig = project.transport.time_signature;
        let tempo = project.tempo_map();

        // --- Toolbar row: heading, position, gain (dB), follow-tempo, delete.
        let mut gain_db = if snapshot.gain > 0.0 {
            20.0 * snapshot.gain.log10()
        } else {
            -60.0
        };
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!("Audio Clip — {track_name} / {}", snapshot.name));
            ui.separator();
            ui.label(
                egui::RichText::new(format!(
                    "Start: {}  |  Len: {} ticks",
                    tick_to_musical_position(snapshot.start_tick, sig),
                    snapshot.length_ticks
                ))
                .small()
                .monospace(),
            );
            ui.separator();
            ui.label("Clip Gain");
            let gain_resp = ui
                .add(
                    theme::Slider::new(&mut gain_db, -60.0..=6.0)
                        .reset(0.0)
                        .width(120.0)
                        .label("Clip Gain"),
                )
                .on_hover_text("Clip gain in decibels; double-click resets to 0 dB");
            let linear = if gain_db <= -59.9 {
                0.0
            } else {
                10f32.powf(gain_db / 20.0)
            };
            ui.label(
                egui::RichText::new(if snapshot.gain <= 0.0 {
                    "-inf dB".to_owned()
                } else {
                    format!("{gain_db:.1} dB")
                })
                .monospace()
                .size(12.0),
            );
            if gain_resp.changed() && project.set_audio_clip_gain(track_id, clip_id, linear) {
                out.audio_clips_dirty = true;
            }
            crate::track_slider_undo(
                &gain_resp,
                &mut out.gesture_active,
                &mut out.discrete_edited,
            );

            ui.separator();
            let mut follow = snapshot.follow_tempo;
            if ui
                .add(theme::Switch::new(&mut follow).text("Follow Tempo"))
                .on_hover_text("Stretch the clip's audio when the tempo changes")
                .changed()
                && let Some(clip) = project.audio_clip_mut(track_id, clip_id)
            {
                clip.set_follow_tempo(follow, &tempo);
                out.audio_clips_dirty = true;
                out.discrete_edited = true;
            }

            ui.separator();
            ui.label("Stretch");
            let mut chosen_mode = None;
            theme::Dropdown::new(
                "audio_clip_stretch_mode",
                snapshot.stretch_mode.label(),
            )
            .small()
            .width(92.0)
            .tooltip("Spectral: independent pitch/time · Repitch: tape-style · Beats: transient slicing")
            .show(ui, |ui| {
                for mode in daw_core::StretchMode::ALL {
                    if ui
                        .selectable_label(snapshot.stretch_mode == mode, mode.label())
                        .clicked()
                    {
                        chosen_mode = Some(mode);
                        ui.close();
                    }
                }
            });
            if let Some(mode) = chosen_mode
                && let Some(clip) = project.audio_clip_mut(track_id, clip_id)
                && clip.stretch_mode != mode
            {
                clip.stretch_mode = mode;
                out.audio_clips_dirty = true;
                out.discrete_edited = true;
            }

            ui.separator();
            ui.label("Pitch");
            let mut pitch = i32::from(snapshot.pitch_semitones);
            let pitch_resp = ui
                .add(
                    egui::DragValue::new(&mut pitch)
                        .range(-24..=24)
                        .speed(0.1)
                        .suffix(" st"),
                )
                .on_hover_text("Non-destructive transpose (double-click to reset)");
            if pitch_resp.double_clicked() {
                pitch = 0;
            }
            if (pitch_resp.changed() || pitch_resp.double_clicked())
                && let Some(clip) = project.audio_clip_mut(track_id, clip_id)
            {
                clip.pitch_semitones = i8::try_from(pitch).unwrap_or(0).clamp(-24, 24);
                out.audio_clips_dirty = true;
            }
            crate::track_slider_undo(
                &pitch_resp,
                &mut out.gesture_active,
                &mut out.discrete_edited,
            );

            ui.label("Detune");
            let mut detune = snapshot.detune_cents;
            let detune_resp = ui
                .add(
                    egui::DragValue::new(&mut detune)
                        .range(-100.0..=100.0)
                        .speed(0.2)
                        .suffix(" ct"),
                )
                .on_hover_text("Fine tuning in cents (double-click to reset)");
            if detune_resp.double_clicked() {
                detune = 0.0;
            }
            if (detune_resp.changed() || detune_resp.double_clicked())
                && let Some(clip) = project.audio_clip_mut(track_id, clip_id)
            {
                clip.detune_cents = if detune.is_finite() {
                    detune.clamp(-100.0, 100.0)
                } else {
                    0.0
                };
                out.audio_clips_dirty = true;
            }
            crate::track_slider_undo(
                &detune_resp,
                &mut out.gesture_active,
                &mut out.discrete_edited,
            );

            ui.separator();
            if ui
                .add(
                    Button::new("Slice to Sampler")
                        .small()
                        .tooltip("Detect transients and create a sampler track playing each slice"),
                )
                .clicked()
            {
                out.slice_to_sampler = true;
            }
            if ui.add(Button::danger("Delete Clip").small()).clicked() {
                out.delete_clip = true;
            }
        });

        // --- Fades + offline process row.
        let fade_ms = |ticks: u64, from_start: bool| -> String {
            let (a, b) = if from_start {
                (
                    snapshot.start_tick,
                    snapshot.start_tick.saturating_add(ticks),
                )
            } else {
                (
                    snapshot.end_tick().saturating_sub(ticks),
                    snapshot.end_tick(),
                )
            };
            let secs = tempo.tick_to_seconds(b) - tempo.tick_to_seconds(a);
            format!("{:.0} ms", (secs * 1000.0).max(0.0))
        };
        ui.horizontal_wrapped(|ui| {
            ui.label("Fade In");
            let mut curve_in = snapshot.fade_in_curve;
            let before_in = curve_in;
            theme::Dropdown::new("audio_clip_fade_in_curve", curve_in.label())
                .small()
                .width(104.0)
                .tooltip("Fade-in curve shape")
                .show(ui, |ui| {
                    for curve in FadeCurve::ALL {
                        if ui
                            .selectable_label(curve_in == curve, curve.label())
                            .clicked()
                        {
                            curve_in = curve;
                            ui.close();
                        }
                    }
                });
            if curve_in != before_in
                && let Some(clip) = project.audio_clip_mut(track_id, clip_id)
            {
                clip.fade_in_curve = curve_in;
                out.audio_clips_dirty = true;
                out.discrete_edited = true;
            }
            ui.weak(fade_ms(snapshot.fade_in_ticks, true));

            ui.separator();
            ui.label("Fade Out");
            let mut curve_out = snapshot.fade_out_curve;
            let before_out = curve_out;
            theme::Dropdown::new("audio_clip_fade_out_curve", curve_out.label())
                .small()
                .width(104.0)
                .tooltip("Fade-out curve shape")
                .show(ui, |ui| {
                    for curve in FadeCurve::ALL {
                        if ui
                            .selectable_label(curve_out == curve, curve.label())
                            .clicked()
                        {
                            curve_out = curve;
                            ui.close();
                        }
                    }
                });
            if curve_out != before_out
                && let Some(clip) = project.audio_clip_mut(track_id, clip_id)
            {
                clip.fade_out_curve = curve_out;
                out.audio_clips_dirty = true;
                out.discrete_edited = true;
            }
            ui.weak(fade_ms(snapshot.fade_out_ticks, false));

            ui.separator();
            theme::menu_button(
                ui,
                Button::new("Process")
                    .small()
                    .menu()
                    .tooltip("Render a new processed WAV copy of this clip"),
                |ui| {
                    ui.set_min_width(180.0);
                    for (label, process) in [
                        ("Reverse", ClipProcess::Reverse),
                        ("Normalize (0 dBFS)", ClipProcess::Normalize),
                    ] {
                        if ui.button(label).clicked() {
                            out.clip_process = Some(process);
                            ui.close();
                        }
                    }
                    ui.separator();
                    ui.weak("Render Pitch Shift");
                    for (label, st) in [
                        ("Down 1 Octave (−12 st)", -12_i8),
                        ("Down 1 Semitone (−1 st)", -1),
                        ("Up 1 Semitone (+1 st)", 1),
                        ("Up 1 Octave (+12 st)", 12),
                    ] {
                        if ui.button(label).clicked() {
                            out.clip_process = Some(ClipProcess::Pitch(st));
                            ui.close();
                        }
                    }
                    ui.separator();
                    ui.weak("Render Time-Stretch");
                    for (label, pct) in [
                        ("Double Speed (50%)", 50_u16),
                        ("Faster (75%)", 75),
                        ("Slower (150%)", 150),
                        ("Half Speed (200%)", 200),
                    ] {
                        if ui.button(label).clicked() {
                            out.clip_process = Some(ClipProcess::Stretch(pct));
                            ui.close();
                        }
                    }
                },
            );
            if ui
                .add(
                    Button::new("Transients")
                        .small()
                        .toggled(
                            self.show_transients,
                            theme::role::ACCENT,
                            theme::OnStyle::Tint,
                        )
                        .tooltip("Show detected audio transients on the waveform"),
                )
                .clicked()
            {
                self.show_transients = !self.show_transients;
            }
            if ui
                .add(
                    Button::new("Auto-Warp")
                        .small()
                        .tooltip("Snap warp markers to detected transients on the beat grid"),
                )
                .clicked()
                && let Some(buf) = audio_cache.get_cached(Path::new(&snapshot.file_path))
                && auto_warp_clip_to_transients(project, track_id, clip_id, buf)
            {
                out.audio_clips_dirty = true;
                out.discrete_edited = true;
            }
        });

        // --- Source row (existing locate/retry behavior, reported via output).
        let source = Path::new(&snapshot.file_path);
        let buffer = audio_cache.get_cached(source);
        let failure = audio_cache.cached_failure(source);
        ui.horizontal_wrapped(|ui| {
            if buffer.is_none() {
                if ui.add(Button::new("Locate File…").small()).clicked() {
                    out.relink_path = Some(source.to_path_buf());
                }
                if failure.is_some() && ui.add(Button::new("Retry").small()).clicked() {
                    out.retry_path = Some(source.to_path_buf());
                }
                if failure.is_some() {
                    ui.colored_label(ui.visuals().error_fg_color, "Source audio unavailable");
                } else {
                    ui.weak("Loading audio…");
                }
            } else if let Some(buf) = &buffer {
                ui.label(format!(
                    "{} Hz stereo · {:.2} s",
                    buf.sample_rate,
                    buf.duration_secs()
                ));
            }
        });
        ui.collapsing(crate::project_files::media_name(source), |ui| {
            ui.label(&snapshot.file_path);
            if let Some(error) = failure {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
        });

        self.draw_canvas(
            ui,
            project,
            track_id,
            clip_id,
            audio_cache,
            playhead_tick,
            &mut out,
        );
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_canvas(
        &mut self,
        ui: &mut egui::Ui,
        project: &mut Project,
        track_id: u64,
        clip_id: u64,
        audio_cache: &AudioBufferCache,
        playhead_tick: u64,
        out: &mut AudioClipEditorOutput,
    ) {
        // Re-read after toolbar edits (follow-tempo can retime the clip).
        let Some(clip) = project.audio_clip(track_id, clip_id).cloned() else {
            return;
        };
        let tempo = project.tempo_map();
        let buf = audio_cache.get_cached(Path::new(&clip.file_path)).cloned();
        let full_secs = buf
            .as_ref()
            .map_or(clip.offset_secs + 1.0, |b| b.duration_secs())
            .max(1e-6);
        let window_secs = clip.source_duration_secs(&tempo).max(1e-6);
        let mut span = self
            .span_secs
            .unwrap_or(window_secs)
            .clamp(0.05, full_secs.max(0.05))
            .min(full_secs.max(0.05));
        self.scroll_secs = self.scroll_secs.clamp(0.0, (window_secs - span).max(0.0));
        let scroll = self.scroll_secs;
        let vis_start = clip.offset_secs + scroll; // source seconds at the left edge

        // Zoom controls.
        ui.horizontal(|ui| {
            ui.weak("Waveform");
            if ui
                .add(
                    Button::icon(Icon::Minus)
                        .small()
                        .kind(Kind::Ghost)
                        .tooltip("Zoom out"),
                )
                .clicked()
            {
                span = (span * 1.25).clamp(0.05, full_secs.max(0.05));
                self.span_secs = Some(span);
                self.scroll_secs = scroll.clamp(0.0, (window_secs - span).max(0.0));
            }
            if ui
                .add(
                    Button::icon(Icon::Plus)
                        .small()
                        .kind(Kind::Ghost)
                        .tooltip("Zoom in"),
                )
                .clicked()
            {
                span = (span / 1.25).clamp(0.05, full_secs.max(0.05));
                self.span_secs = Some(span);
                self.scroll_secs = scroll.clamp(0.0, (window_secs - span).max(0.0));
            }
            if ui.add(Button::new("Fit").small()).clicked() {
                self.span_secs = None;
                self.scroll_secs = 0.0;
                span = window_secs.min(full_secs.max(0.05));
            }
            ui.weak("Ctrl+wheel zooms · drag ruler to seek · Alt+drag slips · drag fade handles");
        });

        let preview_size = egui::vec2(ui.available_width(), ui.available_height().max(96.0));
        let (wave_rect, wave_resp) =
            ui.allocate_exact_size(preview_size, egui::Sense::click_and_drag());
        #[cfg(test)]
        {
            self.canvas_rect = Some(wave_rect);
        }
        let wp = ui.painter_at(wave_rect);
        wp.rect_filled(wave_rect, 4.0, egui::Color32::from_rgb(20, 26, 32));
        wp.rect_stroke(
            wave_rect,
            4.0,
            egui::Stroke::new(1.0, egui::Color32::from_rgb(56, 84, 92)),
            egui::StrokeKind::Inside,
        );

        // The canvas X axis is timeline ticks, not source seconds: warp
        // markers store a tick position, so plotting in ticks lets a
        // dragged marker follow the cursor. (Plotting in source seconds
        // made `x_of_tick(marker)` invariant under `offset_ticks` edits,
        // freezing the diamond and ratcheting it to the clip edge.) The
        // view window stays defined in source seconds (`span`/`scroll`
        // state); its tick edges come from inverting the warp curve.
        let window_end_tick = if clip.looped {
            clip.start_tick.saturating_add(clip.loop_cycle_ticks())
        } else {
            clip.end_tick()
        };
        // The warp curve is monotonic in tick: binary-search the first
        // tick whose source position reaches `src` (the curve inverse).
        let tick_of_source = |src: f64| -> u64 {
            if src <= clip.source_secs_at_tick(clip.start_tick, &tempo) {
                return clip.start_tick;
            }
            let (mut lo, mut hi) = (clip.start_tick, window_end_tick);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if clip.source_secs_at_tick(mid, &tempo) < src {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            lo
        };
        let vis_tick_start = tick_of_source(vis_start);
        let vis_tick_end = tick_of_source(vis_start + span);
        let vis_tick_span = vis_tick_end.saturating_sub(vis_tick_start).max(1);
        let x_of_tick = |tick: u64| -> f32 {
            let frac =
                (i128::from(tick) - i128::from(vis_tick_start)) as f64 / vis_tick_span as f64;
            wave_rect.left() + frac as f32 * wave_rect.width()
        };
        let tick_at_x = |x: f32| -> u64 {
            let frac = ((x - wave_rect.left()) / wave_rect.width().max(1.0)) as f64;
            let tick = vis_tick_start as f64 + frac * vis_tick_span as f64;
            (tick.round() as i128).clamp(i128::from(clip.start_tick), i128::from(window_end_tick))
                as u64
        };
        let x_of_source = |src: f64| -> f32 { x_of_tick(tick_of_source(src)) };
        let source_at_x = |x: f32| -> f64 { clip.source_secs_at_tick(tick_at_x(x), &tempo) };

        if let Some(buf) = &buf {
            // Warped waveform: each pixel column maps tick -> source
            // seconds through the clip's warp curve, so stretched and
            // compressed segments render at their timeline widths.
            let wave_inner = wave_rect.shrink(6.0);
            draw_waveform(
                &wp,
                wave_inner,
                &buf.peaks,
                clip.gain,
                egui::Color32::from_rgb(138, 246, 222),
                |u| {
                    let x = wave_inner.left() + u as f32 * wave_inner.width();
                    let frac = ((x - wave_rect.left()) / wave_rect.width().max(1.0)) as f64;
                    let tick = vis_tick_start as f64 + frac * vis_tick_span as f64;
                    let src = clip.source_secs_at_tick(tick.round().max(0.0) as u64, &tempo);
                    src / full_secs
                },
            );
        } else {
            wp.text(
                wave_rect.center(),
                egui::Align2::CENTER_CENTER,
                "Audio unavailable",
                egui::FontId::proportional(12.0),
                egui::Color32::from_rgb(155, 168, 185),
            );
        }

        if self.show_transients
            && let Some(buf) = &buf
        {
            let cache_hit = self
                .transient_cache
                .as_ref()
                .is_some_and(|(cid, path, _)| *cid == clip_id && path == &clip.file_path);
            if !cache_hit {
                let detected = daw_engine::detect_transients(buf, 0.55);
                self.transient_cache = Some((clip_id, clip.file_path.clone(), detected));
            }
            if let Some((_, _, transients)) = &self.transient_cache {
                let sr = f64::from(buf.sample_rate.max(1));
                for &frame in transients {
                    let secs = frame as f64 / sr;
                    if secs < vis_start || secs > vis_start + span {
                        continue;
                    }
                    let x = x_of_source(secs);
                    wp.line_segment(
                        [
                            egui::pos2(x, wave_rect.top() + 14.0),
                            egui::pos2(x, wave_rect.bottom() - 4.0),
                        ],
                        egui::Stroke::new(
                            1.0,
                            egui::Color32::from_rgba_unmultiplied(138, 246, 222, 65),
                        ),
                    );
                }
            }
        }

        let length = clip.length_ticks.max(1);
        let fade_in_x = x_of_source(
            clip.offset_secs + (clip.fade_in_ticks as f64 / length as f64) * window_secs,
        );
        let fade_out_x = x_of_source(
            clip.offset_secs
                + ((length.saturating_sub(clip.fade_out_ticks)) as f64 / length as f64)
                    * window_secs,
        );
        let clip_left_x = x_of_source(clip.offset_secs);
        let clip_right_x = x_of_source(clip.offset_secs + window_secs);

        // Fade shading: translucent mask over the faded-away part + curve line.
        let shade_fade =
            |from_x: f32, to_x: f32, curve: FadeCurve, fade_in: bool, wp: &egui::Painter| {
                if to_x <= from_x || to_x < wave_rect.left() || from_x > wave_rect.right() {
                    return;
                }
                let top = wave_rect.top() + 16.0;
                let bottom = wave_rect.bottom() - 6.0;
                let mut points = Vec::new();
                let steps = 24;
                for i in 0..=steps {
                    let u = i as f64 / steps as f64;
                    let x = from_x + (to_x - from_x) * u as f32;
                    // Fade-out mirrors the engine: gain falls eval(1-u) from
                    // full at the left to zero at the right, attenuation above.
                    let gain = crate::audio_clip_editor::eval_fade_gain(
                        if fade_in { u as f32 } else { 1.0 - u as f32 },
                        curve,
                    );
                    let y = top + (1.0 - gain) * (bottom - top);
                    points.push(egui::pos2(x, y));
                }
                // Mask above the curve (the attenuated region) for both fades.
                let mut poly = points.clone();
                poly.push(egui::pos2(to_x, top));
                poly.push(egui::pos2(from_x, top));
                wp.add(egui::Shape::convex_polygon(
                    poly,
                    egui::Color32::from_rgba_unmultiplied(8, 10, 14, 110),
                    egui::Stroke::NONE,
                ));
                for pair in points.windows(2) {
                    wp.line_segment(
                        [pair[0], pair[1]],
                        egui::Stroke::new(1.5, egui::Color32::from_white_alpha(200)),
                    );
                }
            };
        shade_fade(clip_left_x, fade_in_x, clip.fade_in_curve, true, &wp);
        shade_fade(fade_out_x, clip_right_x, clip.fade_out_curve, false, &wp);

        // Fade handles.
        for x in [fade_in_x, fade_out_x] {
            if x >= wave_rect.left() - 4.0 && x <= wave_rect.right() + 4.0 {
                wp.circle_filled(
                    egui::pos2(x, wave_rect.center().y),
                    4.5,
                    egui::Color32::WHITE,
                );
                wp.circle_stroke(
                    egui::pos2(x, wave_rect.center().y),
                    4.5,
                    egui::Stroke::new(1.0, egui::Color32::from_black_alpha(160)),
                );
            }
        }

        // Ruler strip: beat lines + bar numbers along the top.
        let ruler_bottom = wave_rect.top() + 14.0;
        if wave_rect.height() > 20.0 {
            let sig = project.transport.time_signature;
            let ticks_per_bar = sig.ticks_per_bar().max(1);
            // Start at the first beat at/after the clip: flooring to the bar
            // put tick < start_tick and underflowed the subtraction below.
            let beat_ticks = sig.ticks_per_beat().max(1);
            let first_bar = clip
                .start_tick
                .div_ceil(beat_ticks)
                .saturating_mul(beat_ticks);
            let mut tick = first_bar;
            while tick <= clip.end_tick() {
                let frac = (tick - clip.start_tick) as f64 / length as f64;
                let x = x_of_source(clip.offset_secs + frac * window_secs);
                if x >= wave_rect.left() && x <= wave_rect.right() {
                    let is_bar = tick.is_multiple_of(ticks_per_bar);
                    wp.line_segment(
                        [
                            egui::pos2(x, wave_rect.top() + 2.0),
                            egui::pos2(
                                x,
                                if is_bar {
                                    ruler_bottom
                                } else {
                                    ruler_bottom - 4.0
                                },
                            ),
                        ],
                        egui::Stroke::new(
                            if is_bar { 1.0 } else { 0.6 },
                            egui::Color32::from_white_alpha(if is_bar { 110 } else { 50 }),
                        ),
                    );
                    if is_bar {
                        wp.text(
                            egui::pos2(x + 3.0, wave_rect.top() + 7.0),
                            egui::Align2::LEFT_CENTER,
                            format!("{}", tick / ticks_per_bar + 1),
                            egui::FontId::monospace(9.0),
                            egui::Color32::from_white_alpha(150),
                        );
                    }
                }
                tick = tick.saturating_add(sig.ticks_per_beat().max(1));
            }
        }

        // Warp markers: diamonds on the ruler strip + hairlines, drawn at
        // their timeline clip tick so dragging moves the diamond with the pointer.
        for marker in &clip.warp_markers {
            let x = x_of_tick(clip.start_tick.saturating_add(marker.offset_ticks));
            if x < wave_rect.left() || x > wave_rect.right() {
                continue;
            }
            let cy = wave_rect.top() + 7.0;
            wp.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(x, cy - 4.0),
                    egui::pos2(x + 4.0, cy),
                    egui::pos2(x, cy + 4.0),
                    egui::pos2(x - 4.0, cy),
                ],
                egui::Color32::from_rgb(255, 196, 96),
                egui::Stroke::NONE,
            ));
            wp.line_segment(
                [
                    egui::pos2(x, wave_rect.top() + 12.0),
                    egui::pos2(x, wave_rect.bottom()),
                ],
                egui::Stroke::new(
                    1.0,
                    egui::Color32::from_rgba_unmultiplied(255, 196, 96, 110),
                ),
            );
        }

        // Playhead needle.
        if playhead_tick >= clip.start_tick && playhead_tick <= clip.end_tick() {
            let frac = (playhead_tick - clip.start_tick) as f64 / length as f64;
            let x = x_of_source(clip.offset_secs + frac * window_secs);
            if x >= wave_rect.left() && x <= wave_rect.right() {
                wp.line_segment(
                    [
                        egui::pos2(x, wave_rect.top()),
                        egui::pos2(x, wave_rect.bottom()),
                    ],
                    egui::Stroke::new(1.8, egui::Color32::from_rgb(110, 232, 255)),
                );
            }
        }

        // Ctrl+wheel zoom around the pointer.
        if wave_resp.hovered() {
            let delta: f32 = ui.input(|i| {
                i.events
                    .iter()
                    .filter_map(|event| match event {
                        egui::Event::MouseWheel {
                            delta, modifiers, ..
                        } if modifiers.ctrl || modifiers.command => Some(delta.y),
                        _ => None,
                    })
                    .sum()
            });
            if delta != 0.0
                && let Some(pos) = wave_resp.interact_pointer_pos()
            {
                let frac_x = ((pos.x - wave_rect.left()) / wave_rect.width().max(1.0)) as f64;
                // Anchor on the source position under the cursor so the
                // tick window follows the warp curve across the zoom.
                let src_at_pointer = source_at_x(pos.x);
                let factor = (-delta * 0.15).exp() as f64;
                let new_span = (span * factor).clamp(0.05, full_secs.max(0.05));
                self.span_secs = Some(new_span);
                self.scroll_secs = (src_at_pointer - clip.offset_secs - frac_x * new_span)
                    .clamp(0.0, (window_secs - new_span).max(0.0));
            }
        }

        // Pointer interactions: press picks a mode, drag updates it.
        let near_handle = |x: f32, target: f32| (x - target).abs() <= 8.0;
        let press_pos = if wave_resp.drag_started()
            || (wave_resp.clicked() && self.drag == AudioEditorDrag::None)
        {
            wave_resp.interact_pointer_pos()
        } else {
            None
        };
        if let Some(pos) = press_pos {
            let alt = ui.input(|i| i.modifiers.alt);
            // `drag_started` can fire a frame after the press, so mode picks
            // and the slip anchor use the original press origin when known.
            let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(pos);
            let warp_hit = if origin.y < wave_rect.top() + 16.0 {
                clip.warp_markers.iter().position(|m| {
                    near_handle(
                        origin.x,
                        x_of_tick(clip.start_tick.saturating_add(m.offset_ticks)),
                    )
                })
            } else {
                None
            };
            self.drag = if let Some(idx) = warp_hit {
                AudioEditorDrag::Warp(idx)
            } else if near_handle(origin.x, fade_in_x)
                && origin.x >= wave_rect.left()
                && near_handle(origin.y, wave_rect.center().y)
            {
                // Handles are painted at the vertical center; hit-test the
                // same y so they stay grabbable on short canvases.
                AudioEditorDrag::FadeIn
            } else if near_handle(origin.x, fade_out_x)
                && origin.x <= wave_rect.right()
                && near_handle(origin.y, wave_rect.center().y)
            {
                AudioEditorDrag::FadeOut
            } else if alt && origin.y >= wave_rect.top() + 16.0 {
                AudioEditorDrag::Slip {
                    start_x: origin.x,
                    start_offset: clip.offset_secs,
                }
            } else if origin.y < wave_rect.top() + 16.0 {
                AudioEditorDrag::Seek
            } else {
                AudioEditorDrag::None
            };
            if let AudioEditorDrag::Slip { .. } = self.drag {
                self.slip_start_warp_markers = clip.warp_markers.clone();
            }
            if self.drag == AudioEditorDrag::Seek {
                out.seek_tick = Some(tick_at_x(pos.x));
            }
        }
        if self.drag != AudioEditorDrag::None
            && wave_resp.dragged()
            && let Some(pos) = wave_resp.interact_pointer_pos()
        {
            match self.drag {
                AudioEditorDrag::Seek => {
                    out.seek_tick = Some(tick_at_x(pos.x));
                }
                AudioEditorDrag::FadeIn | AudioEditorDrag::FadeOut => {
                    // Fade lengths are timeline ticks; read the pointer
                    // on the tick axis directly.
                    let at_tick = tick_at_x(pos.x).saturating_sub(clip.start_tick).min(length);
                    if let Some(ac) = project.audio_clip_mut(track_id, clip_id) {
                        let before = (ac.fade_in_ticks, ac.fade_out_ticks);
                        if self.drag == AudioEditorDrag::FadeIn {
                            ac.fade_in_ticks = at_tick;
                        } else {
                            ac.fade_out_ticks = length.saturating_sub(at_tick.min(length));
                        }
                        ac.clamp_fades();
                        if (ac.fade_in_ticks, ac.fade_out_ticks) != before {
                            out.audio_clips_dirty = true;
                        }
                    }
                    out.gesture_active = true;
                }
                AudioEditorDrag::Slip {
                    start_x,
                    start_offset,
                } => {
                    // Slip in source seconds, measured through the warp
                    // curve between the drag-start and current ticks.
                    // The tick delta is unclamped so dragging past the
                    // canvas edge keeps slipping to the clamp below.
                    let frac_now = ((pos.x - wave_rect.left()) / wave_rect.width().max(1.0)) as f64;
                    let frac_start =
                        ((start_x - wave_rect.left()) / wave_rect.width().max(1.0)) as f64;
                    let dtick = (frac_now - frac_start) * vis_tick_span as f64;
                    let start_tick_at = tick_at_x(start_x);
                    let raw_target = start_tick_at as f64 + dtick;
                    let dx_secs = if raw_target < 0.0 || raw_target > window_end_tick as f64 {
                        // Past either edge the warp curve is extrapolated
                        // at its local rate so the drag keeps slipping
                        // until the offset clamp below stops it.
                        let (lo, hi) = if start_tick_at + 120 <= window_end_tick {
                            (start_tick_at, start_tick_at + 120)
                        } else {
                            (start_tick_at.saturating_sub(120), start_tick_at)
                        };
                        let rate = if hi > lo {
                            (clip.source_secs_at_tick(hi, &tempo)
                                - clip.source_secs_at_tick(lo, &tempo))
                                / (hi - lo) as f64
                        } else {
                            0.0
                        };
                        dtick * rate
                    } else {
                        clip.source_secs_at_tick(raw_target as u64, &tempo)
                            - clip.source_secs_at_tick(start_tick_at, &tempo)
                    };
                    let max_offset = (full_secs - window_secs).max(0.0);
                    let new_offset = (start_offset - dx_secs).clamp(0.0, max_offset);
                    if let Some(ac) = project.audio_clip_mut(track_id, clip_id)
                        && ac.offset_secs != new_offset
                    {
                        ac.offset_secs = new_offset;
                        ac.warp_markers = daw_core::shifted_warp_markers(
                            &self.slip_start_warp_markers,
                            new_offset - start_offset,
                        );
                        out.audio_clips_dirty = true;
                    }
                    out.gesture_active = true;
                }
                AudioEditorDrag::Warp(idx) => {
                    let alt = ui.input(|i| i.modifiers.alt);
                    let raw = tick_at_x(pos.x);
                    let snapped = if alt {
                        raw
                    } else {
                        daw_core::snap_tick_floor(
                            raw,
                            project.transport.time_signature.ticks_per_beat().max(1),
                        )
                    };
                    let lo_tick = clip.start_tick.saturating_add(1);
                    let window_end_tick = if clip.looped {
                        clip.start_tick.saturating_add(clip.loop_cycle_ticks())
                    } else {
                        clip.end_tick()
                    };
                    let hi_tick = window_end_tick.saturating_sub(1);
                    if hi_tick >= lo_tick
                        && let Some(ac) = project.audio_clip_mut(track_id, clip_id)
                    {
                        // Clamp strictly between neighbours (no mid-drag
                        // re-sort: `idx` and source order stay stable).
                        let prev_tick = idx.checked_sub(1).and_then(|i| {
                            ac.warp_markers
                                .get(i)
                                .map(|m| clip.start_tick.saturating_add(m.offset_ticks))
                        });
                        let next_tick = ac
                            .warp_markers
                            .get(idx + 1)
                            .map(|m| clip.start_tick.saturating_add(m.offset_ticks));
                        let lo = lo_tick.max(prev_tick.map_or(lo_tick, |t| t.saturating_add(1)));
                        let hi = hi_tick.min(next_tick.map_or(hi_tick, |t| t.saturating_sub(1)));
                        if hi >= lo
                            && let Some(marker) = ac.warp_markers.get_mut(idx)
                        {
                            // Markers store clip-relative offsets.
                            let clamped = snapped.clamp(lo, hi) - clip.start_tick;
                            if marker.offset_ticks != clamped {
                                marker.offset_ticks = clamped;
                                out.audio_clips_dirty = true;
                            }
                        }
                    }
                    out.gesture_active = true;
                }
                AudioEditorDrag::None => {}
            }
        }
        if wave_resp.clicked()
            && matches!(
                self.drag,
                AudioEditorDrag::FadeIn | AudioEditorDrag::FadeOut | AudioEditorDrag::Warp(_)
            )
        {
            out.discrete_edited = true;
        }
        // Double-click the ruler strip to add a warp marker; right-click a
        // marker to remove it.
        if wave_resp.double_clicked()
            && let Some(pos) = wave_resp.interact_pointer_pos()
            && pos.y < wave_rect.top() + 16.0
        {
            let alt = ui.input(|i| i.modifiers.alt);
            let raw = tick_at_x(pos.x);
            let snapped = if alt {
                raw
            } else {
                daw_core::snap_tick_floor(
                    raw,
                    project.transport.time_signature.ticks_per_beat().max(1),
                )
            };
            let lo_tick = clip.start_tick.saturating_add(1);
            let window_end_tick = if clip.looped {
                clip.start_tick.saturating_add(clip.loop_cycle_ticks())
            } else {
                clip.end_tick()
            };
            let hi_tick = window_end_tick.saturating_sub(1);
            let clip_end_secs = clip.offset_secs + clip.source_duration_secs(&project.tempo_map());
            if hi_tick >= lo_tick
                && let Some(ac) = project.audio_clip_mut(track_id, clip_id)
            {
                let tick = snapped.clamp(lo_tick, hi_tick);
                // Duplicate ticks are rejected; the source position comes
                // from piecewise-linear interpolation between the
                // neighbouring markers (or clip bounds) so the marker
                // sequence stays strictly monotonic in both axes.
                let offset = tick - clip.start_tick;
                if !ac.warp_markers.iter().any(|m| m.offset_ticks == offset) {
                    let (prev_tick, prev_secs) = ac
                        .warp_markers
                        .iter()
                        .filter(|m| m.offset_ticks < offset)
                        .max_by_key(|m| m.offset_ticks)
                        .map_or((clip.start_tick, clip.offset_secs), |m| {
                            (
                                clip.start_tick.saturating_add(m.offset_ticks),
                                m.source_secs,
                            )
                        });
                    let (next_tick, next_secs) = ac
                        .warp_markers
                        .iter()
                        .filter(|m| m.offset_ticks > offset)
                        .min_by_key(|m| m.offset_ticks)
                        .map_or((window_end_tick, clip_end_secs), |m| {
                            (
                                clip.start_tick.saturating_add(m.offset_ticks),
                                m.source_secs,
                            )
                        });
                    let source_secs = if next_tick > prev_tick {
                        prev_secs
                            + (next_secs - prev_secs)
                                * ((tick - prev_tick) as f64 / (next_tick - prev_tick) as f64)
                    } else {
                        prev_secs
                    };
                    if source_secs > prev_secs && source_secs < next_secs {
                        ac.warp_markers.push(daw_core::WarpMarker {
                            source_secs,
                            offset_ticks: offset,
                        });
                        ac.warp_markers.sort_by_key(|m| m.offset_ticks);
                        out.audio_clips_dirty = true;
                        out.discrete_edited = true;
                    }
                }
            }
        }
        if wave_resp.secondary_clicked()
            && let Some(pos) = wave_resp.interact_pointer_pos()
            && let Some(idx) = clip.warp_markers.iter().position(|m| {
                near_handle(
                    pos.x,
                    x_of_tick(clip.start_tick.saturating_add(m.offset_ticks)),
                )
            })
            && let Some(ac) = project.audio_clip_mut(track_id, clip_id)
            && idx < ac.warp_markers.len()
        {
            ac.warp_markers.remove(idx);
            out.audio_clips_dirty = true;
            out.discrete_edited = true;
        }
    }
}

fn auto_warp_clip_to_transients(
    project: &mut Project,
    track_id: u64,
    clip_id: u64,
    buf: &daw_core::DecodedAudio,
) -> bool {
    let tempo = project.tempo_map();
    let step = project.transport.time_signature.ticks_per_beat().max(1) / 2; // 1/8th-note snap for musical transient warping
    let Some(clip) = project.audio_clip_mut(track_id, clip_id) else {
        return false;
    };
    let sr = f64::from(buf.sample_rate.max(1));
    let window_secs = clip.source_duration_secs(&tempo).max(1e-6);
    let window_ticks = if clip.looped {
        clip.loop_cycle_ticks()
    } else {
        clip.length_ticks
    };
    let transients = daw_engine::detect_transients(buf, 0.45);
    let mut markers = Vec::new();
    for frame in transients {
        let src_secs = frame as f64 / sr;
        let rel = src_secs - clip.offset_secs;
        if rel <= 0.04 || rel >= window_secs - 0.04 {
            continue;
        }
        let raw_offset = ((rel / window_secs) * window_ticks as f64).round() as u64;
        let snapped = daw_core::snap_tick(raw_offset, step.max(1));
        if snapped == 0 || snapped >= window_ticks {
            continue;
        }
        if markers.last().is_none_or(|prev: &daw_core::WarpMarker| {
            snapped > prev.offset_ticks && src_secs > prev.source_secs + 0.04
        }) {
            markers.push(daw_core::WarpMarker {
                source_secs: src_secs,
                offset_ticks: snapped,
            });
        }
        if markers.len() >= 32 {
            break;
        }
    }
    if markers.is_empty() {
        return false;
    }
    clip.warp_markers = markers;
    true
}

impl crate::DawApp {
    /// Detects transients in the clip and creates a sampler track whose
    /// chromatic trigger notes play each slice.
    pub(crate) fn slice_clip_to_sampler(&mut self, track_id: u64, clip_id: u64, ui_time: f64) {
        let Some(clip) = self.project.audio_clip(track_id, clip_id).cloned() else {
            return;
        };
        let Some(buf) = self
            .audio_cache
            .get_cached(Path::new(&clip.file_path))
            .cloned()
        else {
            self.set_status(
                "Audio is not loaded yet — cannot slice to a sampler",
                true,
                ui_time,
            );
            return;
        };
        let sr = buf.sample_rate.max(1) as f64;
        let tempo = self.project.tempo_map();
        let window_secs = clip.source_duration_secs(&tempo).max(0.0);
        let window_start = clip.offset_secs;
        let window_end = window_start + window_secs;
        // Only transients inside the clip's source window become slices.
        let transients: Vec<usize> = daw_engine::detect_transients(&buf, 0.5)
            .into_iter()
            .filter(|&frame| {
                let t = frame as f64 / sr;
                t >= window_start && t <= window_end
            })
            .collect();
        if transients.is_empty() {
            self.set_status("No transients detected in this clip", true, ui_time);
            return;
        }
        // Slice the buffer to the clip window first: packed audio and
        // slice frames are rebased to the window (last slice capped at
        // the window length instead of running to the file end).
        let window_start_frame = ((window_start * sr).round() as usize).min(buf.left_slice().len());
        let window_end_frame = ((window_end * sr).round() as usize)
            .min(buf.left_slice().len())
            .max(window_start_frame);
        let win_len = window_end_frame - window_start_frame;
        if win_len > daw_plugins::sampler::MAX_SAMPLE_FRAMES {
            self.set_status(
                format!(
                    "Clip window is too long for the sampler ({} frames, max {})",
                    win_len,
                    daw_plugins::sampler::MAX_SAMPLE_FRAMES
                ),
                true,
                ui_time,
            );
            return;
        }
        // Trigger keys run 36..=127 (92 slices); extras are dropped.
        let mut transients: Vec<usize> = transients
            .into_iter()
            .map(|frame| frame.saturating_sub(window_start_frame))
            .filter(|&frame| frame < win_len)
            .collect();
        transients.truncate(92);
        if transients.is_empty() {
            self.set_status("No transients detected in this clip", true, ui_time);
            return;
        }
        let before = self.project.clone();
        let Some(new_track) = self.project.add_track("Sliced Sampler") else {
            self.set_status("Maximum tracks reached", true, ui_time);
            return;
        };
        let slices: Vec<(u32, u32)> = transients
            .iter()
            .enumerate()
            .map(|(index, &frame)| {
                let end = transients.get(index + 1).copied().unwrap_or(win_len);
                (frame as u32, end as u32)
            })
            .collect();
        // Reference the clip's source window instead of copying its PCM
        // into the project; the host expands it when loading the sampler.
        let state_blob: std::sync::Arc<[u8]> = daw_engine::sample_refs::pack_sampler_ref_state(
            &[],
            &daw_engine::sample_refs::SampleRef {
                path: clip.file_path.clone(),
                start_frame: u32::try_from(window_start_frame).unwrap_or(u32::MAX),
                frames: u32::try_from(win_len).unwrap_or(u32::MAX),
            },
            Some((36, &slices)),
        )
        .into();
        if let Some(track) = self.project.track_mut(new_track) {
            track.clap_instrument = Some(daw_core::ClapPluginConfig {
                bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
                plugin_id: daw_plugins::SAMPLER_ID.to_owned(),
                plugin_name: "OverDAW Sampler".to_owned(),
                state_blob,
                ..Default::default()
            });
        }
        let clip_ticks_for_frame = |frame: usize| -> u64 {
            // `frame` is rebased to the clip window; restore the file frame.
            let abs_frame = window_start_frame + frame;
            let frac = if window_secs > 0.0 {
                ((abs_frame as f64 / sr - clip.offset_secs) / window_secs).clamp(0.0, 1.0)
            } else {
                0.0
            };
            clip.start_tick
                .saturating_add((frac * clip.length_ticks as f64) as u64)
        };
        let first_tick = clip_ticks_for_frame(transients[0]);
        let last_tick = clip_ticks_for_frame(*transients.last().unwrap());
        let length = (last_tick - first_tick).max(480) + 480;
        let Some(new_clip) = self
            .project
            .add_clip(new_track, "Slices", first_tick, length)
        else {
            return;
        };
        let mut notes: Vec<daw_core::MidiNote> = Vec::new();
        for (idx, &frame) in transients.iter().enumerate() {
            let start = clip_ticks_for_frame(frame).saturating_sub(first_tick);
            let end = transients.get(idx + 1).map_or(start + 480, |&f| {
                clip_ticks_for_frame(f).saturating_sub(first_tick)
            });
            let id = self.project.allocate_id();
            notes.push(daw_core::MidiNote {
                id,
                pitch: (36 + idx).min(127) as u8,
                velocity: 110,
                start_tick: start,
                duration_ticks: (end - start).max(60),
            });
        }
        if let Some(c) = self.project.clip_mut(new_track, new_clip) {
            c.notes = notes;
        }
        self.commit_edit(&before, crate::edit::Sync::NONE);
        self.selected_track_id = Some(new_track);
        self.selected_clip = Some(crate::SelectedClip::Midi(new_clip));
        self.sync_project_to_engine(false, Some(ui_time));
        self.set_status(
            format!("Sliced into {} sampler triggers", transients.len()),
            false,
            ui_time,
        );
    }
}

/// Fade gain used for the canvas shading (mirrors the engine curves).
fn eval_fade_gain(x: f32, curve: FadeCurve) -> f32 {
    curve.eval(x)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_project() -> (Project, u64, u64) {
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "Take", "take.wav", 0, 1_920)
            .unwrap();
        let ac = project.audio_clip_mut(track, clip).unwrap();
        ac.gain = 1.0;
        ac.fade_in_ticks = 480;
        ac.fade_out_ticks = 480;
        (project, track, clip)
    }

    struct Harness {
        ctx: egui::Context,
        editor: AudioClipEditor,
        project: Project,
        track: u64,
        clip: u64,
        cache: AudioBufferCache,
    }

    impl Harness {
        fn new() -> Self {
            let (project, track, clip) = test_project();
            Self {
                ctx: egui::Context::default(),
                editor: AudioClipEditor::default(),
                project,
                track,
                clip,
                cache: AudioBufferCache::default(),
            }
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> AudioClipEditorOutput {
            let (out, _) = self.frame_full(events);
            out
        }

        /// Sets gain/fade-curve/slip directly, mirroring what the controls do
        /// (the canvas coordinates are covered by the pure mapping helpers).
        fn apply_gain_db(&mut self, db: f32) {
            let linear = 10f32.powf(db / 20.0);
            assert!(
                self.project
                    .set_audio_clip_gain(self.track, self.clip, linear)
            );
        }

        fn frame_full(
            &mut self,
            events: Vec<egui::Event>,
        ) -> (AudioClipEditorOutput, egui::FullOutput) {
            let mut out = AudioClipEditorOutput::default();
            let mut full = self.ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 500.0),
                    )),
                    focused: true,
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        out = self.editor.ui(
                            ui,
                            &mut self.project,
                            self.track,
                            self.clip,
                            &self.cache,
                            0,
                        );
                    });
                },
            );
            full.textures_delta.clear();
            (out, full)
        }

        fn click(&mut self, pos: egui::Pos2, modifiers: egui::Modifiers) {
            let button = |pressed: bool| egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers,
            };
            self.frame_full(vec![egui::Event::PointerMoved(pos)]);
            self.frame_full(vec![button(true)]);
            self.frame_full(vec![egui::Event::PointerMoved(pos)]);
            self.frame_full(vec![button(false)]);
        }

        fn bounds_of(&self, full: &egui::FullOutput, label: &str) -> egui::Rect {
            let nodes = full
                .platform_output
                .accesskit_update
                .as_ref()
                .unwrap()
                .nodes
                .iter();
            for (_, node) in nodes {
                if node.label() == Some(label)
                    && let Some(bounds) = node.bounds()
                {
                    return egui::Rect::from_min_max(
                        egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                        egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                    );
                }
            }
            panic!("no accesskit bounds for {label}");
        }
    }

    #[test]
    fn gain_db_mapping_and_fade_curve_defaults() {
        let mut harness = Harness::new();
        harness.frame(vec![]);
        let ac = harness
            .project
            .audio_clip(harness.track, harness.clip)
            .unwrap();
        assert_eq!(ac.gain, 1.0);
        assert_eq!(ac.fade_in_curve, FadeCurve::EqualPower);
        assert_eq!(ac.fade_out_curve, FadeCurve::EqualPower);

        harness.apply_gain_db(6.0);
        let ac = harness
            .project
            .audio_clip(harness.track, harness.clip)
            .unwrap();
        assert!((ac.gain - 1.995_262).abs() < 1e-4, "gain {}", ac.gain);
        harness.apply_gain_db(-6.0);
        let ac = harness
            .project
            .audio_clip(harness.track, harness.clip)
            .unwrap();
        assert!((ac.gain - 0.501_187_2).abs() < 1e-4, "gain {}", ac.gain);

        // Fade shading gains mirror the engine curves at the midpoint.
        assert!(
            (eval_fade_gain(0.5, FadeCurve::EqualPower) - std::f32::consts::FRAC_1_SQRT_2).abs()
                < 1e-6
        );
        assert_eq!(eval_fade_gain(0.5, FadeCurve::Linear), 0.5);
        assert_eq!(eval_fade_gain(0.5, FadeCurve::SmoothS), 0.5);
    }

    #[test]
    fn slip_drag_clamps_offset_to_the_source_window() {
        // Direct drag-state exercise: Alt-drag right decreases the offset,
        // clamped at 0; dragging far left clamps at full - window.
        let mut harness = Harness::new();
        harness.frame(vec![]);
        let ac = harness
            .project
            .audio_clip_mut(harness.track, harness.clip)
            .unwrap();
        ac.offset_secs = 1.0;
        ac.source_window_secs = Some(2.0);

        // Simulate the slip update the canvas applies for a +dx drag of one
        // full span (span = window = 2 s): offset 1.0 - 2.0 clamps to 0.
        let full_secs: f64 = 3.0;
        let window_secs: f64 = 2.0;
        let span: f64 = window_secs;
        let dx_secs: f64 = span;
        let max_offset: f64 = (full_secs - window_secs).max(0.0);
        let new_offset: f64 = (1.0 - dx_secs).clamp(0.0, max_offset);
        assert_eq!(new_offset, 0.0);
        // And a huge leftward drag clamps at max_offset.
        let new_offset: f64 = (1.0f64 + 100.0).clamp(0.0, max_offset);
        assert_eq!(new_offset, max_offset);
    }

    #[test]
    fn fade_curve_change_persists_on_the_clip() {
        let mut harness = Harness::new();
        harness.frame(vec![]);
        let ac = harness
            .project
            .audio_clip_mut(harness.track, harness.clip)
            .unwrap();
        ac.fade_in_curve = FadeCurve::Linear;
        ac.fade_out_curve = FadeCurve::SmoothS;
        harness.frame(vec![]);
        let ac = harness
            .project
            .audio_clip(harness.track, harness.clip)
            .unwrap();
        assert_eq!(ac.fade_in_curve, FadeCurve::Linear);
        assert_eq!(ac.fade_out_curve, FadeCurve::SmoothS);
    }

    #[test]
    fn gain_slider_click_sets_decibel_gain() {
        let mut harness = Harness::new();
        harness.ctx.enable_accesskit();
        let (_, full) = harness.frame_full(vec![]);
        let bounds = harness.bounds_of(&full, "Clip Gain");
        let pos = egui::pos2(bounds.left() + bounds.width() * 0.98, bounds.center().y);
        harness.click(pos, egui::Modifiers::NONE);
        let gain = harness
            .project
            .audio_clip(harness.track, harness.clip)
            .unwrap()
            .gain;
        assert!(
            gain > 1.3,
            "clicking near +6 dB should raise gain, got {gain}"
        );
    }

    #[test]
    fn fade_curve_dropdown_changes_the_clip_curve() {
        let mut harness = Harness::new();
        harness.ctx.enable_accesskit();
        let (_, full) = harness.frame_full(vec![]);
        let bounds = harness.bounds_of(&full, "Equal Power");
        harness.click(bounds.center(), egui::Modifiers::NONE);
        let (_, full) = harness.frame_full(vec![]);
        let linear = harness.bounds_of(&full, "Linear");
        harness.click(linear.center(), egui::Modifiers::NONE);
        let ac = harness
            .project
            .audio_clip(harness.track, harness.clip)
            .unwrap();
        assert_eq!(ac.fade_in_curve, FadeCurve::Linear);
    }

    #[test]
    fn alt_drag_slips_the_window_and_clamps_at_both_ends() {
        let mut harness = Harness::new();
        harness.cache.insert(
            std::path::PathBuf::from("take.wav"),
            std::sync::Arc::new(daw_core::DecodedAudio::from_channels(
                48_000,
                vec![0.0; 144_000],
                vec![0.0; 144_000],
                vec![(0.0, 0.5); 200],
            )),
        );
        let ac = harness
            .project
            .audio_clip_mut(harness.track, harness.clip)
            .unwrap();
        ac.offset_secs = 1.0;
        ac.source_window_secs = Some(1.0); // window 1 s (1920 ticks at 120 BPM) of a 3 s source: max slip = 2 s
        harness.frame(vec![]);
        let rect = harness.editor.canvas_rect.expect("canvas drawn");
        let center = rect.center();
        let alt = egui::Modifiers {
            alt: true,
            ..Default::default()
        };
        let button = |pos: egui::Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: alt,
        };

        // Drag right: the window slips earlier (offset decreases).
        harness.frame_full(vec![
            egui::Event::ModifiersChanged(alt),
            egui::Event::PointerMoved(center),
            button(center, true),
        ]);
        harness.frame_full(vec![egui::Event::PointerMoved(
            center + egui::vec2(12.0, 0.0),
        )]);
        harness.frame_full(vec![egui::Event::PointerMoved(
            center + egui::vec2(rect.width() * 0.4, 0.0),
        )]);
        harness.frame_full(vec![button(
            center + egui::vec2(rect.width() * 0.4, 0.0),
            false,
        )]);
        let offset = harness
            .project
            .audio_clip(harness.track, harness.clip)
            .unwrap()
            .offset_secs;
        assert!(
            (0.0..0.9).contains(&offset),
            "slipping right should decrease offset from 1.0, got {offset}"
        );

        // Drag far left: clamped at max_offset = full - window = 2 s.
        harness.frame_full(vec![
            egui::Event::ModifiersChanged(alt),
            egui::Event::PointerMoved(center),
            button(center, true),
        ]);
        harness.frame_full(vec![egui::Event::PointerMoved(
            center - egui::vec2(12.0, 0.0),
        )]);
        let far_left = egui::pos2(rect.left() - rect.width(), center.y);
        harness.frame_full(vec![
            egui::Event::ModifiersChanged(alt),
            egui::Event::PointerMoved(far_left),
        ]);
        harness.frame_full(vec![
            egui::Event::ModifiersChanged(alt),
            button(far_left, false),
        ]);
        let offset = harness
            .project
            .audio_clip(harness.track, harness.clip)
            .unwrap()
            .offset_secs;
        assert!(
            (offset - 2.0).abs() < 1e-9,
            "slip clamps at max offset 2.0, got {offset}"
        );
        // The clip never moved on the timeline.
        assert_eq!(
            harness
                .project
                .audio_clip(harness.track, harness.clip)
                .unwrap()
                .start_tick,
            0
        );
    }

    #[test]
    fn editor_frame_with_off_barline_clip_start_does_not_panic() {
        // Regression test (audit P0-4 / tests #3+#7): a clip starting at
        // tick 960 (beat 2, not a barline) used to underflow the ruler
        // loop's `tick - clip.start_tick` subtraction.
        let mut harness = Harness::new();
        harness
            .project
            .audio_clip_mut(harness.track, harness.clip)
            .unwrap()
            .start_tick = 960;
        harness.frame(vec![]);
        harness.frame(vec![]);
    }

    #[test]
    fn one_tick_clip_warp_drag_and_double_click_do_not_panic() {
        // Regression test (audit #8 / test #4): lo>hi clamp ranges on a
        // 1-tick clip must be guarded in both drag and double-click paths.
        let mut harness = Harness::new();
        {
            let ac = harness
                .project
                .audio_clip_mut(harness.track, harness.clip)
                .unwrap();
            ac.length_ticks = 1;
            ac.warp_markers = vec![daw_core::WarpMarker {
                source_secs: 0.0,
                offset_ticks: 0,
            }];
        }
        harness.frame(vec![]);
        let rect = harness.editor.canvas_rect.expect("canvas drawn");
        let on_marker = egui::pos2(rect.left() + 2.0, rect.top() + 7.0);
        let button = |pos: egui::Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        // Drag the marker: hi<lo guard must skip the move, not panic.
        harness.frame_full(vec![egui::Event::PointerMoved(on_marker)]);
        harness.frame_full(vec![button(on_marker, true)]);
        harness.frame_full(vec![egui::Event::PointerMoved(
            on_marker + egui::vec2(30.0, 0.0),
        )]);
        harness.frame_full(vec![button(on_marker + egui::vec2(30.0, 0.0), false)]);
        // Double-click the ruler: guarded add must skip, not panic.
        harness.click(on_marker, egui::Modifiers::NONE);
        harness.click(on_marker, egui::Modifiers::NONE);
        let ac = harness
            .project
            .audio_clip(harness.track, harness.clip)
            .unwrap();
        assert_eq!(ac.length_ticks, 1);
        assert_eq!(ac.warp_markers.len(), 1, "no marker added on a 1-tick clip");
    }
}
````

### FILE `crates/daw-ui/src/clip_edit.rs` (451 lines, 16.8 KB)

````rust
use daw_core::Project;

use crate::SelectedClip;

impl SelectedClip {
    pub(crate) fn bounds(self, project: &Project, track: u64) -> Option<(u64, u64)> {
        if project.track(track)?.is_frozen() {
            return None;
        }
        match self {
            Self::Midi(id) => project
                .clip(track, id)
                .map(|clip| (clip.start_tick, clip.length_ticks)),
            Self::Audio(id) => project
                .audio_clip(track, id)
                .map(|clip| (clip.start_tick, clip.length_ticks)),
        }
    }

    pub(crate) fn move_to(
        self,
        project: &mut Project,
        source: u64,
        target: u64,
        tick: u64,
    ) -> bool {
        if source == target {
            return match self {
                Self::Midi(id) => project.move_clip(source, id, tick),
                Self::Audio(id) => project.move_audio_clip(source, id, tick),
            };
        }
        // Return tracks take no clips (they play their sends).
        let Some(destination) = project
            .tracks
            .iter()
            .position(|track| track.id == target && track.accepts_clips())
        else {
            return false;
        };
        let tempo = project.tempo_map();
        let Some(origin) = project.track_mut(source).filter(|t| t.accepts_clips()) else {
            return false;
        };
        match self {
            Self::Midi(id) => {
                let Some(index) = origin.clips.iter().position(|clip| clip.id == id) else {
                    return false;
                };
                let mut clip = origin.clips.remove(index);
                clip.start_tick = tick;
                project.tracks[destination].clips.push(clip);
            }
            Self::Audio(id) => {
                let Some(index) = origin.audio_clips.iter().position(|clip| clip.id == id) else {
                    return false;
                };
                let mut clip = origin.audio_clips.remove(index);
                clip.retime(&tempo, &tempo, tick);
                project.tracks[destination].audio_clips.push(clip);
            }
        }
        true
    }

    pub(crate) fn split(self, project: &mut Project, track: u64, tick: u64) -> Option<Self> {
        let (start, length) = self.bounds(project, track)?;
        let cut = tick.checked_sub(start)?;
        if cut == 0 || cut >= length {
            return None;
        }
        match self {
            Self::Midi(id) => {
                // Model-level split (shared with section edits): looped
                // clips are materialised, takes slice with their halves.
                project.split_midi_clip(track, id, tick).map(Self::Midi)
            }
            Self::Audio(id) => {
                // Model-level split preserves loop repetitions (phase slice
                // + cycle-aligned looped remainder) and slices takes.
                let ids = project.split_audio_clip(track, id, tick)?;
                ids.last().copied().map(Self::Audio)
            }
        }
    }

    pub(crate) fn trim_start_tick(
        self,
        project: &Project,
        track: u64,
        desired: u64,
    ) -> Option<u64> {
        let (start, length) = self.bounds(project, track)?;
        let earliest = match self {
            Self::Midi(_) => 0,
            Self::Audio(id) => {
                let tempo = project.tempo_map();
                let clip = project.audio_clip(track, id)?;
                if clip.follow_tempo {
                    let window_ticks = if clip.looped {
                        clip.loop_cycle_ticks()
                    } else {
                        length.max(1)
                    };
                    let secs_per_tick = clip.source_duration_secs(&tempo) / window_ticks as f64;
                    start.saturating_sub((clip.offset_secs / secs_per_tick).round() as u64)
                } else {
                    tempo.seconds_to_tick(tempo.tick_to_seconds(start) - clip.offset_secs)
                }
            }
        };
        let end = start.saturating_add(length);
        Some(desired.clamp(earliest, end.saturating_sub(1).max(earliest)))
    }

    pub(crate) fn trim_start(self, project: &mut Project, track: u64, desired: u64) -> bool {
        let Some((start, length)) = self.bounds(project, track) else {
            return false;
        };
        let Some(next) = self.trim_start_tick(project, track, desired) else {
            return false;
        };
        if next == start {
            return false;
        }
        let new_len = start.saturating_add(length).saturating_sub(next).max(1);
        match self {
            Self::Midi(id) => {
                // Materialised loop-repeat IDs come from the project counter,
                // so they can never collide with IDs on other tracks.
                if !project.trim_clip_left(track, id, next) {
                    return false;
                }
            }
            Self::Audio(id) => {
                // Model-level trim: looped clips slice into a partial
                // lead-in plus a cycle-aligned looped remainder (never a
                // shifted offset on a still-looped clip); warped clips
                // prune stale markers and keep their remaining duration.
                let _ = new_len;
                match project.trim_audio_clip_start(track, id, next) {
                    Some(_) => {}
                    None => return false,
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_move_cross_track_duplicate_split_and_left_trim() {
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let t2 = project.add_track("Track 2").unwrap();
        let c1 = project.add_clip(t1, "Verse", 1_920, 3_840).unwrap();
        let _ = project.add_note(t1, c1, 60, 100, 0, 1_920).unwrap();
        let _ = project.add_note(t1, c1, 64, 100, 1_920, 960).unwrap();

        // Cross-track move commits exact track & tick.
        assert!(SelectedClip::Midi(c1).move_to(&mut project, t1, t2, 3_840));
        assert!(project.clip(t1, c1).is_none());
        assert_eq!(project.clip(t2, c1).unwrap().start_tick, 3_840);

        // Duplicate places an independent copy immediately after.
        let [(_, SelectedClip::Midi(dup))] =
            crate::clipboard::duplicate_clips(&mut project, &[(t2, SelectedClip::Midi(c1))], false)
                [..]
        else {
            panic!("expected one MIDI clip");
        };
        assert_eq!(project.clip(t2, dup).unwrap().start_tick, 7_680);
        assert_ne!(
            project.clip(t2, c1).unwrap().notes[0].id,
            project.clip(t2, dup).unwrap().notes[0].id
        );

        // Split divides notes cleanly across left & right clips.
        let SelectedClip::Midi(right) = SelectedClip::Midi(c1)
            .split(&mut project, t2, 3_840 + 1_920)
            .unwrap()
        else {
            panic!("expected MIDI clip");
        };
        assert_eq!(project.clip(t2, c1).unwrap().length_ticks, 1_920);
        assert_eq!(project.clip(t2, c1).unwrap().notes.len(), 1);
        assert_eq!(project.clip(t2, right).unwrap().start_tick, 3_840 + 1_920);
        assert_eq!(project.clip(t2, right).unwrap().notes[0].pitch, 64);
        assert_eq!(project.clip(t2, right).unwrap().notes[0].start_tick, 0);

        // Left-edge trim inward and leftward extension preserve absolute note timeline position.
        assert!(SelectedClip::Midi(right).trim_start(&mut project, t2, 3_840 + 2_400));
        assert_eq!(
            project.clip(t2, right).unwrap().notes[0].duration_ticks,
            480
        );
        assert!(SelectedClip::Midi(right).trim_start(&mut project, t2, 3_840 + 1_920));
        assert_eq!(project.clip(t2, right).unwrap().notes[0].start_tick, 0);
        assert_eq!(
            project.clip(t2, right).unwrap().notes[0].duration_ticks,
            960
        );
    }

    #[test]
    fn split_keeps_control_points_aligned_with_notes() {
        use daw_core::MidiControlKind;

        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let clip = project.add_clip(track, "Ctrl", 0, 3_840).unwrap();
        project.add_note(track, clip, 60, 100, 0, 960).unwrap();
        project
            .add_control_point(track, clip, MidiControlKind::ControlChange(64), 480, 127)
            .unwrap();
        project
            .add_control_point(track, clip, MidiControlKind::PitchBend, 2_400, 4096)
            .unwrap();

        let SelectedClip::Midi(right) = SelectedClip::Midi(clip)
            .split(&mut project, track, 1_920)
            .unwrap()
        else {
            panic!("expected MIDI clip");
        };
        let left_points: Vec<_> = project
            .clip(track, clip)
            .unwrap()
            .control_events
            .iter()
            .map(|p| (p.tick, p.kind, p.value))
            .collect();
        assert_eq!(
            left_points,
            vec![(480, MidiControlKind::ControlChange(64), 127)]
        );
        let right_points: Vec<_> = project
            .clip(track, right)
            .unwrap()
            .control_events
            .iter()
            .map(|p| (p.tick, p.kind, p.value))
            .collect();
        assert_eq!(right_points, vec![(480, MidiControlKind::PitchBend, 4096)]);
        // Right-half points carry fresh IDs.
        assert_ne!(
            project.clip(track, right).unwrap().control_events[0].id,
            project.clip(track, clip).unwrap().control_events[0].id
        );
    }

    #[test]
    fn split_copies_takes_to_both_halves_for_comping() {
        use daw_core::{MidiNote, MidiTake};

        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let clip = project.add_clip(track, "Comp", 0, 3_840).unwrap();
        let main_id = project.add_note(track, clip, 60, 100, 0, 480).unwrap();
        let alt_id = project.allocate_id();
        let main_notes = project.clip(track, clip).unwrap().notes.clone();
        project.clip_mut(track, clip).unwrap().takes = vec![
            MidiTake {
                name: "Take 1".to_owned(),
                notes: main_notes,
                control_events: Vec::new(),
            },
            MidiTake {
                name: "Take 2".to_owned(),
                notes: vec![MidiNote {
                    id: alt_id,
                    pitch: 62,
                    velocity: 100,
                    start_tick: 2_880,
                    duration_ticks: 480,
                }],
                control_events: Vec::new(),
            },
        ];

        let SelectedClip::Midi(right) = SelectedClip::Midi(clip)
            .split(&mut project, track, 1_920)
            .unwrap()
        else {
            panic!("expected MIDI clip");
        };
        let left = project.clip(track, clip).unwrap();
        let right_clip = project.clip(track, right).unwrap();
        assert_eq!(left.takes.len(), 2);
        assert_eq!(right_clip.takes.len(), 2);
        // Take 2 lives only in the right half, rebased to its local ticks.
        assert!(left.takes[1].notes.is_empty());
        assert_eq!(right_clip.takes[1].notes.len(), 1);
        assert_eq!(
            (
                right_clip.takes[1].notes[0].start_tick,
                right_clip.takes[1].notes[0].pitch
            ),
            (960, 62)
        );
        // IDs are fresh on the right half (no collision with the left).
        assert_ne!(right_clip.takes[1].notes[0].id, alt_id);
        // Each half can switch takes independently.
        assert!(project.set_midi_clip_take(track, right, 1));
        assert_eq!(project.clip(track, right).unwrap().notes[0].pitch, 62);
        assert_eq!(project.clip(track, clip).unwrap().active_take, 0);
        let _ = main_id;
    }

    #[test]
    fn split_looped_midi_materializes_repeats_in_both_halves() {
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let clip = project.add_clip(track, "Loop", 0, 3_840).unwrap();
        project.add_note(track, clip, 60, 100, 0, 240).unwrap();
        project.add_note(track, clip, 64, 100, 960, 240).unwrap();
        {
            let c = project.clip_mut(track, clip).unwrap();
            c.looped = true;
            c.loop_length_ticks = Some(1_920);
        }
        let SelectedClip::Midi(right) = SelectedClip::Midi(clip)
            .split(&mut project, track, 1_920)
            .unwrap()
        else {
            panic!("expected MIDI clip");
        };
        let left = project.clip(track, clip).unwrap();
        let right_clip = project.clip(track, right).unwrap();
        assert!(!left.looped && !right_clip.looped, "halves are unlooped");
        assert_eq!(left.notes.len(), 2, "first cycle in the left half");
        assert_eq!(right_clip.notes.len(), 2, "second cycle materialized right");
        assert_eq!(
            right_clip
                .notes
                .iter()
                .map(|n| (n.start_tick, n.pitch))
                .collect::<Vec<_>>(),
            vec![(0, 60), (960, 64)]
        );
        let mut ids: Vec<u64> = left
            .notes
            .iter()
            .chain(right_clip.notes.iter())
            .map(|n| n.id)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 4, "repeat occurrences get unique ids");
    }

    #[test]
    fn split_looped_audio_offsets_by_cycle_modulo_and_unloops() {
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "Loop", "loop.wav", 0, 3_840)
            .unwrap();
        {
            let c = project.audio_clip_mut(track, clip).unwrap();
            c.looped = true;
            c.loop_length_ticks = Some(1_920);
            c.source_window_secs = Some(2.0);
        }
        let SelectedClip::Audio(right) = SelectedClip::Audio(clip)
            .split(&mut project, track, 2_880)
            .unwrap()
        else {
            panic!("expected Audio clip");
        };
        let right_clip = project.audio_clip(track, right).unwrap();
        assert!(!right_clip.looped && right_clip.loop_length_ticks.is_none());
        let left_clip = project
            .track(track)
            .unwrap()
            .audio_clips
            .iter()
            .find(|c| c.id == clip)
            .unwrap();
        assert!(
            left_clip.looped && left_clip.loop_length_ticks == Some(1_920),
            "left half keeps looping with its cycle"
        );
        // 2880 ticks into a 1920-tick cycle = 960 ticks in: 0.5 s at 120 BPM.
        assert!(
            (right_clip.offset_secs - 0.5).abs() < 1e-9,
            "offset advances within the cycle only, got {}",
            right_clip.offset_secs
        );
    }

    #[test]
    fn trim_start_shifts_every_take_offset() {
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "Take", "take.wav", 0, 3_840)
            .unwrap();
        {
            let c = project.audio_clip_mut(track, clip).unwrap();
            c.offset_secs = 0.0;
            c.takes = vec![
                daw_core::AudioTake {
                    name: "T1".to_owned(),
                    file_path: "take.wav".to_owned(),
                    offset_secs: 0.1,
                },
                daw_core::AudioTake {
                    name: "T2".to_owned(),
                    file_path: "take.wav".to_owned(),
                    offset_secs: 0.2,
                },
            ];
            c.active_take = 0;
        }
        assert!(SelectedClip::Audio(clip).trim_start(&mut project, track, 960));
        let c = project.audio_clip(track, clip).unwrap();
        assert!((c.offset_secs - 0.5).abs() < 1e-9);
        assert!((c.takes[0].offset_secs - 0.6).abs() < 1e-9);
        assert!((c.takes[1].offset_secs - 0.7).abs() < 1e-9);
    }

    #[test]
    fn trim_looped_audio_start_slices_partial_then_loop() {
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "Loop", "loop.wav", 0, 7_680)
            .unwrap();
        {
            let c = project.audio_clip_mut(track, clip).unwrap();
            c.looped = true;
            c.loop_length_ticks = Some(1_920);
            c.source_window_secs = Some(1.0);
            c.follow_tempo = true;
        }
        assert!(SelectedClip::Audio(clip).trim_start(&mut project, track, 960));
        let clips = &project.track(track).unwrap().audio_clips;
        assert_eq!(clips.len(), 2);
        assert!(!clips[0].looped);
        assert!((clips[0].offset_secs - 0.5).abs() < 1e-9);
        assert_eq!(clips[0].source_window_secs, Some(0.5));
        assert!(clips[1].looped);
        assert_eq!(clips[1].start_tick, 1_920);
        assert!((clips[1].offset_secs - 0.0).abs() < 1e-9);
    }
}
````

### FILE `crates/daw-ui/src/clip_process.rs` (699 lines, 26.7 KB)

````rust
//! Offline audio clip processing: reverse, normalize, pitch shift, and
//! pitch-preserving time-stretch.
//!
//! Each edit renders the clip's source window to a new WAV beside the project's
//! recordings and points the clip at it, so undo simply restores the old file.

use std::sync::{Arc, mpsc};

use daw_core::{AudioClip, DecodedAudio};
use daw_engine::{AudioEdit, MAX_CLIP_FRAMES, process_audio_window, write_recording_wav};
use tempfile::TempPath;

use crate::{DawApp, recording::reserve_render_path};

/// An offline edit applied to the selected audio clips.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum ClipProcess {
    Reverse,
    Normalize,
    Pitch(i8),
    /// Pitch-preserving time-stretch to this percentage of the original
    /// length (e.g. `150` renders 50% longer audio at the same pitch).
    Stretch(u16),
}

impl ClipProcess {
    fn edit(self) -> AudioEdit {
        match self {
            Self::Reverse => AudioEdit {
                reverse: true,
                ..AudioEdit::default()
            },
            Self::Normalize => AudioEdit {
                normalize: true,
                ..AudioEdit::default()
            },
            Self::Pitch(semitones) => AudioEdit {
                pitch_semitones: f32::from(semitones),
                ..AudioEdit::default()
            },
            // Zero pitch shift: `process_clip` asks the engine for a
            // different frame count, which time-stretches pitch-preservingly.
            Self::Stretch(_) => AudioEdit::default(),
        }
    }

    fn file_tag(self) -> String {
        match self {
            Self::Reverse => "Reverse".to_owned(),
            Self::Normalize => "Normalize".to_owned(),
            Self::Pitch(semitones) => format!("Pitch {semitones:+}"),
            Self::Stretch(percent) => format!("Stretch {percent}%"),
        }
    }

    pub(crate) fn verb(self) -> String {
        match self {
            Self::Reverse => "Reversed".to_owned(),
            Self::Normalize => "Normalized".to_owned(),
            Self::Pitch(semitones) => format!("Pitch shifted ({semitones:+} st)"),
            Self::Stretch(percent) => format!("Time-stretched ({percent}%)"),
        }
    }
}

/// One clip to process, snapshotted so a later edit can be detected.
struct ClipInput {
    track_id: u64,
    clip: AudioClip,
    source: Arc<DecodedAudio>,
    start_frame: usize,
    frames: usize,
    /// Frames to render for a Stretch: the scaled tick span's wall-clock
    /// duration at the current tempo. A baked stretch clears
    /// `follow_tempo`, so the rendered file must fill the scaled span —
    /// scaling the raw source window instead leaves silence (or a
    /// truncated tail) whenever the span's wall duration differs from the
    /// source window (e.g. after a tempo change on a followed clip).
    stretch_target_frames: usize,
}

struct ClipOutput {
    track_id: u64,
    clip: AudioClip,
    file: TempPath,
    audio: Arc<DecodedAudio>,
}

pub(crate) struct ClipProcessJob {
    process: ClipProcess,
    /// Project generation at request time; a result landing after a
    /// project switch is discarded instead of applied to the new project.
    project_generation: u64,
    result: mpsc::Receiver<Vec<Result<ClipOutput, String>>>,
}

/// The source frames a clip plays: from its offset for its current duration.
fn source_window(clip: &AudioClip, tempo: &daw_core::TempoMap, rate: u32) -> (usize, usize) {
    let rate = f64::from(rate);
    let start = (clip.offset_secs.max(0.0) * rate).round() as usize;
    let frames = (clip.source_duration_secs(tempo) * rate).round().max(1.0) as usize;
    (start, frames)
}

/// Ticks after scaling `ticks` by `percent` (rounded, min 1, saturating).
fn scaled_ticks(ticks: u64, percent: u16) -> u64 {
    let scaled = (u128::from(ticks) * u128::from(percent) + 50) / 100;
    u64::try_from(scaled).unwrap_or(u64::MAX).max(1)
}

/// Frames a Stretch render must produce so the baked file fills the scaled
/// tick span (one loop cycle when looped) at the current tempo.
fn stretch_target_frames(
    clip: &AudioClip,
    tempo: &daw_core::TempoMap,
    rate: u32,
    percent: u16,
) -> usize {
    let span_ticks = if clip.looped {
        clip.loop_cycle_ticks()
    } else {
        clip.length_ticks
    };
    let scaled = scaled_ticks(span_ticks, percent);
    let start = clip.start_tick;
    let secs = (tempo.tick_to_seconds(start.saturating_add(scaled)) - tempo.tick_to_seconds(start))
        .max(0.0);
    let frames = (secs * f64::from(rate)).round() as usize;
    frames.clamp(1, MAX_CLIP_FRAMES)
}

fn process_clip(
    input: ClipInput,
    process: ClipProcess,
    origin: Option<&std::path::Path>,
) -> Result<ClipOutput, String> {
    let target_frames = match process {
        ClipProcess::Stretch(_) => input.stretch_target_frames.clamp(1, MAX_CLIP_FRAMES),
        _ => input.frames,
    };
    let audio = process_audio_window(
        &input.source,
        input.start_frame,
        input.frames,
        target_frames,
        process.edit(),
    )
    .map_err(|error| error.to_string())?;
    let file = reserve_render_path(origin, &input.clip.name, &process.file_tag())
        .map_err(|error| error.to_string())?;
    let interleaved: Vec<f32> = audio
        .left_slice()
        .iter()
        .zip(audio.right_slice())
        .flat_map(|(&l, &r)| [l, r])
        .collect();
    write_recording_wav(&file, audio.sample_rate, &interleaved)
        .map_err(|error| error.to_string())?;
    Ok(ClipOutput {
        track_id: input.track_id,
        clip: input.clip,
        file,
        audio,
    })
}

impl DawApp {
    /// Starts processing the given audio clips on a worker thread.
    pub(super) fn request_clip_process(
        &mut self,
        process: ClipProcess,
        clips: &[(u64, u64)],
        ui_time: f64,
    ) {
        if self.clip_process.is_some() {
            self.set_status("An audio edit is already running", true, ui_time);
            return;
        }
        let tempo = self.project.tempo_map();
        let mut inputs = Vec::new();
        for &(track_id, clip_id) in clips {
            let Some(clip) = self.project.audio_clip(track_id, clip_id) else {
                continue;
            };
            let Some(source) = self
                .audio_cache
                .get_cached(std::path::Path::new(&clip.file_path))
            else {
                self.set_status(
                    format!("“{}” is missing or still loading", clip.name),
                    true,
                    ui_time,
                );
                return;
            };
            let (start_frame, frames) = source_window(clip, &tempo, source.sample_rate);
            let stretch_percent = match process {
                ClipProcess::Stretch(percent) => percent,
                _ => 100,
            };
            inputs.push(ClipInput {
                track_id,
                clip: clip.clone(),
                source: Arc::clone(source),
                start_frame,
                frames,
                stretch_target_frames: stretch_target_frames(
                    clip,
                    &tempo,
                    source.sample_rate,
                    stretch_percent,
                ),
            });
        }
        if inputs.is_empty() {
            self.set_status("Select audio clips to process", true, ui_time);
            return;
        }
        let origin = self.current_project_path.clone();
        let (send, result) = mpsc::channel();
        std::thread::spawn(move || {
            let outputs = inputs
                .into_iter()
                .map(|input| process_clip(input, process, origin.as_deref()))
                .collect();
            let _ = send.send(outputs);
        });
        self.clip_process = Some(ClipProcessJob {
            process,
            project_generation: self.project_generation,
            result,
        });
        self.set_status("Processing audio…", false, ui_time);
    }

    /// Applies finished clip edits as one undo step.
    pub(super) fn poll_clip_process(&mut self, ui_time: f64) {
        let Some(job) = &self.clip_process else {
            return;
        };
        let outputs = match job.result.try_recv() {
            Ok(outputs) => outputs,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                vec![Err("the audio worker stopped".to_owned())]
            }
        };
        let job = self.clip_process.take().expect("checked job");
        let process = job.process;
        if job.project_generation != self.project_generation {
            self.set_status(
                "A clip changed during processing. Apply the edit again.",
                true,
                ui_time,
            );
            return;
        }
        if self.gesture_in_progress {
            self.history.end_gesture(&self.project);
            self.gesture_in_progress = false;
        }
        let before = self.project.clone();
        let (mut applied, mut stale, mut errors) = (0, 0, Vec::new());
        let mut kept: Vec<std::path::PathBuf> = Vec::new();
        for output in outputs {
            let output = match output {
                Ok(output) => output,
                Err(error) => {
                    errors.push(error);
                    continue;
                }
            };
            if self.project.audio_clip(output.track_id, output.clip.id) != Some(&output.clip) {
                stale += 1;
                continue;
            }
            // Applicability first: a track frozen (or clip removed) while
            // the worker rendered makes `audio_clip_mut` refuse. Dropping
            // `output` here deletes its temp file, so stale completions
            // never orphan a kept WAV in the Recordings folder.
            if self
                .project
                .audio_clip_mut(output.track_id, output.clip.id)
                .is_none()
            {
                stale += 1;
                continue;
            }
            let path = match output.file.keep() {
                Ok(path) => {
                    kept.push(path.clone());
                    path
                }
                Err(error) => {
                    errors.push(error.to_string());
                    continue;
                }
            };
            let duration = output.audio.duration_secs();
            // The track may have been frozen while the worker ran:
            // `audio_clip_mut` refuses frozen tracks, so drop the result
            // gracefully instead of panicking.
            let Some(clip) = self.project.audio_clip_mut(output.track_id, output.clip.id) else {
                stale += 1;
                continue;
            };
            let old_offset_secs = clip.offset_secs;
            clip.file_path = path.to_string_lossy().into_owned();
            clip.offset_secs = 0.0;
            clip.source_window_secs = Some(duration);
            if matches!(process, ClipProcess::Normalize) {
                // Markers pin absolute source positions in the OLD file;
                // rebase them into the normalized file (which starts at 0)
                // and prune any that fall outside it.
                for marker in &mut clip.warp_markers {
                    marker.source_secs -= old_offset_secs;
                }
                clip.warp_markers
                    .retain(|marker| marker.source_secs > 0.0 && marker.source_secs < duration);
            } else if matches!(
                process,
                ClipProcess::Reverse | ClipProcess::Pitch(_) | ClipProcess::Stretch(_)
            ) {
                // Warp pins describe the previous file's timing; never
                // apply them to the reversed/pitch-shifted/stretched audio.
                clip.warp_markers.clear();
            }
            if let ClipProcess::Stretch(percent) = process {
                // The baked audio is already the stretched length, so the
                // clip occupies proportionally more/less timeline. Assign
                // `follow_tempo` directly instead of `set_follow_tempo`:
                // that helper recomputes `duration_secs` from the old
                // window and retimes the clip, which would clobber the
                // stretched duration/length set here. A baked stretch must
                // not follow tempo again (its timing is already baked in).
                clip.length_ticks = scaled_ticks(clip.length_ticks, percent);
                if let Some(cycle) = clip.loop_length_ticks {
                    clip.loop_length_ticks = Some(scaled_ticks(cycle, percent));
                }
                clip.clamp_fades();
                clip.follow_tempo = false;
            }
            self.audio_cache.insert(path, output.audio);
            applied += 1;
        }
        if applied > 0
            && !self.commit_edit(&before, crate::edit::Sync::AUDIO)
            && self.last_edit_rejected
        {
            // Rejected (too large to save): the processed files are orphans.
            for path in &kept {
                let _ = std::fs::remove_file(path);
            }
            return;
        }
        let message = if let Some(error) = errors.first() {
            format!("Audio edit failed: {error}")
        } else if stale > 0 {
            "A clip changed during processing. Apply the edit again.".to_owned()
        } else {
            let noun = if applied == 1 { "clip" } else { "clips" };
            format!("{} {applied} audio {noun}", process.verb())
        };
        self.set_status(message, !errors.is_empty() || stale > 0, ui_time);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(frames: usize) -> Arc<DecodedAudio> {
        let left: Vec<f32> = (0..frames)
            .map(|i| i as f32 / frames as f32 * 0.5)
            .collect();
        let right = left.iter().map(|s| -s).collect();
        Arc::new(DecodedAudio::from_channels(1_000, left, right, Vec::new()))
    }

    fn clip(offset_secs: f64, duration_secs: f64) -> AudioClip {
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Take", "take.wav".to_owned(), 0, 960)
            .unwrap();
        let mut clip = project.audio_clip(track, id).unwrap().clone();
        clip.offset_secs = offset_secs;
        clip.source_window_secs = Some(duration_secs);
        clip
    }

    #[test]
    fn reverse_and_normalize_render_the_clip_window_to_a_wav() {
        let dir = tempfile::tempdir().unwrap();
        let project_path = dir.path().join("Song.json");
        let source = source(2_000);
        let clip = clip(0.5, 1.0);
        let (start_frame, frames) =
            source_window(&clip, &daw_core::TempoMap::constant(120.0), 1_000);
        assert_eq!((start_frame, frames), (500, 1_000));

        let input = |clip: &AudioClip| ClipInput {
            track_id: 1,
            clip: clip.clone(),
            source: Arc::clone(&source),
            start_frame,
            frames,
            stretch_target_frames: frames,
        };
        let reversed =
            process_clip(input(&clip), ClipProcess::Reverse, Some(&project_path)).unwrap();
        assert_eq!(reversed.audio.left_slice().len(), 1_000);
        assert_eq!(reversed.audio.left_slice()[0], source.left_slice()[1_499]);
        assert_eq!(reversed.audio.right_slice()[999], source.right_slice()[500]);
        let decoded = daw_engine::decode_audio_file(&reversed.file).unwrap();
        assert_eq!(decoded.left_slice().len(), 1_000);
        assert_eq!(decoded.left_slice()[0], source.left_slice()[1_499]);

        let normalized =
            process_clip(input(&clip), ClipProcess::Normalize, Some(&project_path)).unwrap();
        let peak = normalized
            .audio
            .left_slice()
            .iter()
            .chain(normalized.audio.right_slice())
            .fold(0.0_f32, |peak, s| peak.max(s.abs()));
        assert!((peak - 1.0).abs() < 1e-6, "peak {peak}");
    }
    #[test]
    fn stretch_scaling_rounds_clamps_and_keeps_minimum() {
        assert_eq!(scaled_ticks(960, 150), 1_440);
        assert_eq!(scaled_ticks(960, 50), 480);
        assert_eq!(scaled_ticks(960, 75), 720);
        assert_eq!(scaled_ticks(3, 50), 2, "1.5 rounds up");
        assert_eq!(scaled_ticks(1, 50), 1, "0.5 rounds up to the minimum");
        assert_eq!(scaled_ticks(0, 200), 1);
        assert_eq!(scaled_ticks(u64::MAX, 200), u64::MAX, "saturates");
    }

    #[test]
    fn stretch_renders_scaled_frame_count_to_a_wav() {
        let dir = tempfile::tempdir().unwrap();
        let project_path = dir.path().join("Song.json");
        let source = source(2_000);
        let clip = clip(0.5, 1.0);
        let (start_frame, frames) =
            source_window(&clip, &daw_core::TempoMap::constant(120.0), 1_000);
        assert_eq!((start_frame, frames), (500, 1_000));
        let input = |stretch_target_frames: usize| ClipInput {
            track_id: 1,
            clip: clip.clone(),
            source: Arc::clone(&source),
            start_frame,
            frames,
            stretch_target_frames,
        };

        let stretched =
            process_clip(input(1_500), ClipProcess::Stretch(150), Some(&project_path)).unwrap();
        assert_eq!(stretched.audio.left_slice().len(), 1_500);
        assert_eq!(stretched.audio.sample_rate, 1_000);
        assert_eq!(stretched.audio.duration_secs(), 1.5);
        let decoded = daw_engine::decode_audio_file(&stretched.file).unwrap();
        assert_eq!(
            decoded.left_slice().len(),
            1_500,
            "WAV holds the stretched length"
        );

        let shrunk =
            process_clip(input(500), ClipProcess::Stretch(50), Some(&project_path)).unwrap();
        assert_eq!(shrunk.audio.left_slice().len(), 500);
        assert_eq!(shrunk.audio.duration_secs(), 0.5);
        let decoded = daw_engine::decode_audio_file(&shrunk.file).unwrap();
        assert_eq!(decoded.left_slice().len(), 500);
    }

    #[test]
    fn poll_stretch_scales_clip_length_and_clears_tempo_state() {
        let mut app = crate::DawApp::new();
        let track = app.project.tracks[0].id;
        let id = app
            .project
            .add_audio_clip(track, "Take", "take.wav", 0, 960)
            .unwrap();
        app.audio_cache.insert("take.wav", source(2_000));
        {
            let clip = app.project.audio_clip_mut(track, id).unwrap();
            // 960 ticks at the default 120 BPM is a 0.5 s tick span.
            clip.source_window_secs = Some(0.5);
            clip.follow_tempo = true;
            clip.warp_markers = vec![daw_core::WarpMarker {
                source_secs: 0.25,
                offset_ticks: 480,
            }];
        }
        app.request_clip_process(ClipProcess::Stretch(150), &[(track, id)], 0.0);
        assert!(app.clip_process.is_some(), "job queued");
        for _ in 0..300 {
            app.poll_clip_process(0.1);
            if app.clip_process.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.clip_process.is_none(), "job completed");
        let clip = app.project.audio_clip(track, id).unwrap();
        assert_ne!(clip.file_path, "take.wav", "points at the rendered file");
        assert_eq!(clip.offset_secs, 0.0);
        assert_eq!(clip.source_window_secs, Some(0.75), "stretched duration");
        assert_eq!(clip.length_ticks, 1_440, "960 ticks at 150%");
        assert!(!clip.follow_tempo, "baked stretch no longer follows tempo");
        assert!(clip.warp_markers.is_empty(), "warp pins cleared");
    }

    #[test]
    fn poll_stretch_on_follow_tempo_clip_fills_scaled_timeline() {
        let mut app = crate::DawApp::new();
        app.project.transport.bpm = 60.0;
        let track = app.project.tracks[0].id;
        let id = app
            .project
            .add_audio_clip(track, "Take", "take.wav", 0, 3_840)
            .unwrap();
        app.audio_cache.insert("take.wav", source(4_000));
        {
            // At 60 BPM the 3840-tick span lasts 4 s of timeline, but the
            // followed source window is only 2 s.
            let clip = app.project.audio_clip_mut(track, id).unwrap();
            clip.source_window_secs = Some(2.0);
            clip.follow_tempo = true;
        }
        app.request_clip_process(ClipProcess::Stretch(150), &[(track, id)], 0.0);
        assert!(app.clip_process.is_some(), "job queued");
        for _ in 0..300 {
            app.poll_clip_process(0.1);
            if app.clip_process.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.clip_process.is_none(), "job completed");
        let clip = app.project.audio_clip(track, id).unwrap();
        assert_eq!(clip.length_ticks, 5_760, "3840 ticks at 150%");
        assert_eq!(
            clip.source_window_secs,
            Some(6.0),
            "rendered audio fills the scaled 5760 ticks at 60 BPM (6 s)"
        );
    }

    #[test]
    fn poll_clip_process_after_freeze_does_not_panic() {
        let mut app = crate::DawApp::new();
        let track = app.project.tracks[0].id;
        let id = app
            .project
            .add_audio_clip(track, "Take", "take.wav", 0, 960)
            .unwrap();
        app.audio_cache.insert("take.wav", source(2_000));
        app.request_clip_process(ClipProcess::Reverse, &[(track, id)], 0.0);
        assert!(app.clip_process.is_some(), "job queued");
        // Freeze the track while the worker runs: the finished result
        // must be dropped as stale, never applied (or panicked on).
        let rendered = app.project.audio_clip(track, id).unwrap().clone();
        app.project.track_mut(track).unwrap().frozen = Some(rendered);
        for _ in 0..300 {
            app.poll_clip_process(0.1);
            if app.clip_process.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.clip_process.is_none(), "job completed");
        let clip = app
            .project
            .track(track)
            .unwrap()
            .audio_clips
            .iter()
            .find(|c| c.id == id)
            .unwrap();
        assert_eq!(clip.file_path, "take.wav", "frozen clip untouched");
    }

    #[test]
    fn normalize_rebases_warp_markers_into_new_file_coords() {
        let mut app = crate::DawApp::new();
        let track = app.project.tracks[0].id;
        let id = app
            .project
            .add_audio_clip(track, "Take", "take.wav", 0, 960)
            .unwrap();
        app.audio_cache.insert("take.wav", source(2_000));
        {
            let clip = app.project.audio_clip_mut(track, id).unwrap();
            clip.offset_secs = 0.5;
            clip.source_window_secs = Some(1.0);
            clip.warp_markers = vec![
                daw_core::WarpMarker {
                    source_secs: 0.4, // before the window: pruned
                    offset_ticks: 240,
                },
                daw_core::WarpMarker {
                    source_secs: 1.0, // inside: rebased to 0.5
                    offset_ticks: 480,
                },
                daw_core::WarpMarker {
                    source_secs: 1.75, // after the window: pruned
                    offset_ticks: 720,
                },
            ];
        }
        app.request_clip_process(ClipProcess::Normalize, &[(track, id)], 0.0);
        assert!(app.clip_process.is_some(), "job queued");
        for _ in 0..300 {
            app.poll_clip_process(0.1);
            if app.clip_process.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.clip_process.is_none(), "job completed");
        let clip = app.project.audio_clip(track, id).unwrap();
        assert_eq!(clip.offset_secs, 0.0);
        assert_eq!(clip.source_window_secs, Some(1.0));
        assert_eq!(
            clip.warp_markers.len(),
            1,
            "out-of-window markers pruned, got {:?}",
            clip.warp_markers
        );
        assert!(
            (clip.warp_markers[0].source_secs - 0.5).abs() < 1e-9,
            "marker rebased by -old_offset (1.0 -> 0.5), got {}",
            clip.warp_markers[0].source_secs
        );
        assert_eq!(clip.warp_markers[0].offset_ticks, 480);
    }

    #[test]
    fn frozen_stale_completion_deletes_rendered_file() {
        let mut app = crate::DawApp::new();
        let track = app.project.tracks[0].id;
        let id = app
            .project
            .add_audio_clip(track, "FrozenStale", "take.wav", 0, 960)
            .unwrap();
        app.audio_cache.insert("take.wav", source(2_000));
        let dir = crate::recording::recordings_dir(None);
        let wav_names = |dir: &std::path::Path| {
            let mut names = std::collections::HashSet::new();
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    // The recordings dir is shared with concurrently
                    // running tests; only this test's uniquely named render counts.
                    let ours = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("FrozenStale Reverse "));
                    if ours && path.extension().is_some_and(|ext| ext == "wav") {
                        names.insert(path);
                    }
                }
            }
            names
        };
        let before = wav_names(&dir);
        app.request_clip_process(ClipProcess::Reverse, &[(track, id)], 0.0);
        assert!(app.clip_process.is_some(), "job queued");
        // Wait for the worker's rendered file to appear.
        let mut rendered_path = None;
        for _ in 0..200 {
            if let Some(path) = wav_names(&dir).difference(&before).next() {
                rendered_path = Some(path.clone());
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let rendered_path = rendered_path.expect("worker wrote its render file");
        // Freeze while the result is in flight, then poll it in.
        let rendered_clip = app.project.audio_clip(track, id).unwrap().clone();
        app.project.track_mut(track).unwrap().frozen = Some(rendered_clip);
        for _ in 0..300 {
            app.poll_clip_process(0.1);
            if app.clip_process.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.clip_process.is_none(), "job completed");
        assert!(
            !rendered_path.exists(),
            "stale frozen completion must delete its render, not keep it: {rendered_path:?}"
        );
        let _ = std::fs::remove_file(&rendered_path);
    }
}
````

### FILE `crates/daw-ui/src/clipboard.rs` (793 lines, 29.3 KB)

````rust
//! Copy / cut / paste / duplicate / select-all shortcuts shared by the Arrangement and
//! Piano Roll.
//!
//! Copied items go to the system clipboard as tagged JSON (so Ctrl+V works across
//! OverDAW windows) and to an in-app slot so menu "Paste" works without reading the
//! OS clipboard (egui only delivers clipboard text through a Ctrl+V `Paste` event).

use daw_core::{AudioClip, Clip, MAX_LOOP_ITERATIONS_PER_CLIP, MidiNote, Project};
use eframe::egui;
use serde::{Deserialize, Serialize};

use crate::SelectedClip;

const HEADER: &str = "OverDAW clipboard v2\n";

/// A clip's content inside a copied arrangement selection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) enum CopiedClipData {
    Midi(Clip),
    Audio(AudioClip),
}

/// One clip of a copied arrangement selection, positioned relative to the selection's
/// top track and earliest start so the group keeps its shape when pasted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct CopiedClip {
    pub track_offset: usize,
    pub start_offset: u64,
    pub data: CopiedClipData,
}

/// Something that can be pasted back into a project.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) enum ClipboardItem {
    /// Notes with `start_tick` relative to the earliest copied note.
    Notes(Vec<MidiNote>),
    /// One or more arrangement clips.
    Clips(Vec<CopiedClip>),
}

/// A clip in the arrangement selection: `(track_id, clip)`.
pub(crate) type ClipRef = (u64, SelectedClip);

impl ClipboardItem {
    fn encode(&self) -> String {
        format!(
            "{HEADER}{}",
            serde_json::to_string(self).unwrap_or_default()
        )
    }

    fn decode(text: &str) -> Option<Self> {
        let body = text.strip_prefix(HEADER)?;
        let mut item: Self = serde_json::from_str(body).ok()?;
        // Foreign clipboard JSON (or a NaN that serialized as 1e999) must
        // not smuggle non-finite floats into pasted audio clips, and a
        // looped clip's length must respect the playback iteration cap
        // (an uncapped length/cycle would freeze the timeline painters).
        if let Self::Clips(clips) = &mut item {
            for copied in clips {
                let (looped, cycle, length) = match &mut copied.data {
                    CopiedClipData::Midi(clip) => {
                        (clip.looped, clip.loop_cycle_ticks(), &mut clip.length_ticks)
                    }
                    CopiedClipData::Audio(clip) => {
                        (clip.looped, clip.loop_cycle_ticks(), &mut clip.length_ticks)
                    }
                };
                if looped {
                    *length = (*length).min(cycle.saturating_mul(MAX_LOOP_ITERATIONS_PER_CLIP));
                }
                if let CopiedClipData::Audio(clip) = &mut copied.data {
                    if !clip.offset_secs.is_finite() {
                        clip.offset_secs = 0.0;
                    }
                    if !clip.gain.is_finite() {
                        clip.gain = 1.0;
                    }
                    clip.pitch_semitones = clip.pitch_semitones.clamp(-24, 24);
                    clip.detune_cents = if clip.detune_cents.is_finite() {
                        clip.detune_cents.clamp(-100.0, 100.0)
                    } else {
                        0.0
                    };
                    if clip
                        .source_window_secs
                        .is_some_and(|secs| !secs.is_finite())
                    {
                        clip.source_window_secs = None;
                    }
                    for marker in &mut clip.warp_markers {
                        if !marker.source_secs.is_finite() {
                            marker.source_secs = clip.offset_secs;
                        }
                    }
                    for take in &mut clip.takes {
                        if !take.offset_secs.is_finite() {
                            take.offset_secs = 0.0;
                        }
                    }
                }
            }
        }
        Some(item)
    }

    /// Copies arrangement clips (MIDI notes included), keeping their relative layout.
    pub(crate) fn from_clips(project: &Project, clips: &[ClipRef]) -> Option<Self> {
        let tempo = project.tempo_map();
        let mut entries = Vec::with_capacity(clips.len());
        for &(track, clip) in clips {
            let index = project.tracks.iter().position(|t| t.id == track)?;
            let (start, data) = match clip {
                SelectedClip::Midi(id) => {
                    let c = project.clip(track, id)?;
                    (c.start_tick, CopiedClipData::Midi(c.clone()))
                }
                SelectedClip::Audio(id) => {
                    let mut c = project.audio_clip(track, id)?.clone();
                    if c.source_window_secs.is_none() {
                        c.source_window_secs = Some(c.source_duration_secs(&tempo));
                    }
                    (c.start_tick, CopiedClipData::Audio(c))
                }
            };
            entries.push((index, start, data));
        }
        let top = entries.iter().map(|e| e.0).min()?;
        let first = entries.iter().map(|e| e.1).min()?;
        Some(Self::Clips(
            entries
                .into_iter()
                .map(|(index, start, data)| CopiedClip {
                    track_offset: index - top,
                    start_offset: start - first,
                    data,
                })
                .collect(),
        ))
    }

    /// Copies `ids` from a MIDI clip, rebased so the earliest note starts at tick 0.
    pub(crate) fn from_notes(
        project: &Project,
        track: u64,
        clip: u64,
        ids: &[u64],
    ) -> Option<Self> {
        let mut notes: Vec<MidiNote> = project
            .clip(track, clip)?
            .notes
            .iter()
            .filter(|note| ids.contains(&note.id))
            .copied()
            .collect();
        let first = notes.iter().map(|note| note.start_tick).min()?;
        for note in &mut notes {
            note.start_tick -= first;
        }
        notes.sort_by_key(|note| (note.start_tick, note.pitch));
        Some(Self::Notes(notes))
    }
}

fn memory_id() -> egui::Id {
    egui::Id::NULL.with("overdaw in-app clipboard")
}

/// Puts `item` on the system clipboard and in the in-app slot.
pub(crate) fn store(ctx: &egui::Context, item: ClipboardItem) {
    ctx.copy_text(item.encode());
    ctx.data_mut(|data| data.insert_temp(memory_id(), item));
}

/// The last item copied inside OverDAW (for menu "Paste").
pub(crate) fn in_app(ctx: &egui::Context) -> Option<ClipboardItem> {
    ctx.data(|data| data.get_temp::<ClipboardItem>(memory_id()))
}

/// Editing shortcuts pressed this frame. Read only when the pane owns the keyboard.
#[derive(Debug, Default)]
pub(crate) struct EditShortcuts {
    pub copy: bool,
    pub cut: bool,
    pub paste: Option<ClipboardItem>,
    pub duplicate: bool,
    pub select_all: bool,
    /// Ctrl+L: loop playback over the selection.
    pub loop_selection: bool,
    /// Ctrl+E: split at the playhead.
    pub split: bool,
}

pub(crate) fn edit_shortcuts(ui: &egui::Ui) -> EditShortcuts {
    let mut out = EditShortcuts::default();
    let mut paste_text = None;
    ui.input(|input| {
        for event in &input.events {
            match event {
                egui::Event::Copy => out.copy = true,
                egui::Event::Cut => out.cut = true,
                egui::Event::Paste(text) => paste_text = Some(text.clone()),
                egui::Event::Key {
                    key,
                    pressed: true,
                    repeat: false,
                    modifiers,
                    ..
                } if modifiers.command_only() => match key {
                    egui::Key::D => out.duplicate = true,
                    egui::Key::A => out.select_all = true,
                    egui::Key::L => out.loop_selection = true,
                    egui::Key::E => out.split = true,
                    _ => {}
                },
                _ => {}
            }
        }
    });
    // Text copied in another app means the clipboard no longer holds an OverDAW item:
    // ignore the paste and forget the in-app copy so menus agree with Ctrl+V.
    if let Some(text) = paste_text {
        out.paste = ClipboardItem::decode(&text);
        if out.paste.is_none() {
            ui.ctx()
                .data_mut(|data| data.remove::<ClipboardItem>(memory_id()));
        }
    }
    out
}

/// Formats a menu shortcut label in the platform's style (e.g. `Ctrl+C`).
pub(crate) fn shortcut_text(ctx: &egui::Context, key: egui::Key) -> String {
    ctx.format_shortcut(&egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, key))
}

/// Pastes copied clips with their top track on `track` and earliest start at `tick`,
/// giving every clip and note fresh ids. Rows below the last track land on the last track.
pub(crate) fn paste_clips(
    project: &mut Project,
    track: u64,
    tick: u64,
    clips: &[CopiedClip],
) -> Vec<ClipRef> {
    let Some(top) = project.tracks.iter().position(|t| t.id == track) else {
        return Vec::new();
    };
    if project.tracks[top].is_frozen() {
        return Vec::new();
    }
    let last = project.tracks.len() - 1;
    let mut pasted = Vec::with_capacity(clips.len());
    let tempo = project.tempo_map();
    for entry in clips {
        // Return tracks take no clips: use the nearest instrument track instead.
        let wanted = (top + entry.track_offset).min(last);
        let Some(index) = (0..=last)
            .filter(|&i| project.tracks[i].accepts_clips())
            .min_by_key(|&i| (i.abs_diff(wanted), i < wanted))
        else {
            continue;
        };
        let start = tick.saturating_add(entry.start_offset);
        let selected = match &entry.data {
            CopiedClipData::Midi(source) => {
                let mut clip = source.clone();
                clip.id = project.allocate_id();
                clip.start_tick = start;
                clip.reassign_note_ids(|| project.allocate_id());
                let selected = SelectedClip::Midi(clip.id);
                project.tracks[index].clips.push(clip);
                selected
            }
            CopiedClipData::Audio(source) => {
                let mut clip = source.clone();
                clip.id = project.allocate_id();
                clip.retime(&tempo, &tempo, start);
                let selected = SelectedClip::Audio(clip.id);
                project.tracks[index].audio_clips.push(clip);
                selected
            }
        };
        pasted.push((project.tracks[index].id, selected));
    }
    pasted
}

/// Earliest start and latest end of a set of clips.
pub(crate) fn group_span(project: &Project, clips: &[ClipRef]) -> Option<(u64, u64)> {
    clips
        .iter()
        .filter_map(|&(track, clip)| clip.bounds(project, track))
        .fold(None, |span, (start, length)| {
            let end = start.saturating_add(length);
            Some(span.map_or((start, end), |(lo, hi): (u64, u64)| {
                (lo.min(start), hi.max(end))
            }))
        })
}

/// Duplicates a group of clips right after itself (same tracks, shifted by its span).
/// With `follow_automation`, the copied clips' spans also duplicate their
/// automation points at the same shift.
pub(crate) fn duplicate_clips(
    project: &mut Project,
    clips: &[ClipRef],
    follow_automation: bool,
) -> Vec<ClipRef> {
    let (Some((group_start, end)), Some(ClipboardItem::Clips(copied))) = (
        group_span(project, clips),
        ClipboardItem::from_clips(project, clips),
    ) else {
        return Vec::new();
    };
    let spans: Vec<(u64, u64, u64)> = clips
        .iter()
        .filter_map(|&(track, clip)| {
            clip.bounds(project, track)
                .map(|(start, len)| (track, start, len))
        })
        .collect();
    let top = clips
        .iter()
        .filter_map(|&(track, _)| project.tracks.iter().position(|t| t.id == track))
        .min()
        .map(|index| project.tracks[index].id);
    let pasted = top.map_or_else(Vec::new, |track| paste_clips(project, track, end, &copied));
    if follow_automation {
        let delta = end as i64 - group_start as i64;
        for (track, start, len) in spans {
            project.duplicate_automation_in_span(track, track, start, start + len, delta);
        }
    }
    pasted
}

/// Deletes every clip in `clips`. Returns how many were removed. With
/// `follow_automation`, automation inside each clip's span is removed too.
pub(crate) fn delete_clips(
    project: &mut Project,
    clips: &[ClipRef],
    follow_automation: bool,
) -> usize {
    let spans: Vec<(u64, u64, u64)> = clips
        .iter()
        .filter_map(|&(track, clip)| {
            clip.bounds(project, track)
                .map(|(start, len)| (track, start, len))
        })
        .collect();
    let removed = clips
        .iter()
        .filter(|&&(track, clip)| match clip {
            SelectedClip::Midi(id) => project.delete_clip(track, id),
            SelectedClip::Audio(id) => project.delete_audio_clip(track, id),
        })
        .count();
    if follow_automation {
        for (track, start, len) in spans {
            project.remove_automation_in_span(track, start, start + len);
        }
    }
    removed
}

/// Moves a group by `ticks` and `tracks`, keeping its shape. Returns the clips' new
/// `(track, clip)` refs, or `None` if the move would leave the track list or land on a
/// return track. Moves that
/// would start before tick 0 are clamped so the earliest clip lands on 0.
pub(crate) fn move_clips(
    project: &mut Project,
    clips: &[ClipRef],
    ticks: i64,
    tracks: i64,
    follow_automation: bool,
) -> Option<Vec<ClipRef>> {
    let (earliest, _) = group_span(project, clips)?;
    let ticks = ticks.max(-(earliest as i64));
    let mut plan = Vec::with_capacity(clips.len());
    for &(track, clip) in clips {
        let index = project.tracks.iter().position(|t| t.id == track)? as i64 + tracks;
        let target = project
            .tracks
            .get(usize::try_from(index).ok()?)
            .filter(|t| t.accepts_clips())?
            .id;
        let (start, len) = clip.bounds(project, track)?;
        plan.push((
            track,
            clip,
            target,
            (start as i64 + ticks) as u64,
            start,
            len,
        ));
    }
    for &(track, clip, target, start, _, _) in &plan {
        clip.move_to(project, track, target, start);
    }
    if follow_automation {
        // Batch extraction: every source span is taken before any point is
        // inserted, so one clip's moved points cannot be shifted again by
        // a later clip's span.
        let moves: Vec<(u64, u64, u64, u64, i64)> = plan
            .iter()
            .map(|&(track, _, target, start, old_start, len)| {
                (
                    track,
                    target,
                    old_start,
                    old_start + len,
                    start as i64 - old_start as i64,
                )
            })
            .collect();
        project.carry_automation_batch(&moves);
    }
    Some(
        plan.into_iter()
            .map(|(_, clip, target, _, _, _)| (target, clip))
            .collect(),
    )
}

/// "Copied clip “Verse”" for one clip, "Copied 3 clips" for several.
pub(crate) fn clips_label(project: &Project, clips: &[ClipRef]) -> String {
    match clips {
        [(track, clip)] => {
            let name = match *clip {
                SelectedClip::Midi(id) => project.clip(*track, id).map(|c| c.name.clone()),
                SelectedClip::Audio(id) => project.audio_clip(*track, id).map(|c| c.name.clone()),
            };
            name.map_or_else(|| "1 clip".to_owned(), |name| format!("clip “{name}”"))
        }
        _ => count_label(clips.len(), "clip"),
    }
}

/// Result of [`paste_notes`].
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct PastedNotes {
    pub ids: Vec<u64>,
    /// New clip length when the clip had to grow to fit the notes.
    pub extended_to: Option<u64>,
}

/// Pastes notes into a MIDI clip at clip-local `tick`, giving them fresh ids. If any
/// note would end past the clip, the clip grows to the next bar line so nothing is lost.
pub(crate) fn paste_notes(
    project: &mut Project,
    track: u64,
    clip: u64,
    tick: u64,
    notes: &[MidiNote],
) -> PastedNotes {
    let Some(length) = project.clip(track, clip).map(|c| c.length_ticks) else {
        return PastedNotes::default();
    };
    let end = notes
        .iter()
        .map(|note| tick.saturating_add(note.end_tick()))
        .max()
        .unwrap_or(0);
    let mut extended_to = None;
    if end > length {
        let bar = project.transport.time_signature.ticks_per_bar().max(1);
        let new_length = end.div_ceil(bar).saturating_mul(bar);
        if project.resize_clip(track, clip, new_length) {
            extended_to = Some(new_length);
        }
    }
    let ids = notes
        .iter()
        .filter_map(|note| {
            let start = tick.checked_add(note.start_tick)?;
            project.add_note(
                track,
                clip,
                note.pitch,
                note.velocity,
                start,
                note.duration_ticks,
            )
        })
        .collect();
    PastedNotes { ids, extended_to }
}

/// "1 note" / "4 notes".
pub(crate) fn count_label(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// Text an egui frame put on the system clipboard (test helper).
#[cfg(test)]
pub(crate) fn copied_text(output: &egui::FullOutput) -> Option<String> {
    output
        .platform_output
        .commands
        .iter()
        .find_map(|command| match command {
            egui::OutputCommand::CopyText(text) => Some(text.clone()),
            _ => None,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copying_a_looped_clip_stamps_one_cycle_not_the_arranged_span() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip_id = project
            .add_audio_clip(track, "Loop", "loop.wav", 0, 4 * 960)
            .unwrap();
        let tempo = project.tempo_map();
        let expected = {
            let clip = project.audio_clip_mut(track, clip_id).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(960);
            clip.source_window_secs = None;
            clip.source_duration_secs(&tempo)
        };
        let item = ClipboardItem::from_clips(&project, &[(track, SelectedClip::Audio(clip_id))])
            .expect("audio clip copies");
        let ClipboardItem::Clips(entries) = item else {
            panic!("expected arrangement clips");
        };
        let CopiedClipData::Audio(copied) = &entries[0].data else {
            panic!("expected an audio clip");
        };
        assert_eq!(
            copied.source_window_secs,
            Some(expected),
            "looped copy must store one cycle, not the four-cycle span"
        );
    }

    #[test]
    fn decode_clamps_looped_clip_lengths_to_the_iteration_cap() {
        // Foreign clipboard JSON can carry a looped clip whose length is
        // astronomically past the playback iteration cap; pasting it must
        // not hand the timeline painters an effectively unbounded loop.
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let audio_id = project
            .add_audio_clip(track, "Loop", "loop.wav", 0, 960)
            .unwrap();
        {
            let clip = project.audio_clip_mut(track, audio_id).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(960);
            clip.length_ticks = u64::MAX;
        }
        let midi_id = project.add_clip(track, "Loop", 0, 960).unwrap();
        {
            let clip = project.clip_mut(track, midi_id).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(480);
            clip.length_ticks = u64::MAX;
        }
        let item = ClipboardItem::from_clips(
            &project,
            &[
                (track, SelectedClip::Audio(audio_id)),
                (track, SelectedClip::Midi(midi_id)),
            ],
        )
        .expect("clips copy");
        let decoded = ClipboardItem::decode(&item.encode()).expect("decodes");
        let ClipboardItem::Clips(entries) = decoded else {
            panic!("expected clips");
        };
        let mut lengths = Vec::new();
        for entry in &entries {
            match &entry.data {
                CopiedClipData::Audio(clip) => lengths.push(clip.length_ticks),
                CopiedClipData::Midi(clip) => lengths.push(clip.length_ticks),
            }
        }
        assert_eq!(
            lengths,
            vec![
                960 * daw_core::MAX_LOOP_ITERATIONS_PER_CLIP,
                480 * daw_core::MAX_LOOP_ITERATIONS_PER_CLIP
            ],
            "looped lengths clamp to cycle * iteration cap on decode"
        );
    }

    #[test]
    fn clipboard_text_round_trips_and_rejects_foreign_text() {
        let item = ClipboardItem::Notes(vec![MidiNote {
            id: 7,
            pitch: 60,
            velocity: 90,
            start_tick: 0,
            duration_ticks: 240,
        }]);
        assert_eq!(ClipboardItem::decode(&item.encode()), Some(item));
        assert_eq!(ClipboardItem::decode("hello"), None);
    }

    #[test]
    fn pasted_notes_get_new_ids_and_fit_inside_the_clip() {
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let clip = project.add_clip(track, "A", 0, 1_920).unwrap();
        let a = project.add_note(track, clip, 60, 100, 480, 480).unwrap();
        let b = project.add_note(track, clip, 64, 100, 960, 480).unwrap();
        let Some(ClipboardItem::Notes(notes)) =
            ClipboardItem::from_notes(&project, track, clip, &[a, b])
        else {
            panic!("expected notes");
        };
        assert_eq!(notes[0].start_tick, 0);
        assert_eq!(notes[1].start_tick, 480);

        // Pasting at 1_440 runs past the 1_920-tick clip: it grows to the next bar (3_840).
        let pasted = paste_notes(&mut project, track, clip, 1_440, &notes);
        assert_eq!(pasted.ids.len(), 2);
        assert_eq!(pasted.extended_to, Some(3_840));
        assert_eq!(project.clip(track, clip).unwrap().length_ticks, 3_840);
        let second = project
            .clip(track, clip)
            .unwrap()
            .notes
            .iter()
            .find(|n| n.id == pasted.ids[1])
            .unwrap();
        assert_eq!((second.start_tick, second.duration_ticks), (1_920, 480));
        assert!(!pasted.ids.contains(&a) && !pasted.ids.contains(&b));
    }

    #[test]
    fn pasted_note_near_the_tick_limit_saturates_the_bar_growth() {
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let clip = project.add_clip(track, "A", 0, 1_920).unwrap();
        let notes = vec![MidiNote {
            id: 9,
            pitch: 60,
            velocity: 90,
            start_tick: u64::MAX - 100,
            duration_ticks: 50,
        }];
        // Rounding the end up to the next bar must saturate, not overflow.
        let pasted = paste_notes(&mut project, track, clip, 0, &notes);
        assert_eq!(pasted.extended_to, Some(u64::MAX));
        assert_eq!(project.clip(track, clip).unwrap().length_ticks, u64::MAX);
    }

    #[test]
    fn pasted_clip_is_an_independent_copy() {
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let clip = project.add_clip(track, "A", 0, 1_920).unwrap();
        let note = project.add_note(track, clip, 60, 100, 0, 480).unwrap();
        let Some(ClipboardItem::Clips(copied)) =
            ClipboardItem::from_clips(&project, &[(track, SelectedClip::Midi(clip))])
        else {
            panic!("expected clips");
        };
        let pasted = paste_clips(&mut project, track, 3_840, &copied);
        let [(_, SelectedClip::Midi(copy))] = pasted[..] else {
            panic!("expected one MIDI clip");
        };
        let copy = project.clip(track, copy).unwrap();
        assert_eq!(copy.start_tick, 3_840);
        assert_ne!(copy.id, clip);
        assert_ne!(copy.notes[0].id, note);
    }

    #[test]
    fn clips_never_land_on_return_tracks() {
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let ret = project.add_return_track("Reverb").unwrap();
        let a = SelectedClip::Midi(project.add_clip(t1, "A", 0, 1_920).unwrap());
        let Some(ClipboardItem::Clips(copied)) = ClipboardItem::from_clips(&project, &[(t1, a)])
        else {
            panic!("expected clips");
        };
        // Pasting with the return selected falls back to the instrument track.
        let pasted = paste_clips(&mut project, ret, 3_840, &copied);
        assert_eq!(pasted.len(), 1);
        assert_eq!(pasted[0].0, t1);
        assert!(project.track(ret).unwrap().clips.is_empty());
        // Moving down onto the return is refused, as is a direct move.
        assert!(move_clips(&mut project, &[(t1, a)], 0, 1, false).is_none());
        assert!(!a.move_to(&mut project, t1, ret, 0));
        assert!(project.track(ret).unwrap().clips.is_empty());
    }

    #[test]
    fn clip_groups_keep_their_shape_through_copy_duplicate_and_move() {
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let t2 = project.add_track("Bass").unwrap();
        let t3 = project.add_track("Keys").unwrap();
        let a = SelectedClip::Midi(project.add_clip(t1, "A", 1_920, 1_920).unwrap());
        let b = SelectedClip::Midi(project.add_clip(t2, "B", 3_840, 3_840).unwrap());
        let group = [(t1, a), (t2, b)];
        assert_eq!(group_span(&project, &group), Some((1_920, 7_680)));

        // Paste onto track 2 at tick 0: A lands on t2 at 0, B on t3 at 1_920.
        let Some(ClipboardItem::Clips(copied)) = ClipboardItem::from_clips(&project, &group) else {
            panic!("expected clips");
        };
        let pasted = paste_clips(&mut project, t2, 0, &copied);
        let starts: Vec<_> = pasted
            .iter()
            .map(|&(track, clip)| (track, clip.bounds(&project, track).unwrap().0))
            .collect();
        assert_eq!(starts, vec![(t2, 0), (t3, 1_920)]);
        // Pasting at the last track clamps lower rows onto it.
        let pasted = paste_clips(&mut project, t3, 0, &copied);
        assert!(pasted.iter().all(|&(track, _)| track == t3));

        // Duplicate shifts the group by its span (7_680 - 1_920 = 5_760).
        let dup = duplicate_clips(&mut project, &group, false);
        assert_eq!(dup[0].1.bounds(&project, dup[0].0).unwrap().0, 7_680);
        assert_eq!(dup[1].1.bounds(&project, dup[1].0).unwrap().0, 9_600);

        // Move down one track and left past zero: clamped so A starts at 0.
        let moved = move_clips(&mut project, &group, -10_000, 1, false).unwrap();
        assert_eq!(moved, vec![(t2, a), (t3, b)]);
        assert_eq!(a.bounds(&project, t2).unwrap().0, 0);
        assert_eq!(b.bounds(&project, t3).unwrap().0, 1_920);
        // Moving below the last track is refused and leaves clips in place.
        assert!(move_clips(&mut project, &moved, 0, 1, false).is_none());
        assert_eq!(a.bounds(&project, t2).unwrap().0, 0);

        assert_eq!(delete_clips(&mut project, &moved, false), 2);
        assert!(
            project
                .clip(
                    t2,
                    match a {
                        SelectedClip::Midi(id) => id,
                        _ => 0,
                    }
                )
                .is_none()
        );
    }

    #[test]
    fn automation_follows_clips_on_move_duplicate_and_delete() {
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let t2 = project.add_track("Bass").unwrap();
        let a = SelectedClip::Midi(project.add_clip(t1, "A", 0, 1_920).unwrap());
        let point = |tick| daw_core::AutomationPoint {
            tick,
            value: 0.5,
            curve: 0.0,
        };
        project.track_mut(t1).unwrap().volume_automation.points = vec![point(0), point(960)];
        project.track_mut(t1).unwrap().volume_automation.enabled = true;
        let ticks = |p: &Project, t: u64| -> Vec<u64> {
            p.track(t)
                .unwrap()
                .volume_automation
                .points
                .iter()
                .map(|pt| pt.tick)
                .collect()
        };

        // Move down a track and right 960: points in the clip span follow.
        let moved = move_clips(&mut project, &[(t1, a)], 960, 1, true).unwrap();
        assert_eq!(moved, vec![(t2, a)]);
        assert_eq!(ticks(&project, t1), Vec::<u64>::new());
        assert_eq!(ticks(&project, t2), vec![960, 1_920]);

        // Duplicate: copies land after the group span (ends 2880) with points.
        let dup = duplicate_clips(&mut project, &moved, true);
        assert_eq!(dup.len(), 1);
        assert_eq!(ticks(&project, t2), vec![960, 1_920, 2_880, 3_840]);

        // Delete with follow removes the moved clip's points (960..2880 span
        // on t2 after the earlier move: points at 960 and 1920).
        assert_eq!(delete_clips(&mut project, &moved, true), 1);
        assert_eq!(ticks(&project, t2), vec![2_880, 3_840]);
    }
}
````

### FILE `crates/daw-ui/src/edit.rs` (813 lines, 32.2 KB)

````rust
//! The single funnel for undoable project edits (Architecture plan, Phase 2).
//!
//! Every mutation of `DawApp::project` has to keep five invariants in step:
//! fold live plug-in state into the project first, record exactly one undo
//! step from the pre-edit project, refresh the dirty flag, resync the parts
//! of the engine the edit touched, and leave the per-frame widget-undo
//! snapshot consistent so a later edit in the same frame is neither lost nor
//! recorded twice. [`DawApp::edit`] does all of it; call sites only say what
//! changed ([`Sync`]) and perform the mutation.
//!
//! Widget edits that mutate the project in place during drawing (timeline,
//! piano roll, mixer faders) still use the frame transaction: `frame_before`
//! is captured at the start of a frame that may edit and committed at its
//! end. An explicit edit mid-frame *rebases* that snapshot onto its own
//! result ([`DawApp::rebase_frame_undo`]) instead of suppressing the frame
//! commit, which used to swallow any second edit made in the same frame.

use daw_core::Project;

use crate::DawApp;

/// Engine state an edit invalidated. Combine with `|`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sync(u8);

impl Sync {
    /// Nothing beyond what the edit sent itself.
    pub(crate) const NONE: Self = Self(0);
    /// Notes, controllers and automation (recompile and swap the sequence).
    pub(crate) const SEQUENCE: Self = Self(1);
    /// Audio clip schedule.
    pub(crate) const AUDIO: Self = Self(1 << 1);
    /// Tempo map.
    pub(crate) const TEMPO: Self = Self(1 << 2);
    /// Mounted CLAP plug-ins (insert/remove/reorder/state).
    pub(crate) const CLAP: Self = Self(1 << 3);
    /// Every track's mixer/routing/modulator state (full engine resync).
    pub(crate) const TRACKS: Self = Self(1 << 4);
    /// Modulator targets and learned-CC ownership (after plug-in refs change).
    pub(crate) const MODULATION: Self = Self(1 << 5);
    /// Plug-ins plus the sequence that addresses their parameters, and the
    /// modulator/CC state that references their slot/UIDs.
    pub(crate) const PLUGINS: Self = Self(Self::CLAP.0 | Self::SEQUENCE.0 | Self::MODULATION.0);

    pub(crate) const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0 && other.0 != 0
    }

    pub(crate) const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl std::ops::BitOr for Sync {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl std::ops::BitOrAssign for Sync {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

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
        if self.last_edit_rejected {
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
        self.commit_edit_inner(before, sync, true, true)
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
        self.commit_edit_inner(before, sync, true, false)
    }

    /// Rolls back an edit that would make the project unsaveable (past the
    /// compiled-event or scheduled-audio budgets the loader enforces). The
    /// whole edit is undone, never a part of it, and the user is told why.
    /// Returns whether the edit was rejected.
    pub(crate) fn reject_over_budget_edit(&mut self, before: &Project) -> bool {
        let Err(err) = self.project.edit_budget_error(before) else {
            return false;
        };
        self.project = before.clone();
        self.last_edit_rejected = true;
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
        true
    }

    /// Commits a multi-frame session whose `before` predates this frame (live
    /// automation writes). The frame's widget snapshot is not flushed: it
    /// already contains the session's intermediate points, and recording it
    /// before `before` would put the undo stack out of order.
    pub(crate) fn commit_session_edit(&mut self, before: &Project, sync: Sync) -> bool {
        self.commit_edit_inner(before, sync, false, true)
    }

    fn commit_edit_inner(
        &mut self,
        before: &Project,
        sync: Sync,
        flush_frame_before: bool,
        enforce_budget: bool,
    ) -> bool {
        self.last_edit_rejected = false;
        // Chain edits only mutate chains: references re-derive their slots
        // from stable plug-in uids here (and drop when their plug-in left).
        self.project.normalize_derived_state();
        if !crate::projects_differ_ignoring_runtime(before, &self.project) {
            // Engine-only changes (e.g. a send already pushed) still resync.
            self.apply_sync(sync);
            return false;
        }
        if enforce_budget && self.reject_over_budget_edit(before) {
            return false;
        }
        if !self.gesture_in_progress {
            // During a widget gesture the gesture's begin snapshot already
            // precedes this edit; recording here would split the step.
            // An earlier same-frame widget edit is not yet in history: record
            // its snapshot before this edit's, or rebasing below would drop it.
            if flush_frame_before
                && let Some(frame_before) = self.frame_before.as_ref()
                && crate::projects_differ_ignoring_runtime(frame_before, before)
            {
                self.history.record_snapshot(frame_before);
            }
            self.history.record_snapshot(before);
        }
        self.rebase_frame_undo();
        self.update_dirty_state();
        self.apply_sync(sync);
        true
    }

    /// Re-anchors this frame's widget-undo snapshot at the current project,
    /// after an explicit edit (already recorded) or a project replacement.
    pub(crate) fn rebase_frame_undo(&mut self) {
        if self.frame_before.is_some() {
            self.frame_before = Some(self.project.clone());
        }
    }

    /// Defers a resync to the end of the frame, after every editor has
    /// drawn: several widget edits in one frame resync each subsystem once.
    pub(crate) fn queue_sync(&mut self, sync: Sync) {
        self.frame_sync |= sync;
    }

    /// Applies resyncs queued with [`Self::queue_sync`].
    pub(crate) fn flush_queued_sync(&mut self) {
        let sync = std::mem::take(&mut self.frame_sync);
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
            self.sync_consumed_midi_ccs();
        }
    }

    /// Starts a continuous parameter gesture keyed by `key` (a plug-in
    /// slider drag, a device-chain knob): the first frame records one undo
    /// step from the pre-edit project; later frames of the same gesture
    /// fold into it. Returns whether this call started the gesture.
    pub(crate) fn begin_param_gesture(&mut self, key: ParamGestureKey) -> bool {
        if self.param_gesture == Some(key) {
            return false;
        }
        // The project still holds the pre-edit state; refresh it from the
        // plug-ins first so Undo returns to exactly what was heard.
        self.snapshot_clap_states_into_project();
        self.history.record_snapshot(&self.project);
        self.param_gesture = Some(key);
        self.rebase_frame_undo();
        true
    }

    /// Ends the gesture started by [`Self::begin_param_gesture`] (if `key`
    /// owns it), folding the final plug-in state into the project without
    /// recording another undo step.
    pub(crate) fn end_param_gesture(&mut self, key: ParamGestureKey) {
        if self.param_gesture != Some(key) {
            return;
        }
        self.param_gesture = None;
        self.snapshot_clap_states_into_project();
        self.rebase_frame_undo();
        self.update_dirty_state();
    }

    /// Whether `key` currently owns the parameter gesture.
    pub(crate) fn param_gesture_active(&self, key: ParamGestureKey) -> bool {
        self.param_gesture == Some(key)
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
        app.frame_before = Some(app.project.clone());
        app.edit(Sync::NONE, |app| app.project.add_marker(0));
        app.edit(Sync::NONE, |app| app.project.master_volume = 0.5);
        // A widget edit in the same frame after both explicit edits.
        app.project.tracks[0].volume = 0.25;
        let frame_before = app.frame_before.take();
        crate::commit_frame_undo(
            &mut app.history,
            &mut app.gesture_in_progress,
            &app.project,
            frame_before.as_ref(),
            false,
            true,
        );
        assert_eq!(app.history.undo_len(), 3, "marker, master volume, fader");
        let step1 = app.history.undo(&app.project).unwrap();
        assert_eq!(step1.tracks[0].volume, original.tracks[0].volume);
        assert_eq!(step1.master_volume, 0.5, "fader undone alone");
        let step2 = app.history.undo(&step1).unwrap();
        assert_eq!(step2.master_volume, original.master_volume);
        assert_eq!(step2.markers.len(), 1, "master volume undone alone");
        let step3 = app.history.undo(&step2).unwrap();
        assert!(
            !crate::projects_differ_ignoring_runtime(&step3, &original),
            "all edits undone"
        );
    }

    #[test]
    fn explicit_edit_after_a_same_frame_widget_edit_keeps_both_undo_steps() {
        let mut app = app();
        let original = app.project.clone();
        app.frame_before = Some(app.project.clone());
        // A widget mutates directly before the explicit edit.
        app.project.tracks[0].volume = 0.25;
        // The explicit edit captures the post-widget state and mutates again.
        app.edit(Sync::NONE, |app| app.project.master_volume = 0.5);
        let frame_before = app.frame_before.take();
        crate::commit_frame_undo(
            &mut app.history,
            &mut app.gesture_in_progress,
            &app.project,
            frame_before.as_ref(),
            false,
            true,
        );
        assert_eq!(
            app.history.undo_len(),
            2,
            "widget fader and explicit edit are separate steps"
        );
        let step1 = app.history.undo(&app.project).unwrap();
        assert_eq!(step1.master_volume, original.master_volume);
        assert_eq!(step1.tracks[0].volume, 0.25, "fader edit survives");
        let step2 = app.history.undo(&step1).unwrap();
        assert_eq!(step2.tracks[0].volume, original.tracks[0].volume);
    }

    #[test]
    fn edits_that_change_nothing_record_nothing() {
        let mut app = app();
        app.edit(Sync::NONE, |_| {});
        let volume = app.project.master_volume;
        app.edit(Sync::NONE, |app| app.project.master_volume = volume);
        assert_eq!(app.history.undo_len(), 0);
        assert!(!app.is_dirty);
    }

    #[test]
    fn undo_redo_and_jump_clear_active_param_gesture() {
        let mut app = app();
        assert!(app.begin_param_gesture(ParamGestureKey::DeviceChain));
        app.perform_undo(0.0);
        assert!(
            !app.param_gesture_active(ParamGestureKey::DeviceChain),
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
        app.param_gesture = Some(ParamGestureKey::ClapWindow);
        app.perform_redo(0.0);
        assert!(
            !app.param_gesture_active(ParamGestureKey::ClapWindow),
            "redo abandons the in-flight drag gesture"
        );
        // History-jump path.
        app.param_gesture = Some(ParamGestureKey::DeviceChain);
        app.jump_history(-1, 0.0);
        assert!(
            !app.param_gesture_active(ParamGestureKey::DeviceChain),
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
        assert!(app.history.undo_len() > 0 && app.history.undo_len() <= edits);
        while let Some(prev) = app.history.undo(&app.project) {
            app.project = prev;
        }
        assert!(!crate::projects_differ_ignoring_runtime(
            &app.project,
            &original
        ));
    }

    /// Guard: undo steps are recorded only by the funnel (`edit.rs`) and the
    /// frame transaction (`commit_frame_undo`). A new direct
    /// `self.history.record_snapshot` would bypass dirty-state, plug-in
    /// snapshots and frame rebasing again.
    #[test]
    fn undo_steps_are_only_recorded_through_the_funnel() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut offenders = Vec::new();
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if name == "edit.rs" || path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path)
                .unwrap()
                .replace("\r\n", "\n");
            let production = text.split("#[cfg(test)]\nmod tests").next().unwrap_or("");
            for (line_no, line) in production.lines().enumerate() {
                if line.contains("self.history.record_snapshot(")
                    || line.contains("self.history.begin_gesture(")
                {
                    offenders.push(format!("{name}:{}: {}", line_no + 1, line.trim()));
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "record undo through DawApp::edit/commit_edit instead:\n{}",
            offenders.join("\n")
        );
    }

    #[test]
    fn queued_syncs_coalesce_until_flushed() {
        let mut app = app();
        app.queue_sync(Sync::SEQUENCE);
        app.queue_sync(Sync::SEQUENCE | Sync::AUDIO);
        assert_eq!(app.frame_sync, Sync::SEQUENCE | Sync::AUDIO);
        app.flush_queued_sync();
        assert!(app.frame_sync.is_empty());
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
            !crate::projects_differ_ignoring_runtime(&original, &app.project),
            "no part of the rejected edit may remain"
        );
        assert_eq!(
            app.history.undo_len(),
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
        assert!(crate::projects_differ_ignoring_runtime(
            &before,
            &app.project
        ));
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
        let (engine, ch) = daw_engine::AudioEngine::from_project(48_000, &app.project);
        app.engine_track_ids = app.project.tracks.iter().map(|t| t.id).collect();
        app.channels = Some(crate::ActiveEngine {
            cmd_tx: crate::engine_commands::EngineCommands::new(ch.cmd_tx),
            armed_track_id: ch.armed_track_id,
            telemetry: ch.telemetry,
            garbage_rx: ch.garbage_rx,
            clap_cmd_tx: crate::engine_commands::ClapCommands::new(ch.clap_cmd_tx),
            clap_garbage_rx: ch.clap_garbage_rx,
            monitor_garbage_rx: ch.monitor_garbage_rx,
            delay_grow_rx: ch.delay_grow_rx,
        });
        engine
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
        assert!(!crate::projects_differ_ignoring_runtime(
            before,
            &app.project
        ));
        assert_eq!(app.history.undo_len(), 0, "no undo step");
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
        let dirty = app.is_dirty;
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
        assert_eq!(app.is_dirty, dirty, "dirty flag unchanged");
        assert_eq!((app.selected_track_id, app.selected_clip), selected);
        // The same edit on a light project still commits normally.
        let mut light = dense_app(10);
        let mut engine = attach_engine(&mut light);
        let track = light.project.tracks[0].id;
        light.edit(Sync::NONE, |app| app.duplicate_track(track, 0.0));
        assert!(!light.last_edit_rejected);
        assert_eq!(light.history.undo_len(), 1);
        assert_eq!(engine_ids(&mut engine), project_ids(&light));
    }

    #[test]
    fn rejected_note_insertion_and_clip_duplication_roll_back() {
        // Notes: one more note per clip is fine; a burst of 60k is not.
        let mut app = dense_app(124_000);
        let mut engine = attach_engine(&mut app);
        let before = app.project.clone();
        let dirty = app.is_dirty;
        let (track, clip) = (app.project.tracks[0].id, app.project.tracks[0].clips[0].id);
        app.edit(Sync::SEQUENCE, |app| {
            for i in 0..2_000 {
                app.project.add_note(track, clip, 60, 100, i, 10);
            }
        });
        assert!(app.last_edit_rejected);
        assert_rolled_back(&app, &mut engine, &before);
        assert_eq!(app.is_dirty, dirty, "dirty flag unchanged");

        let mut app = dense_app(70_000);
        let mut engine = attach_engine(&mut app);
        let before = app.project.clone();
        let dirty = app.is_dirty;
        let (track, clip) = (app.project.tracks[0].id, app.project.tracks[0].clips[0].id);
        app.edit(Sync::SEQUENCE, |app| {
            let dup = crate::clipboard::duplicate_clips(
                &mut app.project,
                &[(track, crate::SelectedClip::Midi(clip))],
                false,
            );
            app.selected_clip = dup.first().map(|(_, c)| *c);
        });
        assert_rolled_back(&app, &mut engine, &before);
        assert_eq!(app.is_dirty, dirty, "dirty flag unchanged");
        assert_eq!(app.selected_clip, Some(crate::SelectedClip::Midi(clip)));
    }

    #[test]
    fn rejected_widget_frame_edit_resyncs_the_engine() {
        // Timeline / piano-roll edits mutate in place during the frame and
        // are guarded at frame end.
        let mut app = dense_app(70_000);
        let mut engine = attach_engine(&mut app);
        let before = app.project.clone();
        let dirty = app.is_dirty;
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
        app.guard_frame_edits(&before);
        assert!(app.last_edit_rejected);
        assert!(
            !engine_ids(&mut engine).contains(&copy),
            "rejected track removed"
        );
        assert_eq!(engine_ids(&mut engine), project_ids(&app));
        assert!(app.project.track(app.selected_track_id.unwrap()).is_some());
        assert_eq!(app.is_dirty, dirty, "dirty flag unchanged");
        assert_eq!(app.history.undo_len(), 0);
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
        let dirty = app.is_dirty;
        app.import_midi(&path, 0.0);
        assert_rolled_back(&app, &mut engine, &before);
        assert_eq!(app.is_dirty, dirty, "dirty flag unchanged");
    }
}
````

### FILE `crates/daw-ui/src/auto_write.rs` (727 lines, 30.1 KB)

````rust
//! Live automation writing (Touch / Latch): while the transport plays,
//! dragging a volume/pan/plug-in parameter slider writes breakpoints into
//! the matching lane at the playhead instead of only moving the control.

use daw_core::{AutomationLane, ParamLane, Project};

use crate::DawApp;

/// Which lane a live-write session feeds.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum AutoLaneKind {
    Volume,
    Pan,
    Send {
        return_id: u64,
    },
    Param {
        slot: u8,
        param_id: u32,
        min: f64,
        max: f64,
        stepped: bool,
        name: String,
    },
}

/// One in-progress live-write gesture.
#[derive(Debug, Clone)]
pub(crate) struct AutoWriteSession {
    pub(crate) track_id: u64,
    pub(crate) kind: AutoLaneKind,
    pub(crate) start_tick: u64,
    pub(crate) last_write_tick: u64,
    pub(crate) last_value: f32,
    pub(crate) last_call: f64,
    /// Project as it was before the gesture, for one undo step on finish.
    pub(crate) before: Project,
    /// Normalized value the control had before the gesture, when the
    /// caller knows it (plug-in parameters have no project field to read
    /// it back from). Touch returns here when no lane existed.
    pub(crate) origin: Option<f32>,
}

impl DawApp {
    /// Records one live automation point at the playhead (called from slider
    /// drags while playing in Touch/Latch mode). Rewrites the segment since
    /// the last write, enables the lane, and pushes updated sequence data
    /// throttled to ~20 Hz.
    pub(crate) fn note_auto_write(
        &mut self,
        track_id: u64,
        kind: AutoLaneKind,
        value: f32,
        ui_time: f64,
    ) {
        self.note_auto_write_with_snapshot(track_id, kind, value, ui_time, None);
    }

    /// Like [`Self::note_auto_write`] but the session's `before` snapshot is
    /// the caller-supplied pre-widget project (captured before the fader /
    /// knob mutation), so Touch return ramps target the pre-drag value.
    pub(crate) fn note_auto_write_with_snapshot(
        &mut self,
        track_id: u64,
        kind: AutoLaneKind,
        value: f32,
        ui_time: f64,
        before_snapshot: Option<Project>,
    ) {
        use crate::timeline::AutoWriteMode;

        if self.timeline.auto_write_mode == AutoWriteMode::Read || !self.project.transport.playing {
            self.finish_auto_write(ui_time);
            return;
        }
        let tick = self.transport.playhead_tick;
        let restart = !self
            .auto_session
            .as_ref()
            .is_some_and(|session| session.track_id == track_id && session.kind == kind);
        if restart {
            self.finish_auto_write(ui_time);
            let origin = self
                .pending_auto_origin
                .take()
                .filter(|(origin_track, origin_kind, _)| {
                    *origin_track == track_id && *origin_kind == kind
                })
                .map(|(_, _, value)| value);
            self.auto_session = Some(AutoWriteSession {
                track_id,
                kind: kind.clone(),
                start_tick: tick,
                last_write_tick: tick,
                last_value: value,
                last_call: ui_time,
                before: before_snapshot.unwrap_or_else(|| self.project.clone()),
                origin,
            });
        }
        let (from, to) = {
            let session = self.auto_session.as_mut().expect("session just set");
            if tick < session.last_write_tick {
                // Loop wrapped under the gesture: restart the segment here.
                session.start_tick = tick;
            }
            (session.last_write_tick.min(tick), tick)
        };
        if let Some(lane) = Self::auto_lane_mut(&mut self.project, track_id, &kind) {
            if restart && !lane.enabled {
                // A switched-off lane was not playing: the control's static
                // value was. Writing into it starts fresh instead of
                // silently re-enabling stale points around the new ones
                // (undoable: the session's `before` keeps them).
                lane.points.clear();
            }
            lane.enabled = true;
            lane.points.retain(|p| p.tick <= from || p.tick > to);
            lane.insert_point(tick, value);
        }
        if let Some(session) = &mut self.auto_session {
            session.last_write_tick = tick;
            session.last_value = value;
            session.last_call = ui_time;
        }
        // An origin is only meaningful for the write it was queued with.
        self.pending_auto_origin = None;
        if ui_time - self.auto_last_sync >= 0.05 {
            self.auto_last_sync = ui_time;
            self.sync_sequence_to_engine();
        }
    }

    /// Per-frame housekeeping: Touch finishes on pointer release (with a
    /// return ramp), Latch keeps writing the held value until playback
    /// stops, and any session finalizes when the transport stops.
    /// `control_held` is whether the pointer is currently down: while a
    /// Touch control is held still, widgets stop emitting `changed()`
    /// events, so the heartbeat here refreshes `last_call` and keeps
    /// writing the held value at the playhead instead of letting the
    /// session time out mid-drag.
    pub(crate) fn poll_auto_write(&mut self, ui_time: f64, control_held: bool) {
        use crate::timeline::AutoWriteMode;

        let Some(session) = self.auto_session.clone() else {
            return;
        };
        if !self.project.transport.playing || self.timeline.auto_write_mode == AutoWriteMode::Read {
            self.finish_auto_write(ui_time);
            return;
        }
        if self.timeline.auto_write_mode == AutoWriteMode::Touch {
            if control_held {
                if self.transport.playhead_tick == session.last_write_tick {
                    if let Some(active) = &mut self.auto_session {
                        active.last_call = ui_time;
                    }
                } else {
                    let (track_id, kind, value) =
                        (session.track_id, session.kind.clone(), session.last_value);
                    self.note_auto_write(track_id, kind, value, ui_time);
                }
                return;
            }
            // Released: finalize now, no arbitrary 50 ms grace period.
            self.finish_auto_write_touch(ui_time);
            return;
        }
        if ui_time - session.last_call < 0.05 {
            return;
        }
        match self.timeline.auto_write_mode {
            AutoWriteMode::Read => self.finish_auto_write(ui_time),
            AutoWriteMode::Touch => self.finish_auto_write_touch(ui_time),
            AutoWriteMode::Latch => {
                let (track_id, kind, value) =
                    (session.track_id, session.kind.clone(), session.last_value);
                self.note_auto_write(track_id, kind, value, ui_time);
            }
        }
    }

    /// Whether the control driving a live write is still being touched: the
    /// mouse is down, or a hardware controller is mid-sweep (a learned CC
    /// arrived within the MIDI Learn gesture window, ~300 ms). Without the
    /// second half every CC would end the Touch session immediately and the
    /// next one would restart it from the already-moved value — Latch.
    pub(crate) fn auto_write_control_held(&self, pointer_down: bool) -> bool {
        pointer_down || self.midi_learn_gesture_last.is_some()
    }

    /// Finalizes the session plainly (mode switch, track switch, stop).
    pub(crate) fn finish_auto_write(&mut self, _ui_time: f64) {
        self.finish_auto_write_inner(false);
    }

    /// Touch release: ramp back to the underlying lane value, then thin.
    fn finish_auto_write_touch(&mut self, _ui_time: f64) {
        self.finish_auto_write_inner(true);
    }

    fn finish_auto_write_inner(&mut self, touch_release: bool) {
        let Some(session) = self.auto_session.take() else {
            return;
        };
        // Where the Touch return lands: `touch_return_ms` after the last
        // written point (at least one tick).
        let return_tick = if touch_release {
            let tempo = self.project.tempo_map();
            let from = tempo.tick_to_seconds(session.last_write_tick);
            let to = from + f64::from(self.timeline.touch_return_ms.max(0.0)) / 1_000.0;
            tempo
                .seconds_to_tick(to)
                .max(session.last_write_tick.saturating_add(1))
        } else {
            session.last_write_tick
        };
        // A disabled lane did not sound before the touch: return to the
        // control's static value, as if there were no lane.
        let before_lane_points =
            Self::auto_lane_ref(&session.before, session.track_id, &session.kind)
                .filter(|lane| lane.enabled)
                .map(|lane| lane.points.clone())
                .unwrap_or_default();
        if touch_release {
            // Underlying value: what the pre-gesture lane sounded where the
            // return lands (evaluated on the session's `before` snapshot,
            // so written points never pollute the ramp target), or the
            // control's pre-gesture value when there was no automation.
            let underlying = daw_core::automation_value(&before_lane_points, return_tick)
                .unwrap_or_else(|| match &session.kind {
                    AutoLaneKind::Volume if session.track_id == daw_core::MASTER_BUS_ID => {
                        session.before.master_volume
                    }
                    AutoLaneKind::Volume => session
                        .before
                        .track(session.track_id)
                        .map_or(0.8, |t| t.volume),
                    AutoLaneKind::Pan => session
                        .before
                        .track(session.track_id)
                        .map_or(0.0, |t| t.pan),
                    AutoLaneKind::Send { return_id } => session
                        .before
                        .track(session.track_id)
                        .map_or(0.0, |t| t.send_level(*return_id)),
                    // Plug-in parameters: back to where the knob was before
                    // it was touched. Only when that is unknown does Touch
                    // fall back to holding the last value.
                    AutoLaneKind::Param { .. } => session.origin.unwrap_or(session.last_value),
                });
            if let Some(lane) =
                Self::auto_lane_mut(&mut self.project, session.track_id, &session.kind)
            {
                // The glide replaces whatever the lane held in between.
                lane.points
                    .retain(|p| p.tick <= session.last_write_tick || p.tick > return_tick);
                lane.insert_point(return_tick, underlying);
                // A lane that did not exist before the touch must also keep
                // the untouched value *before* the gesture: otherwise the
                // first written value would play from the song start.
                if before_lane_points.is_empty() && session.start_tick > 0 {
                    lane.insert_point(session.start_tick - 1, underlying);
                }
            }
        }
        let Some(lane) = Self::auto_lane_mut(&mut self.project, session.track_id, &session.kind)
        else {
            return;
        };
        // Thin the written segment in place.
        let seg_lo = session.start_tick;
        // Thin only what was written: the last held value is the
        // segment's endpoint, so the Touch return (outside it) can never
        // thin it away and turn the hold into an early ramp.
        let seg_hi = session.last_write_tick;
        let mut segment: Vec<daw_core::AutomationPoint> = lane
            .points
            .iter()
            .filter(|p| (seg_lo..=seg_hi).contains(&p.tick))
            .copied()
            .collect();
        let outside: Vec<daw_core::AutomationPoint> = lane
            .points
            .iter()
            .filter(|p| !(seg_lo..=seg_hi).contains(&p.tick))
            .copied()
            .collect();
        daw_core::thin_automation_points(&mut segment, 20, 0.01);
        lane.points = outside;
        for point in segment {
            lane.insert_point(point.tick, point.value);
            if let Some(at) = lane.points.iter_mut().find(|p| p.tick == point.tick) {
                at.curve = point.curve;
            }
        }
        lane.points.sort_by_key(|p| p.tick);
        // One undo step + dirty tracking for the whole gesture, when the
        // lane actually changed (points and/or enabled state).
        let before_lane = Self::auto_lane_ref(&session.before, session.track_id, &session.kind);
        let lane_changed = match (
            before_lane,
            Self::auto_lane_ref(&self.project, session.track_id, &session.kind),
        ) {
            (Some(before), Some(after)) => {
                before.enabled != after.enabled || before.points != after.points
            }
            (None, Some(after)) => after.enabled || !after.points.is_empty(),
            (Some(_), None) => true,
            (None, None) => false,
        };
        if lane_changed {
            // The slider drag that drove this write may also have a
            // coalesced gesture entry pending; cancel it so the frame
            // commit does not record a second, slightly different step.
            self.history.cancel_gesture();
            self.gesture_in_progress = false;
            self.commit_session_edit(&session.before, crate::edit::Sync::SEQUENCE);
        } else {
            self.sync_sequence_to_engine();
        }
    }

    /// Read-only lane lookup (never creates a lane, unlike `auto_lane_mut`).
    fn auto_lane_ref<'a>(
        project: &'a Project,
        track_id: u64,
        kind: &AutoLaneKind,
    ) -> Option<&'a AutomationLane> {
        if track_id == daw_core::MASTER_BUS_ID {
            return match kind {
                AutoLaneKind::Volume => Some(&project.master_volume_automation),
                AutoLaneKind::Param { slot, param_id, .. } => project
                    .master_param_automation
                    .iter()
                    .find(|param| param.slot == *slot && param.param_id == *param_id)
                    .map(|param| &param.lane),
                AutoLaneKind::Pan | AutoLaneKind::Send { .. } => None,
            };
        }
        let track = project.track(track_id)?;
        match kind {
            AutoLaneKind::Volume => Some(&track.volume_automation),
            AutoLaneKind::Pan => Some(&track.pan_automation),
            AutoLaneKind::Send { return_id } => track
                .send_automation
                .iter()
                .find(|send| send.return_id == *return_id)
                .map(|send| &send.lane),
            AutoLaneKind::Param { slot, param_id, .. } => track
                .param_automation
                .iter()
                .find(|param| param.slot == *slot && param.param_id == *param_id)
                .map(|param| &param.lane),
        }
    }

    fn auto_lane_mut<'a>(
        project: &'a mut Project,
        track_id: u64,
        kind: &AutoLaneKind,
    ) -> Option<&'a mut AutomationLane> {
        if let AutoLaneKind::Send { return_id } = kind
            && !project.send_targets(track_id).contains(return_id)
        {
            return None;
        }
        if track_id == daw_core::MASTER_BUS_ID {
            return match kind {
                AutoLaneKind::Volume => Some(&mut project.master_volume_automation),
                AutoLaneKind::Param {
                    slot,
                    param_id,
                    min,
                    max,
                    stepped,
                    name,
                } => {
                    let existing = project
                        .master_param_automation
                        .iter()
                        .position(|param| param.slot == *slot && param.param_id == *param_id);
                    if let Some(index) = existing {
                        return Some(&mut project.master_param_automation[index].lane);
                    }
                    if project.master_param_automation.len() >= daw_core::MAX_PARAM_LANES {
                        return None;
                    }
                    project.master_param_automation.push(ParamLane {
                        plugin_uid: 0,
                        slot: *slot,
                        param_id: *param_id,
                        name: name.clone(),
                        min: *min,
                        max: *max,
                        stepped: *stepped,
                        lane: AutomationLane::default(),
                    });
                    Some(&mut project.master_param_automation.last_mut().unwrap().lane)
                }
                AutoLaneKind::Pan | AutoLaneKind::Send { .. } => None,
            };
        }
        let track = project.track_mut(track_id)?;
        match kind {
            AutoLaneKind::Volume => Some(&mut track.volume_automation),
            AutoLaneKind::Pan => Some(&mut track.pan_automation),
            AutoLaneKind::Send { return_id } => {
                let existing = track
                    .send_automation
                    .iter()
                    .position(|send| send.return_id == *return_id);
                if let Some(index) = existing {
                    return Some(&mut track.send_automation[index].lane);
                }
                if track.send_automation.len() >= daw_core::MAX_RETURNS {
                    return None;
                }
                track.send_automation.push(daw_core::SendLane {
                    return_id: *return_id,
                    lane: AutomationLane::default(),
                });
                Some(&mut track.send_automation.last_mut().unwrap().lane)
            }
            AutoLaneKind::Param {
                slot,
                param_id,
                min,
                max,
                stepped,
                name,
            } => {
                let existing = track
                    .param_automation
                    .iter()
                    .position(|param| param.slot == *slot && param.param_id == *param_id);
                if let Some(index) = existing {
                    return Some(&mut track.param_automation[index].lane);
                }
                if track.param_automation.len() >= daw_core::MAX_PARAM_LANES {
                    return None;
                }
                track.param_automation.push(ParamLane {
                    plugin_uid: 0,
                    slot: *slot,
                    param_id: *param_id,
                    name: name.clone(),
                    min: *min,
                    max: *max,
                    stepped: *stepped,
                    lane: AutomationLane::default(),
                });
                Some(&mut track.param_automation.last_mut().unwrap().lane)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auto_write::AutoLaneKind;
    use crate::timeline::AutoWriteMode;

    fn playing_app(mode: AutoWriteMode) -> (DawApp, u64) {
        let mut app = DawApp::new();
        app.timeline.auto_write_mode = mode;
        app.project.transport.playing = true;
        let track = app.project.tracks[0].id;
        (app, track)
    }

    #[test]
    fn touch_writes_points_then_ramps_back_on_release() {
        let (mut app, track) = playing_app(AutoWriteMode::Touch);
        app.transport.playhead_tick = 0;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.5, 0.0);
        app.transport.playhead_tick = 480;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.8, 0.01);
        app.transport.playhead_tick = 960;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.8, 0.02);
        // Released: poll finishes with a return ramp to the underlying value.
        app.poll_auto_write(0.2, false);
        assert!(app.auto_session.is_none());
        let lane = &app.project.track(track).unwrap().volume_automation;
        assert!(lane.enabled);
        let ticks: Vec<u64> = lane.points.iter().map(|p| p.tick).collect();
        assert_eq!(ticks.first(), Some(&0));
        assert!(ticks.contains(&480));
        assert!(ticks.contains(&961), "return ramp at 961: {ticks:?}");
        assert_eq!(lane.points[0].value, 0.5);
    }

    #[test]
    fn touch_uses_pre_widget_snapshot_for_return_ramp() {
        let (mut app, track) = playing_app(AutoWriteMode::Touch);
        // Pre-widget project: fader at its original 0.9-ish value (demo
        // default volume). The widget mutates the fader first, then the
        // write arrives with the pre-widget snapshot.
        let before = app.project.clone();
        let original = before.track(track).unwrap().volume;
        app.project.track_mut(track).unwrap().volume = 0.5;
        app.transport.playhead_tick = 0;
        app.note_auto_write_with_snapshot(track, AutoLaneKind::Volume, 0.5, 0.0, Some(before));
        app.poll_auto_write(0.2, false);
        let lane = &app.project.track(track).unwrap().volume_automation;
        let ramp = lane.points.last().unwrap();
        assert_eq!(
            ramp.value, original,
            "Touch ramps back to the pre-drag fader value"
        );
    }

    #[test]
    fn touch_finish_does_not_double_record_with_slider_gesture() {
        let (mut app, track) = playing_app(AutoWriteMode::Touch);
        // The fader drag that drives the write also has a coalesced
        // gesture pending; finishing the write must cancel it so the
        // frame commit records exactly one undo step.
        app.history.begin_gesture(&app.project);
        app.transport.playhead_tick = 0;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.5, 0.0);
        app.project.track_mut(track).unwrap().volume = 0.5;
        app.poll_auto_write(0.2, false);
        assert_eq!(app.history.undo_len(), 1);
        assert!(!app.history.end_gesture(&app.project));
        assert_eq!(app.history.undo_len(), 1);
    }

    #[test]
    fn finish_after_multiple_frames_does_not_record_an_out_of_order_snapshot() {
        let (mut app, track) = playing_app(AutoWriteMode::Touch);
        let before = app.project.clone();
        app.transport.playhead_tick = 0;
        app.note_auto_write_with_snapshot(
            track,
            AutoLaneKind::Volume,
            0.5,
            0.0,
            Some(before.clone()),
        );
        app.transport.playhead_tick = 480;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.8, 0.01);
        // A later frame's widget snapshot already contains the written
        // points; flushing it before the session's pre-gesture snapshot would
        // put the undo stack out of order.
        app.frame_before = Some(app.project.clone());
        app.finish_auto_write(0.02);
        assert_eq!(app.history.undo_len(), 1, "one step for the whole write");
        let restored = app.history.undo(&app.project).unwrap();
        let lane = &restored.track(track).unwrap().volume_automation;
        assert!(
            !lane.enabled && lane.points.is_empty(),
            "undo must land on the pre-gesture lane"
        );
        assert!(
            app.history.undo(&restored).is_none(),
            "no intermediate frame snapshot may remain on the undo stack"
        );
    }

    #[test]
    fn latch_keeps_writing_after_release_until_stop() {
        let (mut app, track) = playing_app(AutoWriteMode::Latch);
        app.transport.playhead_tick = 0;
        app.note_auto_write(track, AutoLaneKind::Pan, 0.25, 0.0);
        app.transport.playhead_tick = 480;
        app.note_auto_write(track, AutoLaneKind::Pan, -0.25, 0.01);
        // Slider released, playback continues: poll keeps writing the held value.
        app.transport.playhead_tick = 960;
        app.poll_auto_write(0.1, false);
        assert!(app.auto_session.is_some(), "latch session persists");
        let lane = &app.project.track(track).unwrap().pan_automation;
        assert!(
            lane.points
                .iter()
                .any(|p| p.tick == 960 && p.value == -0.25)
        );
        // Stopping finalizes (thins) and clears the session.
        app.project.transport.playing = false;
        app.poll_auto_write(0.2, false);
        assert!(app.auto_session.is_none());
    }
    #[test]
    fn touch_held_still_does_not_finish_until_release() {
        let (mut app, track) = playing_app(AutoWriteMode::Touch);
        app.transport.playhead_tick = 0;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.5, 0.0);
        // Held steady at 0.5 for 0.25 s of playback: no changed() events,
        // only the held heartbeat. The session must survive and no return
        // ramp may be written yet.
        for step in 1..=5_u64 {
            app.transport.playhead_tick = step * 480;
            app.poll_auto_write(0.05 * step as f64, true);
            assert!(
                app.auto_session.is_some(),
                "held Touch session finished early at step {step}"
            );
        }
        let lane = &app.project.track(track).unwrap().volume_automation;
        assert!(
            lane.points.iter().all(|p| p.value == 0.5),
            "no premature return ramp while held: {:?}",
            lane.points
        );
        assert!(
            lane.points.iter().any(|p| p.tick == 2_400),
            "heartbeat kept writing at the playhead: {:?}",
            lane.points
        );
        // Release finalizes immediately (next poll, no 50 ms wait).
        app.poll_auto_write(0.26, false);
        assert!(app.auto_session.is_none(), "release finalizes the session");
        let lane = &app.project.track(track).unwrap().volume_automation;
        assert!(
            lane.points.iter().any(|p| p.tick == 2_401),
            "return ramp written on release: {:?}",
            lane.points
        );
    }

    fn param_kind() -> AutoLaneKind {
        AutoLaneKind::Param {
            slot: 1,
            param_id: 7,
            min: 0.0,
            max: 1.0,
            stepped: false,
            name: "Cutoff".to_owned(),
        }
    }

    #[test]
    fn touch_on_a_static_plugin_parameter_returns_to_its_original_value() {
        let (mut app, track) = playing_app(AutoWriteMode::Touch);
        app.project.track_mut(track).unwrap().clap_effects = vec![daw_core::ClapPluginConfig {
            bundle_path: "fx.clap".into(),
            plugin_id: "fx".into(),
            ..Default::default()
        }];
        // The knob sat at 0.3 (no automation) and is dragged to 0.9.
        app.pending_auto_origin = Some((track, param_kind(), 0.3));
        app.transport.playhead_tick = 960;
        app.note_auto_write(track, param_kind(), 0.6, 0.0);
        assert!(app.pending_auto_origin.is_none(), "origin consumed");
        app.transport.playhead_tick = 1_440;
        app.note_auto_write(track, param_kind(), 0.9, 0.01);
        app.poll_auto_write(0.2, false);
        let lane = &app.project.track(track).unwrap().param_automation[0].lane;
        let points: Vec<(u64, f32)> = lane.points.iter().map(|p| (p.tick, p.value)).collect();
        // Before the touch: untouched value; during: written; after: back.
        assert_eq!(
            daw_core::automation_value(&lane.points, 0),
            Some(0.3),
            "{points:?}"
        );
        assert_eq!(daw_core::automation_value(&lane.points, 1_440), Some(0.9));
        assert_eq!(
            daw_core::automation_value(&lane.points, 5_000),
            Some(0.3),
            "Touch is not Latch: {points:?}"
        );
    }

    #[test]
    fn touch_return_time_glides_back_over_the_configured_span() {
        let (mut app, track) = playing_app(AutoWriteMode::Touch);
        app.project.transport.bpm = 120.0;
        app.project.tempo_points.clear();
        app.timeline.touch_return_ms = 500.0; // one beat at 120 BPM
        let original = app.project.track(track).unwrap().volume;
        app.transport.playhead_tick = 0;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.2, 0.0);
        app.transport.playhead_tick = 960;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.2, 0.01);
        app.poll_auto_write(0.2, false);
        let lane = &app.project.track(track).unwrap().volume_automation;
        let ret = lane.points.last().unwrap();
        assert_eq!(ret.tick, 960 + 960, "return lands one beat later");
        assert_eq!(ret.value, original);
        let mid = daw_core::automation_value(&lane.points, 1_440).unwrap();
        assert!(mid > 0.2 && mid < original, "glides, not jumps: {mid}");
    }

    #[test]
    fn stale_origin_is_not_applied_to_a_different_write() {
        let (mut app, track) = playing_app(AutoWriteMode::Touch);
        app.pending_auto_origin = Some((track, param_kind(), 0.3));
        app.transport.playhead_tick = 0;
        app.note_auto_write(track, AutoLaneKind::Pan, 0.5, 0.0);
        assert!(app.pending_auto_origin.is_none());
        assert_eq!(app.auto_session.as_ref().unwrap().origin, None);
    }

    #[test]
    fn touch_into_a_disabled_lane_returns_to_the_static_value() {
        let (mut app, track) = playing_app(AutoWriteMode::Touch);
        let static_volume = app.project.track(track).unwrap().volume;
        {
            let lane = &mut app.project.track_mut(track).unwrap().volume_automation;
            lane.insert_point(0, 0.1);
            lane.insert_point(10_000, 0.1);
            lane.enabled = false;
        }
        app.transport.playhead_tick = 960;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.5, 0.0);
        app.transport.playhead_tick = 1_440;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.6, 0.01);
        app.poll_auto_write(0.2, false);
        let lane = &app.project.track(track).unwrap().volume_automation;
        assert!(lane.enabled);
        assert_eq!(
            daw_core::automation_value(&lane.points, 20_000),
            Some(static_volume),
            "stale disabled points are not resurrected: {:?}",
            lane.points
        );
        assert_eq!(
            daw_core::automation_value(&lane.points, 0),
            Some(static_volume)
        );
        // Undo restores the disabled lane exactly.
        let undone = app.history.undo(&app.project).unwrap();
        let lane = &undone.track(track).unwrap().volume_automation;
        assert!(!lane.enabled && lane.points.len() == 2);
    }
}
````

### FILE `crates/daw-ui/src/keyboard_input.rs` (485 lines, 18.2 KB)

````rust
//! Computer-keyboard shortcuts and note input, and the on-screen piano keyboard.

use daw_core::{Command, monotonic_ns};
use eframe::egui;

use crate::{BottomTab, DawApp, append_track, editor_shortcuts_allowed};

impl DawApp {
    pub(crate) fn handle_keyboard_input(&mut self, ctx: &egui::Context, ui_time: f64) {
        if !editor_shortcuts_allowed(ctx)
            || ctx.text_edit_focused()
            || crate::modal_focus::any_dialog_blocks_shortcuts(self, ctx)
        {
            self.release_all_live_inputs();
            return;
        }

        // Without a target (e.g. the selected track is frozen) keys play no notes, but the
        // global shortcuts below still work.
        let target = self.live_input_target();

        let mut pending_cmds: Vec<Command> = Vec::new();
        let mut recorded_on: Vec<(u8, u8)> = Vec::new();
        let mut recorded_off: Vec<u8> = Vec::new();
        let mut toggle_play = false;
        let mut panic_all = false;
        let mut escape_cancel_recording = false;
        let mut undo_requested = false;
        let mut redo_requested = false;
        let mut save_requested = false;
        let mut learn_toggle_requested = false;
        let mut learn_exit_requested = false;
        let mut octave_delta: i8 = 0;
        // Not mid-drag: the drag's undo step must not be split around the new track.
        if self.bottom_tab == BottomTab::Mixer
            && !self.gesture_in_progress
            && self.project.tracks.len() < daw_core::MAX_TRACKS
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::T))
        {
            self.edit(crate::edit::Sync::NONE, |app| {
                let (id, cmd) = append_track(&mut app.project);
                app.send_command(cmd);
                app.selected_track_id = Some(id);
                app.selected_clip = None;
            });
        }
        // Ctrl+Shift+D duplicates in the Mixer too (its context menu advertises
        // the shortcut; the timeline only handles it when it owns focus).
        if self.bottom_tab == BottomTab::Mixer
            && !self.gesture_in_progress
            && ctx.input_mut(|i| {
                i.consume_key(
                    egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                    egui::Key::D,
                )
            })
            && let Some(id) = self.active_track_id()
        {
            self.edit(crate::edit::Sync::NONE, |app| {
                app.duplicate_track(id, ui_time)
            });
        }

        // Shift+Tab toggles the bottom pane between Clip Editor and Device Chain.
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, egui::Key::Tab)) {
            self.bottom_tab = match self.bottom_tab {
                BottomTab::Devices => BottomTab::PianoRoll,
                BottomTab::PianoRoll => BottomTab::Devices,
                BottomTab::Mixer => BottomTab::Mixer,
            };
        }

        // An open egui popup/context menu owns the first Escape: closing
        // the menu must never also cancel a live recording take.
        let popup_open = ctx.any_popup_open();
        ctx.input_mut(|input| {
            // Check Ctrl/Cmd chords FIRST so Z/Y/S shortcuts never trigger QWERTY piano or octave shifts.
            if input.consume_key(
                egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                egui::Key::Z,
            ) || input.consume_key(egui::Modifiers::COMMAND, egui::Key::Y)
            {
                redo_requested = true;
            } else if input.consume_key(egui::Modifiers::COMMAND, egui::Key::Z) {
                undo_requested = true;
            } else if input.consume_key(egui::Modifiers::COMMAND, egui::Key::S) {
                save_requested = true;
            } else if input.consume_key(egui::Modifiers::COMMAND, egui::Key::M) {
                learn_toggle_requested = true;
            }

            let no_cmd_mod = !input.modifiers.command
                && !input.modifiers.ctrl
                && !input.modifiers.alt
                && !input.modifiers.mac_cmd;

            if no_cmd_mod && input.consume_key(egui::Modifiers::NONE, egui::Key::Space) {
                toggle_play = true;
            }
            if input.key_pressed(egui::Key::Escape) {
                // A dialog that owns Escape (shortcuts window, title rename,
                // inline track/clip renames) receives it first. Next, an
                // active count-in or take is cancelled without saving.
                // Anything else just releases stuck notes.
                let dialog_owns_escape = popup_open
                    || self.popup_open_last_frame
                    || self.show_shortcuts
                    || self.show_audio_settings
                    || self.clap.editor_slot.is_some()
                    || self.project_title_draft.is_some()
                    || self.timeline.is_renaming()
                    || self.mixer.is_renaming();
                if self.midi_learn_mode && !dialog_owns_escape {
                    // Escape leaves MIDI Learn mode before any panic/take cancel.
                    learn_exit_requested = true;
                } else if self.recording.session.is_some() && !dialog_owns_escape {
                    escape_cancel_recording = true;
                } else if !dialog_owns_escape {
                    panic_all = true;
                }
            }
            if self.computer_keyboard_enabled && no_cmd_mod {
                if input.key_pressed(egui::Key::Z) {
                    octave_delta -= 1;
                }
                if input.key_pressed(egui::Key::X) {
                    octave_delta += 1;
                }
            }

            for &(key, semitone_offset) in QWERTY_PIANO_KEYS {
                if let Some((active_tid, monitor_input)) = target
                    && self.computer_keyboard_enabled
                    && no_cmd_mod
                    && input.key_pressed(key)
                    && !self.qwerty_held.contains_key(&key)
                {
                    let pitch = ((i16::from(self.base_octave) + 1) * 12
                        + i16::from(semitone_offset))
                    .clamp(0, 127) as u8;
                    self.qwerty_held.insert(key, (active_tid, pitch));
                    recorded_on.push((pitch, 105));
                    if monitor_input {
                        pending_cmds.push(Command::NoteOn {
                            track_id: active_tid,
                            pitch,
                            velocity: 105,
                        });
                    }
                }
                if input.key_released(key)
                    && let Some((tid, pitch)) = self.qwerty_held.remove(&key)
                {
                    recorded_off.push(pitch);
                    pending_cmds.push(Command::NoteOff {
                        track_id: tid,
                        pitch,
                    });
                }
            }
        });

        let now_ns = monotonic_ns();
        for (pitch, vel) in recorded_on {
            self.record_note_on(pitch, vel, now_ns);
        }
        for pitch in recorded_off {
            self.record_note_off(pitch, now_ns);
        }
        if octave_delta != 0 {
            self.base_octave = (self.base_octave + octave_delta).clamp(1, 7);
        }
        if toggle_play {
            self.toggle_play_or_finish_recording(ui_time);
        }
        if escape_cancel_recording {
            self.finish_recording(ui_time, false);
            self.panic_all_notes();
        } else if panic_all {
            self.panic_all_notes();
        } else {
            for cmd in pending_cmds {
                self.send_command(cmd);
            }
        }
        if undo_requested {
            self.perform_undo(ui_time);
        } else if redo_requested {
            self.perform_redo(ui_time);
        }
        if save_requested {
            self.save_project_or_pick(false, ui_time);
        }
        if learn_toggle_requested {
            self.midi_learn_mode = !self.midi_learn_mode;
            if !self.midi_learn_mode {
                self.midi_learn_target = None;
            }
            self.set_status(
                if self.midi_learn_mode {
                    "MIDI Learn on — click a highlighted control, then move a knob or key (Esc/Ctrl+M to exit)"
                } else {
                    "MIDI Learn off"
                },
                false,
                ui_time,
            );
        }
        if learn_exit_requested {
            self.midi_learn_mode = false;
            self.midi_learn_target = None;
            self.set_status("MIDI Learn off", false, ui_time);
        }
    }

    pub(crate) fn draw_piano_keyboard(&mut self, ui: &mut egui::Ui) {
        let Some((active_tid, monitor_input)) = self.live_input_target() else {
            return;
        };
        // Same octave the QWERTY keys play; 25 keys from C8 still end below MIDI 127.
        let start_midi = ((i16::from(self.base_octave) + 1) * 12).clamp(0, 127 - 24) as u8;
        let num_semitones = 25_u8;
        let end_midi = start_midi + num_semitones - 1;

        let white_notes: Vec<u8> = (start_midi..=end_midi)
            .filter(|&n| !is_black_key(n))
            .collect();
        let black_notes: Vec<u8> = (start_midi..=end_midi)
            .filter(|&n| is_black_key(n))
            .collect();

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(crate::theme::micro_heading("Keyboard"));
            if ui
                .add_enabled(
                    self.base_octave > 1,
                    crate::theme::Button::new("Oct −")
                        .small()
                        .tooltip("Shift down one octave (Z)"),
                )
                .clicked()
            {
                self.base_octave = (self.base_octave - 1).clamp(1, 7);
            }
            ui.label(
                egui::RichText::new(format!(
                    "C{}–C{}",
                    self.base_octave,
                    (self.base_octave + 2).min(9)
                ))
                .small()
                .monospace()
                .color(crate::theme::palette::TEXT_MUTED),
            );
            if ui
                .add_enabled(
                    self.base_octave < 7,
                    crate::theme::Button::new("Oct +")
                        .small()
                        .tooltip("Shift up one octave (X)"),
                )
                .clicked()
            {
                self.base_octave = (self.base_octave + 1).clamp(1, 7);
            }
            ui.separator();
            if ui
        .add(
            crate::theme::Button::new("QWERTY Input")
                .small()
                .toggled(
                    self.computer_keyboard_enabled,
                    crate::theme::role::ACCENT,
                    crate::theme::OnStyle::Tint,
                )
                .tooltip("Play notes with your computer keyboard (A–L white keys, W–P black keys)"),
        )
        .clicked()
    {
        self.computer_keyboard_enabled = !self.computer_keyboard_enabled;
        if !self.computer_keyboard_enabled {
            self.release_all_live_inputs();
        }
    }
        });
        ui.add_space(2.0);
        let available = ui.available_size();
        let kb_size = egui::vec2(available.x.max(240.0), available.y.clamp(48.0, 138.0));
        let (rect, response) = ui.allocate_exact_size(kb_size, egui::Sense::click_and_drag());
        response
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Group, true, "Piano keyboard"));
        let painter = ui.painter_at(rect);

        let white_w = rect.width() / (white_notes.len() as f32);
        let black_w = white_w * 0.62;
        let black_h = rect.height() * 0.62;

        let mut white_rects = Vec::with_capacity(white_notes.len());
        for (i, &midi) in white_notes.iter().enumerate() {
            let x0 = rect.left() + (i as f32) * white_w;
            let key_rect = egui::Rect::from_min_max(
                egui::pos2(x0, rect.top()),
                egui::pos2(x0 + white_w - 1.0, rect.bottom()),
            );
            white_rects.push((midi, key_rect));
        }

        let mut black_rects = Vec::with_capacity(black_notes.len());
        for &midi in &black_notes {
            let prev_white_idx = white_notes.iter().position(|&w| w == midi - 1).unwrap_or(0);
            let center_x = rect.left() + ((prev_white_idx + 1) as f32) * white_w;
            let key_rect = egui::Rect::from_min_max(
                egui::pos2(center_x - black_w * 0.5, rect.top()),
                egui::pos2(center_x + black_w * 0.5, rect.top() + black_h),
            );
            black_rects.push((midi, key_rect));
        }

        let pointer_down = response.is_pointer_button_down_on()
            || (response.dragged() && ui.input(|i| i.pointer.primary_down()));
        let hovered_pitch = if pointer_down {
            ui.input(|i| i.pointer.interact_pos()).and_then(|pos| {
                black_rects
                    .iter()
                    .find(|(_, r)| r.contains(pos))
                    .or_else(|| white_rects.iter().find(|(_, r)| r.contains(pos)))
                    .map(|(midi, _)| *midi)
            })
        } else {
            None
        };

        let next_note = hovered_pitch.map(|p| (active_tid, p));
        if next_note != self.mouse_held_note {
            if let Some((old_tid, old_pitch)) = self.mouse_held_note {
                self.record_note_off(old_pitch, monotonic_ns());
                self.send_command(Command::NoteOff {
                    track_id: old_tid,
                    pitch: old_pitch,
                });
            }
            if let Some((new_tid, new_pitch)) = next_note {
                self.record_note_on(new_pitch, 108, monotonic_ns());
                if monitor_input {
                    self.send_command(Command::NoteOn {
                        track_id: new_tid,
                        pitch: new_pitch,
                        velocity: 108,
                    });
                }
            }
            self.mouse_held_note = next_note;
        }

        let is_pitch_active = |midi: u8| -> bool {
            self.mouse_held_note.is_some_and(|(_, p)| p == midi)
                || self.qwerty_held.values().any(|&(_, p)| p == midi)
        };
        // Sequenced selected-track notes light keys via pitch_flash too.
        let flash_of = |midi: u8| {
            self.pitch_flash
                .get(usize::from(midi))
                .copied()
                .unwrap_or(0.0)
                .clamp(0.0, 1.0)
        };

        for &(midi, key_rect) in &white_rects {
            let active = is_pitch_active(midi);
            let fill = if active {
                egui::Color32::from_rgb(104, 212, 255)
            } else {
                crate::theme::mix(
                    egui::Color32::from_rgb(238, 241, 246),
                    egui::Color32::from_rgb(104, 212, 255),
                    flash_of(midi) * 0.8,
                )
            };
            painter.rect_filled(key_rect, 3.0, fill);
            painter.rect_stroke(
                key_rect,
                3.0,
                egui::Stroke::new(1.0, egui::Color32::from_rgb(70, 78, 92)),
                egui::StrokeKind::Inside,
            );

            if midi % 12 == 0 {
                let oct = (midi / 12) as i8 - 1;
                painter.text(
                    egui::pos2(key_rect.center().x, key_rect.bottom() - 10.0),
                    egui::Align2::CENTER_CENTER,
                    format!("C{oct}"),
                    egui::FontId::proportional(11.0),
                    egui::Color32::from_rgb(48, 56, 68),
                );
            }
            if let Some(hint) = qwerty_hint_for_offset(midi.saturating_sub(start_midi)) {
                painter.text(
                    egui::pos2(key_rect.center().x, key_rect.bottom() - 25.0),
                    egui::Align2::CENTER_CENTER,
                    hint,
                    egui::FontId::monospace(11.0),
                    egui::Color32::from_rgb(110, 120, 136),
                );
            }
        }

        for &(midi, key_rect) in &black_rects {
            let active = is_pitch_active(midi);
            let fill = if active {
                egui::Color32::from_rgb(66, 178, 238)
            } else {
                crate::theme::mix(
                    egui::Color32::from_rgb(28, 32, 40),
                    egui::Color32::from_rgb(66, 178, 238),
                    flash_of(midi) * 0.8,
                )
            };
            painter.rect_filled(key_rect, 3.0, fill);
            painter.rect_stroke(
                key_rect,
                3.0,
                egui::Stroke::new(1.0, egui::Color32::from_rgb(12, 15, 20)),
                egui::StrokeKind::Inside,
            );
            if let Some(hint) = qwerty_hint_for_offset(midi.saturating_sub(start_midi)) {
                painter.text(
                    egui::pos2(key_rect.center().x, key_rect.bottom() - 12.0),
                    egui::Align2::CENTER_CENTER,
                    hint,
                    egui::FontId::monospace(11.0),
                    egui::Color32::from_rgb(200, 210, 224),
                );
            }
        }
    }
}

const fn is_black_key(midi: u8) -> bool {
    matches!(midi % 12, 1 | 3 | 6 | 8 | 10)
}

const QWERTY_PIANO_KEYS: &[(egui::Key, u8)] = &[
    (egui::Key::A, 0),
    (egui::Key::W, 1),
    (egui::Key::S, 2),
    (egui::Key::E, 3),
    (egui::Key::D, 4),
    (egui::Key::F, 5),
    (egui::Key::T, 6),
    (egui::Key::G, 7),
    (egui::Key::Y, 8),
    (egui::Key::H, 9),
    (egui::Key::U, 10),
    (egui::Key::J, 11),
    (egui::Key::K, 12),
    (egui::Key::O, 13),
    (egui::Key::L, 14),
    (egui::Key::P, 15),
    (egui::Key::Semicolon, 16),
];

const fn qwerty_hint_for_offset(offset: u8) -> Option<&'static str> {
    match offset {
        0 => Some("A"),
        1 => Some("W"),
        2 => Some("S"),
        3 => Some("E"),
        4 => Some("D"),
        5 => Some("F"),
        6 => Some("T"),
        7 => Some("G"),
        8 => Some("Y"),
        9 => Some("H"),
        10 => Some("U"),
        11 => Some("J"),
        12 => Some("K"),
        13 => Some("O"),
        14 => Some("L"),
        15 => Some("P"),
        16 => Some(";"),
        _ => None,
    }
}
````

### FILE `crates/daw-ui/src/command_palette.rs` (677 lines, 28.7 KB)

````rust
use super::*;

#[derive(Default)]
pub(super) struct Palette {
    query: Option<String>,
    selected: usize,
}

impl Palette {
    pub fn open(&mut self) {
        self.query = Some(String::new());
        self.selected = 0;
    }
}

const COMMANDS: &[(&str, &str)] = &[
    ("Play / Pause", "Space"),
    ("Stop and rewind", ""),
    ("Record MIDI", ""),
    ("Capture Recent MIDI", ""),
    ("Toggle metronome", ""),
    ("Add master reverb", ""),
    ("Add master delay", ""),
    ("Release all notes", "Esc"),
    ("Add track", "Ctrl+T"),
    ("Duplicate track", "Ctrl+Shift+D"),
    ("Add reverb return", ""),
    ("Add delay return", ""),
    ("Add group bus", ""),
    ("Create MIDI clip", ""),
    ("Add marker", "M"),
    ("Toggle volume automation", ""),
    ("Toggle ghost notes", ""),
    ("Open instrument parameters", ""),
    ("Open effect parameters", ""),
    ("Scan CLAP Plug-ins", ""),
    ("Open project", ""),
    ("Save project", "Ctrl+S"),
    ("Open demo", ""),
    ("Import audio", ""),
    ("Import MIDI", ""),
    ("Export Audio", ""),
    ("Export stems", ""),
    ("Export MIDI", ""),
    ("Undo", "Ctrl+Z"),
    ("Redo", "Ctrl+Shift+Z"),
    ("Show mixer", ""),
    ("Show arrangement", ""),
    ("Audio settings", ""),
    ("Keyboard shortcuts", "F1"),
    ("Toggle sample browser", ""),
    ("Collect all media…", ""),
    ("Import Audio / YouTube to MIDI…", ""),
    ("Freeze / Unfreeze track", ""),
    ("Bounce track to audio", ""),
    ("Toggle devices / piano roll", "Shift+Tab"),
    ("Toggle track inspector", ""),
    ("Toggle tempo lane", ""),
    ("Toggle chromatic tuner", ""),
    ("Toggle MIDI learn mode", ""),
    ("Toggle piano keyboard", ""),
    ("Slice audio clip to sampler", ""),
    ("Workspace: Arrange", "F2"),
    ("Workspace: Edit", "F3"),
    ("Workspace: Mix", "F4"),
    ("Workspace: Focus", "F5"),
];

impl DawApp {
    pub(super) fn draw_command_palette(&mut self, ctx: &egui::Context, time: f64) {
        if self.files.blocks_editor_keys() || self.show_audio_settings {
            return;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::K)) {
            self.palette.open();
            self.release_all_live_inputs();
        }
        if self.palette.query.is_none() {
            return;
        }
        ctx.data_mut(|d| d.insert_temp(dialog_keyboard_id(), true));
        let entries = self.palette_entries();
        let mut chosen = None;
        let modal = egui::Modal::new(egui::Id::unique("command_palette")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.heading("Commands");
            let query = self.palette.query.as_mut().expect("palette is open");
            let search = ui.add(egui::TextEdit::singleline(query).hint_text("Find a command"));
            search.request_focus();
            if search.changed() {
                self.palette.selected = 0;
            }
            let matches = rank_palette_entries(&entries, query);
            if matches.is_empty() {
                ui.label("No matching commands");
                return;
            }
            let selected = &mut self.palette.selected;
            *selected = (*selected).min(matches.len() - 1);
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown)) {
                *selected = (*selected + 1).min(matches.len() - 1);
            }
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp)) {
                *selected = selected.saturating_sub(1);
            }
            if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                chosen = Some(matches[*selected].action.clone());
            }
            egui::ScrollArea::vertical()
                .max_height(320.0)
                .show(ui, |ui| {
                    for (idx, entry) in matches.iter().enumerate() {
                        let response = ui
                            .horizontal(|ui| {
                                crate::theme::badge(
                                    ui,
                                    entry.badge,
                                    palette_badge_color(entry.badge),
                                );
                                let resp = ui.add(
                                    egui::Button::new(&entry.label).selected(idx == *selected),
                                );
                                if !entry.shortcut.is_empty() {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            crate::theme::keycap(ui, entry.shortcut);
                                        },
                                    );
                                }
                                resp
                            })
                            .inner;
                        if response.clicked() {
                            chosen = Some(entry.action.clone());
                        }
                        if idx == *selected {
                            response.scroll_to_me(None);
                        }
                    }
                });
        });
        if chosen.is_some() || modal.should_close() {
            self.palette.query = None;
            ctx.memory_mut(|m| m.stop_text_input());
        }
        let Some(action) = chosen else { return };
        let track = self.active_track_id();
        match action {
            PaletteAction::Command(action) => match action {
                "Play / Pause" => self.toggle_play_or_finish_recording(time),
                "Stop and rewind" => {
                    self.finish_recording_as_edit(time);
                    self.transport.stop_and_rewind(
                        &mut self.project.transport,
                        self.channels.as_mut().map(|ch| &mut ch.cmd_tx),
                    );
                }
                "Record MIDI" => {
                    if self.recording.session.is_some() {
                        self.finish_recording_as_edit(time);
                    } else {
                        self.start_recording(time);
                    }
                }
                "Capture Recent MIDI" => self.capture_retrospective_midi(time),
                "Release all notes" => self.panic_all_notes(),
                "Scan CLAP Plug-ins" => {
                    if self.clap.scan_rx.is_none() {
                        let (tx, rx) = std::sync::mpsc::channel();
                        self.clap.scan_rx = Some(rx);
                        std::thread::spawn(move || {
                            let _ = tx.send(crate::plugin_worker::scan());
                        });
                        self.set_status("Scanning CLAP plug-ins…", false, time);
                    }
                }
                "Toggle metronome" => {
                    self.metronome_enabled = !self.metronome_enabled;
                    self.send_metronome_params();
                }
                "Add master reverb" | "Add master delay" => {
                    let reverb = action == "Add master reverb";
                    let (plugin_id, name) = if reverb {
                        (daw_core::BUILTIN_REVERB_ID, "OverDAW Reverb")
                    } else {
                        (daw_core::BUILTIN_DELAY_ID, "OverDAW Delay")
                    };
                    if self.project.master_effects.len() < daw_core::MAX_TRACK_EFFECTS {
                        self.edit(crate::edit::Sync::PLUGINS, |app| {
                            app.project.master_effects.push(daw_core::ClapPluginConfig {
                                bundle_path: daw_core::BUILTIN_CLAP_BUNDLE.to_owned(),
                                plugin_id: plugin_id.to_owned(),
                                plugin_name: name.to_owned(),
                                ..Default::default()
                            });
                        });
                        self.set_status(format!("Added {name} to the master bus"), false, time);
                    } else {
                        self.set_status("The master rack is full", true, time);
                    }
                }
                "Add reverb return" | "Add delay return" => {
                    let before = self.project.clone();
                    self.add_return(action == "Add delay return", time);
                    self.commit_edit(&before, crate::edit::Sync::NONE);
                }
                "Add track"
                | "Duplicate track"
                | "Add marker"
                | "Add group bus"
                | "Create MIDI clip"
                | "Toggle volume automation" => {
                    let before = self.project.clone();
                    match action {
                        "Duplicate track" => {
                            if let Some(id) = track {
                                self.duplicate_track(id, time);
                            }
                        }
                        "Add track" if self.project.tracks.len() < daw_core::MAX_TRACKS => {
                            let (id, _) = append_track(&mut self.project);
                            self.selected_track_id = Some(id);
                        }
                        "Create MIDI clip" => {
                            if let Some(id) = track {
                                let length = self.project.transport.time_signature.ticks_per_bar();
                                self.selected_clip = self
                                    .project
                                    .add_clip(id, "MIDI clip", self.transport.playhead_tick, length)
                                    .map(SelectedClip::Midi);
                                self.bottom_tab = BottomTab::PianoRoll;
                                self.editor_focus = EditorFocus::PianoRoll;
                            }
                        }
                        "Add marker" => {
                            self.project.add_marker(self.transport.playhead_tick);
                        }
                        "Add group bus" => {
                            self.add_group(time);
                        }
                        "Toggle volume automation" => {
                            let toggled = self.active_track_mut().map(|track| {
                                track.volume_automation.enabled = !track.volume_automation.enabled;
                                (track.id, track.volume_automation.enabled)
                            });
                            if let Some((track_id, true)) = toggled {
                                let lanes =
                                    self.timeline.automation_lanes.entry(track_id).or_default();
                                if !lanes.contains(&crate::timeline::AutoParam::Volume) {
                                    lanes.push(crate::timeline::AutoParam::Volume);
                                }
                            }
                        }
                        _ => {}
                    }
                    self.commit_edit(&before, crate::edit::Sync::TRACKS);
                }
                "Open instrument parameters" | "Open effect parameters" => {
                    if let Some(id) = track {
                        self.clap.editor_slot = Some((
                            id,
                            if action == "Open instrument parameters" {
                                ClapPluginRole::Instrument
                            } else {
                                ClapPluginRole::Effect(0)
                            },
                        ));
                    }
                }
                "Toggle ghost notes" => self.piano_roll.show_ghosts = !self.piano_roll.show_ghosts,
                "Open project" => self.files.picker = Some(FilePicker::OpenProject),
                "Save project" => self.save_project_or_pick(false, time),
                "Open demo" => self.request_project_action(ProjectAction::Demo, time),
                "Import audio" => self.files.picker = Some(FilePicker::ImportAudio),
                "Import MIDI" => self.files.picker = Some(FilePicker::ImportMidi),
                "Export MIDI" => self.files.picker = Some(FilePicker::ExportMidi),
                "Export Audio" => {
                    if !self.files.export.is_running() {
                        if self.files.export.mode != crate::project_files::ExportMode::MasterMix {
                            // Switching modes invalidates the old destination/state.
                            self.files.export.destination = None;
                            self.files.export.state = crate::project_files::ExportState::Idle;
                        }
                        self.files.export.mode = crate::project_files::ExportMode::MasterMix;
                    }
                    self.files.export.open = true;
                }
                "Export stems" => {
                    if !self.files.export.is_running() {
                        if self.files.export.mode != crate::project_files::ExportMode::Stems {
                            // Switching modes invalidates the old destination/state.
                            self.files.export.destination = None;
                            self.files.export.state = crate::project_files::ExportState::Idle;
                        }
                        self.files.export.mode = crate::project_files::ExportMode::Stems;
                    }
                    self.files.export.open = true;
                }
                "Undo" => self.perform_undo(time),
                "Redo" => self.perform_redo(time),
                "Show mixer" => self.bottom_tab = BottomTab::Mixer,
                "Show arrangement" => self.bottom_tab = BottomTab::PianoRoll,
                "Audio settings" => self.show_audio_settings = true,
                "Keyboard shortcuts" => self.show_shortcuts = true,
                "Toggle sample browser" => {
                    let open = !self.samples.open;
                    self.set_sample_browser_open(open);
                }
                "Collect all media…" => self.collect_all_media(time),
                "Import Audio / YouTube to MIDI…" => {
                    self.audio_to_midi.open = true;
                }
                "Freeze / Unfreeze track" => {
                    if let Some(id) = track {
                        let state = self.project.track(id).map(|t| {
                            (
                                t.is_frozen(),
                                !t.clips.is_empty() || !t.audio_clips.is_empty(),
                                t.is_return() || t.is_group(),
                            )
                        });
                        match state {
                            Some((true, _, false)) => {
                                let _ = self.request_track_render(
                                    crate::track_render::TrackRenderAction::Unfreeze(id),
                                    time,
                                );
                            }
                            Some((false, true, false)) => {
                                let _ = self.request_track_render(
                                    crate::track_render::TrackRenderAction::Render(
                                        id,
                                        crate::track_render::TrackRenderMode::Freeze,
                                    ),
                                    time,
                                );
                            }
                            Some(_) => {
                                self.set_status("Nothing to freeze on this track", true, time)
                            }
                            None => self.set_status("Select a track first", true, time),
                        }
                    } else {
                        self.set_status("Select a track first", true, time);
                    }
                }
                "Bounce track to audio" => {
                    if let Some(id) = track {
                        let bouncible = self.project.track(id).is_some_and(|t| {
                            (!t.clips.is_empty() || !t.audio_clips.is_empty())
                                && !t.is_return()
                                && !t.is_group()
                                && self.project.tracks.len() < daw_core::MAX_TRACKS
                        });
                        if bouncible {
                            let _ = self.request_track_render(
                                crate::track_render::TrackRenderAction::Render(
                                    id,
                                    crate::track_render::TrackRenderMode::Bounce,
                                ),
                                time,
                            );
                        } else {
                            self.set_status("Nothing to bounce on this track", true, time);
                        }
                    } else {
                        self.set_status("Select a track first", true, time);
                    }
                }
                "Toggle devices / piano roll" => {
                    self.bottom_tab = match self.bottom_tab {
                        BottomTab::Devices => BottomTab::PianoRoll,
                        _ => BottomTab::Devices,
                    };
                }
                "Toggle track inspector" => {
                    self.show_synth_panel = !self.show_synth_panel;
                }
                "Toggle tempo lane" => {
                    self.timeline.tempo_lane.visible = !self.timeline.tempo_lane.visible;
                }
                "Toggle chromatic tuner" => {
                    self.tuner.enabled = !self.tuner.enabled;
                }
                "Toggle MIDI learn mode" => {
                    self.midi_learn_mode = !self.midi_learn_mode;
                    if !self.midi_learn_mode {
                        self.midi_learn_target = None;
                    }
                }
                "Toggle piano keyboard" => {
                    self.show_keyboard_panel = !self.show_keyboard_panel;
                }
                "Workspace: Arrange" | "Workspace: Edit" | "Workspace: Mix"
                | "Workspace: Focus" => {
                    let preset = match action {
                        "Workspace: Arrange" => crate::workspace_layout::WorkspacePreset::Arrange,
                        "Workspace: Edit" => crate::workspace_layout::WorkspacePreset::Edit,
                        "Workspace: Mix" => crate::workspace_layout::WorkspacePreset::Mix,
                        _ => crate::workspace_layout::WorkspacePreset::Focus,
                    };
                    let content_height = ctx.input(|i| i.content_rect().height());
                    self.apply_workspace_preset(preset, content_height, time);
                }
                "Slice audio clip to sampler" => {
                    if let (Some(tid), Some(SelectedClip::Audio(ac_id))) =
                        (self.selected_track_id, self.selected_clip)
                    {
                        self.slice_clip_to_sampler(tid, ac_id, time);
                    } else {
                        self.set_status("Select an audio clip first", true, time);
                    }
                }
                _ => {}
            },
            PaletteAction::SelectTrack(id) => {
                self.selected_track_id = Some(id);
                self.editor_focus = EditorFocus::Timeline;
            }
            PaletteAction::JumpMarker(tick) => {
                if self.recording.session.is_none() {
                    let cmd_tx = self.channels.as_mut().map(|channels| &mut channels.cmd_tx);
                    self.transport
                        .issue_seek_tick(tick, &mut self.project.transport, cmd_tx);
                }
            }
            PaletteAction::AddPlugin(index, instrument) => {
                let Some(plugin) = self.clap.discovered.get(index).cloned() else {
                    return;
                };
                let Some(track_id) = track else {
                    self.set_status("Select a track first", true, time);
                    return;
                };
                let config = daw_core::ClapPluginConfig {
                    bundle_path: plugin.path.to_string_lossy().into_owned(),
                    plugin_id: plugin.id.clone(),
                    plugin_name: plugin.name.clone(),
                    ..daw_core::ClapPluginConfig::default()
                };
                let before = self.project.clone();
                let mut mounted = false;
                if let Some(track) = self.project.track_mut(track_id) {
                    if instrument {
                        // Instruments mount only on clip-accepting tracks;
                        // mounting over an existing instrument replaces it
                        // cleanly (its slot-0 automation lanes go with it).
                        if track.accepts_clips() {
                            // A new instance (uid 0): normalizing drops the
                            // old instrument's lanes, targets and mappings.
                            track.clap_instrument = Some(config);
                            mounted = true;
                        }
                    } else if !track.is_frozen()
                        && track.clap_effects.len() < daw_core::MAX_TRACK_EFFECTS
                    {
                        track.clap_effects.push(config);
                        mounted = true;
                    }
                }
                if mounted {
                    self.project.normalize_plugin_refs();
                    let track_label = self
                        .project
                        .track(track_id)
                        .map_or_else(String::new, |track| track.name.clone());
                    self.commit_edit(&before, crate::edit::Sync::PLUGINS);
                    self.set_status(
                        format!("Added {} to {track_label}", plugin.name),
                        false,
                        time,
                    );
                } else {
                    self.set_status(
                        format!(
                            "No free {} slot on the selected track",
                            if instrument { "instrument" } else { "effect" }
                        ),
                        true,
                        time,
                    );
                }
            }
        }
    }
}

/// What choosing a palette entry does.
#[derive(Debug, Clone, PartialEq)]
enum PaletteAction {
    /// A built-in command, dispatched by its static label.
    Command(&'static str),
    /// Select the track with this id.
    SelectTrack(u64),
    /// Move the playhead to this marker tick.
    JumpMarker(u64),
    /// Mount `discovered[index]` (as instrument or effect) on the active track.
    AddPlugin(usize, bool),
}

/// One searchable palette row: a command, track, marker, or plug-in.
#[derive(Debug, Clone)]
struct PaletteEntry {
    label: String,
    /// Category badge: `CMD`, `TRK`, `MRK`, `FX`, or `INST`.
    badge: &'static str,
    shortcut: &'static str,
    action: PaletteAction,
}

fn palette_badge_color(badge: &str) -> egui::Color32 {
    match badge {
        "TRK" => crate::theme::role::PLAY,
        "MRK" => crate::theme::role::MARKER,
        "FX" => crate::theme::role::AUTO_PARAM,
        "INST" => crate::theme::role::PLAYHEAD,
        _ => crate::theme::role::ACCENT,
    }
}

/// Match tier for `query` against `label` (lower is better, `None` no match):
/// 0 = label prefix, 1 = word prefix, 2 = subsequence (or empty query).
fn palette_score(label: &str, query: &str) -> Option<u32> {
    let label = label.to_lowercase();
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Some(2);
    }
    if label.starts_with(&query) {
        return Some(0);
    }
    if label
        .split_whitespace()
        .any(|word| word.starts_with(&query))
    {
        return Some(1);
    }
    let mut chars = label.chars();
    if query.chars().all(|wanted| chars.any(|c| c == wanted)) {
        return Some(2);
    }
    None
}

/// Entries matching `query`, best tier first, stable within a tier.
fn rank_palette_entries<'a>(entries: &'a [PaletteEntry], query: &str) -> Vec<&'a PaletteEntry> {
    let mut scored: Vec<(u32, usize, &PaletteEntry)> = entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            palette_score(&entry.label, query).map(|score| (score, index, entry))
        })
        .collect();
    scored.sort_by_key(|(score, index, _)| (*score, *index));
    scored.into_iter().map(|(_, _, entry)| entry).collect()
}

impl DawApp {
    /// Every palette entry for the current project: static commands, tracks,
    /// markers, and discovered plug-ins.
    fn palette_entries(&self) -> Vec<PaletteEntry> {
        let mut entries: Vec<PaletteEntry> = COMMANDS
            .iter()
            .map(|(label, keys)| PaletteEntry {
                label: (*label).to_owned(),
                badge: "CMD",
                shortcut: keys,
                action: PaletteAction::Command(label),
            })
            .collect();
        for track in &self.project.tracks {
            entries.push(PaletteEntry {
                label: format!("Track: {}", track.name),
                badge: "TRK",
                shortcut: "",
                action: PaletteAction::SelectTrack(track.id),
            });
        }
        let signature = self.project.transport.time_signature;
        for marker in &self.project.markers {
            entries.push(PaletteEntry {
                label: format!(
                    "Marker: {} ({})",
                    marker.name,
                    daw_core::tick_to_musical_position(marker.tick, signature)
                ),
                badge: "MRK",
                shortcut: "",
                action: PaletteAction::JumpMarker(marker.tick),
            });
        }
        for (index, plugin) in self.clap.discovered.iter().enumerate() {
            if plugin.is_instrument {
                entries.push(PaletteEntry {
                    label: format!("Insert instrument: {}", plugin.name),
                    badge: "INST",
                    shortcut: "",
                    action: PaletteAction::AddPlugin(index, true),
                });
            }
            if plugin.is_effect {
                entries.push(PaletteEntry {
                    label: format!("Insert effect: {}", plugin.name),
                    badge: "FX",
                    shortcut: "",
                    action: PaletteAction::AddPlugin(index, false),
                });
            }
        }
        entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(label: &str, badge: &'static str) -> PaletteEntry {
        PaletteEntry {
            label: label.to_owned(),
            badge,
            shortcut: "",
            action: PaletteAction::Command("Play / Pause"),
        }
    }

    #[test]
    fn prefix_matches_rank_above_word_and_subsequence_matches() {
        let entries = vec![
            entry("Toggle master reverb", "CMD"),
            entry("Reverb plate", "CMD"),
            entry("Prepare a verse", "CMD"),
            entry("Play", "CMD"),
        ];
        let ranked: Vec<&str> = rank_palette_entries(&entries, "rev")
            .iter()
            .map(|entry| entry.label.as_str())
            .collect();
        assert_eq!(
            ranked,
            vec!["Reverb plate", "Toggle master reverb", "Prepare a verse"]
        );
        // Empty query keeps declaration order and matches everything.
        let all: Vec<&str> = rank_palette_entries(&entries, "")
            .iter()
            .map(|entry| entry.label.as_str())
            .collect();
        assert_eq!(all.len(), 4);
        assert_eq!(all[0], "Toggle master reverb");
    }

    #[test]
    fn entries_include_tracks_markers_and_plugins() {
        let mut app = DawApp::new();
        app.project = daw_core::Project::demo_4bar();
        app.project.add_marker(960);
        let entries = app.palette_entries();
        assert!(
            entries
                .iter()
                .any(|entry| { entry.badge == "TRK" && entry.label.starts_with("Track: ") })
        );
        assert!(entries.iter().any(|entry| {
            entry.badge == "MRK" && matches!(entry.action, PaletteAction::JumpMarker(960))
        }));
        assert!(entries.iter().any(|entry| entry.badge == "FX"));
        assert!(entries.iter().any(|entry| entry.badge == "INST"));
        // Typing a track name finds it ahead of command noise.
        let first = &app.project.tracks[0];
        let ranked = rank_palette_entries(&entries, &first.name.to_lowercase());
        assert!(matches!(
            ranked.first().map(|entry| &entry.action),
            Some(PaletteAction::SelectTrack(id)) if *id == first.id
        ));
    }
}
````

### FILE `crates/daw-ui/src/midi_learn.rs` (879 lines, 34.1 KB)

````rust
//! MIDI Learn: bind hardware CCs/notes to mixer, transport, macro and CLAP
//! parameters, then apply incoming values to the project and engine.

use daw_core::{
    MAX_MIDI_MAPPINGS, MidiControlSource, MidiLearnSourceKind, MidiLearnTarget, MidiMapping,
    TaggedMidiEvent,
};
use daw_engine::clap_host::ClapTrackCommand;

use crate::DawApp;

pub(crate) fn midi_target_label(target: &MidiLearnTarget) -> String {
    match target {
        MidiLearnTarget::TransportPlay => "Transport Play".to_owned(),
        MidiLearnTarget::TransportStop => "Transport Stop".to_owned(),
        MidiLearnTarget::TransportRecord => "Transport Record".to_owned(),
        MidiLearnTarget::MasterVolume => "Master Volume".to_owned(),
        MidiLearnTarget::TrackVolume { track_id } => format!("Track {track_id} Volume"),
        MidiLearnTarget::TrackPan { track_id } => format!("Track {track_id} Pan"),
        MidiLearnTarget::TrackMute { track_id } => format!("Track {track_id} Mute"),
        MidiLearnTarget::TrackSolo { track_id } => format!("Track {track_id} Solo"),
        MidiLearnTarget::TrackSend {
            track_id,
            return_id,
        } => format!("Track {track_id} Send {return_id}"),
        MidiLearnTarget::TrackMacro {
            track_id,
            mod_index,
        } => {
            format!("Track {track_id} Macro {}", mod_index + 1)
        }
        MidiLearnTarget::ClapParam {
            track_id,
            slot,
            param_id,
            ..
        } => format!("Track {track_id} Plug-in Slot {slot} Param {param_id}"),
    }
}

/// [`midi_target_label`] with real track names resolved from the project
/// (UX Batch 1.5): `"Drums Volume"`, `"Master · Compressor Threshold"`, ….
pub(crate) fn midi_target_label_in_project(
    project: &daw_core::Project,
    target: &MidiLearnTarget,
) -> String {
    let track_name = |id: u64| {
        if id == daw_core::MASTER_BUS_ID {
            "Master".to_owned()
        } else {
            project
                .track(id)
                .map_or_else(|| format!("Track {id}"), |t| t.name.clone())
        }
    };
    match target {
        MidiLearnTarget::TrackVolume { track_id } => format!("{} Volume", track_name(*track_id)),
        MidiLearnTarget::TrackPan { track_id } => format!("{} Pan", track_name(*track_id)),
        MidiLearnTarget::TrackMute { track_id } => format!("{} Mute", track_name(*track_id)),
        MidiLearnTarget::TrackSolo { track_id } => format!("{} Solo", track_name(*track_id)),
        MidiLearnTarget::TrackSend {
            track_id,
            return_id,
        } => format!("{} → {}", track_name(*track_id), track_name(*return_id)),
        MidiLearnTarget::TrackMacro {
            track_id,
            mod_index,
        } => format!("{} Macro {}", track_name(*track_id), mod_index + 1),
        MidiLearnTarget::ClapParam {
            track_id,
            slot,
            param_id,
            ..
        } => {
            let param_name = if *track_id == daw_core::MASTER_BUS_ID {
                project
                    .master_param_automation
                    .iter()
                    .find(|l| l.slot == *slot && l.param_id == *param_id)
                    .map(|l| l.name.clone())
            } else {
                project.track(*track_id).and_then(|t| {
                    t.param_automation
                        .iter()
                        .find(|l| l.slot == *slot && l.param_id == *param_id)
                        .map(|l| l.name.clone())
                })
            };
            match param_name {
                Some(name) if !name.is_empty() => format!("{} · {name}", track_name(*track_id)),
                _ => format!("{} · Slot {slot} Param {param_id}", track_name(*track_id)),
            }
        }
        _ => midi_target_label(target),
    }
}

/// Live (playhead-evaluated, denormalized) value of an active plug-in
/// parameter lane, for automation ghost indicators on sliders. `None` when
/// no lane exists, the lane is Off/empty, or evaluating yields no value.
pub(crate) fn param_live_value(
    project: &daw_core::Project,
    track_id: u64,
    slot: u8,
    param_id: u32,
    tick: u64,
) -> Option<f32> {
    let lane = if track_id == daw_core::MASTER_BUS_ID {
        project
            .master_param_automation
            .iter()
            .find(|l| l.slot == slot && l.param_id == param_id)?
    } else {
        project
            .track(track_id)?
            .param_automation
            .iter()
            .find(|l| l.slot == slot && l.param_id == param_id)?
    };
    lane.lane
        .is_active()
        .then(|| lane.lane.value_at(tick))
        .flatten()
        .map(|n| lane.denormalize(n) as f32)
}

/// Short badge (`CC7` / `N60`) for the mapping bound to `target`, if any
/// (Feature 4 Ableton-style overlay).
#[must_use]
pub(crate) fn mapping_badge_for(
    project: &daw_core::Project,
    target: &MidiLearnTarget,
) -> Option<String> {
    let mapping = project.midi_mappings.iter().find(|m| m.target == *target)?;
    Some(match mapping.source.kind {
        MidiLearnSourceKind::Cc(cc) => format!("CC{cc}"),
        MidiLearnSourceKind::Note(note) => format!("N{note}"),
    })
}

/// Paints the MIDI Learn overlay over a learnable control's rect: pulsing
/// purple while armed (waiting for hardware input), steady blue when a
/// mapping exists, faint accent otherwise. `armed` shows a `WAIT…` tag;
/// a mapped control shows its `CCnn`/`Nnn` badge.
pub(crate) fn paint_learn_overlay(
    ui: &egui::Ui,
    rect: egui::Rect,
    armed: bool,
    mapped_badge: Option<&str>,
) {
    let painter = ui.painter();
    let pulse = crate::theme::pulse(ui.ctx(), 2.0);
    let fill = if armed {
        egui::Color32::from_rgba_unmultiplied(168, 120, 255, (55.0 + 45.0 * pulse) as u8)
    } else if mapped_badge.is_some() {
        egui::Color32::from_rgba_unmultiplied(92, 198, 255, 42)
    } else {
        egui::Color32::from_rgba_unmultiplied(138, 180, 248, 28)
    };
    let stroke_color = if armed {
        egui::Color32::from_rgb(196, 150, 255)
    } else if mapped_badge.is_some() {
        crate::theme::role::PLAYHEAD
    } else {
        crate::theme::role::ACCENT.gamma_multiply(0.75)
    };
    painter.rect_filled(rect, 4.0, fill);
    painter.rect_stroke(
        rect,
        4.0,
        egui::Stroke::new(if armed { 1.8 } else { 1.0 }, stroke_color),
        egui::StrokeKind::Inside,
    );
    let tag = if armed { Some("WAIT…") } else { mapped_badge };
    if let Some(tag) = tag {
        let galley = painter.layout_no_wrap(
            tag.to_owned(),
            egui::FontId::monospace(9.0),
            egui::Color32::WHITE,
        );
        let badge_rect = egui::Rect::from_min_size(
            rect.min + egui::vec2(2.0, 2.0),
            galley.size() + egui::vec2(6.0, 2.0),
        );
        painter.rect_filled(
            badge_rect,
            3.0,
            if armed {
                egui::Color32::from_rgb(130, 82, 220)
            } else {
                egui::Color32::from_rgb(28, 76, 112)
            },
        );
        painter.galley(
            badge_rect.min + egui::vec2(3.0, 1.0),
            galley,
            egui::Color32::WHITE,
        );
    }
}

impl DawApp {
    /// Slim purple banner shown while MIDI Learn mode is on (Feature 4),
    /// drawn at the top of the central panel next to the take banner.
    pub(crate) fn draw_midi_learn_banner(&mut self, ui: &mut egui::Ui, ui_time: f64) {
        if !self.midi_learn_mode {
            return;
        }
        egui::Frame::new()
            .fill(egui::Color32::from_rgba_unmultiplied(88, 58, 170, 110))
            .corner_radius(8.0)
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new(
                            "MIDI Learn Mode (Ctrl+M) — Click any highlighted control, \
                             then turn a hardware knob or key",
                        )
                        .color(egui::Color32::WHITE),
                    );
                    if let Some(target) = &self.midi_learn_target {
                        ui.label(
                            egui::RichText::new(format!(
                                "Waiting for hardware input → {}",
                                midi_target_label_in_project(&self.project, target)
                            ))
                            .color(crate::theme::role::AUTO_PARAM),
                        );
                    }
                    ui.label(
                        egui::RichText::new(format!("{} mapped", self.project.midi_mappings.len()))
                            .color(egui::Color32::WHITE),
                    );
                    if ui
                        .add(crate::theme::Button::primary("Done").small())
                        .clicked()
                    {
                        self.midi_learn_mode = false;
                        self.midi_learn_target = None;
                        self.set_status("MIDI Learn off", false, ui_time);
                    }
                });
            });
        ui.add_space(4.0);
    }

    /// Sends the current learned-CC bitmap so instruments do not also react
    /// to knobs that MIDI Learn owns.
    pub(crate) fn sync_consumed_midi_ccs(&mut self) {
        let mut mask_by_channel = [[0_u64; 2]; 16];
        for mapping in &self.project.midi_mappings {
            if let MidiLearnSourceKind::Cc(cc) = mapping.source.kind {
                let channel = usize::from(mapping.source.channel.min(15));
                mask_by_channel[channel][usize::from(cc) / 64] |= 1_u64 << (cc % 64);
            }
        }
        self.send_command(daw_core::Command::SetConsumedMidiCcs {
            mask_by_channel: Box::new(mask_by_channel),
        });
    }

    /// Arms `target`; the next incoming CC or note creates a mapping.
    pub(crate) fn arm_midi_learn(&mut self, target: MidiLearnTarget, ui_time: f64) {
        self.midi_learn_target = Some(target);
        self.set_status(
            "MIDI Learn: move a hardware knob or play a note",
            false,
            ui_time,
        );
    }

    /// Handles one incoming event while learning. Returns true when the
    /// event created a mapping (and should not also drive a mapping).
    pub(crate) fn handle_midi_learn(&mut self, event: &TaggedMidiEvent, ui_time: f64) -> bool {
        if !self.midi_learn_mode {
            return false;
        }
        let Some(target) = self.midi_learn_target.clone() else {
            return false;
        };
        let kind = match event.event {
            daw_core::LiveMidiEvent::ControlChange { cc, .. } => MidiLearnSourceKind::Cc(cc),
            daw_core::LiveMidiEvent::NoteOn { pitch, velocity } if velocity > 0 => {
                MidiLearnSourceKind::Note(pitch)
            }
            _ => return false,
        };
        let source = MidiControlSource {
            channel: event.channel.min(15),
            kind,
        };
        let before = self.project.clone();
        self.project
            .midi_mappings
            .retain(|mapping| mapping.source != source);
        self.project.midi_mappings.push(MidiMapping {
            source,
            target,
            min: 0.0,
            max: 1.0,
            invert: false,
        });
        self.project.midi_mappings.truncate(MAX_MIDI_MAPPINGS);
        self.commit_edit(&before, crate::edit::Sync::NONE);
        self.sync_consumed_midi_ccs();
        self.midi_learn_target = None;
        self.set_status("MIDI mapping learned", false, ui_time);
        true
    }

    /// Applies every matching mapping for one hardware event.
    pub(crate) fn apply_midi_mappings(&mut self, event: &TaggedMidiEvent, ui_time: f64) {
        self.poll_midi_learn_gesture(ui_time);
        if self.project.midi_mappings.is_empty() {
            return;
        }
        let (value, rising) = match event.event {
            daw_core::LiveMidiEvent::ControlChange { value, .. } => {
                (f32::from(value) / 127.0, value >= 64)
            }
            daw_core::LiveMidiEvent::NoteOn { velocity, .. } => {
                (f32::from(velocity) / 127.0, velocity > 0)
            }
            _ => return,
        };
        let mappings: Vec<MidiMapping> = self
            .project
            .midi_mappings
            .iter()
            .filter(|mapping| {
                mapping.source.channel == event.channel.min(15)
                    && match (mapping.source.kind, event.event) {
                        (
                            MidiLearnSourceKind::Cc(cc),
                            daw_core::LiveMidiEvent::ControlChange { cc: event_cc, .. },
                        ) => cc == event_cc,
                        (
                            MidiLearnSourceKind::Note(note),
                            daw_core::LiveMidiEvent::NoteOn { pitch, .. },
                        ) => note == pitch,
                        _ => false,
                    }
            })
            .cloned()
            .collect();
        if mappings.is_empty() {
            return;
        }
        // One undo step per knob sweep, not per CC message: opening the
        // param gesture records the pre-sweep snapshot through the edit
        // funnel; later CCs fold into it until flushed (idle timeout, or
        // explicitly before Undo/Redo/Save/Export/replace). Transport-only
        // mappings mutate no project state and open no gesture.
        let mutates_project = mappings.iter().any(|mapping| {
            !matches!(
                mapping.target,
                MidiLearnTarget::TransportPlay
                    | MidiLearnTarget::TransportStop
                    | MidiLearnTarget::TransportRecord
            )
        });
        if mutates_project && !self.param_gesture_active(crate::edit::ParamGestureKey::MidiLearn) {
            self.begin_param_gesture(crate::edit::ParamGestureKey::MidiLearn);
        }
        let mut changed = false;
        for mapping in mappings {
            let mut norm = mapping.min + (mapping.max - mapping.min) * value;
            if mapping.invert {
                norm = mapping.min + mapping.max - norm;
            }
            changed |= self.apply_midi_target(&mapping.target, norm, rising, ui_time);
        }
        if changed && mutates_project {
            self.midi_learn_gesture_last = Some(ui_time);
        }
    }

    /// Closes an open MIDI Learn CC gesture, keeping its single undo step.
    /// Called before Undo/Redo, Save, Export, and project replacement so a
    /// sweep in flight can never be recorded against the wrong project.
    pub(crate) fn flush_midi_learn_gesture(&mut self) {
        if self.param_gesture_active(crate::edit::ParamGestureKey::MidiLearn) {
            self.end_param_gesture(crate::edit::ParamGestureKey::MidiLearn);
        }
        self.midi_learn_gesture_last = None;
    }

    /// Closes the MIDI Learn gesture after about 300 ms without a CC.
    pub(crate) fn poll_midi_learn_gesture(&mut self, ui_time: f64) {
        if let Some(last) = self.midi_learn_gesture_last
            && ui_time - last > 0.3
        {
            self.flush_midi_learn_gesture();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_midi_target(
        &mut self,
        target: &MidiLearnTarget,
        value: f32,
        rising: bool,
        ui_time: f64,
    ) -> bool {
        let value = value.clamp(0.0, 1.0);
        match target {
            MidiLearnTarget::TransportPlay => {
                if rising {
                    // Same path as the transport Play button; transport
                    // state is runtime state, so no undo step is recorded.
                    if self.recording.session.is_some() {
                        self.finish_recording_as_edit(ui_time);
                    } else {
                        let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
                        self.transport
                            .set_playing(&mut self.project.transport, true, cmd_tx);
                    }
                }
                false
            }
            MidiLearnTarget::TransportStop => {
                if rising {
                    // Same path as the transport Stop button: finishing a
                    // recording first keeps the take instead of stranding
                    // the UI in an active recording session.
                    if self.recording.session.is_some() {
                        self.finish_recording_as_edit(ui_time);
                    }
                    let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
                    self.transport
                        .stop_and_rewind(&mut self.project.transport, cmd_tx);
                }
                false
            }
            MidiLearnTarget::TransportRecord => {
                if rising {
                    if self.recording.session.is_some() {
                        self.finish_recording(ui_time, true);
                    } else {
                        self.start_recording(ui_time);
                    }
                    return true;
                }
                false
            }
            MidiLearnTarget::MasterVolume => {
                self.project.master_volume = value * 1.5;
                self.send_command(daw_core::Command::SetMasterVolume(
                    self.project.master_volume,
                ));
                self.note_auto_write(
                    daw_core::MASTER_BUS_ID,
                    crate::auto_write::AutoLaneKind::Volume,
                    self.project.master_volume,
                    ui_time,
                );
                true
            }
            MidiLearnTarget::TrackVolume { track_id } => {
                let Some(track) = self.project.track_mut(*track_id) else {
                    return false;
                };
                track.volume = value * 1.5;
                let volume = track.volume;
                self.send_command(daw_core::Command::SetTrackVolume {
                    track_id: *track_id,
                    volume,
                });
                self.note_auto_write(
                    *track_id,
                    crate::auto_write::AutoLaneKind::Volume,
                    volume,
                    ui_time,
                );
                true
            }
            MidiLearnTarget::TrackPan { track_id } => {
                let Some(track) = self.project.track_mut(*track_id) else {
                    return false;
                };
                let pan = value * 2.0 - 1.0;
                track.pan = pan;
                self.send_command(daw_core::Command::SetTrackPan {
                    track_id: *track_id,
                    pan,
                });
                self.note_auto_write(
                    *track_id,
                    crate::auto_write::AutoLaneKind::Pan,
                    pan,
                    ui_time,
                );
                true
            }
            MidiLearnTarget::TrackMute { track_id } => {
                if !rising {
                    return false;
                }
                let Some(track) = self.project.track_mut(*track_id) else {
                    return false;
                };
                track.muted = !track.muted;
                let muted = track.muted;
                self.send_command(daw_core::Command::SetTrackMute {
                    track_id: *track_id,
                    muted,
                });
                true
            }
            MidiLearnTarget::TrackSolo { track_id } => {
                if !rising {
                    return false;
                }
                let Some(track) = self.project.track_mut(*track_id) else {
                    return false;
                };
                track.solo = !track.solo;
                let solo = track.solo;
                self.send_command(daw_core::Command::SetTrackSolo {
                    track_id: *track_id,
                    solo,
                });
                true
            }
            MidiLearnTarget::TrackSend {
                track_id,
                return_id,
            } => {
                if !self.project.set_send_level(*track_id, *return_id, value) {
                    return false;
                }
                if let Some(track) = self.project.track(*track_id) {
                    let (kind, output_bus, sends) = track.routing();
                    self.send_command(daw_core::Command::SetTrackRouting {
                        track_id: *track_id,
                        kind,
                        output_bus,
                        sends: Box::new(sends),
                    });
                }
                self.note_auto_write(
                    *track_id,
                    crate::auto_write::AutoLaneKind::Send {
                        return_id: *return_id,
                    },
                    value,
                    ui_time,
                );
                true
            }
            MidiLearnTarget::TrackMacro {
                track_id,
                mod_index,
            } => {
                let Some(track) = self.project.track_mut(*track_id) else {
                    return false;
                };
                let Some(modulator) = track.modulators.get_mut(usize::from(*mod_index)) else {
                    return false;
                };
                if let daw_core::ModSource::Macro { value: macro_value } = &mut modulator.source {
                    *macro_value = value;
                    let modulators = track.fixed_modulators();
                    self.send_command(daw_core::Command::SetTrackModulators {
                        track_id: *track_id,
                        modulators: Box::new(modulators),
                    });
                    return true;
                }
                false
            }
            MidiLearnTarget::ClapParam {
                track_id,
                slot,
                param_id,
                ..
            } => {
                let role = if *slot == 0 {
                    daw_engine::clap_host::ClapPluginRole::Instrument
                } else {
                    daw_engine::clap_host::ClapPluginRole::Effect(slot - 1)
                };
                // Resolve bounds from the automation lane when one exists;
                // otherwise read them (and the param name) straight off the
                // mounted plug-in, so a learn created from the editor window
                // works before any lane is shown. Covers the master bus too.
                let info = if *track_id == daw_core::MASTER_BUS_ID {
                    self.project
                        .master_param_automation
                        .iter()
                        .find(|lane| lane.slot == *slot && lane.param_id == *param_id)
                        .map(|lane| (lane.min, lane.max, lane.stepped, lane.name.clone()))
                } else {
                    self.project
                        .track(*track_id)
                        .and_then(|track| {
                            track
                                .param_automation
                                .iter()
                                .find(|lane| lane.slot == *slot && lane.param_id == *param_id)
                        })
                        .map(|lane| (lane.min, lane.max, lane.stepped, lane.name.clone()))
                }
                .or_else(|| {
                    let rec = self.clap.mounted.get(&(*track_id, role))?;
                    let loaded = self.clap.instances.get_mut(&rec.instance_id)?;
                    loaded
                        .list_params()
                        .into_iter()
                        .find(|p| p.id == *param_id)
                        .map(|p| (p.min_value, p.max_value, p.is_stepped, p.name))
                });
                let Some((min, max, stepped, name)) = info else {
                    return false;
                };
                let mut param_value = min + f64::from(value) * (max - min);
                if stepped {
                    param_value = param_value.round();
                }
                let kind = crate::auto_write::AutoLaneKind::Param {
                    slot: *slot,
                    param_id: *param_id,
                    min,
                    max,
                    stepped,
                    name,
                };
                // First CC of a hardware Touch gesture: remember where the
                // parameter sat *before* this message moves it, so release
                // returns there instead of holding the last value (Latch).
                // Read once per gesture only (`list_params` crosses into the
                // plug-in), never on later CCs of the same session.
                let starting = self.timeline.auto_write_mode
                    == crate::timeline::AutoWriteMode::Touch
                    && self.project.transport.playing
                    && !self.auto_session.as_ref().is_some_and(|session| {
                        session.track_id == *track_id && session.kind == kind
                    });
                if starting {
                    let current = self
                        .clap
                        .mounted
                        .get(&(*track_id, role))
                        .and_then(|rec| self.clap.instances.get_mut(&rec.instance_id))
                        .and_then(|loaded| {
                            loaded.list_params().into_iter().find(|p| p.id == *param_id)
                        })
                        .map(|p| p.value);
                    if let Some(current) = current {
                        let norm = if max > min {
                            ((current - min) / (max - min)).clamp(0.0, 1.0) as f32
                        } else {
                            0.0
                        };
                        self.pending_auto_origin = Some((*track_id, kind.clone(), norm));
                    }
                }
                if let Some(channels) = &mut self.channels {
                    channels.clap_cmd_tx.send(ClapTrackCommand::SetParam {
                        track_id: *track_id,
                        role,
                        param_id: *param_id,
                        value: param_value,
                    });
                }
                self.note_auto_write(*track_id, kind, value, ui_time);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn learned_cc_drives_track_volume_and_undo_removes_the_mapping() {
        let mut app = DawApp::new();
        app.midi_learn_mode = true;
        let track = app.project.tracks[0].id;
        app.arm_midi_learn(MidiLearnTarget::TrackVolume { track_id: track }, 0.0);
        let event = TaggedMidiEvent {
            port_index: 0,
            channel: 0,
            event: daw_core::LiveMidiEvent::ControlChange { cc: 7, value: 127 },
        };
        assert!(app.handle_midi_learn(&event, 0.0));
        assert_eq!(app.project.midi_mappings.len(), 1);
        app.apply_midi_mappings(&event, 0.1);
        assert!((app.project.track(track).unwrap().volume - 1.5).abs() < 1e-4);

        let undone = app.history.undo(&app.project).unwrap();
        assert_eq!(undone.midi_mappings.len(), 1, "volume edit undone first");
        assert!((undone.track(track).unwrap().volume - 0.8).abs() < 1e-4);
        let undone = app.history.undo(&undone).unwrap();
        assert!(undone.midi_mappings.is_empty(), "mapping removed too");
    }

    #[test]
    fn cc_sweep_is_one_undo_step() {
        let mut app = DawApp::new();
        app.midi_learn_mode = true;
        let track = app.project.tracks[0].id;
        let original = app.project.track(track).unwrap().volume;
        app.arm_midi_learn(MidiLearnTarget::TrackVolume { track_id: track }, 0.0);
        let learn = TaggedMidiEvent {
            port_index: 0,
            channel: 0,
            event: daw_core::LiveMidiEvent::ControlChange { cc: 7, value: 0 },
        };
        assert!(app.handle_midi_learn(&learn, 0.0));
        let steps_after_learn = app.history.undo_len();
        for (index, value) in [0_u8, 32, 64, 96, 127].into_iter().enumerate() {
            app.apply_midi_mappings(
                &TaggedMidiEvent {
                    port_index: 0,
                    channel: 0,
                    event: daw_core::LiveMidiEvent::ControlChange { cc: 7, value },
                },
                0.1 + index as f64 * 0.05,
            );
        }
        app.flush_midi_learn_gesture();
        assert_eq!(
            app.history.undo_len(),
            steps_after_learn + 1,
            "one sweep, one undo step"
        );
        let undone = app.history.undo(&app.project).unwrap();
        assert!(
            (undone.track(track).unwrap().volume - original).abs() < 1e-4,
            "undo returns to the pre-sweep volume"
        );
    }

    /// Mounts the built-in EQ as insert 1 of `track` (UI-side instance only,
    /// as the device chain would) and maps CC 20 to its parameter `param_id`.
    fn app_with_learned_eq_param(param_id: u32) -> (DawApp, u64, f64) {
        use daw_engine::clap_host::{ClapPluginRole, LoadedClapPlugin};
        let mut app = DawApp::new();
        let track = app.project.tracks[0].id;
        let cfg = daw_core::ClapPluginConfig {
            bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
            plugin_id: "org.overdaw.eq".to_owned(),
            plugin_name: "OverDAW EQ".to_owned(),
            ..Default::default()
        };
        app.project.track_mut(track).unwrap().clap_effects = vec![cfg.clone()];
        app.project.normalize_plugin_refs();
        let (mut loaded, node) = LoadedClapPlugin::load_from_path(
            std::path::Path::new(daw_engine::clap_host::BUILTIN_BUNDLE_PATH),
            "org.overdaw.eq",
            "OverDAW EQ",
            ClapPluginRole::Effect(0),
            48_000,
            256,
            None,
        )
        .unwrap();
        loaded.deactivate_node(node);
        let info = loaded
            .list_params()
            .into_iter()
            .find(|p| p.id == param_id)
            .unwrap();
        let origin = (info.value - info.min_value) / (info.max_value - info.min_value);
        let instance_id = loaded.instance_id();
        app.clap.instances.insert(instance_id, loaded);
        app.clap.mounted.insert(
            (track, ClapPluginRole::Effect(0)),
            crate::MountedClapRecord {
                instance_id,
                config: cfg,
                initial_state: None,
            },
        );
        app.project.midi_mappings.push(MidiMapping {
            source: daw_core::MidiControlSource {
                channel: 0,
                kind: daw_core::MidiLearnSourceKind::Cc(20),
            },
            target: MidiLearnTarget::ClapParam {
                track_id: track,
                slot: 1,
                param_id,
                plugin_uid: 0,
            },
            min: 0.0,
            max: 1.0,
            invert: false,
        });
        app.project.normalize_plugin_refs();
        app.timeline.auto_write_mode = crate::timeline::AutoWriteMode::Touch;
        app.project.transport.playing = true;
        (app, track, origin)
    }

    fn cc(app: &mut DawApp, value: u8, tick: u64, time: f64) {
        app.transport.playhead_tick = tick;
        app.apply_midi_mappings(
            &TaggedMidiEvent {
                port_index: 0,
                channel: 0,
                event: daw_core::LiveMidiEvent::ControlChange { cc: 20, value },
            },
            time,
        );
        // The frame's auto-write heartbeat (mouse up; controller decides).
        let held = app.auto_write_control_held(false);
        app.poll_auto_write(time, held);
    }

    #[test]
    fn controller_touch_returns_to_the_static_value_when_the_sweep_ends() {
        let param_id = 1; // first band's gain-type parameter on the EQ
        let (mut app, track, origin) = app_with_learned_eq_param(param_id);
        for (step, value) in [10_u8, 60, 120, 127].into_iter().enumerate() {
            cc(
                &mut app,
                value,
                960 + step as u64 * 240,
                0.1 + step as f64 * 0.05,
            );
            assert!(
                app.auto_session.is_some(),
                "one session for the whole sweep"
            );
        }
        // Controller idle past the gesture window: Touch releases.
        app.poll_midi_learn_gesture(1.0);
        let held = app.auto_write_control_held(false);
        app.poll_auto_write(1.0, held);
        assert!(app.auto_session.is_none());
        let lane = &app.project.track(track).unwrap().param_automation[0].lane;
        let before = daw_core::automation_value(&lane.points, 0).unwrap();
        let during = daw_core::automation_value(&lane.points, 960 + 3 * 240).unwrap();
        let after = daw_core::automation_value(&lane.points, 20_000).unwrap();
        assert!(
            (f64::from(before) - origin).abs() < 1e-3,
            "{before} vs {origin}"
        );
        assert!((during - 1.0).abs() < 1e-3);
        assert!(
            (f64::from(after) - origin).abs() < 1e-3,
            "returns to the pre-sweep value, not Latch: {after}"
        );
    }

    #[test]
    fn controller_touch_over_an_existing_lane_returns_to_the_lane() {
        let param_id = 1;
        let (mut app, track, _) = app_with_learned_eq_param(param_id);
        // An existing lane holding 0.25 everywhere.
        cc(&mut app, 32, 0, 0.0);
        app.poll_midi_learn_gesture(1.0);
        app.poll_auto_write(1.0, false);
        let steps = app.history.undo_len();
        {
            let lane = &mut app.project.track_mut(track).unwrap().param_automation[0].lane;
            lane.points.clear();
            lane.insert_point(0, 0.25);
        }
        for (step, value) in [100_u8, 127].into_iter().enumerate() {
            cc(
                &mut app,
                value,
                4_000 + step as u64 * 240,
                2.0 + step as f64 * 0.05,
            );
        }
        app.poll_midi_learn_gesture(3.0);
        app.poll_auto_write(3.0, app.auto_write_control_held(false));
        let lane = &app.project.track(track).unwrap().param_automation[0].lane;
        assert_eq!(daw_core::automation_value(&lane.points, 30_000), Some(0.25));
        assert!(app.history.undo_len() > steps);
    }
}
````

### FILE `crates/daw-ui/src/chord_detect.rs` (104 lines, 3.6 KB)

````rust
//! Live chord-name detection from a set of MIDI pitches (Feature 2):
//! pitch-class mask matching against common chord templates, with
//! root-position preference and slash notation for inversions.

const SHARP_NAMES: [&str; 12] = [
    "C", "C♯", "D", "D♯", "E", "F", "F♯", "G", "G♯", "A", "A♯", "B",
];
const FLAT_NAMES: [&str; 12] = [
    "C", "D♭", "D", "E♭", "E", "F", "G♭", "G", "A♭", "A", "B♭", "B",
];

// (bitmask of intervals relative to root 0..11, suffix, preference bonus)
const CHORD_TEMPLATES: &[(u16, &str, i32)] = &[
    (0b0000_1001_0001, "", 10),     // major triad: 0, 4, 7
    (0b0000_1000_1001, "m", 10),    // minor triad: 0, 3, 7
    (0b0000_1000_0001, "5", 5),     // power chord: 0, 7
    (0b0000_1010_0001, "sus4", 8),  // 0, 5, 7
    (0b0000_1000_0101, "sus2", 8),  // 0, 2, 7
    (0b0000_0100_1001, "dim", 8),   // 0, 3, 6
    (0b0001_0001_0001, "aug", 8),   // 0, 4, 8
    (0b1000_1001_0001, "maj7", 11), // 0, 4, 7, 11
    (0b0100_1001_0001, "7", 11),    // 0, 4, 7, 10
    (0b0100_1000_1001, "m7", 11),   // 0, 3, 7, 10
    (0b1000_1000_1001, "mMaj7", 9), // 0, 3, 7, 11
    (0b0010_0100_1001, "dim7", 9),  // 0, 3, 6, 9
    (0b0100_0100_1001, "m7♭5", 10), // 0, 3, 6, 10
    (0b0010_1001_0001, "6", 9),     // 0, 4, 7, 9
    (0b0010_1000_1001, "m6", 9),    // 0, 3, 7, 9
    (0b0000_1001_0101, "add9", 9),  // 0, 2, 4, 7
    (0b0000_1000_1101, "madd9", 9), // 0, 2, 3, 7
    (0b0100_1010_0001, "7sus4", 9), // 0, 5, 7, 10
    (0b1000_1001_0101, "maj9", 10), // 0, 2, 4, 7, 11
    (0b0100_1001_0101, "9", 10),    // 0, 2, 4, 7, 10
    (0b0100_1000_1101, "m9", 10),   // 0, 2, 3, 7, 10
    (0b0010_1001_0101, "6/9", 8),   // 0, 2, 4, 7, 9
];

/// Identifies a chord symbol (e.g. `Cmaj7`, `Dm/F`, `F♯m9`) from MIDI pitches.
#[must_use]
pub(crate) fn detect_chord(pitches: &[u8], use_flats: bool) -> Option<String> {
    let &bass_pitch = pitches.iter().min()?;
    let bass_pc = bass_pitch % 12;

    let mut mask: u16 = 0;
    for &p in pitches {
        mask |= 1_u16 << (p % 12);
    }
    if mask.count_ones() < 2 {
        return None;
    }

    let names = if use_flats { &FLAT_NAMES } else { &SHARP_NAMES };
    let mut best: Option<(i32, u8, &'static str)> = None;

    for root in 0_u8..12 {
        if mask & (1_u16 << root) == 0 {
            continue;
        }
        // Rotate pitch-class mask so `root` sits at bit 0.
        let r = u32::from(root);
        let shifted = ((mask >> r) | (mask << (12 - r))) & 0x0FFF;

        for &(tmpl, suffix, bonus) in CHORD_TEMPLATES {
            if shifted == tmpl {
                let root_pos_bonus = if root == bass_pc { 20 } else { 0 };
                let score = bonus + root_pos_bonus;
                if best.is_none_or(|(b_score, _, _)| score > b_score) {
                    best = Some((score, root, suffix));
                }
            }
        }
    }

    let (_, root, suffix) = best?;
    let root_name = names[usize::from(root)];
    if root == bass_pc {
        Some(format!("{root_name}{suffix}"))
    } else {
        Some(format!(
            "{root_name}{suffix}/{}",
            names[usize::from(bass_pc)]
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_triads_sevenths_and_inversions() {
        assert_eq!(detect_chord(&[60, 64, 67], false).as_deref(), Some("C"));
        assert_eq!(detect_chord(&[64, 67, 72], false).as_deref(), Some("C/E"));
        assert_eq!(
            detect_chord(&[62, 65, 69, 72], true).as_deref(),
            Some("Dm7")
        );
        assert_eq!(
            detect_chord(&[60, 64, 67, 71, 74], false).as_deref(),
            Some("Cmaj9")
        );
        assert_eq!(detect_chord(&[60], false), None);
    }
}
````

### FILE `crates/daw-ui/src/tempo_lane.rs` (276 lines, 9.2 KB)

````rust
//! Arrangement controls for step tempo changes.

use daw_core::{MAX_BPM, MIN_BPM, Project, TempoPoint, normalize_tempo_points, snap_tick};
use eframe::egui;

use crate::theme::{palette, role};

pub(crate) const HEIGHT: f32 = 60.0;

#[derive(Default)]
pub(crate) struct TempoLane {
    pub visible: bool,
    drag: Option<TempoEdit>,
    editor: Option<TempoEdit>,
    menu: Option<TempoEdit>,
}

#[derive(Clone, Copy)]
struct TempoEdit {
    previous_tick: Option<u64>,
    point: TempoPoint,
}

pub(crate) struct LaneLayout {
    pub origin_x: f32,
    pub px_per_tick: f32,
    pub end_tick: u64,
    pub snap_step: u64,
}

impl TempoLane {
    pub(crate) fn draw(
        &mut self,
        ui: &mut egui::Ui,
        response: &egui::Response,
        layout: LaneLayout,
        project: &mut Project,
    ) -> bool {
        let rect = response.rect;
        let plot = rect.shrink2(egui::vec2(0.0, 8.0));
        let pos = |point: TempoPoint| {
            let y = (point.bpm - MIN_BPM) / (MAX_BPM - MIN_BPM);
            egui::pos2(
                layout.origin_x + point.tick as f32 * layout.px_per_tick,
                egui::lerp(plot.bottom()..=plot.top(), y as f32),
            )
        };
        let tick_at = |x: f32| {
            snap_tick(
                ((x - layout.origin_x) / layout.px_per_tick).max(0.0) as u64,
                layout.snap_step,
            )
            .clamp(
                layout.snap_step.max(1).min(layout.end_tick),
                layout.end_tick,
            )
        };
        let hit = |at: egui::Pos2| {
            project
                .tempo_points
                .iter()
                .copied()
                .filter(|&point| pos(point).distance(at) <= 9.0)
                .min_by(|&a, &b| pos(a).distance_sq(at).total_cmp(&pos(b).distance_sq(at)))
        };
        let edit_at = |at| match hit(at) {
            Some(point) => TempoEdit {
                previous_tick: Some(point.tick),
                point,
            },
            None => {
                let tick = tick_at(at.x);
                let tempo = project.tempo_map();
                TempoEdit {
                    previous_tick: None,
                    point: TempoPoint {
                        tick,
                        bpm: tempo.bpm_at_tick(tick),
                    },
                }
            }
        };

        if let Some(at) = response.interact_pointer_pos() {
            if response.double_clicked() {
                self.editor = Some(edit_at(at));
            }
            if response.secondary_clicked() {
                self.menu = Some(edit_at(at));
            }
        }
        if response.drag_started()
            && let Some(at) = ui.input(|i| i.pointer.press_origin())
            && let Some(point) = hit(at)
        {
            self.drag = Some(TempoEdit {
                previous_tick: Some(point.tick),
                point,
            });
        }
        if let Some(drag) = &mut self.drag
            && let Some(at) = ui.input(|i| i.pointer.interact_pos())
        {
            drag.point.tick = tick_at(at.x);
            let norm = ((plot.bottom() - at.y) / plot.height()).clamp(0.0, 1.0);
            let bpm = MIN_BPM + f64::from(norm) * (MAX_BPM - MIN_BPM);
            drag.point.bpm = (bpm * 10.0).round() / 10.0;
        }

        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, palette::BG0);
        let stroke = egui::Stroke::new(1.5, role::ACCENT);
        let mut prior = pos(TempoPoint {
            tick: 0,
            bpm: project.transport.bpm,
        });
        // The full BPM range spans only a few dozen pixels, so each segment carries its value.
        let label = |at: egui::Pos2, bpm: f64| {
            let above = at.y - plot.top() > plot.bottom() - at.y;
            painter.text(
                at + egui::vec2(6.0, if above { -3.0 } else { 3.0 }),
                if above {
                    egui::Align2::LEFT_BOTTOM
                } else {
                    egui::Align2::LEFT_TOP
                },
                format!("{bpm:.0}"),
                egui::FontId::proportional(10.0),
                palette::TEXT_MUTED,
            );
        };
        label(prior, project.transport.bpm);
        for &point in &project.tempo_points {
            let at = pos(point);
            painter.hline(prior.x..=at.x, prior.y, stroke);
            painter.vline(at.x, prior.y.min(at.y)..=prior.y.max(at.y), stroke);
            painter.circle_filled(at, 4.0, role::ACCENT);
            if self
                .drag
                .is_none_or(|drag| drag.previous_tick != Some(point.tick))
            {
                label(at, point.bpm);
            }
            prior = at;
        }
        painter.hline(prior.x..=rect.right().max(prior.x), prior.y, stroke);
        if let Some(drag) = self.drag {
            let at = pos(drag.point);
            painter.circle_stroke(at, 5.0, egui::Stroke::new(2.0, egui::Color32::WHITE));
            painter.text(
                at + egui::vec2(7.0, 0.0),
                egui::Align2::LEFT_CENTER,
                format!("{:.1} BPM", drag.point.bpm),
                egui::FontId::proportional(11.0),
                palette::TEXT,
            );
        }

        let mut changed = false;
        if response.drag_stopped()
            && let Some(edit) = self.drag.take()
        {
            changed |= apply_edit(project, edit, false);
        } else if !ui.input(|i| i.pointer.primary_down()) {
            self.drag = None;
        }
        response.context_menu(|ui| {
            let Some(edit) = self.menu else { return };
            let label = if edit.previous_tick.is_some() {
                "Edit Tempo Change…"
            } else {
                "Add Tempo Change…"
            };
            if ui.button(label).clicked() {
                self.editor = Some(edit);
                ui.close();
            }
            if edit.previous_tick.is_some() && ui.button("Delete Tempo Change").clicked() {
                changed |= apply_edit(project, edit, true);
                ui.close();
            }
        });
        if let Some(mut edit) = self.editor {
            let mut open = true;
            let mut applied = false;
            crate::modal_focus::claim_modal_keyboard(ui.ctx());
            let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
            let esc = ui.input(|i| i.key_pressed(egui::Key::Escape)) && !ui.ctx().any_popup_open();
            if esc {
                open = false;
            }
            egui::Window::new("Tempo Change")
                .id(egui::Id::unique("arrangement_tempo_change"))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ui.ctx(), |ui| {
                    ui.label(
                        daw_core::tick_to_musical_position(
                            edit.point.tick,
                            project.transport.time_signature,
                        )
                        .to_string(),
                    );
                    crate::theme::value_box(
                        ui,
                        egui::DragValue::new(&mut edit.point.bpm)
                            .range(MIN_BPM..=MAX_BPM)
                            .fixed_decimals(1)
                            .speed(0.2)
                            .suffix(" BPM"),
                    );
                    if ui
                        .add(crate::theme::Button::primary("Apply").small())
                        .clicked()
                        || enter
                    {
                        // Apply closes the modal even when the value was
                        // already correct (apply_edit reports no change).
                        applied = true;
                        changed |= apply_edit(project, edit, false);
                        ui.close();
                    }
                });
            self.editor = (open && !changed && !applied).then_some(edit);
        }
        changed
    }
}

fn apply_edit(project: &mut Project, edit: TempoEdit, delete: bool) -> bool {
    if !delete
        && edit.previous_tick == Some(edit.point.tick)
        && project.tempo_points.contains(&edit.point)
    {
        return false;
    }
    let before = project.tempo_map();
    project
        .tempo_points
        .retain(|point| Some(point.tick) != edit.previous_tick);
    if !delete {
        project.tempo_points.push(edit.point);
        normalize_tempo_points(&mut project.tempo_points);
    }
    project.retime_audio_for_tempo(&before);
    true
}

pub(crate) fn ruler_marks(
    painter: &egui::Painter,
    rect: egui::Rect,
    origin_x: f32,
    px_per_tick: f32,
    points: &[TempoPoint],
) {
    let y = rect.top() + 17.0;
    let mut next_label = rect.left();
    for point in points {
        let x = origin_x + point.tick as f32 * px_per_tick;
        if !rect.x_range().contains(x) {
            continue;
        }
        painter.vline(x, y..=(y + 11.0), egui::Stroke::new(1.0, role::ACCENT));
        if x >= next_label {
            painter.text(
                egui::pos2(x + 3.0, y),
                egui::Align2::LEFT_TOP,
                format!("{:.1} BPM", point.bpm),
                egui::FontId::proportional(9.0),
                role::ACCENT,
            );
            next_label = x + 58.0;
        }
    }
}
````

### FILE `crates/daw-ui/src/track_templates.rs` (184 lines, 6.4 KB)

````rust
//! Track templates on disk: `*.overdaw-track.json` files in the per-user
//! `Track Templates` folder (see [`daw_core::TrackTemplate`]).

use std::path::{Path, PathBuf};

use daw_core::TrackTemplate;

/// File-name suffix of a saved track template.
pub(crate) const TEMPLATE_SUFFIX: &str = ".overdaw-track.json";

/// Largest template file accepted (plug-in state blobs can be big, but a
/// template is never a media file).
const MAX_TEMPLATE_BYTES: u64 = 64 * 1024 * 1024;

/// One saved template: display name and file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TemplateEntry {
    pub name: String,
    pub path: PathBuf,
}

/// `%LOCALAPPDATA%\OverDAW\Track Templates` (platform equivalent elsewhere).
pub(crate) fn templates_dir() -> Option<PathBuf> {
    Some(crate::app_settings::data_dir()?.join("Track Templates"))
}

/// Saved templates in `dir`, sorted by name (case-insensitive). A missing
/// folder is simply an empty list.
pub(crate) fn list_templates(dir: &Path) -> Vec<TemplateEntry> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut templates: Vec<TemplateEntry> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = path
                .file_name()?
                .to_str()?
                .strip_suffix(TEMPLATE_SUFFIX)?
                .to_owned();
            (!name.is_empty() && path.is_file()).then_some(TemplateEntry { name, path })
        })
        .collect();
    templates.sort_by_key(|entry| entry.name.to_lowercase());
    templates
}

/// A file-system-safe template name derived from a track name.
fn safe_name(name: &str) -> String {
    let safe: String = name
        .chars()
        .take(60)
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '(' | ')') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe = safe.trim();
    if safe.is_empty() {
        "Track".to_owned()
    } else {
        safe.to_owned()
    }
}

/// Writes `template` into `dir` named after its track, never overwriting
/// an existing template (`Name 2`, `Name 3`, … on collisions). Returns the
/// written file.
pub(crate) fn save_template(dir: &Path, template: &TrackTemplate) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let json = template
        .to_json_pretty()
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    let base = safe_name(&template.track.name);
    for n in 1..=999_u32 {
        let name = if n == 1 {
            base.clone()
        } else {
            format!("{base} {n}")
        };
        let path = dir.join(format!("{name}{TEMPLATE_SUFFIX}"));
        match daw_core::file_io::write_atomically(&path, json.as_bytes(), false) {
            Ok(()) => return Ok(path),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        format!("too many templates named “{base}”"),
    ))
}

/// Reads and parses a template file (size-capped).
pub(crate) fn load_template(path: &Path) -> Result<TrackTemplate, String> {
    let len = std::fs::metadata(path)
        .map_err(|err| err.to_string())?
        .len();
    if len > MAX_TEMPLATE_BYTES {
        return Err(format!(
            "the file is {} MB; templates are at most {} MB",
            len / (1024 * 1024),
            MAX_TEMPLATE_BYTES / (1024 * 1024)
        ));
    }
    let json = std::fs::read_to_string(path).map_err(|err| err.to_string())?;
    TrackTemplate::from_json(&json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_list_and_load_round_trip_without_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        let project = daw_core::Project::demo_4bar();
        let mut template = project.track_template(project.tracks[0].id).unwrap();
        template.track.name = "Lead: Bright/Wide".to_owned();

        let first = save_template(dir.path(), &template).unwrap();
        let second = save_template(dir.path(), &template).unwrap();
        assert_ne!(first, second, "a second save never overwrites the first");

        let listed = list_templates(dir.path());
        let names: Vec<&str> = listed.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, vec!["Lead_ Bright_Wide", "Lead_ Bright_Wide 2"]);
        assert_eq!(load_template(&listed[0].path).unwrap(), template);

        std::fs::write(dir.path().join("notes.txt"), b"ignored").unwrap();
        assert_eq!(
            list_templates(dir.path()).len(),
            2,
            "only template files listed"
        );
        assert!(list_templates(&dir.path().join("missing")).is_empty());
    }

    #[test]
    fn corrupt_template_reports_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("Bad{TEMPLATE_SUFFIX}"));
        std::fs::write(&path, b"{ not json").unwrap();
        assert!(load_template(&path).is_err());
    }
}

#[cfg(test)]
mod app_tests {
    use super::*;

    #[test]
    fn app_adds_template_below_selection_and_rejects_bad_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = crate::DawApp::new();
        let source = app.project.tracks[0].id;
        app.project.track_mut(source).unwrap().name = "Pad".to_owned();
        let template = app.project.track_template(source).unwrap();
        let path = save_template(dir.path(), &template).unwrap();

        app.selected_track_id = Some(source);
        let before = app.project.tracks.len();
        assert!(app.add_track_from_template(&path, 0.0));
        assert_eq!(app.project.tracks.len(), before + 1);
        let added = app.selected_track_id.expect("new track selected");
        assert_ne!(added, source);
        assert_eq!(
            app.project.tracks[1].id, added,
            "placed below the selection"
        );
        assert_eq!(app.project.track(added).unwrap().name, "Pad");
        assert!(app.project.track(added).unwrap().clips.is_empty());

        let bad = dir.path().join(format!("Bad{TEMPLATE_SUFFIX}"));
        std::fs::write(&bad, b"{").unwrap();
        let snapshot = app.project.clone();
        assert!(!app.add_track_from_template(&bad, 0.0));
        assert_eq!(app.project, snapshot, "a bad file changes nothing");
    }
}
````

### FILE `crates/daw-ui/src/clap_matcher.rs` (253 lines, 9.6 KB)

````rust
use daw_core::ClapPluginConfig;
use daw_engine::{DiscoveredClapPlugin, InstrumentChoice, InstrumentRole};

/// Minimum score for an automatic match. Only a role-specific hit (a known
/// synth/sampler for the role, or a drum plug-in for drums) clears it; a
/// plug-in that merely *is* an instrument, or only gets the generic
/// sample-player boost, does not — otherwise the only installed instrument
/// would be assigned to every track whatever it sounds like.
const MIN_MATCH_SCORE: i32 = 50;

/// Picks the best matching installed third-party CLAP instrument for a detected `InstrumentRole`
/// and GM program, preferring real third-party synths/samplers over built-ins when available.
#[must_use]
pub(crate) fn match_installed_clap(
    role: InstrumentRole,
    gm_program: u8,
    discovered: &[DiscoveredClapPlugin],
) -> Option<InstrumentChoice> {
    let mut best: Option<(i32, &DiscoveredClapPlugin)> = None;

    for plugin in discovered.iter().filter(|p| p.is_instrument) {
        if daw_engine::clap_host::is_builtin_bundle(&plugin.path) {
            continue;
        }
        let name = plugin.name.to_ascii_lowercase();
        let desc = plugin
            .description
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let feats: Vec<String> = plugin
            .features
            .iter()
            .map(|f| f.to_ascii_lowercase())
            .collect();
        let has_feat = |needle: &str| feats.iter().any(|f| f == needle);
        let words: Vec<&str> = name
            .split(|c: char| !c.is_ascii_alphanumeric())
            .chain(desc.split(|c: char| !c.is_ascii_alphanumeric()))
            .filter(|w| !w.is_empty())
            .collect();
        // Short tokens ("ep", "fm") only count as whole words: a substring
        // test would match "deep", "step", "chfm"... and mis-assign plug-ins.
        let text_has = |needle: &str| {
            if needle.len() <= 3 && !needle.contains(' ') && !needle.contains('-') {
                words.contains(&needle)
            } else {
                name.contains(needle) || desc.contains(needle)
            }
        };

        let mut score: i32 = 1; // baseline for any third-party instrument

        if role.is_drum() {
            if has_feat("drum") || has_feat("drum-machine") || text_has("drum") || text_has("kick")
            {
                score += 100;
            } else {
                continue; // never route drums to a melodic synth!
            }
        } else {
            if has_feat("drum")
                || has_feat("drum-machine")
                || text_has("kick")
                || text_has("drumtraqs")
            {
                continue; // never route melodic parts to a drum machine!
            }
            match role {
                InstrumentRole::ElectricPiano | InstrumentRole::BrightKeys => {
                    if text_has("dexed")
                        || text_has("fm")
                        || text_has("six sines")
                        || text_has("dx7")
                    {
                        score += 80;
                    } else if text_has("piano") || text_has("keys") || text_has("ep") {
                        score += 70;
                    }
                }
                InstrumentRole::AcousticPiano
                | InstrumentRole::AcousticGuitar
                | InstrumentRole::CleanElectricGuitar => {
                    if has_feat("sampler")
                        || text_has("floe")
                        || text_has("shortcircuit")
                        || text_has("piano")
                        || text_has("guitar")
                    {
                        score += 85;
                    } else if text_has("dexed") || text_has("six sines") {
                        score += 40;
                    }
                }
                InstrumentRole::Sub808Bass
                | InstrumentRole::SynthBass
                | InstrumentRole::WarmElectricBass => {
                    if text_has("vital")
                        || text_has("surge")
                        || text_has("tyrell")
                        || text_has("charlatan")
                        || text_has("odin")
                    {
                        score += 75;
                    } else if text_has("ob-x") {
                        score += 55;
                    }
                }
                InstrumentRole::StringsPad | InstrumentRole::VocalHarmony => {
                    if text_has("ob-x")
                        || text_has("surge")
                        || text_has("vital")
                        || text_has("zebralette")
                        || text_has("floe")
                    {
                        score += 80;
                    }
                }
                InstrumentRole::SynthLead
                | InstrumentRole::SynthPluck
                | InstrumentRole::DistortedGuitar
                | InstrumentRole::OrganBrass
                | InstrumentRole::LeadVocal
                    if text_has("surge")
                        || text_has("vital")
                        || text_has("odin")
                        || text_has("ob-x")
                        || text_has("zebralette") =>
                {
                    score += 75;
                }
                _ => {}
            }
            // Extra boost for orchestral/acoustic GM programs when a sample library player is installed.
            if matches!(gm_program, 0..=15 | 24..=35 | 40..=79)
                && (has_feat("sampler")
                    || text_has("floe")
                    || text_has("sfizz")
                    || text_has("decent"))
            {
                score += 25;
            }
        }

        if score >= MIN_MATCH_SCORE && best.is_none_or(|(best_score, _)| score > best_score) {
            best = Some((score, plugin));
        }
    }

    best.map(|(_, plugin)| {
        InstrumentChoice::Clap(ClapPluginConfig {
            bundle_path: plugin.path.to_string_lossy().into_owned(),
            plugin_id: plugin.id.clone(),
            plugin_name: plugin.name.clone(),
            ..Default::default()
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn plugin(name: &str, id: &str, features: &[&str]) -> DiscoveredClapPlugin {
        DiscoveredClapPlugin {
            path: PathBuf::from(format!("/plugins/{name}.clap")),
            id: id.to_owned(),
            name: name.to_owned(),
            vendor: None,
            version: None,
            description: None,
            features: features.iter().map(|f| (*f).to_owned()).collect(),
            is_instrument: true,
            is_effect: false,
            has_sidechain: false,
        }
    }

    fn matched_name(choice: Option<InstrumentChoice>) -> Option<String> {
        match choice {
            Some(InstrumentChoice::Clap(cfg)) => Some(cfg.plugin_name),
            _ => None,
        }
    }

    #[test]
    fn electric_piano_prefers_an_fm_synth() {
        let discovered = vec![
            plugin("Surge XT", "org.surge-xt", &["instrument"]),
            plugin("Dexed", "com.dgithub.dexed", &["instrument"]),
        ];
        let matched = match_installed_clap(InstrumentRole::ElectricPiano, 4, &discovered);
        assert_eq!(matched_name(matched).as_deref(), Some("Dexed"));
    }

    #[test]
    fn drums_never_match_a_melodic_synth() {
        let discovered = vec![plugin("Surge XT", "org.surge-xt", &["instrument"])];
        assert!(match_installed_clap(InstrumentRole::AcousticKit, 0, &discovered).is_none());
        let discovered = vec![
            plugin("Surge XT", "org.surge-xt", &["instrument"]),
            plugin("ChowKick", "org.chow.kick", &["drum"]),
        ];
        let matched = match_installed_clap(InstrumentRole::Electronic808Kit, 0, &discovered);
        assert_eq!(matched_name(matched).as_deref(), Some("ChowKick"));
    }

    #[test]
    fn an_unrelated_lone_instrument_is_not_auto_assigned() {
        // The only installed instrument is a generic one with no evidence
        // it suits the role: no match (the caller falls back to GM/built-in).
        let discovered = vec![plugin("Mystery Box", "com.example.box", &["instrument"])];
        for role in [
            InstrumentRole::AcousticPiano,
            InstrumentRole::SynthBass,
            InstrumentRole::StringsPad,
            InstrumentRole::SynthLead,
        ] {
            assert!(
                match_installed_clap(role, 0, &discovered).is_none(),
                "{role:?}"
            );
        }
        // A sampler alone (generic boost) is not enough either for a role
        // it has no specific evidence for.
        let discovered = vec![plugin(
            "Some Sampler",
            "com.example.s",
            &["instrument", "sampler"],
        )];
        assert!(match_installed_clap(InstrumentRole::SynthBass, 38, &discovered).is_none());
        // Substrings of short tokens do not count ("Deep" is not "EP").
        let discovered = vec![plugin("Deep Space", "com.example.deep", &["instrument"])];
        assert!(match_installed_clap(InstrumentRole::ElectricPiano, 4, &discovered).is_none());
        let discovered = vec![plugin("Retro EP", "com.example.ep", &["instrument"])];
        assert_eq!(
            matched_name(match_installed_clap(
                InstrumentRole::ElectricPiano,
                4,
                &discovered
            ))
            .as_deref(),
            Some("Retro EP")
        );
    }

    #[test]
    fn bass_never_matches_a_drum_machine() {
        let discovered = vec![plugin("ChowKick", "org.chow.kick", &["drum"])];
        assert!(match_installed_clap(InstrumentRole::Sub808Bass, 38, &discovered).is_none());
    }
}
````

### FILE `crates/daw-ui/src/track_render.rs` (562 lines, 21.8 KB)

````rust
//! Background rendering for bounce and freeze.

use std::path::PathBuf;
use std::sync::{Arc, mpsc};

use daw_core::{AudioClip, DecodedAudio, MAX_TRACKS, Project, TempoMap, TimeSignature, Track};
use daw_engine::{ExportConfig, WavFormat, decode_audio_file};
use eframe::egui;
use tempfile::TempPath;

use crate::{
    DawApp, SelectedClip, first_selected_clip, plugin_worker, recording::reserve_render_path,
};

#[derive(Debug, Clone, Copy)]
pub(crate) enum TrackRenderAction {
    Render(u64, TrackRenderMode),
    Unfreeze(u64),
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum TrackRenderMode {
    Bounce,
    Freeze,
}

pub(crate) struct TrackRenderJob {
    source: Track,
    /// Snapshots of every track in the render's audible closure
    /// (tapped track plus transitive bus/send/sidechain dependencies),
    /// so an edit to any of them mid-render discards the stale result.
    dependencies: Vec<Track>,
    tempo: TempoMap,
    signature: TimeSignature,
    mode: TrackRenderMode,
    result: mpsc::Receiver<Result<RenderedTrack, String>>,
}

struct RenderedTrack {
    file: TempPath,
    audio: Arc<DecodedAudio>,
}

/// Returns the selected action from the arrangement or mixer track menu.
pub(crate) fn track_render_menu(
    ui: &mut egui::Ui,
    track: &Track,
    track_count: usize,
) -> Option<TrackRenderAction> {
    if track.is_return() {
        return None;
    }
    ui.separator();
    if track.is_frozen() {
        return ui
            .button("Unfreeze Track")
            .clicked()
            .then_some(TrackRenderAction::Unfreeze(track.id));
    }
    let has_clips = !track.clips.is_empty() || !track.audio_clips.is_empty();
    if ui
        .add_enabled(
            has_clips && track_count < MAX_TRACKS,
            egui::Button::new("Bounce to Audio"),
        )
        .clicked()
    {
        return Some(TrackRenderAction::Render(track.id, TrackRenderMode::Bounce));
    }
    ui.add_enabled(has_clips, egui::Button::new("Freeze Track"))
        .clicked()
        .then_some(TrackRenderAction::Render(track.id, TrackRenderMode::Freeze))
}

impl DawApp {
    /// Returns true when the request immediately changed the project.
    pub(super) fn request_track_render(&mut self, action: TrackRenderAction, ui_time: f64) -> bool {
        let (track_id, mode) = match action {
            TrackRenderAction::Unfreeze(id) => {
                if let Some(track) = self.project.track_mut(id)
                    && track.frozen.take().is_some()
                {
                    self.selected_track_id = Some(id);
                    self.selected_clip = first_selected_clip(&self.project, Some(id));
                    self.sync_project_to_engine(false, Some(ui_time));
                    self.set_status("Track unfrozen", false, ui_time);
                    return true;
                }
                return false;
            }
            TrackRenderAction::Render(id, mode) => (id, mode),
        };

        if self.track_render.is_some() {
            self.set_status("A track render is already running", true, ui_time);
            return false;
        }
        if self
            .recording
            .session
            .as_ref()
            .is_some_and(|session| session.track_id == track_id)
        {
            self.set_status("Stop recording before rendering this track", true, ui_time);
            return false;
        }
        if !self.project.track(track_id).is_some_and(|track| {
            track.accepts_clips() && (!track.clips.is_empty() || !track.audio_clips.is_empty())
        }) || (matches!(mode, TrackRenderMode::Bounce)
            && self.project.tracks.len() >= MAX_TRACKS)
        {
            return false;
        }

        self.flush_midi_learn_gesture();
        self.snapshot_all_clap_states_into_project();
        let project = self.project.clone();
        let source = project.track(track_id).expect("checked track").clone();
        let origin = self.current_project_path.clone();
        let config = track_render_config(
            self.audio_host
                .as_ref()
                .map_or(48_000, |host| host.sample_rate),
        );
        let dependencies = render_dependencies(&project, track_id);
        let (send, result) = mpsc::channel();
        self.track_render = Some(TrackRenderJob {
            source,
            dependencies,
            tempo: project.tempo_map(),
            signature: project.transport.time_signature,
            mode,
            result,
        });
        std::thread::spawn(move || {
            let _ = send.send(render_track(project, track_id, origin, config, mode));
        });
        self.set_status("Rendering track…", false, ui_time);
        false
    }

    pub(super) fn poll_track_render(&mut self, ui_time: f64) {
        let Some(job) = &self.track_render else {
            return;
        };
        let rendered = match job.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err("The render worker stopped".to_owned()),
        };
        let job = self.track_render.take().expect("checked render job");
        let render = match rendered {
            Ok(render) => render,
            Err(error) => {
                self.set_status(format!("Track render failed: {error}"), true, ui_time);
                return;
            }
        };
        self.snapshot_clap_states_into_project();
        let track_id = job.source.id;
        if self.project.track(track_id) != Some(&job.source)
            || job
                .dependencies
                .iter()
                .any(|dependency| self.project.track(dependency.id) != Some(dependency))
            || self.project.tempo_map() != job.tempo
            || self.project.transport.time_signature != job.signature
            || self
                .recording
                .session
                .as_ref()
                .is_some_and(|session| session.track_id == track_id)
        {
            self.set_status(
                "The track changed during rendering. Render it again.",
                true,
                ui_time,
            );
            return;
        }
        if matches!(job.mode, TrackRenderMode::Bounce) && self.project.tracks.len() >= MAX_TRACKS {
            self.set_status("No room for the bounced track", true, ui_time);
            return;
        }
        let path = match render.file.keep() {
            Ok(path) => path,
            Err(error) => {
                self.set_status(
                    format!("Could not keep the rendered audio: {error}"),
                    true,
                    ui_time,
                );
                return;
            }
        };
        if self.gesture_in_progress {
            self.history.end_gesture(&self.project);
            self.gesture_in_progress = false;
        }
        let before = self.project.clone();
        let duration = render.audio.duration_secs();
        let mut length = job.tempo.seconds_to_tick(duration).max(1);
        if job.tempo.tick_to_seconds(length) < duration {
            length = length.saturating_add(1);
        }
        let reference = path.to_string_lossy().into_owned();
        let name = job.source.name;

        match job.mode {
            TrackRenderMode::Freeze => {
                let clip_id = self.project.allocate_id();
                let track = self.project.track_mut(track_id).expect("checked track");
                track.armed = false;
                track.frozen = Some(AudioClip {
                    id: clip_id,
                    name: format!("{name} Frozen"),
                    file_path: reference,
                    start_tick: 0,
                    length_ticks: length,
                    source_window_secs: Some(duration),
                    // The render stands in for tick-based MIDI/plug-in content,
                    // so it must stay on the grid when the tempo changes later
                    // (stretched like any tempo-following clip) instead of
                    // keeping its seconds and drifting against the other tracks.
                    follow_tempo: true,
                    offset_secs: 0.0,
                    gain: 1.0,
                    fade_in_ticks: 0,
                    fade_out_ticks: 0,
                    fade_in_curve: daw_core::FadeCurve::EqualPower,
                    fade_out_curve: daw_core::FadeCurve::EqualPower,
                    looped: false,
                    loop_length_ticks: None,
                    takes: Vec::new(),
                    active_take: 0,
                    muted: false,
                    color: None,
                    warp_markers: Vec::new(),
                    pitch_semitones: 0,
                    detune_cents: 0.0,
                    stretch_mode: daw_core::StretchMode::Spectral,
                });
                self.timeline.selection.retain(|&(id, _)| id != track_id);
                if self.selected_track_id == Some(track_id) {
                    self.selected_clip = None;
                }
                self.set_status(format!("Froze “{name}”"), false, ui_time);
            }
            TrackRenderMode::Bounce => {
                let index = self
                    .project
                    .tracks
                    .iter()
                    .position(|t| t.id == track_id)
                    .unwrap();
                let new_name = format!("{name} Audio");
                let id = self
                    .project
                    .add_track(&new_name)
                    .expect("checked track capacity");
                let track = self.project.track_mut(id).expect("new track");
                // The stereo file already contains the source's pan. Compensate for
                // the center of the new track's equal-power panner.
                track.volume = std::f32::consts::SQRT_2;
                track.output_bus = job.source.output_bus;
                // The bounced file bakes the source fader in, so copied
                // sends become post-fader taps of the bounced track;
                // keeping pre-fader would double-apply the fader change.
                track.sends = job
                    .source
                    .sends
                    .iter()
                    .map(|send| daw_core::TrackSend {
                        pre_fader: false,
                        ..*send
                    })
                    .collect();
                track.solo = job.source.solo;
                let clip = self
                    .project
                    .add_audio_clip(id, new_name, reference, 0, length)
                    .expect("new track accepts audio");
                if let Some(clip) = self.project.audio_clip_mut(id, clip) {
                    clip.source_window_secs = Some(duration);
                }
                self.project.move_track(id, index + 1);
                let source = self.project.track_mut(track_id).expect("checked track");
                source.muted = true;
                source.solo = false;
                self.selected_track_id = Some(id);
                self.selected_clip = Some(SelectedClip::Audio(clip));
                self.timeline.selection = vec![(id, SelectedClip::Audio(clip))];
                self.set_status(format!("Bounced “{name}” to audio"), false, ui_time);
            }
        }
        self.audio_cache.insert(path.clone(), render.audio);
        if !self.commit_edit(&before, crate::edit::Sync::TRACKS) && self.last_edit_rejected {
            // Rejected: nothing references the render; do not leave it behind.
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Snapshots every track in `track_id`'s audible closure (the track plus
/// its transitive bus/send/sidechain dependencies) so a finished render
/// can be discarded if any of them changed while it ran.
fn render_dependencies(project: &Project, track_id: u64) -> Vec<Track> {
    daw_engine::export::audible_dependency_ids(project, &[track_id])
        .into_iter()
        .filter_map(|id| project.track(id).cloned())
        .collect()
}

fn render_track(
    project: Project,
    track_id: u64,
    origin: Option<PathBuf>,
    config: ExportConfig,
    mode: TrackRenderMode,
) -> Result<RenderedTrack, String> {
    let name = &project.track(track_id).expect("checked snapshot").name;
    let kind = match mode {
        TrackRenderMode::Bounce => "Bounce",
        TrackRenderMode::Freeze => "Freeze",
    };
    let file =
        reserve_render_path(origin.as_deref(), name, kind).map_err(|error| error.to_string())?;
    plugin_worker::render_track(project, file.to_path_buf(), origin, config, track_id)
        .map_err(|e| e.to_string())?;
    let audio = decode_audio_file(&file).map_err(|e| e.to_string())?;
    Ok(RenderedTrack { file, audio })
}

/// Offline render settings for Freeze and Bounce in Place. Plug-in tails
/// are included automatically (a delay at high feedback or a long reverb
/// reports many seconds; the engine extends to the longer of the configured
/// 1.5 s and the reported tails, capped at `MAX_AUTO_TAIL_SECS`), the same
/// rule the export dialog offers, so a frozen track never stops ringing
/// earlier than the live one.
fn track_render_config(sample_rate: u32) -> ExportConfig {
    ExportConfig {
        sample_rate,
        format: WavFormat::Float32,
        auto_plugin_tail: true,
        ..ExportConfig::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freeze_result_is_discarded_when_sidechain_source_changes() {
        // The tapped track's sidechain compressor bakes the source
        // track's signal into the render. Editing only that source track
        // while the render runs must discard the stale freeze instead of
        // applying audio ducked to the pre-edit signal.
        let mut app = DawApp::new();
        app.project = Project::demo_4bar();
        let tapped_id = app.project.tracks[0].id;
        let sidechain_id = app.project.add_track("Kick").unwrap();
        app.project.track_mut(tapped_id).unwrap().clap_effects = vec![daw_core::ClapPluginConfig {
            sidechain_track_id: Some(sidechain_id),
            ..Default::default()
        }];
        let source = daw_core::Track::clone(app.project.track(tapped_id).unwrap());

        let dir = tempfile::tempdir().unwrap();
        let file = tempfile::NamedTempFile::new_in(dir.path())
            .unwrap()
            .into_temp_path();
        let audio = Arc::new(DecodedAudio::from_channels(
            8_000,
            vec![0.0; 16],
            vec![0.0; 16],
            Vec::new(),
        ));
        let dependencies = render_dependencies(&app.project, tapped_id);
        assert!(
            dependencies.iter().any(|track| track.id == sidechain_id),
            "sidechain source is part of the tapped render's closure"
        );
        let (sender, result) = mpsc::channel();
        sender.send(Ok(RenderedTrack { file, audio })).ok().unwrap();
        app.track_render = Some(TrackRenderJob {
            source,
            dependencies,
            tempo: app.project.tempo_map(),
            signature: app.project.transport.time_signature,
            mode: TrackRenderMode::Freeze,
            result,
        });

        // Edit only the sidechain source while the render is in flight.
        app.project.track_mut(sidechain_id).unwrap().volume = 0.123;
        app.poll_track_render(1.0);

        assert!(
            app.project.track(tapped_id).unwrap().frozen.is_none(),
            "stale freeze (sidechain source changed) must be discarded"
        );
    }

    /// Rendered-audio check: a delay tail longer than the fixed 1.5 s
    /// export tail survives a freeze render.
    #[test]
    fn freeze_render_keeps_plugin_tails_past_the_fixed_tail() {
        const SR: u32 = 8_000;
        let mut project = Project::demo_4bar();
        let track_id = project.tracks[0].id;
        // A long feedback delay rings for several seconds.
        project.tracks[0].clap_effects = vec![daw_core::ClapPluginConfig {
            bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
            plugin_id: "org.overdaw.delay".to_owned(),
            plugin_name: "OverDAW Delay".to_owned(),
            ..Default::default()
        }];
        let dir = tempfile::tempdir().unwrap();
        let render = |config: ExportConfig, name: &str| {
            let path = dir.path().join(name);
            let summary = daw_engine::export_tracks_to_wav(
                &project,
                &path,
                config,
                daw_engine::ExportOptions {
                    overwrite: true,
                    ..Default::default()
                },
                &[track_id],
            )
            .unwrap();
            let samples: Vec<f32> = hound::WavReader::open(&path)
                .unwrap()
                .samples::<f32>()
                .map(Result::unwrap)
                .collect();
            (summary, samples)
        };
        let fixed = ExportConfig {
            auto_plugin_tail: false,
            ..track_render_config(SR)
        };
        let (fixed_summary, _) = render(fixed, "fixed.wav");
        let (frozen_summary, samples) = render(track_render_config(SR), "frozen.wav");
        assert!(
            frozen_summary.frames_written > fixed_summary.frames_written,
            "freeze extends past the fixed 1.5 s tail"
        );
        // Audible echoes after the point the old fixed tail cut off.
        let cut = fixed_summary.frames_written as usize * 2;
        let after_cut = samples[cut..]
            .iter()
            .fold(0.0_f32, |peak, s| peak.max(s.abs()));
        assert!(
            after_cut > 1e-4,
            "tail beyond 1.5 s was rendered ({after_cut})"
        );
    }

    #[test]
    fn freeze_and_bounce_commit_rendered_media_and_are_undoable() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = DawApp::new();
        app.project = Project::demo_4bar();
        let source = daw_core::Track::clone(&app.project.tracks[0]);
        let config = ExportConfig {
            sample_rate: 8_000,
            format: WavFormat::Float32,
            ..Default::default()
        };

        for mode in [TrackRenderMode::Freeze, TrackRenderMode::Bounce] {
            let file = tempfile::NamedTempFile::new_in(dir.path())
                .unwrap()
                .into_temp_path();
            daw_engine::export_tracks_to_wav(
                &app.project,
                &file,
                config,
                daw_engine::ExportOptions {
                    overwrite: true,
                    ..Default::default()
                },
                &[source.id],
            )
            .unwrap();
            let audio = decode_audio_file(&file).unwrap();
            let dependencies = render_dependencies(&app.project, source.id);
            let (sender, result) = mpsc::channel();
            sender.send(Ok(RenderedTrack { file, audio })).ok().unwrap();
            app.track_render = Some(TrackRenderJob {
                source: source.clone(),
                dependencies,
                tempo: app.project.tempo_map(),
                signature: app.project.transport.time_signature,
                mode,
                result,
            });
            app.poll_track_render(1.0);
            let track = app.project.track(source.id).unwrap();
            match mode {
                TrackRenderMode::Freeze => {
                    let frozen = track.frozen.as_ref().unwrap();
                    let (frozen_follows, frozen_ticks) = (frozen.follow_tempo, frozen.length_ticks);
                    assert!(
                        app.audio_cache
                            .get_cached(frozen.file_path.as_ref())
                            .is_some()
                    );
                    assert_eq!(track.clips, source.clips);
                    assert!(
                        app.project
                            .compile_sequence()
                            .events
                            .iter()
                            .all(|ev| ev.track_id != source.id)
                    );
                    let reloaded: Project =
                        serde_json::from_str(&app.project.to_json_pretty().unwrap()).unwrap();
                    assert_eq!(
                        reloaded.track(source.id).unwrap().frozen.as_ref(),
                        Some(frozen)
                    );
                    assert!(
                        app.project
                            .clip_mut(source.id, source.clips[0].id)
                            .is_none()
                    );
                    // A later tempo change keeps the frozen render on the grid.
                    assert!(frozen_follows);
                    let frozen_clip = app
                        .project
                        .track(source.id)
                        .unwrap()
                        .frozen
                        .clone()
                        .unwrap();
                    // At its own tempo the render plays as-is (no stretch job).
                    assert!(
                        app.audio_cache
                            .pending_tempo_renders(&frozen_clip, &app.project.tempo_map())
                            .is_empty()
                    );
                    let before = app.project.tempo_map();
                    let mut retimed = app.project.clone();
                    retimed.transport.bpm /= 2.0;
                    retimed.retime_audio_for_tempo(&before);
                    let frozen_after = retimed.track(source.id).unwrap().frozen.as_ref().unwrap();
                    assert_eq!(frozen_after.length_ticks, frozen_ticks);
                }
                TrackRenderMode::Bounce => {
                    assert!(track.muted);
                    assert_eq!(app.project.tracks[1].audio_clips.len(), 1);
                    assert_eq!(app.project.tracks[1].audio_clips[0].start_tick, 0);
                }
            }
            app.perform_undo(2.0);
            assert_eq!(app.project.track(source.id), Some(&source));
        }
    }
}
````

