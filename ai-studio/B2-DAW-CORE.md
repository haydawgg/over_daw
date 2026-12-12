# OverDAW AI Studio context - daw-core: model, commands, undo, timing and MIDI

Generated: 2026-12-11 21:56
Repository: https://github.com/haydawgg/over_daw.git
Commit: 1fd465d (main)
Working tree: modified tracked files (packs contain the working tree)

Contents (17 files):
- `crates/daw-core/Cargo.toml` (12 lines, 0.2 KB)
- `crates/daw-core/src/lib.rs` (65 lines, 3.1 KB)
- `crates/daw-core/src/model.rs` (12639 lines, 474.8 KB)
- `crates/daw-core/src/command.rs` (1690 lines, 62.5 KB)
- `crates/daw-core/src/history.rs` (557 lines, 19.4 KB)
- `crates/daw-core/src/tempo.rs` (471 lines, 17.6 KB)
- `crates/daw-core/src/time.rs` (701 lines, 23.0 KB)
- `crates/daw-core/src/midi.rs` (858 lines, 32.5 KB)
- `crates/daw-core/src/file_io.rs` (396 lines, 15.1 KB)
- `crates/daw-core/src/takes.rs` (300 lines, 11.4 KB)
- `crates/daw-core/src/plugin_refs.rs` (326 lines, 11.6 KB)
- `crates/daw-core/src/master_fx_migration.rs` (294 lines, 11.6 KB)
- `crates/daw-core/src/track_template.rs` (378 lines, 15.0 KB)
- `crates/daw-core/src/voice.rs` (85 lines, 3.3 KB)
- `crates/daw-core/src/shared.rs` (116 lines, 3.0 KB)
- `crates/daw-core/src/intervals.rs` (87 lines, 2.3 KB)
- `crates/daw-core/src/base64.rs` (98 lines, 3.1 KB)

Every file is verbatim. It starts after a `### FILE` heading and a four-backtick fence, and ends at the matching fence.

---

### FILE `crates/daw-core/Cargo.toml` (12 lines, 0.2 KB)

````toml
[package]
name = "daw-core"
version.workspace = true
edition.workspace = true
license.workspace = true

[dependencies]
serde.workspace = true
serde_json.workspace = true
midly.workspace = true
tempfile.workspace = true
same-file.workspace = true
````

### FILE `crates/daw-core/src/lib.rs` (65 lines, 3.1 KB)

````rust
//! Pure musical data models, sample-accurate timing math, undo/redo history,
//! Standard MIDI File import/export, and lock-free engine communication types.
//!
//! `daw-core` intentionally has zero audio-driver or UI dependencies so its
//! timing conversions, serialization, MIDI codec, and history stack can be
//! unit-tested quickly in isolation.

pub mod command;
pub mod file_io;
pub mod history;
mod intervals;
pub mod master_fx_migration;
pub mod midi;
pub mod model;
mod plugin_refs;
mod shared;
mod takes;
pub mod tempo;
pub mod time;
pub mod track_template;
pub mod voice;

pub use command::{
    ANALYZER_SAMPLES, AudioClipSchedule, CHASE_CHECKPOINT_EVENTS, Command, ControlChaseIndex,
    ControlEvent, DecodedAudio, Garbage, LiveMidiEvent, MappedChannels, MidiOutPacket, NoteEvent,
    NoteEventKind, ParamAutomation, PreparedAudioClips, PreparedSequence, SCOPE_SAMPLES,
    ScheduledAudioClip, SendAutomation, SequenceData, SequenceNoteIndex, SharedTelemetry,
    TaggedMidiEvent, TelemetryBlockExtras, TelemetrySnapshot, TrackAutomation, TrackModulatorSet,
    TrackPeakSnapshot, TrackSendTable, monotonic_ns,
};
pub use history::{UndoHistory, describe_change};
pub(crate) mod base64;

pub use master_fx_migration::{
    BUILTIN_CLAP_BUNDLE, BUILTIN_DELAY_ID, BUILTIN_REVERB_ID, builtin_param_state,
};
pub use midi::{
    ImportedMidi, ImportedMidiTrack, MidiFileError, export_project_to_midi_bytes,
    export_project_to_midi_file, import_midi_bytes, import_midi_file,
};
pub use model::{
    AdsrParams, ArpMode, AudioClip, AudioTake, AutoLaneKey, AutomationLane, AutomationPoint,
    AutomationTransfer, CURRENT_FORMAT_VERSION, ClapPluginConfig, Clip, FadeCurve, FilterParams,
    FixedTrackModulator, LfoShape, MASTER_BUS_ID, MAX_COMPILED_CONTROL_EVENTS,
    MAX_COMPILED_NOTE_EVENTS, MAX_GROUPS, MAX_LOOP_ITERATIONS_PER_CLIP, MAX_MIDI_IN_PORTS,
    MAX_MIDI_MAPPINGS, MAX_MIDI_OUT_PORTS, MAX_MOD_TARGETS, MAX_MODULATORS, MAX_NOTE_FX,
    MAX_PARAM_LANES, MAX_RETURNS, MAX_SCHEDULED_AUDIO_CLIPS, MAX_TRACK_EFFECTS, MAX_TRACKS, Marker,
    MasterDelayParams, MasterReverbParams, MidiControlKind, MidiControlPoint, MidiControlSource,
    MidiLearnSourceKind, MidiLearnTarget, MidiMapping, MidiNote, MidiTake, ModSource, ModTarget,
    NoteFxConfig, ParamLane, Project, SendLane, StretchMode, SynthPatch, TRACK_COLOR_COUNT, Track,
    TrackInputSource, TrackKind, TrackModulator, TrackSend, TransportState, WarpMarker, Waveform,
    automation_curve, automation_value, midi_target_track_id, shifted_warp_markers,
    thin_automation_points,
};
pub use shared::Shared;
pub use tempo::{TempoMap, TempoPoint, normalize_tempo_points};
pub use time::{
    DEFAULT_BPM, GridDivision, LoopRegion, MAX_BPM, MIN_BPM, MusicalPosition, PPQ, PunchRegion,
    SegmentStep, TimeSignature, clamp_bpm, next_loop_segment, sample_to_beat_f64,
    sample_to_musical_position, sample_to_tick, sample_to_tick_floor, samples_per_beat,
    samples_per_tick, snap_tick, snap_tick_floor, snap_tick_with_swing, tick_to_musical_position,
    tick_to_sample, wrap_sample_in_loop, wrap_tick_in_loop,
};
pub use track_template::{TRACK_TEMPLATE_FORMAT, TrackTemplate, TrackTemplateError};
pub use voice::{NoteSalt, derive_note_id};
````

### FILE `crates/daw-core/src/model.rs` (12639 lines, 474.8 KB)

````rust
//! Core musical project data structures.

use std::collections::HashSet;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::command::{NoteEvent, NoteEventKind, ParamAutomation, SequenceData, TrackAutomation};
use crate::midi::ImportedMidi;
use crate::shared::Shared;
use crate::tempo::{TempoMap, TempoPoint, normalize_tempo_points};
use crate::time::{DEFAULT_BPM, GridDivision, LoopRegion, PPQ, TimeSignature, clamp_bpm};

/// Maximum number of host modulators per track.
pub const MAX_MODULATORS: usize = 4;
/// Maximum modulation targets per modulator.
pub const MAX_MOD_TARGETS: usize = 4;
/// Maximum pre-instrument note-FX modules per track.
pub const MAX_NOTE_FX: usize = 4;

/// Maximum number of pre-allocated instrument tracks supported by the audio mixer.
pub const MAX_TRACKS: usize = 64;
/// Insert-effect slots in each track's CLAP chain.
pub const MAX_TRACK_EFFECTS: usize = 8;
/// Return (send effect) tracks a project may have.
pub const MAX_RETURNS: usize = 8;
pub const MAX_MIDI_IN_PORTS: usize = 8;
pub const MAX_MIDI_OUT_PORTS: usize = 8;
pub const MAX_MIDI_MAPPINGS: usize = 256;
/// Most plug-in parameter automation lanes per track.
pub const MAX_PARAM_LANES: usize = 16;
/// Maximum loop repetitions expanded for any single clip.
pub const MAX_LOOP_ITERATIONS_PER_CLIP: u64 = 4_096;
/// Maximum compiled note events (on/off pairs count as two) per project.
pub const MAX_COMPILED_NOTE_EVENTS: usize = 250_000;
/// Maximum compiled control events per project.
pub const MAX_COMPILED_CONTROL_EVENTS: usize = 250_000;
/// Maximum scheduled audio-clip entries per project schedule.
pub const MAX_SCHEDULED_AUDIO_CLIPS: usize = 65_536;

/// Longest looped-clip length (ticks) for a given cycle at the iteration cap.
fn loop_max_length(cycle: u64) -> u64 {
    cycle.max(1).saturating_mul(MAX_LOOP_ITERATIONS_PER_CLIP)
}
/// Pseudo track id for the master bus plug-in rack (never a real track).
pub const MASTER_BUS_ID: u64 = u64::MAX;

/// Oscillator waveform shapes supported by the built-in synth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Waveform {
    Sine,
    #[default]
    Saw,
    Square,
}

impl Waveform {
    /// Human-readable label for UI controls.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Sine => "Sine",
            Self::Saw => "Saw",
            Self::Square => "Square",
        }
    }
}

/// ADSR amplitude envelope parameters in seconds / normalized sustain.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AdsrParams {
    pub attack_secs: f32,
    pub decay_secs: f32,
    pub sustain_level: f32,
    pub release_secs: f32,
}

impl Default for AdsrParams {
    fn default() -> Self {
        Self {
            attack_secs: 0.008,
            decay_secs: 0.16,
            sustain_level: 0.65,
            release_secs: 0.18,
        }
    }
}

impl AdsrParams {
    /// Clamps envelope parameters to click-free, finite ranges.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let clamp_time = |v: f32, min: f32| {
            if v.is_finite() {
                v.clamp(min, 5.0)
            } else {
                min
            }
        };
        let sustain = if self.sustain_level.is_finite() {
            self.sustain_level.clamp(0.0, 1.0)
        } else {
            0.65
        };
        Self {
            attack_secs: clamp_time(self.attack_secs, 0.002),
            decay_secs: clamp_time(self.decay_secs, 0.002),
            sustain_level: sustain,
            release_secs: clamp_time(self.release_secs, 0.005),
        }
    }
}

/// Synth instrument patch configuration.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SynthPatch {
    pub waveform: Waveform,
    pub adsr: AdsrParams,
    pub gain: f32,
}

impl Default for SynthPatch {
    fn default() -> Self {
        Self {
            waveform: Waveform::Saw,
            adsr: AdsrParams::default(),
            gain: 0.25,
        }
    }
}

/// Per-track 12 dB/oct low-pass filter settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FilterParams {
    pub enabled: bool,
    pub cutoff_hz: f32,
    pub resonance: f32,
}

impl Default for FilterParams {
    fn default() -> Self {
        Self {
            enabled: false,
            cutoff_hz: 8_000.0,
            resonance: 0.15,
        }
    }
}

impl FilterParams {
    /// Clamps cutoff and resonance to stable finite audio ranges.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let cutoff_hz = if self.cutoff_hz.is_finite() {
            self.cutoff_hz.clamp(20.0, 20_000.0)
        } else {
            8_000.0
        };
        let resonance = if self.resonance.is_finite() {
            self.resonance.clamp(0.0, 0.95)
        } else {
            0.15
        };
        Self {
            enabled: self.enabled,
            cutoff_hz,
            resonance,
        }
    }
}

/// Master bus algorithmic reverb settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MasterReverbParams {
    pub enabled: bool,
    /// Room size, `0.0` (small) to `1.0` (hall).
    pub size: f32,
    /// High-frequency damping of the tail, `0.0` (bright) to `1.0` (dark).
    pub damping: f32,
    /// Wet level added on top of the dry signal, `0.0..=1.0`.
    pub mix: f32,
}

impl Default for MasterReverbParams {
    fn default() -> Self {
        Self {
            enabled: false,
            size: 0.6,
            damping: 0.45,
            mix: 0.2,
        }
    }
}

impl MasterReverbParams {
    /// Clamps every field to a stable finite range.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let defaults = Self::default();
        let unit = |value: f32, fallback: f32| {
            if value.is_finite() {
                value.clamp(0.0, 1.0)
            } else {
                fallback
            }
        };
        Self {
            enabled: self.enabled,
            size: unit(self.size, defaults.size),
            damping: unit(self.damping, defaults.damping),
            mix: unit(self.mix, defaults.mix),
        }
    }
}

/// Master bus stereo delay effect settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MasterDelayParams {
    pub enabled: bool,
    pub time_ms: f32,
    pub feedback: f32,
    pub mix: f32,
}

impl Default for MasterDelayParams {
    fn default() -> Self {
        Self {
            enabled: false,
            time_ms: 375.0,
            feedback: 0.35,
            mix: 0.25,
        }
    }
}

impl MasterDelayParams {
    /// Clamps delay time, feedback, and wet mix to stable finite ranges.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let time_ms = if self.time_ms.is_finite() {
            self.time_ms.clamp(10.0, 1_500.0)
        } else {
            375.0
        };
        let feedback = if self.feedback.is_finite() {
            self.feedback.clamp(0.0, 0.9)
        } else {
            0.35
        };
        let mix = if self.mix.is_finite() {
            self.mix.clamp(0.0, 1.0)
        } else {
            0.25
        };
        Self {
            enabled: self.enabled,
            time_ms,
            feedback,
            mix,
        }
    }
}

/// A single MIDI note event in PPQ tick space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MidiNote {
    pub id: u64,
    pub pitch: u8,
    pub velocity: u8,
    pub start_tick: u64,
    pub duration_ticks: u64,
}

impl MidiNote {
    /// End tick of the note (`start_tick + duration_ticks`).
    #[must_use]
    pub const fn end_tick(self) -> u64 {
        self.start_tick.saturating_add(self.duration_ticks)
    }
}

/// A persisted expressive MIDI controller event inside a [`Clip`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MidiControlKind {
    /// Standard MIDI CC (e.g., 1 = Mod Wheel, 11 = Expression, 64 = Sustain Pedal).
    ControlChange(u8),
    /// 14-bit signed pitch bend (`-8192..=8191`).
    PitchBend,
}

impl MidiControlKind {
    /// Deterministic ordering key: CC numbers ascending, pitch bend last.
    #[must_use]
    pub fn order_key(self) -> u16 {
        match self {
            Self::ControlChange(cc) => u16::from(cc.min(119)),
            Self::PitchBend => 120,
        }
    }

    /// Clamps `value` into this kind's valid range (CC `0..=127`, bend `-8192..=8191`).
    #[must_use]
    pub fn clamp_value(self, value: i16) -> i16 {
        match self {
            Self::ControlChange(_) => value.clamp(0, 127),
            Self::PitchBend => value.clamp(-8192, 8191),
        }
    }

    /// Whether this kind survives sanitization (channel-mode CCs `120..=127` do not).
    #[must_use]
    pub const fn is_persistable(self) -> bool {
        match self {
            Self::ControlChange(cc) => cc <= 119,
            Self::PitchBend => true,
        }
    }
}

/// One timestamped controller point in a clip, at a clip-local tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MidiControlPoint {
    pub id: u64,
    pub tick: u64, // clip-local tick
    pub kind: MidiControlKind,
    /// `0..=127` for CC, `-8192..=8191` for PitchBend.
    pub value: i16,
}

/// One alternate recorded pass of a MIDI clip (comping lane).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MidiTake {
    pub name: String,
    pub notes: Vec<MidiNote>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub control_events: Vec<MidiControlPoint>,
}

/// One alternate recorded pass of an audio clip: a window into a source file
/// (loop passes share one continuous WAV with different offsets).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioTake {
    pub name: String,
    pub file_path: String,
    pub offset_secs: f64,
}

/// A MIDI clip placed on a track timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Clip {
    pub id: u64,
    pub name: String,
    pub start_tick: u64,
    pub length_ticks: u64,
    pub notes: Vec<MidiNote>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trimmed_notes: Vec<MidiNote>,
    #[serde(default)]
    pub offset_ticks: u64,
    /// Expressive controller events (sustain, mod wheel, pitch bend, …) in clip-local ticks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub control_events: Vec<MidiControlPoint>,
    /// Repeat the clip's pattern (notes / audio window) across its full length.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub looped: bool,
    /// Length of one loop cycle in ticks when `looped == true`. `None` uses `length_ticks`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_length_ticks: Option<u64>,
    /// Alternate loop-recording passes; `clip.notes` mirrors `takes[active_take]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub takes: Vec<MidiTake>,
    #[serde(default)]
    pub active_take: usize,
    /// Muted clips stay on the timeline but produce no playback.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub muted: bool,
    /// Per-clip color override (palette slot); `None` inherits the track color.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<u8>,
}

impl Clip {
    /// Length of one loop cycle in ticks (`length_ticks` when unset/zero).
    #[must_use]
    pub fn loop_cycle_ticks(&self) -> u64 {
        self.loop_length_ticks
            .filter(|&cycle| cycle > 0)
            .unwrap_or(self.length_ticks)
            .max(1)
    }

    /// Note starts and persistable control events inside the first `cycle`
    /// ticks: what one loop repetition contributes to the compiled-event
    /// budgets (see [`Project::validate_loop_budgets`]).
    fn cycle_event_counts(&self, cycle: u64) -> (u64, u64) {
        let notes = self
            .notes
            .iter()
            .filter(|note| note.start_tick < cycle)
            .count() as u64;
        let controls = self
            .control_events
            .iter()
            .filter(|point| point.tick < cycle && point.kind.is_persistable())
            .count() as u64;
        (notes, controls)
    }

    /// Bounded loop expansion shared by compilation and SMF export:
    /// `(note, local_start, local_end)` per repetition, each clamped at its
    /// cycle end and at the clip end (matching playback exactly).
    pub fn effective_note_occurrences(&self) -> Vec<(&MidiNote, u64, u64)> {
        let cycle = if self.looped {
            self.loop_cycle_ticks()
        } else {
            self.length_ticks.max(1)
        };
        let iterations = if self.looped {
            self.length_ticks
                .div_ceil(cycle)
                .clamp(1, MAX_LOOP_ITERATIONS_PER_CLIP)
        } else {
            1
        };
        let mut out = Vec::new();
        for note in &self.notes {
            if note.start_tick >= cycle {
                continue;
            }
            for iter in 0..iterations {
                let base = iter.saturating_mul(cycle);
                let occ_start = base.saturating_add(note.start_tick);
                if occ_start >= self.length_ticks {
                    break;
                }
                let occ_end = occ_start
                    .saturating_add(note.duration_ticks.max(1))
                    .min(base.saturating_add(cycle))
                    .min(self.length_ticks);
                if occ_end > occ_start {
                    out.push((note, occ_start, occ_end));
                }
            }
        }
        out
    }

    /// Bounded loop expansion for control points: `(point, local_tick)` per
    /// repetition inside the clip length.
    pub fn effective_control_occurrences(&self) -> Vec<(&MidiControlPoint, u64)> {
        let cycle = if self.looped {
            self.loop_cycle_ticks()
        } else {
            self.length_ticks.max(1)
        };
        let iterations = if self.looped {
            self.length_ticks
                .div_ceil(cycle)
                .clamp(1, MAX_LOOP_ITERATIONS_PER_CLIP)
        } else {
            1
        };
        let mut out = Vec::new();
        for point in &self.control_events {
            if point.tick >= cycle {
                continue;
            }
            for iter in 0..iterations {
                let local = iter.saturating_mul(cycle).saturating_add(point.tick);
                if local >= self.length_ticks {
                    break;
                }
                out.push((point, local));
            }
        }
        out
    }

    /// Unrolls a looped clip's pattern (notes, controls and every take)
    /// across `[0, length_ticks)` and clears looping, so slicing the result
    /// preserves every repetition. Repeats past the first occurrence get
    /// fresh IDs from `allocate`; occurrences clamp at their cycle end.
    pub fn materialize_loop(&mut self, allocate: &mut impl FnMut() -> u64) {
        if !self.looped {
            return;
        }
        fn unroll_notes(
            notes: &[MidiNote],
            cycle: u64,
            length: u64,
            allocate: &mut impl FnMut() -> u64,
        ) -> Vec<MidiNote> {
            let mut out = Vec::new();
            for note in notes {
                if note.start_tick >= cycle {
                    continue;
                }
                let mut base = 0_u64;
                let mut first = true;
                while base < length {
                    let occ_start = base.saturating_add(note.start_tick);
                    if occ_start >= length {
                        break;
                    }
                    let occ_end = occ_start
                        .saturating_add(note.duration_ticks.max(1))
                        .min(base.saturating_add(cycle))
                        .min(length);
                    if occ_end > occ_start {
                        out.push(MidiNote {
                            id: if first { note.id } else { allocate() },
                            start_tick: occ_start,
                            duration_ticks: occ_end - occ_start,
                            ..*note
                        });
                    }
                    first = false;
                    base = base.saturating_add(cycle);
                }
            }
            out.sort_by_key(|note| note.start_tick);
            out
        }
        fn unroll_controls(
            points: &[MidiControlPoint],
            cycle: u64,
            length: u64,
            allocate: &mut impl FnMut() -> u64,
        ) -> Vec<MidiControlPoint> {
            let mut out = Vec::new();
            for point in points {
                if point.tick >= cycle {
                    continue;
                }
                let mut base = 0_u64;
                let mut first = true;
                while base < length {
                    let tick = base.saturating_add(point.tick);
                    if tick >= length {
                        break;
                    }
                    out.push(MidiControlPoint {
                        id: if first { point.id } else { allocate() },
                        tick,
                        ..*point
                    });
                    first = false;
                    base = base.saturating_add(cycle);
                }
            }
            out.sort_by_key(|point| point.tick);
            out
        }
        let cycle = self.loop_cycle_ticks();
        // Bound expansion the same way compilation does; validated projects
        // never exceed it, and a pathological in-memory clip cannot OOM here.
        let length = self
            .length_ticks
            .min(cycle.saturating_mul(MAX_LOOP_ITERATIONS_PER_CLIP));
        let notes = std::mem::take(&mut self.notes);
        self.notes = unroll_notes(&notes, cycle, length, allocate);
        let controls = std::mem::take(&mut self.control_events);
        self.control_events = unroll_controls(&controls, cycle, length, allocate);
        for take in &mut self.takes {
            let take_notes = std::mem::take(&mut take.notes);
            take.notes = unroll_notes(&take_notes, cycle, length, allocate);
            let take_controls = std::mem::take(&mut take.control_events);
            take.control_events = unroll_controls(&take_controls, cycle, length, allocate);
        }
        self.looped = false;
        self.loop_length_ticks = None;
    }

    /// Assigns fresh IDs while keeping the two pieces of a note crossing the trim boundary linked.
    /// Controller points get fresh IDs from the same allocation.
    pub fn reassign_note_ids(&mut self, mut allocate: impl FnMut() -> u64) {
        let mut ids = std::collections::HashMap::new();
        for note in self.notes.iter_mut().chain(&mut self.trimmed_notes) {
            note.id = *ids.entry(note.id).or_insert_with(&mut allocate);
        }
        for point in &mut self.control_events {
            point.id = *ids.entry(point.id).or_insert_with(&mut allocate);
        }
        for take in &mut self.takes {
            for note in &mut take.notes {
                note.id = *ids.entry(note.id).or_insert_with(&mut allocate);
            }
            for point in &mut take.control_events {
                point.id = *ids.entry(point.id).or_insert_with(&mut allocate);
            }
        }
    }

    pub fn trim_left(&mut self, next: u64) {
        if self.looped {
            // A left trim rotates/materialises the pattern: unroll first so
            // the content-space trim below sees every repetition. Fresh IDs
            // start above every ID already in this clip; project callers
            // should prefer `Project::trim_clip_left` so IDs come from the
            // global allocator instead.
            let mut nid = 1_u64;
            for note in self
                .notes
                .iter()
                .chain(self.trimmed_notes.iter())
                .chain(self.takes.iter().flat_map(|take| take.notes.iter()))
            {
                nid = nid.max(note.id.saturating_add(1));
            }
            for point in self.control_events.iter().chain(
                self.takes
                    .iter()
                    .flat_map(|take| take.control_events.iter()),
            ) {
                nid = nid.max(point.id.saturating_add(1));
            }
            let mut allocate = || {
                let id = nid;
                nid = nid.saturating_add(1);
                id
            };
            self.trim_left_with(next, &mut allocate);
            return;
        }
        self.trim_left_with(next, &mut || 1_u64);
    }

    /// Left-trims the clip, allocating materialised loop repeat IDs from
    /// `allocate` so they can never collide with IDs elsewhere in a project.
    pub fn trim_left_with(&mut self, next: u64, allocate: &mut impl FnMut() -> u64) {
        if self.looped {
            self.materialize_loop(allocate);
        }
        let end = self.start_tick.saturating_add(self.length_ticks);
        // Signed clip-relative move of the left edge, for the alternate takes.
        let take_shift = i128::from(next) - i128::from(self.start_tick);
        let shift = self.start_tick.saturating_sub(next);
        let leading_silence = shift.saturating_sub(self.offset_ticks);
        let offset = self
            .offset_ticks
            .saturating_add(next.saturating_sub(self.start_tick))
            .saturating_sub(shift);
        let old_offset = self.offset_ticks;
        let mut source = std::mem::take(&mut self.trimmed_notes);
        for note in &mut source {
            note.start_tick = note.start_tick.saturating_add(leading_silence);
        }
        for mut note in self.notes.drain(..) {
            note.start_tick = note
                .start_tick
                .saturating_add(self.offset_ticks)
                .saturating_add(leading_silence);
            if let Some(prefix) = source
                .iter_mut()
                .find(|p| p.id == note.id && p.end_tick() == note.start_tick)
            {
                prefix.duration_ticks = prefix.duration_ticks.saturating_add(note.duration_ticks);
                prefix.pitch = note.pitch;
                prefix.velocity = note.velocity;
            } else {
                // The visible part was moved away from its hidden head: the two are no longer
                // one note, and keeping both would duplicate the ID. The head goes.
                source.retain(|p| p.id != note.id);
                source.push(note);
            }
        }
        for note in source {
            let note_end = note.end_tick();
            if note.start_tick < offset {
                self.trimmed_notes.push(MidiNote {
                    duration_ticks: note_end.min(offset) - note.start_tick,
                    ..note
                });
            }
            if note_end > offset {
                self.notes.push(MidiNote {
                    start_tick: note.start_tick.saturating_sub(offset),
                    duration_ticks: note_end - note.start_tick.max(offset),
                    ..note
                });
            }
        }
        // Controller points ride the same content-space shift as visible notes:
        // points falling into the newly hidden region are dropped.
        let mut kept_controls = Vec::new();
        for mut point in std::mem::take(&mut self.control_events) {
            let content_tick = point
                .tick
                .saturating_add(old_offset)
                .saturating_add(leading_silence);
            if content_tick >= offset {
                point.tick = content_tick - offset;
                kept_controls.push(point);
            }
        }
        kept_controls.sort_by_key(|p| (p.tick, p.kind.order_key()));
        self.control_events = kept_controls;
        // Alternate takes ride the same edge move (destructively: they keep
        // no hidden head), so comping still works after a left trim instead
        // of every take being discarded. The active take mirrors the clip.
        let new_length = end.saturating_sub(next).max(1);
        for take in &mut self.takes {
            take.notes = shift_take_notes(&take.notes, take_shift, new_length);
            take.control_events = shift_take_controls(&take.control_events, take_shift, new_length);
        }
        if let Some(active) = self.takes.get_mut(self.active_take) {
            active.notes = self.notes.clone();
            active.control_events = self.control_events.clone();
        }
        self.offset_ticks = offset;
        self.start_tick = next;
        self.length_ticks = end.saturating_sub(next).max(1);
    }
}

/// Shape of an audio clip's fade-in / fade-out curve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FadeCurve {
    /// Equal-power (`sin`) crossfade curve.
    #[default]
    EqualPower,
    Linear,
    /// Smoothstep S-curve (`x²(3−2x)`).
    SmoothS,
}

impl FadeCurve {
    pub const ALL: [Self; 3] = [Self::EqualPower, Self::Linear, Self::SmoothS];

    /// Fade-in gain at normalized position `x` (`0` = silent, `1` = full),
    /// clamped to `0..=1`. Fade-outs evaluate `1 - x`. The engine renders
    /// with this and every editor draws with it, so what is seen is heard.
    #[must_use]
    pub fn eval(self, x: f32) -> f32 {
        let x = x.clamp(0.0, 1.0);
        match self {
            Self::EqualPower => (x * std::f32::consts::FRAC_PI_2).sin(),
            Self::Linear => x,
            Self::SmoothS => x * x * (3.0 - 2.0 * x),
        }
    }

    /// Dropdown label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::EqualPower => "Equal Power",
            Self::Linear => "Linear",
            Self::SmoothS => "S-Curve",
        }
    }
}

const fn default_audio_clip_gain() -> f32 {
    1.0
}

fn sanitize_audio_clip_gain(gain: f32) -> f32 {
    if gain.is_finite() {
        gain.clamp(0.0, 2.0)
    } else {
        default_audio_clip_gain()
    }
}

fn sanitize_offset_secs(offset_secs: f64) -> f64 {
    if offset_secs.is_finite() && offset_secs >= 0.0 {
        offset_secs
    } else {
        0.0
    }
}

/// How a non-destructive pitch shift is rendered when the clip is stretched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum StretchMode {
    /// Phase-vocoder spectral stretch: keeps duration and shifts pitch independently.
    #[default]
    Spectral,
    /// Resampling: pitch and speed move together (turntable-style).
    Repitch,
    /// Transient-sliced stretch: preserves sharp drum attacks.
    Beats,
}

impl StretchMode {
    pub const ALL: [Self; 3] = [Self::Spectral, Self::Repitch, Self::Beats];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Spectral => "Spectral",
            Self::Repitch => "Repitch",
            Self::Beats => "Beats",
        }
    }
}

fn is_zero_i8(value: &i8) -> bool {
    *value == 0
}

fn is_zero_f32(value: &f32) -> bool {
    *value == 0.0
}

/// An audio sample clip placed on a track timeline, referencing an audio file on disk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioClip {
    pub id: u64,
    pub name: String,
    pub file_path: String,
    pub start_tick: u64,
    pub length_ticks: u64,
    /// Source seconds covered by one window of the clip: the whole clip
    /// when unlooped, ONE loop cycle when looped (never the arranged span
    /// of a looped clip). `None` = derive from the tick span at the
    /// current tempo. Serialized as `duration_secs` for compatibility.
    #[serde(
        rename = "duration_secs",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub source_window_secs: Option<f64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub follow_tempo: bool,
    #[serde(default)]
    pub offset_secs: f64,
    #[serde(default = "default_audio_clip_gain")]
    pub gain: f32,
    /// Fade-in length from the clip start, in ticks.
    #[serde(default)]
    pub fade_in_ticks: u64,
    /// Fade-out length before the clip end, in ticks.
    #[serde(default)]
    pub fade_out_ticks: u64,
    /// Fade-in curve shape.
    #[serde(default)]
    pub fade_in_curve: FadeCurve,
    /// Fade-out curve shape.
    #[serde(default)]
    pub fade_out_curve: FadeCurve,
    /// Repeat the clip's audio window across its full length.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub looped: bool,
    /// Length of one loop cycle in ticks when `looped == true`. `None` uses `length_ticks`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_length_ticks: Option<u64>,
    /// Alternate loop-recording passes; `file_path`/`offset_secs` mirror `takes[active_take]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub takes: Vec<AudioTake>,
    #[serde(default)]
    pub active_take: usize,
    /// Muted clips stay on the timeline but produce no playback.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub muted: bool,
    /// Per-clip color override (palette slot); `None` inherits the track color.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<u8>,
    /// Warp markers pinning source positions to clip ticks, strictly increasing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warp_markers: Vec<WarpMarker>,
    /// Non-destructive transpose in semitones (`-24..=24`).
    #[serde(default, skip_serializing_if = "is_zero_i8")]
    pub pitch_semitones: i8,
    /// Fine tuning in cents (`-100.0..=100.0`).
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub detune_cents: f32,
    /// How stretching and pitch shifting are rendered.
    #[serde(default)]
    pub stretch_mode: StretchMode,
}

impl AudioClip {
    /// Total non-destructive transpose in semitones (coarse + fine).
    #[must_use]
    pub fn total_pitch_semitones(&self) -> f32 {
        f32::from(self.pitch_semitones) + self.detune_cents * 0.01
    }

    /// Whether the clip needs a pitch-shifting render.
    #[must_use]
    pub fn has_pitch_shift(&self) -> bool {
        self.pitch_semitones != 0 || self.detune_cents.abs() > 1e-4
    }

    /// Length of one loop cycle in ticks (`length_ticks` when unset/zero).
    #[must_use]
    pub fn loop_cycle_ticks(&self) -> u64 {
        self.loop_length_ticks
            .filter(|&cycle| cycle > 0)
            .unwrap_or(self.length_ticks)
            .max(1)
    }

    pub fn end_tick(&self) -> u64 {
        self.start_tick.saturating_add(self.length_ticks)
    }

    pub fn source_duration_secs(&self, tempo: &TempoMap) -> f64 {
        // `duration_secs` is canonical: for a looped clip it is the source
        // window of ONE loop cycle; otherwise the arranged source window.
        // The fallback therefore spans one cycle when looped.
        self.source_window_secs.unwrap_or_else(|| {
            let end = if self.looped {
                self.start_tick.saturating_add(self.loop_cycle_ticks())
            } else {
                self.end_tick()
            };
            tempo.tick_to_seconds(end) - tempo.tick_to_seconds(self.start_tick)
        })
    }

    /// Source-audio position (seconds, absolute in the file) heard at song
    /// tick `tick`, following warp markers piecewise-linearly. Looped clips
    /// map modulo the loop cycle into the first cycle. Outside the window
    /// the nearest edge segment is extrapolated (non-looped only).
    pub fn source_secs_at_tick(&self, tick: u64, tempo: &TempoMap) -> f64 {
        let window_end = if self.looped {
            self.start_tick.saturating_add(self.loop_cycle_ticks())
        } else {
            self.end_tick()
        };
        let t = if self.looped {
            let cycle = self.loop_cycle_ticks().max(1);
            let rel = i128::from(tick) - i128::from(self.start_tick);
            self.start_tick
                .saturating_add(rel.rem_euclid(i128::from(cycle)) as u64)
        } else {
            tick
        };
        self.source_secs_at_mapped_tick(t, window_end, tempo)
    }

    /// Source position at `offset_in_cycle` ticks into the (first) loop
    /// cycle. Unlike [`Self::source_secs_at_tick`], an offset exactly equal
    /// to the cycle length evaluates at the window end
    /// (`offset_secs + source_duration_secs`) instead of wrapping to the
    /// cycle start — needed for intervals that end on a cycle boundary.
    pub fn source_secs_at_cycle_offset(&self, offset_in_cycle: u64, tempo: &TempoMap) -> f64 {
        let cycle = self.loop_cycle_ticks();
        if offset_in_cycle >= cycle {
            let window_end = self.start_tick.saturating_add(cycle);
            return self.source_secs_at_mapped_tick(window_end, window_end, tempo);
        }
        let tick = self.start_tick.saturating_add(offset_in_cycle);
        let window_end = if self.looped {
            self.start_tick.saturating_add(cycle)
        } else {
            self.end_tick()
        };
        self.source_secs_at_mapped_tick(tick, window_end, tempo)
    }

    fn source_secs_at_mapped_tick(&self, t: u64, window_end: u64, tempo: &TempoMap) -> f64 {
        if self.warp_markers.is_empty() {
            if self.follow_tempo {
                let span = window_end.saturating_sub(self.start_tick).max(1) as f64;
                let delta = i128::from(t) - i128::from(self.start_tick);
                return self.offset_secs + self.source_duration_secs(tempo) * delta as f64 / span;
            }
            return self.offset_secs
                + (tempo.tick_to_seconds(t) - tempo.tick_to_seconds(self.start_tick));
        }
        let mut points: Vec<(u64, f64)> = Vec::with_capacity(self.warp_markers.len() + 2);
        points.push((self.start_tick, self.offset_secs));
        for marker in &self.warp_markers {
            let tick = self.start_tick.saturating_add(marker.offset_ticks);
            if marker.offset_ticks > 0 && tick < window_end {
                points.push((tick, marker.source_secs));
            }
        }
        points.push((
            window_end,
            self.offset_secs + self.source_duration_secs(tempo),
        ));
        points.sort_by_key(|&(tick, _)| tick);
        let segment = |a: (u64, f64), b: (u64, f64), tick: u64| -> f64 {
            if b.0 <= a.0 {
                return b.1;
            }
            a.1 + (b.1 - a.1) * (tick as f64 - a.0 as f64) / (b.0 - a.0) as f64
        };
        if t <= self.start_tick {
            return segment(points[0], points[1], t);
        }
        for pair in points.windows(2) {
            if t <= pair[1].0 {
                return segment(pair[0], pair[1], t);
            }
        }
        let last = points[points.len() - 2];
        let end = points[points.len() - 1];
        segment(last, end, t)
    }

    pub fn set_follow_tempo(&mut self, enabled: bool, tempo: &TempoMap) {
        if enabled == self.follow_tempo {
            return;
        }
        self.source_window_secs = Some(self.source_duration_secs(tempo));
        self.follow_tempo = enabled;
        if !enabled {
            // Force the tick length back to the source window even though the
            // tempo maps are identical: leaving follow mode must end the
            // stretch immediately.
            self.retime_inner(tempo, tempo, self.start_tick, true);
        }
    }

    /// Updates the clip region after a trim or resize.
    pub fn set_length_ticks(&mut self, length: u64) {
        // A looped clip keeps its source window: extending it adds loop
        // repetitions rather than stretching the source, so `duration_secs`
        // is unchanged. (Callers that materialize a looped clip into an
        // unlooped slice clear `looped` first, so their duration still
        // scales to the sliced window.)
        let length = if self.looped {
            length.max(1).min(loop_max_length(self.loop_cycle_ticks()))
        } else {
            length.max(1)
        };
        self.source_window_secs = if self.looped {
            self.source_window_secs
        } else if self.follow_tempo {
            self.source_window_secs
                .map(|secs| secs * length.max(1) as f64 / self.length_ticks.max(1) as f64)
        } else {
            None
        };
        self.length_ticks = length;
        self.clamp_fades();
    }

    /// Keeps warp markers strictly increasing in both axes after a rescale
    /// that may have compressed two markers onto the same tick.
    fn dedup_warp_markers(&mut self) {
        let mut last: Option<WarpMarker> = None;
        self.warp_markers.retain(|m| {
            let keep = last.is_none_or(|prev| {
                m.offset_ticks > prev.offset_ticks && m.source_secs > prev.source_secs
            });
            if keep {
                last = Some(*m);
            }
            keep
        });
    }

    /// Keeps the audio and fade times when its position or the song tempo changes.
    pub fn retime(&mut self, before: &TempoMap, after: &TempoMap, start_tick: u64) {
        self.retime_inner(before, after, start_tick, false);
    }

    /// [`Self::retime`] with an explicit recompute override. Disabling
    /// follow-tempo passes `force_recompute = true` even when the tempo map
    /// did not change, because the clip must snap back from its stretched
    /// tick length to the source window's natural length.
    fn retime_inner(
        &mut self,
        before: &TempoMap,
        after: &TempoMap,
        start_tick: u64,
        force_recompute: bool,
    ) {
        // Pure moves never recompute length: follow-tempo clips keep their
        // tick length at any tempo, and an unchanged constant tempo can
        // only shift the clip (clip-relative warp markers move with it).
        if !force_recompute && (self.follow_tempo || (before == after && before.is_constant())) {
            self.start_tick = start_tick;
            return;
        }
        if self.looped {
            // `duration_secs` is the source window of one cycle. A tempo
            // change rescales the cycle (and therefore the total length at
            // the same repetition count); the window seconds stay fixed.
            let old_length = self.length_ticks.max(1);
            let old_cycle = self.loop_cycle_ticks();
            let cycle_secs = self.source_duration_secs(before);
            let new_start_secs = after.tick_to_seconds(start_tick);
            let new_cycle = after
                .seconds_to_tick(new_start_secs + cycle_secs)
                .saturating_sub(start_tick)
                .max(1);
            let scaled = (u128::from(old_length) * u128::from(new_cycle)
                + u128::from(old_cycle) / 2)
                / u128::from(old_cycle);
            let new_length = u64::try_from(scaled)
                .unwrap_or(u64::MAX)
                .max(1)
                .min(loop_max_length(new_cycle));
            if !self.warp_markers.is_empty() {
                let old_cycle128 = u128::from(old_cycle.max(1));
                let new_cycle128 = u128::from(new_cycle);
                for marker in &mut self.warp_markers {
                    let offset = u128::from(marker.offset_ticks);
                    let cycle_index = offset / old_cycle128;
                    let within = offset % old_cycle128;
                    let scaled_within = within * new_cycle128 / old_cycle128;
                    let new_offset = cycle_index * new_cycle128 + scaled_within;
                    marker.offset_ticks = u64::try_from(new_offset).unwrap_or(u64::MAX);
                }
                self.dedup_warp_markers();
            }
            let fade_in = (u128::from(self.fade_in_ticks) * u128::from(new_length)
                + u128::from(old_length) / 2)
                / u128::from(old_length);
            let fade_out = (u128::from(self.fade_out_ticks) * u128::from(new_length)
                + u128::from(old_length) / 2)
                / u128::from(old_length);
            self.start_tick = start_tick;
            self.loop_length_ticks = Some(new_cycle);
            self.length_ticks = new_length;
            self.source_window_secs = Some(cycle_secs);
            self.fade_in_ticks = u64::try_from(fade_in).unwrap_or(u64::MAX);
            self.fade_out_ticks = u64::try_from(fade_out).unwrap_or(u64::MAX);
            self.clamp_fades();
            return;
        }
        let old_length = self.length_ticks.max(1);
        let start = before.tick_to_seconds(self.start_tick);
        let end = before.tick_to_seconds(self.end_tick());
        let fade_in =
            before.tick_to_seconds(self.start_tick.saturating_add(self.fade_in_ticks)) - start;
        let fade_out =
            end - before.tick_to_seconds(self.end_tick().saturating_sub(self.fade_out_ticks));
        let duration = self.source_window_secs.unwrap_or(end - start);
        let new_start = after.tick_to_seconds(start_tick);
        let new_end = after.seconds_to_tick(new_start + duration);
        self.start_tick = start_tick;
        self.length_ticks = new_end.saturating_sub(start_tick).max(1);
        // Scale the loop cycle with the clip so a tempo change preserves the
        // loop count, and rebase warp markers proportionally inside the new
        // bounds (they pin source positions, which stay put).
        if let Some(cycle) = self.loop_length_ticks {
            self.loop_length_ticks = Some(
                ((cycle as f64 * self.length_ticks as f64 / old_length as f64).round() as u64)
                    .max(1),
            );
        }
        if !self.warp_markers.is_empty() {
            for marker in &mut self.warp_markers {
                let offset = u128::from(marker.offset_ticks);
                let scaled = offset * u128::from(self.length_ticks) / u128::from(old_length);
                marker.offset_ticks = u64::try_from(scaled).unwrap_or(u64::MAX);
            }
            self.dedup_warp_markers();
        }
        self.source_window_secs = Some(duration);
        self.fade_in_ticks = after
            .seconds_to_tick(new_start + fade_in)
            .saturating_sub(start_tick);
        self.fade_out_ticks =
            new_end.saturating_sub(after.seconds_to_tick(new_start + duration - fade_out));
        self.clamp_fades();
    }

    /// Keeps both fades inside the clip without overlapping.
    pub fn clamp_fades(&mut self) {
        self.fade_in_ticks = self.fade_in_ticks.min(self.length_ticks);
        self.fade_out_ticks = self
            .fade_out_ticks
            .min(self.length_ticks.saturating_sub(self.fade_in_ticks));
    }
}

/// Serializable reference and saved binary state for a CLAP plugin mounted on a track.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ClapPluginConfig {
    /// Path to the `.clap` dynamic library / bundle.
    pub bundle_path: String,
    /// Unique CLAP plugin identifier (e.g. `"com.u-he.diva"`).
    pub plugin_id: String,
    /// Display name cached for UI when offline or before rescanning.
    #[serde(default)]
    pub plugin_name: String,
    /// Bypass flag for this mounted plugin.
    #[serde(default)]
    pub bypassed: bool,
    /// Run this plug-in's audio in a separate host process (crash/hang
    /// isolation). Experimental; defaults off (in-process).
    #[serde(default)]
    pub isolated: bool,
    /// Opaque CLAP `state` extension binary preset blob. Serializes as a
    /// base64 string; legacy integer-array JSON still deserializes.
    #[serde(default, with = "state_blob_serde")]
    pub state_blob: std::sync::Arc<[u8]>,
    /// Track whose post-fader output duck-drives this effect's sidechain
    /// detector (overrides the effect's own input when set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidechain_track_id: Option<u64>,
    /// Stable identity of this mounted instance within its chain. Automation
    /// lanes, modulator targets and MIDI mappings reference plug-ins by this
    /// ID, so inserting, removing or reordering a chain cannot re-point
    /// them; positional `slot` fields are derived from it
    /// ([`Project::normalize_plugin_refs`]). `0` = not yet assigned.
    #[serde(default)]
    pub uid: u64,
}

/// Serde shim for `state_blob`: base64 string on write; base64 string,
/// legacy `u8` array, or null/unit on read (all existing saves load).
mod state_blob_serde {
    use serde::de::{self, SeqAccess, Visitor};
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        blob: &std::sync::Arc<[u8]>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&crate::base64::encode(blob))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<std::sync::Arc<[u8]>, D::Error> {
        struct BlobVisitor;

        impl<'de> Visitor<'de> for BlobVisitor {
            type Value = std::sync::Arc<[u8]>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a base64 string or array of bytes")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                crate::base64::decode(value)
                    .map(|bytes| std::sync::Arc::from(bytes.into_boxed_slice()))
                    .map_err(|()| de::Error::custom("invalid base64 in state_blob"))
            }

            fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
                self.visit_str(&value)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut bytes = Vec::new();
                while let Some(byte) = seq.next_element::<u8>()? {
                    bytes.push(byte);
                }
                Ok(bytes.into())
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(std::sync::Arc::default())
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(std::sync::Arc::default())
            }
        }

        deserializer.deserialize_any(BlobVisitor)
    }
}

impl ClapPluginConfig {
    /// Returns `true` when both the bundle path and plugin ID are non-empty.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        !self.bundle_path.trim().is_empty() && !self.plugin_id.trim().is_empty()
    }
}

/// Which live input feeds an armed track while recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TrackInputSource {
    #[default]
    Midi,
    /// Stereo pair starting at the given 0-based hardware channel.
    AudioStereo(u16),
    /// One 0-based hardware channel, recorded to both sides.
    AudioMono(u16),
}

/// What a track carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TrackKind {
    /// MIDI and audio clips played through the built-in synth or a CLAP instrument.
    #[default]
    Instrument,
    /// Submix bus: no clips; sums every track whose `output_bus` points here.
    Group,
    /// No clips: its input is the sum of other tracks' sends (reverb / delay buses).
    Return,
}

impl TrackKind {
    /// Dropdown label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Instrument => "Instrument",
            Self::Group => "Group",
            Self::Return => "Return",
        }
    }
}

/// Maximum number of group (submix) buses.
pub const MAX_GROUPS: usize = 8;

/// A send from one track to a return track.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TrackSend {
    pub return_id: u64,
    /// Linear gain, `0.0..=1.0`.
    pub level: f32,
    /// Tap before the track fader (true) or after it (false, default).
    #[serde(default)]
    pub pre_fader: bool,
}

/// Breakpoint automation for one send level.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SendLane {
    pub return_id: u64,
    pub lane: AutomationLane,
}

/// Hardware gesture that can drive a MIDI Learn mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MidiLearnSourceKind {
    Cc(u8),
    Note(u8),
}

/// Source of one MIDI Learn mapping, including its channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MidiControlSource {
    /// `0..=15`.
    pub channel: u8,
    pub kind: MidiLearnSourceKind,
}

/// Destination a learned CC/note drives.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MidiLearnTarget {
    TransportPlay,
    TransportStop,
    TransportRecord,
    MasterVolume,
    TrackVolume {
        track_id: u64,
    },
    TrackPan {
        track_id: u64,
    },
    TrackMute {
        track_id: u64,
    },
    TrackSolo {
        track_id: u64,
    },
    TrackSend {
        track_id: u64,
        return_id: u64,
    },
    TrackMacro {
        track_id: u64,
        mod_index: u8,
    },
    ClapParam {
        track_id: u64,
        /// Derived from `plugin_uid` (see [`Project::normalize_plugin_refs`]).
        slot: u8,
        param_id: u32,
        /// Stable [`ClapPluginConfig::uid`] of the plug-in (`0` = unbound).
        #[serde(default)]
        plugin_uid: u64,
    },
}

const fn default_one() -> f32 {
    1.0
}

/// One MIDI Learn mapping.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MidiMapping {
    pub source: MidiControlSource,
    pub target: MidiLearnTarget,
    #[serde(default)]
    pub min: f32,
    #[serde(default = "default_one")]
    pub max: f32,
    #[serde(default)]
    pub invert: bool,
}

/// LFO waveform shapes for host modulators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LfoShape {
    #[default]
    Sine,
    Triangle,
    Square,
    Saw,
}

/// A modulation source evaluated on the audio thread (normalized `-1..=1`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ModSource {
    Lfo {
        shape: LfoShape,
        rate_hz: f32,
        /// Tempo-synced rate in beats, overriding `rate_hz` when set.
        sync_beats: Option<f32>,
        phase: f32,
    },
    EnvFollower {
        source_track_id: Option<u64>,
        attack_ms: f32,
        release_ms: f32,
    },
    Macro {
        value: f32,
    },
}

/// One modulation destination: plug-in `slot` (0 = instrument, n+1 = effect n),
/// parameter id, and bipolar depth (`-1..=1` of the parameter range).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ModTarget {
    /// Derived from `plugin_uid` (see [`Project::normalize_plugin_refs`]).
    pub slot: u8,
    pub param_id: u32,
    pub depth: f32,
    /// Stable [`ClapPluginConfig::uid`] of the target plug-in (`0` = unbound).
    #[serde(default)]
    pub plugin_uid: u64,
}

/// A host modulator and its targets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackModulator {
    pub source: ModSource,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<ModTarget>,
}

impl TrackModulator {
    /// Compiles to the fixed-size RT representation carried by
    /// `Command::SetTrackModulators` (dropping a `Vec` payload on the
    /// audio thread would deallocate there).
    #[must_use]
    pub fn to_fixed(&self) -> FixedTrackModulator {
        let mut targets = [ModTarget {
            slot: 0,
            param_id: 0,
            depth: 0.0,
            plugin_uid: 0,
        }; MAX_MOD_TARGETS];
        let count = self.targets.len().min(MAX_MOD_TARGETS);
        targets[..count].copy_from_slice(&self.targets[..count]);
        FixedTrackModulator {
            source: self.source,
            targets,
            target_count: count as u8,
        }
    }
}

/// Fixed-size `Copy` form of [`TrackModulator`] for RT-safe commands:
/// at most [`MAX_MOD_TARGETS`] targets, `target_count` of them valid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FixedTrackModulator {
    pub source: ModSource,
    pub targets: [ModTarget; MAX_MOD_TARGETS],
    pub target_count: u8,
}

/// Arpeggiator direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ArpMode {
    #[default]
    Up,
    Down,
    UpDown,
    Random,
}

/// A pre-instrument note effect (runs before synth / CLAP instrument dispatch).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum NoteFxConfig {
    Arpeggiator {
        enabled: bool,
        rate: GridDivision,
        mode: ArpMode,
        octaves: u8,
        gate: f32,
    },
    Chord {
        enabled: bool,
        intervals: [i8; 4],
    },
    ScaleEnforcer {
        enabled: bool,
        root: u8,
        kind: u8,
    },
    NoteChance {
        enabled: bool,
        probability: f32,
    },
}

impl NoteFxConfig {
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        match self {
            Self::Arpeggiator { enabled, .. }
            | Self::Chord { enabled, .. }
            | Self::ScaleEnforcer { enabled, .. }
            | Self::NoteChance { enabled, .. } => *enabled,
        }
    }
}

/// A warp marker: source-audio position pinned to a tick inside the clip.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WarpMarker {
    pub source_secs: f64,
    /// Ticks from the clip's `start_tick` (clip-relative, like note
    /// starts), so moving a clip never touches its markers. Files before
    /// format version 2 stored song-absolute `clip_tick`; they are
    /// converted on load.
    #[serde(alias = "clip_tick")]
    pub offset_ticks: u64,
}

/// Take notes after the clip's left edge moved by `shift` ticks (positive =
/// trimmed inward), clipped to `[0, length)` of the new clip.
fn shift_take_notes(notes: &[MidiNote], shift: i128, length: u64) -> Vec<MidiNote> {
    notes
        .iter()
        .filter_map(|note| {
            let start = i128::from(note.start_tick) - shift;
            let end = start + i128::from(note.duration_ticks);
            let from = start.max(0);
            let to = end.min(i128::from(length));
            (from < to).then(|| MidiNote {
                start_tick: u64::try_from(from).unwrap_or(0),
                duration_ticks: u64::try_from(to - from).unwrap_or(0),
                ..*note
            })
        })
        .collect()
}

/// Take controller points after the clip's left edge moved by `shift`.
fn shift_take_controls(
    points: &[MidiControlPoint],
    shift: i128,
    length: u64,
) -> Vec<MidiControlPoint> {
    points
        .iter()
        .filter_map(|point| {
            let tick = i128::from(point.tick) - shift;
            (tick >= 0 && tick < i128::from(length)).then(|| MidiControlPoint {
                tick: u64::try_from(tick).unwrap_or(0),
                ..*point
            })
        })
        .collect()
}

/// `clip`'s warp markers whose song tick lies strictly inside `(from, to)`,
/// re-expressed relative to a piece starting at `from`.
///
/// A looped clip stores its markers once, relative to the first cycle, and
/// every repetition replays them (each cycle restarts the same source
/// window, so `source_secs` is identical per cycle). The occurrences in
/// every cycle that intersects `(from, to)` are therefore projected, not
/// only cycle zero's — otherwise slicing, splitting, trimming or comping
/// inside a later repetition silently drops its warp. A range crossing a
/// cycle boundary would replay the source backwards, which one unlooped
/// piece cannot express; the result keeps markers strictly increasing in
/// both axes (the first occurrence wins).
fn rebase_warp_markers(clip: &AudioClip, from: u64, to: u64) -> Vec<WarpMarker> {
    let project = |tick: u64, marker: &WarpMarker| {
        (tick > from && tick < to).then(|| WarpMarker {
            offset_ticks: tick - from,
            ..*marker
        })
    };
    if !clip.looped {
        return clip
            .warp_markers
            .iter()
            .filter_map(|marker| {
                project(clip.start_tick.saturating_add(marker.offset_ticks), marker)
            })
            .collect();
    }
    let cycle = clip.loop_cycle_ticks().max(1);
    let first_cycle = from.saturating_sub(clip.start_tick) / cycle;
    let last_cycle = to
        .saturating_sub(clip.start_tick)
        .div_ceil(cycle)
        .min(clip.length_ticks.div_ceil(cycle));
    let mut out: Vec<WarpMarker> = Vec::new();
    for k in first_cycle..last_cycle.max(first_cycle) {
        let cycle_start = clip.start_tick.saturating_add(k.saturating_mul(cycle));
        for marker in clip.warp_markers.iter().filter(|m| m.offset_ticks < cycle) {
            let tick = cycle_start.saturating_add(marker.offset_ticks);
            if tick >= clip.end_tick() {
                continue;
            }
            if let Some(projected) = project(tick, marker)
                && out.last().is_none_or(|prev| {
                    projected.offset_ticks > prev.offset_ticks
                        && projected.source_secs > prev.source_secs
                })
            {
                out.push(projected);
            }
        }
    }
    out
}

/// Warp markers for a clip slipped by `delta_secs` of source, computed from
/// a drag-start snapshot (never by shifting the live markers in place), so
/// dragging right and back left is lossless: shifting a snapshot by `+d`
/// and then by `-d` reproduces it exactly. Marker `source_secs` are
/// absolute in the source file, so a slip moves them by the same delta as
/// the clip offset, preserving every segment's source span.
pub fn shifted_warp_markers(snapshot: &[WarpMarker], delta_secs: f64) -> Vec<WarpMarker> {
    snapshot
        .iter()
        .map(|marker| WarpMarker {
            source_secs: marker.source_secs + delta_secs,
            ..*marker
        })
        .collect()
}

/// A single instrument/MIDI + audio clip track in a project.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: u64,
    pub name: String,
    pub volume: f32,
    pub pan: f32,
    pub muted: bool,
    pub solo: bool,
    #[serde(default)]
    pub armed: bool,
    #[serde(default = "default_true")]
    pub monitor_input: bool,
    pub patch: SynthPatch,
    #[serde(default)]
    pub filter: FilterParams,
    pub clips: Vec<Clip>,
    #[serde(default)]
    pub audio_clips: Vec<AudioClip>,
    /// Post-fader render used while the original clips and plug-ins are frozen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frozen: Option<AudioClip>,
    #[serde(default)]
    pub clap_instrument: Option<ClapPluginConfig>,
    /// Insert effects, processed in order (at most [`MAX_TRACK_EFFECTS`]).
    #[serde(default)]
    pub clap_effects: Vec<ClapPluginConfig>,
    /// Single insert effect written by older versions; moved into `clap_effects` on load.
    #[serde(default, rename = "clap_effect", skip_serializing)]
    pub legacy_clap_effect: Option<ClapPluginConfig>,
    /// Instrument track, or a return track fed by other tracks' sends.
    #[serde(default)]
    pub kind: TrackKind,
    /// Group bus this track sums into (`None` = Master).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_bus: Option<u64>,
    /// Post-fader sends to return tracks.
    #[serde(default)]
    pub sends: Vec<TrackSend>,
    /// Send-level automation lanes (at most [`MAX_RETURNS`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub send_automation: Vec<SendLane>,
    /// Slot in the UI's track color palette (`0..TRACK_COLOR_COUNT`). Stored so a track
    /// keeps its color when others are added, removed, or reordered.
    #[serde(default)]
    pub color: Option<u8>,
    /// Fader automation (linear gain, `0.0..=1.5`).
    #[serde(default)]
    pub volume_automation: AutomationLane,
    /// Pan automation (`-1.0..=1.0`).
    #[serde(default)]
    pub pan_automation: AutomationLane,
    /// Plug-in parameter automation lanes (at most [`MAX_PARAM_LANES`]).
    #[serde(default)]
    pub param_automation: Vec<ParamLane>,
    /// Pre-fader input trim in dB (`-24.0..=24.0`, default unity).
    #[serde(default)]
    pub input_trim_db: f32,
    /// Invert polarity (multiply both channels by -1), pre-fader.
    #[serde(default)]
    pub phase_invert: bool,
    /// Stereo width via M/S scaling (`0.0` = mono, `1.0` = natural, `2.0` = wide).
    #[serde(default = "default_stereo_width")]
    pub stereo_width: f32,
    /// Host modulators driving CLAP PARAM_MOD targets (at most [`MAX_MODULATORS`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modulators: Vec<TrackModulator>,
    /// Pre-instrument note effects (arp/chord/scale/chance), at most [`MAX_NOTE_FX`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub note_fx: Vec<NoteFxConfig>,
    /// MIDI input port name filter (`None` = every enabled port).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi_input_port: Option<String>,
    /// MIDI input channel filter (`None` = omni).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi_input_channel: Option<u8>,
    /// MIDI output port name (`None` = no hardware output).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi_output_port: Option<String>,
    /// MIDI output channel (`0..=15`).
    #[serde(default)]
    pub midi_output_channel: u8,
    /// Live recording input source.
    #[serde(default)]
    pub input_source: TrackInputSource,
}

const fn default_stereo_width() -> f32 {
    1.0
}

impl Track {
    /// A fresh instrument track with default settings.
    #[must_use]
    pub fn new(id: u64, name: impl Into<String>, color: u8) -> Self {
        Self {
            id,
            name: name.into(),
            volume: 0.8,
            pan: 0.0,
            muted: false,
            solo: false,
            armed: false,
            monitor_input: true,
            patch: SynthPatch::default(),
            filter: FilterParams::default(),
            clips: Vec::new(),
            audio_clips: Vec::new(),
            frozen: None,
            clap_instrument: None,
            clap_effects: Vec::new(),
            legacy_clap_effect: None,
            kind: TrackKind::Instrument,
            output_bus: None,
            sends: Vec::new(),
            send_automation: Vec::new(),
            color: Some(color),
            volume_automation: AutomationLane::default(),
            pan_automation: AutomationLane::default(),
            param_automation: Vec::new(),
            input_trim_db: 0.0,
            phase_invert: false,
            stereo_width: 1.0,
            modulators: Vec::new(),
            note_fx: Vec::new(),
            midi_input_port: None,
            midi_input_channel: None,
            midi_output_port: None,
            midi_output_channel: 0,
            input_source: TrackInputSource::Midi,
        }
    }

    #[must_use]
    pub fn is_return(&self) -> bool {
        self.kind == TrackKind::Return
    }

    #[must_use]
    pub fn is_group(&self) -> bool {
        self.kind == TrackKind::Group
    }

    #[must_use]
    pub fn is_frozen(&self) -> bool {
        self.frozen.is_some()
    }

    #[must_use]
    pub fn accepts_clips(&self) -> bool {
        !self.is_return() && !self.is_group() && !self.is_frozen()
    }

    /// Whether this track stays audible under solo (pure model twin of the
    /// engine's `TrackMixer::solo_audible`). Two passes so soloing one member
    /// of a group never un-mutes its siblings: first propagate downward from
    /// explicitly soloed buses to their descendants, then upward from that set
    /// through `output_bus` and active sends to the ancestor buses/returns
    /// that must render it.
    #[must_use]
    pub fn solo_audible(self_track: &Track, tracks: &[Shared<Track>]) -> bool {
        if self_track.solo {
            return true;
        }
        let mut audible = vec![false; tracks.len()];
        for (index, track) in tracks.iter().enumerate() {
            audible[index] = track.solo && !track.is_return();
        }
        if !audible.iter().any(|&a| a) {
            return false;
        }
        // Pass 1: a soloed bus brings all of its descendants with it.
        loop {
            let mut grew = false;
            for (index, track) in tracks.iter().enumerate() {
                if audible[index] {
                    continue;
                }
                let parent_audible = track.output_bus.is_some_and(|bus| {
                    tracks
                        .iter()
                        .zip(&audible)
                        .any(|(parent, &a)| a && parent.id == bus)
                });
                if parent_audible {
                    audible[index] = true;
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
        // Pass 2: open the buses/returns carrying an audible signal, without
        // pulling in their other children (pass 1 already finished).
        loop {
            let mut grew = false;
            for (index, track) in tracks.iter().enumerate() {
                if audible[index] {
                    continue;
                }
                let ancestor_of_audible = tracks
                    .iter()
                    .zip(&audible)
                    .any(|(child, &a)| a && child.output_bus == Some(track.id));
                let fed_by_audible = tracks.iter().zip(&audible).any(|(source, &a)| {
                    if !a {
                        return false;
                    }
                    source
                        .sends
                        .iter()
                        .any(|send| send.return_id == track.id && send.level > 0.0)
                        || source
                            .send_automation
                            .iter()
                            .any(|lane| lane.return_id == track.id && !lane.lane.points.is_empty())
                });
                if ancestor_of_audible || fed_by_audible {
                    audible[index] = true;
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
        tracks
            .iter()
            .zip(&audible)
            .any(|(t, &a)| a && t.id == self_track.id)
    }

    /// Audio referenced by the project, including the frozen render and its source clips.
    pub fn media_clips(&self) -> impl Iterator<Item = &AudioClip> {
        self.audio_clips.iter().chain(&self.frozen)
    }

    /// Every referenced media path: each clip's active file plus every
    /// alternate take's file (frozen render included). Use this — not just
    /// `media_clips()` — wherever a path must be protected from overwrite,
    /// retained in cache, or checked for references, so inactive takes can
    /// never be mistaken for free space.
    pub fn all_media_paths(&self) -> impl Iterator<Item = &str> {
        self.media_clips().flat_map(|clip| {
            std::iter::once(clip.file_path.as_str())
                .chain(clip.takes.iter().map(|take| take.file_path.as_str()))
        })
    }

    /// Fixed-size modulator list for RT-safe engine commands.
    #[must_use]
    pub fn fixed_modulators(&self) -> [Option<FixedTrackModulator>; MAX_MODULATORS] {
        let mut out = [None; MAX_MODULATORS];
        for (index, modulator) in self.modulators.iter().take(MAX_MODULATORS).enumerate() {
            out[index] = Some(modulator.to_fixed());
        }
        out
    }

    /// Fixed-size note-FX list for RT-safe engine commands.
    #[must_use]
    pub fn fixed_note_fx(&self) -> [Option<NoteFxConfig>; MAX_NOTE_FX] {
        let mut out = [None; MAX_NOTE_FX];
        for (index, config) in self.note_fx.iter().take(MAX_NOTE_FX).enumerate() {
            out[index] = Some(*config);
        }
        out
    }

    /// Audio the engine plays in the current state.
    pub fn playback_audio_clips(&self) -> &[AudioClip] {
        self.frozen
            .as_ref()
            .map_or(self.audio_clips.as_slice(), std::slice::from_ref)
    }

    /// Engine routing: kind, output bus, and sends `(return_id, level, pre_fader)`
    /// padded with zero slots.
    #[must_use]
    pub fn routing(&self) -> (TrackKind, Option<u64>, [(u64, f32, bool); MAX_RETURNS]) {
        let mut sends = [(0, 0.0, false); MAX_RETURNS];
        let mut count = 0;
        for send in &self.sends {
            if count >= MAX_RETURNS {
                break;
            }
            sends[count] = (send.return_id, send.level, send.pre_fader);
            count += 1;
        }
        // An automated send may have no static entry (its fader sits at
        // zero, which removes `TrackSend`): route it at level 0 so the
        // engine can still evaluate its lane.
        for lane in &self.send_automation {
            if count >= MAX_RETURNS || self.sends.iter().any(|s| s.return_id == lane.return_id) {
                continue;
            }
            sends[count] = (lane.return_id, 0.0, false);
            count += 1;
        }
        (self.kind, self.output_bus, sends)
    }

    /// Sets this track's send to `return_id` (removing it at 0) without checking that the
    /// target is a return; [`Project::set_send_level`] validates, and `sanitize` prunes.
    pub fn set_send(&mut self, return_id: u64, level: f32) {
        let level = if level.is_finite() {
            level.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let full = self.sends.len() >= MAX_RETURNS;
        match self
            .sends
            .iter_mut()
            .find(|send| send.return_id == return_id)
        {
            Some(send) if level > 0.0 => send.level = level,
            Some(_) => self.sends.retain(|send| send.return_id != return_id),
            None if level > 0.0 && !full => {
                self.sends.push(TrackSend {
                    return_id,
                    level,
                    pre_fader: false,
                });
            }
            None => {}
        }
    }

    /// Index of the automation lane for `param_id` on plug-in `slot`, if there is one.
    #[must_use]
    pub fn param_lane_index(&self, slot: u8, param_id: u32) -> Option<usize> {
        self.param_automation
            .iter()
            .position(|p| p.slot == slot && p.param_id == param_id)
    }

    /// Plug-in id hosted at `slot` (0 = instrument, n+1 = effect n), if any.
    #[must_use]
    pub fn plugin_id_at_slot(&self, slot: u8) -> Option<&str> {
        match slot {
            0 => self
                .clap_instrument
                .as_ref()
                .map(|cfg| cfg.plugin_id.as_str()),
            n => self
                .clap_effects
                .get(usize::from(n - 1))
                .map(|cfg| cfg.plugin_id.as_str()),
        }
    }

    /// Send level to `return_id` (0 when there is no send).
    #[must_use]
    pub fn send_level(&self, return_id: u64) -> f32 {
        self.sends
            .iter()
            .find(|send| send.return_id == return_id)
            .map_or(0.0, |send| send.level)
    }
}

/// One automation breakpoint: a parameter value at a song tick. `curve` bends the segment
/// that starts here (0 is a straight line; positive starts slowly, negative starts fast).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AutomationPoint {
    pub tick: u64,
    pub value: f32,
    #[serde(default)]
    pub curve: f32,
}

/// Breakpoint automation for one track parameter. While `enabled` (Read) and holding at
/// least one point, the parameter follows the lane; otherwise the fader or knob rules.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AutomationLane {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub points: Vec<AutomationPoint>,
}

impl AutomationLane {
    /// The lane drives its parameter.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.enabled && !self.points.is_empty()
    }

    /// The lane's value at `tick`, or `None` without points.
    #[must_use]
    pub fn value_at(&self, tick: u64) -> Option<f32> {
        automation_value(&self.points, tick)
    }

    /// Adds a point (replacing one at the same tick), keeps points sorted, and returns its index.
    pub fn insert_point(&mut self, tick: u64, value: f32) -> usize {
        match self.points.binary_search_by_key(&tick, |p| p.tick) {
            Ok(index) => {
                self.points[index].value = value;
                index
            }
            Err(index) => {
                self.points.insert(
                    index,
                    AutomationPoint {
                        tick,
                        value,
                        curve: 0.0,
                    },
                );
                index
            }
        }
    }

    /// Sorts points, drops duplicates and non-finite values, and clamps values to `range`.
    pub fn sanitize(&mut self, range: std::ops::RangeInclusive<f32>) {
        self.points.retain(|p| p.value.is_finite());
        for point in &mut self.points {
            point.value = point.value.clamp(*range.start(), *range.end());
            point.curve = if point.curve.is_finite() {
                point.curve.clamp(-1.0, 1.0)
            } else {
                0.0
            };
        }
        self.points.sort_by_key(|p| p.tick);
        self.points.dedup_by_key(|p| p.tick);
    }
}

/// Thins a recorded automation gesture with a Ramer–Douglas–Peucker pass:
/// keeps the endpoints and only the interior points whose value deviates
/// from the straight line between kept neighbors by more than
/// `value_epsilon`, never keeping a point closer than `min_tick_gap` to a
/// kept neighbor. Points carrying a curve bend are always kept.
pub fn thin_automation_points(
    points: &mut Vec<AutomationPoint>,
    min_tick_gap: u64,
    value_epsilon: f32,
) {
    if points.len() <= 2 || !value_epsilon.is_finite() || value_epsilon <= 0.0 {
        return;
    }
    points.sort_by_key(|p| p.tick);
    points.dedup_by_key(|p| p.tick);
    let count = points.len();
    if count <= 2 {
        return;
    }
    let mut keep = vec![false; count];
    keep[0] = true;
    keep[count - 1] = true;
    let mut stack: Vec<(usize, usize)> = vec![(0, count - 1)];
    while let Some((start, end)) = stack.pop() {
        if end <= start + 1 {
            continue;
        }
        // A bent segment must split at the bend so curves survive thinning.
        if let Some(bend) = (start + 1..end).find(|&i| points[i].curve != 0.0) {
            keep[bend] = true;
            stack.push((start, bend));
            stack.push((bend, end));
            continue;
        }
        let (t0, v0) = (points[start].tick as f64, f64::from(points[start].value));
        let (t1, v1) = (points[end].tick as f64, f64::from(points[end].value));
        let mut worst: Option<(usize, f32)> = None;
        for index in start + 1..end {
            let point = &points[index];
            if point.tick.saturating_sub(points[start].tick) < min_tick_gap
                || points[end].tick.saturating_sub(point.tick) < min_tick_gap
            {
                continue;
            }
            let expected = if t1 > t0 {
                v0 + (v1 - v0) * ((point.tick as f64 - t0) / (t1 - t0))
            } else {
                v0
            };
            let deviation = (f64::from(point.value) - expected).abs() as f32;
            if worst.is_none_or(|(_, worst_dev)| deviation > worst_dev) {
                worst = Some((index, deviation));
            }
        }
        if let Some((index, deviation)) = worst
            && deviation > value_epsilon
        {
            keep[index] = true;
            stack.push((start, index));
            stack.push((index, end));
        }
    }
    let mut index = 0;
    points.retain(|_| {
        let kept = keep[index];
        index += 1;
        kept
    });
}

/// Identifies one automation lane on a track (for clip-follow transfers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoLaneKey {
    Volume,
    Pan,
    Send { return_id: u64 },
    Param { slot: u8, param_id: u32 },
}

/// One automation point in transit between tracks (clip move/duplicate follow).
#[derive(Debug, Clone)]
pub struct AutomationTransfer {
    pub key: AutoLaneKey,
    /// Source parameter-lane metadata when the key is a plug-in lane.
    pub template: Option<ParamLane>,
    pub enabled: bool,
    pub point: AutomationPoint,
    /// Track the point was taken/copied from (cross-track plug-in checks).
    pub source_track: u64,
}

/// Automation of one plug-in parameter. Points hold the value normalized to `0..=1`
/// across `min..=max`, so the lane draws the same way for every parameter.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ParamLane {
    /// `0` = the track's CLAP instrument, `n` = insert effect `n - 1`.
    /// Derived from `plugin_uid` (see [`Project::normalize_plugin_refs`]).
    pub slot: u8,
    /// Stable [`ClapPluginConfig::uid`] of the automated plug-in (`0` = unbound).
    #[serde(default)]
    pub plugin_uid: u64,
    pub param_id: u32,
    /// Parameter name as the plug-in reported it (shown on the lane).
    pub name: String,
    pub min: f64,
    pub max: f64,
    #[serde(default)]
    pub stepped: bool,
    pub lane: AutomationLane,
}

impl ParamLane {
    /// The plug-in value for a normalized lane value.
    #[must_use]
    pub fn denormalize(&self, norm: f32) -> f64 {
        let value = self.min + f64::from(norm.clamp(0.0, 1.0)) * (self.max - self.min);
        if self.stepped { value.round() } else { value }
    }

    /// The normalized lane value for a plug-in value.
    #[must_use]
    pub fn normalize(&self, value: f64) -> f32 {
        let span = self.max - self.min;
        if span.abs() < f64::EPSILON {
            0.0
        } else {
            ((value - self.min) / span).clamp(0.0, 1.0) as f32
        }
    }
}

/// Interpolates breakpoint automation at `tick`: flat before the first and after the last
/// point, and along each segment's curve in between.
#[must_use]
pub fn automation_value(points: &[AutomationPoint], tick: u64) -> Option<f32> {
    let first = points.first()?;
    if tick <= first.tick {
        return Some(first.value);
    }
    let index = points.partition_point(|p| p.tick <= tick);
    let a = points[index - 1];
    let Some(b) = points.get(index) else {
        return Some(a.value);
    };
    let span = b.tick.saturating_sub(a.tick).max(1) as f32;
    let t = ((tick - a.tick) as f32 / span).clamp(0.0, 1.0);
    Some(a.value + (b.value - a.value) * automation_curve(t, a.curve))
}

/// Shapes a segment position `t` (`0..=1`) by `curve` (`-1..=1`).
#[must_use]
pub fn automation_curve(t: f32, curve: f32) -> f32 {
    if curve.abs() < 1e-3 {
        t
    } else {
        t.powf(2.0_f32.powf(curve * 2.5))
    }
}

/// Number of track colors in the UI palette.
pub const TRACK_COLOR_COUNT: u8 = 8;

const fn default_true() -> bool {
    true
}

/// Transport state persisted with the project and mirrored in the UI.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TransportState {
    pub playing: bool,
    pub bpm: f64,
    pub loop_region: LoopRegion,
    #[serde(default)]
    pub punch_region: crate::time::PunchRegion,
    pub time_signature: TimeSignature,
    pub playhead_tick: u64,
}

impl Default for TransportState {
    fn default() -> Self {
        Self {
            playing: false,
            bpm: DEFAULT_BPM,
            loop_region: LoopRegion::default(),
            punch_region: crate::time::PunchRegion::default(),
            time_signature: TimeSignature::FOUR_FOUR,
            playhead_tick: 0,
        }
    }
}

/// Current on-disk project schema version. Legacy files without
/// `format_version` deserialize as 0 and upgrade silently; files from a
/// newer version are rejected so they cannot be silently downgraded.
pub const CURRENT_FORMAT_VERSION: u32 = 3;

/// Top-level DAW project document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub name: String,
    /// On-disk schema version (see [`CURRENT_FORMAT_VERSION`]).
    #[serde(default)]
    pub format_version: u32,
    pub transport: TransportState,
    /// Step changes after the base tempo at tick zero.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tempo_points: Vec<TempoPoint>,
    /// Shared copy-on-write, so project snapshots only copy the tracks that change.
    pub tracks: Vec<Shared<Track>>,
    #[serde(default = "default_next_id")]
    pub next_id: u64,
    #[serde(default = "default_master_volume")]
    pub master_volume: f32,
    /// Legacy (format < 3) master delay switch: read for migration only,
    /// never written; loading moves an enabled one onto the master rack
    /// (see `master_fx_migration`).
    #[serde(default, skip_serializing)]
    pub master_delay: MasterDelayParams,
    /// Legacy (format < 3) master reverb switch; see `master_delay`.
    #[serde(default, skip_serializing)]
    pub master_reverb: MasterReverbParams,
    /// Plug-ins inserted on the master bus, before the master fader.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub master_effects: Vec<ClapPluginConfig>,
    /// Named positions on the timeline, kept sorted by tick.
    #[serde(default)]
    pub markers: Vec<Marker>,
    /// Master mono compatibility check: collapse the master bus to mono.
    #[serde(default)]
    pub master_mono: bool,
    /// Master fader automation (linear gain, `0.0..=1.5`).
    #[serde(default)]
    pub master_volume_automation: AutomationLane,
    /// Master insert plug-in parameter automation lanes (at most [`MAX_PARAM_LANES`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub master_param_automation: Vec<ParamLane>,
    /// MIDI Learn hardware-control mappings (at most [`MAX_MIDI_MAPPINGS`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub midi_mappings: Vec<MidiMapping>,
}

/// A named position on the timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    pub id: u64,
    pub tick: u64,
    pub name: String,
}

const fn default_next_id() -> u64 {
    1
}

const fn default_master_volume() -> f32 {
    0.8
}

impl Default for Project {
    fn default() -> Self {
        Self::demo_4bar()
    }
}

impl Project {
    pub fn tempo_map(&self) -> TempoMap {
        TempoMap::new(self.transport.bpm, &self.tempo_points)
    }

    /// Applies a tempo edit and keeps existing audio at its original speed.
    pub fn retime_audio_for_tempo(&mut self, before: &TempoMap) {
        let after = self.tempo_map();
        if *before == after {
            return;
        }
        for track in &mut self.tracks {
            if track.audio_clips.is_empty() && track.frozen.is_none() {
                continue;
            }
            let track = &mut **track;
            for clip in track.audio_clips.iter_mut().chain(&mut track.frozen) {
                clip.retime(before, &after, clip.start_tick);
            }
        }
    }

    /// Ensures `next_id` is strictly greater than every existing track, clip, audio clip,
    /// and note ID (`>= 1`).
    pub fn ensure_valid_next_id(&mut self) {
        let mut max_id = 0_u64;
        for track in &self.tracks {
            max_id = max_id.max(track.id);
            for clip in &track.clips {
                max_id = max_id.max(clip.id);
                for note in clip.notes.iter().chain(&clip.trimmed_notes) {
                    max_id = max_id.max(note.id);
                }
                for point in &clip.control_events {
                    max_id = max_id.max(point.id);
                }
                for take in &clip.takes {
                    for note in &take.notes {
                        max_id = max_id.max(note.id);
                    }
                    for point in &take.control_events {
                        max_id = max_id.max(point.id);
                    }
                }
            }
            for audio_clip in track.media_clips() {
                max_id = max_id.max(audio_clip.id);
            }
            // Plug-in uids come from the same counter: a fresh id must
            // never collide with an existing plug-in's identity.
            for cfg in track.clap_instrument.iter().chain(&track.clap_effects) {
                max_id = max_id.max(cfg.uid);
            }
        }
        for cfg in &self.master_effects {
            max_id = max_id.max(cfg.uid);
        }
        for marker in &self.markers {
            max_id = max_id.max(marker.id);
        }
        self.next_id = self.next_id.max(max_id.saturating_add(1)).max(1);
    }

    /// Adds a marker named "Marker N" at `tick` and returns its id.
    pub fn add_marker(&mut self, tick: u64) -> u64 {
        let id = self.allocate_id();
        let name = format!("Marker {}", self.markers.len() + 1);
        self.markers.push(Marker { id, tick, name });
        self.markers.sort_by_key(|m| m.tick);
        id
    }

    /// Moves a marker to `tick`. Returns `true` if it moved.
    pub fn move_marker(&mut self, id: u64, tick: u64) -> bool {
        let Some(marker) = self.markers.iter_mut().find(|m| m.id == id) else {
            return false;
        };
        if marker.tick == tick {
            return false;
        }
        marker.tick = tick;
        self.markers.sort_by_key(|m| m.tick);
        true
    }

    /// Renames a marker (trimmed; empty names are refused). Returns `true` if changed.
    pub fn rename_marker(&mut self, id: u64, name: &str) -> bool {
        let name = name.trim();
        match self.markers.iter_mut().find(|m| m.id == id) {
            Some(marker) if !name.is_empty() && marker.name != name => {
                marker.name = name.to_owned();
                true
            }
            _ => false,
        }
    }

    pub fn delete_marker(&mut self, id: u64) -> bool {
        let before = self.markers.len();
        self.markers.retain(|m| m.id != id);
        self.markers.len() != before
    }

    /// The nearest marker strictly after (`forward`) or before `tick`.
    pub fn adjacent_marker(&self, tick: u64, forward: bool) -> Option<&Marker> {
        if forward {
            self.markers.iter().find(|m| m.tick > tick)
        } else {
            self.markers.iter().rev().find(|m| m.tick < tick)
        }
    }

    /// Sanitizes deserialized or imported project values into safe finite ranges, guarantees
    /// at least one track exists, and repairs any zero (`id == 0`) or duplicate entity IDs.
    #[must_use]
    pub fn sanitized(self) -> Self {
        self.sanitized_with_report().0
    }

    /// Like [`Self::sanitized`], but also returns concise repair notes for
    /// every category of loaded data sanitization actually changed
    /// (non-finite floats, truncated tracks, duplicate/zero IDs, invalid
    /// output buses, stripped orphan lanes/targets, missing send targets).
    /// A legacy `format_version` of 0 upgrades silently with no note.
    pub fn sanitized_with_report(mut self) -> (Self, Vec<String>) {
        let loaded_format = self.format_version;
        let mut notes: Vec<String> = Vec::new();
        let mut id_repairs = 0usize;
        let mut orphan_param_lanes = 0usize;
        let mut truncated_mod_targets = 0usize;
        let mut invalid_output_buses = 0usize;
        let mut missing_send_targets = 0usize;
        let repaired_floats = self.sanitize_floats_for_save();
        if repaired_floats > 0 {
            notes.push(format!(
                "replaced {repaired_floats} non-finite float value(s)"
            ));
        }
        if self.format_version < 2 {
            // Format 2: warp markers became clip-relative.
            self.migrate_warp_markers_to_clip_relative();
        }
        self.format_version = CURRENT_FORMAT_VERSION;
        if self.tracks.len() > MAX_TRACKS {
            notes.push(format!(
                "truncated {} extra track(s) past the {}-track limit",
                self.tracks.len() - MAX_TRACKS,
                MAX_TRACKS
            ));
        }
        self.tracks.truncate(MAX_TRACKS);
        // A project must always contain an instrument track (buses have no
        // clips, so a Group/Return-only project cannot hold any content).
        // Returns and groups past their caps are demoted to instruments
        // further down, so those count as instruments here.
        let will_have_instrument = self
            .tracks
            .iter()
            .any(|track| track.kind == TrackKind::Instrument)
            || self.tracks.iter().filter(|t| t.is_return()).count() > MAX_RETURNS
            || self.tracks.iter().filter(|t| t.is_group()).count() > MAX_GROUPS;
        if !will_have_instrument {
            // Unreachable at MAX_TRACKS (capped buses would be demoted), but
            // never push past the limit.
            self.tracks.truncate(MAX_TRACKS - 1);
            let fresh_id = self
                .tracks
                .iter()
                .map(|track| track.id)
                .max()
                .unwrap_or(0)
                .saturating_add(1);
            self.tracks.push(Shared::new(Track {
                id: fresh_id,
                name: "Track 1".to_owned(),
                volume: 0.8,
                pan: 0.0,
                muted: false,
                solo: false,
                armed: true,
                monitor_input: true,
                patch: SynthPatch::default(),
                filter: FilterParams::default(),
                clips: Vec::new(),
                audio_clips: Vec::new(),
                frozen: None,
                clap_instrument: None,
                clap_effects: Vec::new(),
                legacy_clap_effect: None,
                kind: TrackKind::Instrument,
                output_bus: None,
                sends: Vec::new(),
                send_automation: Vec::new(),
                color: Some(0),
                volume_automation: AutomationLane::default(),
                pan_automation: AutomationLane::default(),
                param_automation: Vec::new(),
                input_trim_db: 0.0,
                phase_invert: false,
                stereo_width: 1.0,
                modulators: Vec::new(),
                note_fx: Vec::new(),
                midi_input_port: None,
                midi_input_channel: None,
                midi_output_port: None,
                midi_output_channel: 0,
                input_source: TrackInputSource::Midi,
            }));
            notes.push(
                "replaced empty or bus-only track list with a fresh instrument track".to_owned(),
            );
        }
        // Older projects have no stored colors: hand out palette slots in track order.
        for i in 0..self.tracks.len() {
            if self.tracks[i]
                .color
                .is_none_or(|color| color >= TRACK_COLOR_COUNT)
            {
                self.tracks[i].color = None;
                self.tracks[i].color = Some(self.next_track_color());
            }
        }

        self.transport.playing = false;
        self.transport.bpm = clamp_bpm(self.transport.bpm);
        normalize_tempo_points(&mut self.tempo_points);
        let tempo = self.tempo_map();
        self.transport.time_signature.numerator = self.transport.time_signature.numerator.max(1);
        // Meter denominators are note values: only powers of two up to 32
        // are meaningful (MIDI export stores the exponent, the grid divides
        // a whole note by it). Anything else falls back to quarter notes.
        if !matches!(
            self.transport.time_signature.denominator,
            1 | 2 | 4 | 8 | 16 | 32
        ) {
            notes.push(format!(
                "replaced unsupported time-signature denominator {} with 4",
                self.transport.time_signature.denominator
            ));
            self.transport.time_signature.denominator = 4;
        }
        if self.transport.loop_region.end_tick <= self.transport.loop_region.start_tick {
            // Repair downward when the end would saturate at u64::MAX, so the
            // region stays valid instead of collapsing to zero length.
            let bar_ticks = self.transport.time_signature.ticks_per_bar();
            if self
                .transport
                .loop_region
                .start_tick
                .saturating_add(bar_ticks)
                > self.transport.loop_region.start_tick
            {
                self.transport.loop_region.end_tick = self
                    .transport
                    .loop_region
                    .start_tick
                    .saturating_add(bar_ticks);
            } else {
                self.transport.loop_region.start_tick = self
                    .transport
                    .loop_region
                    .end_tick
                    .saturating_sub(bar_ticks);
            }
        }
        if self.transport.punch_region.punch_out && !self.transport.punch_region.is_valid() {
            self.transport.punch_region.end_tick = self
                .transport
                .punch_region
                .start_tick
                .saturating_add(self.transport.time_signature.ticks_per_bar());
        }
        self.master_volume = if self.master_volume.is_finite() {
            self.master_volume.clamp(0.0, 1.5)
        } else {
            default_master_volume()
        };
        self.master_delay = self.master_delay.sanitized();
        self.master_reverb = self.master_reverb.sanitized();
        self.master_effects.retain(ClapPluginConfig::is_valid);
        self.master_effects.truncate(MAX_TRACK_EFFECTS);
        self.master_volume_automation.sanitize(0.0..=1.5);
        // Bind automation lanes and MIDI mappings to stable plug-in uids
        // before invalid configs are stripped: slot indices shift afterwards,
        // so an unbound lane on a later valid insert would otherwise be
        // mistaken for an orphan and dropped.
        self.normalize_plugin_refs();
        self.master_effects.retain(ClapPluginConfig::is_valid);
        self.master_effects.truncate(MAX_TRACK_EFFECTS);
        let master_effect_uids: Vec<u64> = self.master_effects.iter().map(|c| c.uid).collect();
        let master_effect_count = self.master_effects.len();
        let mut seen_master_params = Vec::new();
        self.master_param_automation.retain(|p| {
            let key = (p.slot, p.param_id);
            let uid_exists = p.plugin_uid == 0 || master_effect_uids.contains(&p.plugin_uid);
            let slot_exists = if p.plugin_uid != 0 {
                true
            } else {
                usize::from(p.slot) >= 1 && usize::from(p.slot) <= master_effect_count
            };
            let keep = slot_exists
                && uid_exists
                && p.min.is_finite()
                && p.max.is_finite()
                && p.max >= p.min
                && !seen_master_params.contains(&key);
            // Only kept lanes claim their key: a discarded (invalid)
            // duplicate must not shadow a later valid lane.
            if keep {
                seen_master_params.push(key);
            }
            keep
        });
        self.master_param_automation.truncate(MAX_PARAM_LANES);
        for param in &mut self.master_param_automation {
            param.lane.sanitize(0.0..=1.0);
        }
        let mut max_id = 0_u64;
        for track in &self.tracks {
            max_id = max_id.max(track.id);
            for clip in &track.clips {
                max_id = max_id.max(clip.id);
                for note in clip.notes.iter().chain(&clip.trimmed_notes) {
                    max_id = max_id.max(note.id);
                }
                for point in &clip.control_events {
                    max_id = max_id.max(point.id);
                }
                for take in &clip.takes {
                    for note in &take.notes {
                        max_id = max_id.max(note.id);
                    }
                    for point in &take.control_events {
                        max_id = max_id.max(point.id);
                    }
                }
            }
            for audio_clip in track.media_clips() {
                max_id = max_id.max(audio_clip.id);
            }
        }
        for marker in &self.markers {
            max_id = max_id.max(marker.id);
        }
        let mut next_fresh = max_id.saturating_add(1).max(1);
        let mut seen_ids = HashSet::new();

        for track in &mut self.tracks {
            let track = &mut **track;
            if repair_unique_id(&mut track.id, &mut seen_ids, &mut next_fresh) {
                id_repairs += 1;
            }
            track.volume = if track.volume.is_finite() {
                track.volume.clamp(0.0, 1.5)
            } else {
                0.8
            };
            track.volume_automation.sanitize(0.0..=1.5);
            track.pan_automation.sanitize(-1.0..=1.0);
            track.pan = if track.pan.is_finite() {
                track.pan.clamp(-1.0, 1.0)
            } else {
                0.0
            };
            track.input_trim_db = if track.input_trim_db.is_finite() {
                track.input_trim_db.clamp(-24.0, 24.0)
            } else {
                0.0
            };
            track.stereo_width = if track.stereo_width.is_finite() {
                track.stereo_width.clamp(0.0, 2.0)
            } else {
                1.0
            };
            track.modulators.truncate(MAX_MODULATORS);
            for modulator in &mut track.modulators {
                match &mut modulator.source {
                    ModSource::Lfo {
                        rate_hz,
                        sync_beats,
                        phase,
                        ..
                    } => {
                        *rate_hz = if rate_hz.is_finite() {
                            rate_hz.clamp(0.01, 64.0)
                        } else {
                            1.0
                        };
                        *sync_beats = sync_beats.filter(|b| b.is_finite() && *b > 0.0);
                        *phase = if phase.is_finite() {
                            phase.rem_euclid(1.0)
                        } else {
                            0.0
                        };
                    }
                    ModSource::EnvFollower {
                        attack_ms,
                        release_ms,
                        ..
                    } => {
                        *attack_ms = if attack_ms.is_finite() {
                            attack_ms.clamp(0.1, 1_000.0)
                        } else {
                            10.0
                        };
                        *release_ms = if release_ms.is_finite() {
                            release_ms.clamp(1.0, 5_000.0)
                        } else {
                            100.0
                        };
                    }
                    ModSource::Macro { value } => {
                        *value = if value.is_finite() {
                            value.clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                    }
                }
                let targets_before = modulator.targets.len();
                modulator.targets.truncate(MAX_MOD_TARGETS);
                truncated_mod_targets += targets_before - modulator.targets.len();
                for target in &mut modulator.targets {
                    target.depth = if target.depth.is_finite() {
                        target.depth.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    };
                }
            }
            track.note_fx.truncate(MAX_NOTE_FX);
            for fx in &mut track.note_fx {
                match fx {
                    NoteFxConfig::Arpeggiator { octaves, gate, .. } => {
                        *octaves = (*octaves).clamp(1, 4);
                        *gate = if gate.is_finite() {
                            gate.clamp(0.05, 1.0)
                        } else {
                            0.9
                        };
                    }
                    NoteFxConfig::ScaleEnforcer { root, kind, .. } => {
                        *root %= 12;
                        *kind = (*kind).min(7);
                    }
                    NoteFxConfig::NoteChance { probability, .. } => {
                        *probability = if probability.is_finite() {
                            probability.clamp(0.0, 1.0)
                        } else {
                            1.0
                        };
                    }
                    NoteFxConfig::Chord { intervals, .. } => {
                        for interval in intervals {
                            *interval = (*interval).clamp(-24, 24);
                        }
                    }
                }
            }
            track.midi_input_channel = track.midi_input_channel.map(|channel| channel.min(15));
            track.midi_output_channel = track.midi_output_channel.min(15);
            track.input_source = match track.input_source {
                TrackInputSource::Midi => TrackInputSource::Midi,
                TrackInputSource::AudioStereo(channel) => {
                    TrackInputSource::AudioStereo(channel.min(15))
                }
                TrackInputSource::AudioMono(channel) => {
                    TrackInputSource::AudioMono(channel.min(15))
                }
            };
            if track
                .midi_input_port
                .as_deref()
                .is_some_and(|port| port.trim().is_empty())
            {
                track.midi_input_port = None;
            }
            if track
                .midi_output_port
                .as_deref()
                .is_some_and(|port| port.trim().is_empty())
            {
                track.midi_output_port = None;
            }
            track.patch.adsr = track.patch.adsr.sanitized();
            track.patch.gain = if track.patch.gain.is_finite() {
                track.patch.gain.clamp(0.0, 1.0)
            } else {
                0.25
            };
            track.filter = track.filter.sanitized();
            for clip in &mut track.clips {
                if repair_unique_id(&mut clip.id, &mut seen_ids, &mut next_fresh) {
                    id_repairs += 1;
                }
                clip.length_ticks = clip.length_ticks.max(1);
                if clip.color.is_some_and(|c| c >= TRACK_COLOR_COUNT) {
                    clip.color = None;
                }
                clip.loop_length_ticks = clip.loop_length_ticks.filter(|&cycle| cycle > 0);
                let mut repaired = std::collections::HashMap::new();
                for note in &mut clip.notes {
                    let old = note.id;
                    if repair_unique_id(&mut note.id, &mut seen_ids, &mut next_fresh) {
                        id_repairs += 1;
                    }
                    repaired.insert(old, note.id);
                    note.pitch = note.pitch.min(127);
                    note.velocity = note.velocity.clamp(1, 127);
                    note.duration_ticks = note.duration_ticks.max(1);
                }
                for note in &mut clip.trimmed_notes {
                    if let Some(id) = repaired.remove(&note.id) {
                        note.id = id;
                    } else {
                        if repair_unique_id(&mut note.id, &mut seen_ids, &mut next_fresh) {
                            id_repairs += 1;
                        }
                    }
                    note.pitch = note.pitch.min(127);
                    note.velocity = note.velocity.clamp(1, 127);
                    note.duration_ticks = note.duration_ticks.max(1);
                }
                clip.control_events
                    .retain(|point| point.kind.is_persistable());
                for point in &mut clip.control_events {
                    if repair_unique_id(&mut point.id, &mut seen_ids, &mut next_fresh) {
                        id_repairs += 1;
                    }
                    point.value = point.kind.clamp_value(point.value);
                }
                clip.control_events
                    .sort_by_key(|point| (point.tick, point.kind.order_key()));
                // The active take is a mirror of the clip's own notes and
                // controls and shares their IDs by design; it is
                // overwritten from the clip below, so it must not go
                // through duplicate-ID repair (that would report every
                // valid take clip as corrupt and dirty it on each open).
                clip.active_take = clip.active_take.min(clip.takes.len().saturating_sub(1));
                let active = clip.active_take;
                for (take_idx, take) in clip.takes.iter_mut().enumerate() {
                    if take_idx == active {
                        continue;
                    }
                    for note in &mut take.notes {
                        if repair_unique_id(&mut note.id, &mut seen_ids, &mut next_fresh) {
                            id_repairs += 1;
                        }
                        note.pitch = note.pitch.min(127);
                        note.velocity = note.velocity.clamp(1, 127);
                        note.duration_ticks = note.duration_ticks.max(1);
                    }
                    take.control_events
                        .retain(|point| point.kind.is_persistable());
                    for point in &mut take.control_events {
                        if repair_unique_id(&mut point.id, &mut seen_ids, &mut next_fresh) {
                            id_repairs += 1;
                        }
                        point.value = point.kind.clamp_value(point.value);
                    }
                    take.control_events
                        .sort_by_key(|point| (point.tick, point.kind.order_key()));
                }
                if clip.takes.is_empty() {
                    clip.active_take = 0;
                } else {
                    // The clip's visible notes are authoritative (every edit
                    // path mutates them, not the takes): write them back into
                    // the active take so edits survive a save/reload instead
                    // of being overwritten by the stale take snapshot.
                    clip.takes[active].notes = clip.notes.clone();
                    clip.takes[active].control_events = clip.control_events.clone();
                }
            }
            for audio_clip in track.audio_clips.iter_mut().chain(&mut track.frozen) {
                if repair_unique_id(&mut audio_clip.id, &mut seen_ids, &mut next_fresh) {
                    id_repairs += 1;
                }
                audio_clip.length_ticks = audio_clip.length_ticks.max(1);
                audio_clip.pitch_semitones = audio_clip.pitch_semitones.clamp(-24, 24);
                audio_clip.detune_cents = if audio_clip.detune_cents.is_finite() {
                    audio_clip.detune_cents.clamp(-100.0, 100.0)
                } else {
                    0.0
                };
                if audio_clip.color.is_some_and(|c| c >= TRACK_COLOR_COUNT) {
                    audio_clip.color = None;
                }
                audio_clip.loop_length_ticks =
                    audio_clip.loop_length_ticks.filter(|&cycle| cycle > 0);
                audio_clip.source_window_secs = audio_clip
                    .source_window_secs
                    .filter(|s| s.is_finite() && *s > 0.0);
                // Canonical loop window is one cycle. Projects written
                // before that invariant (format < 2) could store the whole
                // arranged span for looped clips; detect that shape (window
                // matches the full span, not one cycle) and divide by
                // repetitions. A one-time migration: never second-guess
                // files written under the invariant.
                if loaded_format < 2
                    && audio_clip.looped
                    && let Some(duration) = audio_clip.source_window_secs
                {
                    let cycle = audio_clip.loop_cycle_ticks();
                    if cycle > 0 && audio_clip.length_ticks > cycle {
                        let reps = audio_clip.length_ticks as f64 / cycle as f64;
                        let cycle_secs = tempo
                            .tick_to_seconds(audio_clip.start_tick.saturating_add(cycle))
                            - tempo.tick_to_seconds(audio_clip.start_tick);
                        let total_secs = tempo.tick_to_seconds(audio_clip.end_tick())
                            - tempo.tick_to_seconds(audio_clip.start_tick);
                        if (duration - total_secs).abs() < 1e-6
                            && (duration - cycle_secs).abs() >= 1e-6
                            && reps > 1.0
                        {
                            audio_clip.source_window_secs = Some(duration / reps);
                        }
                    }
                }
                if audio_clip.follow_tempo && audio_clip.source_window_secs.is_none() {
                    audio_clip.source_window_secs = Some(audio_clip.source_duration_secs(&tempo));
                }
                audio_clip.offset_secs = sanitize_offset_secs(audio_clip.offset_secs);
                audio_clip.gain = sanitize_audio_clip_gain(audio_clip.gain);
                audio_clip.clamp_fades();
                audio_clip
                    .takes
                    .retain(|take| !take.file_path.trim().is_empty());
                for take in &mut audio_clip.takes {
                    take.offset_secs = sanitize_offset_secs(take.offset_secs);
                }
                if audio_clip.takes.is_empty() {
                    audio_clip.active_take = 0;
                } else {
                    // Clip fields are authoritative (trims/relinks edit them);
                    // mirror them into the active take rather than the reverse.
                    audio_clip.active_take = audio_clip.active_take.min(audio_clip.takes.len() - 1);
                    let active = audio_clip.active_take;
                    audio_clip.takes[active].file_path = audio_clip.file_path.clone();
                    audio_clip.takes[active].offset_secs = audio_clip.offset_secs;
                }
                // Warp markers are clip-relative pins into the *source file*:
                // validate them only after `offset_secs`/`source_window_secs`
                // are sanitized, against the resulting source window.
                let marker_window = if audio_clip.looped {
                    audio_clip.loop_cycle_ticks()
                } else {
                    audio_clip.length_ticks
                }
                .max(1);
                let source_start = audio_clip.offset_secs;
                let source_end = source_start + audio_clip.source_duration_secs(&tempo);
                audio_clip.warp_markers.retain(|m| {
                    m.source_secs.is_finite()
                        && m.source_secs > source_start
                        && m.source_secs < source_end
                        && m.offset_ticks < marker_window
                });
                audio_clip.warp_markers.sort_by_key(|m| m.offset_ticks);
                let mut last: Option<WarpMarker> = None;
                audio_clip.warp_markers.retain(|m| {
                    let keep = last.is_none_or(|prev| {
                        m.offset_ticks > prev.offset_ticks && m.source_secs > prev.source_secs
                    });
                    if keep {
                        last = Some(*m);
                    }
                    keep
                });
            }
            if track
                .clap_instrument
                .as_ref()
                .is_some_and(|c| !c.is_valid())
            {
                track.clap_instrument = None;
            }
            if let Some(legacy) = track.legacy_clap_effect.take() {
                track.clap_effects.insert(0, legacy);
            }
            track.clap_effects.retain(ClapPluginConfig::is_valid);
            track.clap_effects.truncate(MAX_TRACK_EFFECTS);
            let effects = track.clap_effects.len();
            let has_instrument = track.clap_instrument.is_some();
            let instrument_uid = track.clap_instrument.as_ref().map(|cfg| cfg.uid);
            let effect_uids: Vec<u64> = track.clap_effects.iter().map(|cfg| cfg.uid).collect();
            let param_lanes_before = track.param_automation.len();
            let mut seen = Vec::new();
            track.param_automation.retain(|p| {
                let slot_exists = if p.plugin_uid != 0 {
                    true
                } else if p.slot == 0 {
                    has_instrument
                } else {
                    usize::from(p.slot) <= effects
                };
                let uid_exists = p.plugin_uid == 0
                    || instrument_uid == Some(p.plugin_uid)
                    || effect_uids.contains(&p.plugin_uid);
                let key = (p.slot, p.param_id);
                let keep = slot_exists
                    && uid_exists
                    && p.min.is_finite()
                    && p.max.is_finite()
                    && p.max >= p.min
                    && !seen.contains(&key);
                if keep {
                    seen.push(key);
                }
                keep
            });
            track.param_automation.truncate(MAX_PARAM_LANES);
            orphan_param_lanes += param_lanes_before - track.param_automation.len();
            for param in &mut track.param_automation {
                param.lane.sanitize(0.0..=1.0);
            }
            if track.is_frozen() {
                track.armed = false;
            }
            if track.is_return() {
                // Returns take their input from sends only.
                track.clips.clear();
                track.audio_clips.clear();
                track.frozen = None;
                track.clap_instrument = None;
                track.armed = false;
                track.sends.clear();
                track.send_automation.clear();
            }
            if track.is_group() {
                // Groups sum member outputs; they carry no clips of their own
                // (inserts and sends stay).
                track.clips.clear();
                track.audio_clips.clear();
                track.frozen = None;
                track.clap_instrument = None;
                track.armed = false;
            }
        }
        // Keep the first MAX_RETURNS returns, and only sends that point at one of them.
        let mut returns = 0;
        for track in &mut self.tracks {
            if track.is_return() {
                returns += 1;
                if returns > MAX_RETURNS {
                    track.kind = TrackKind::Instrument;
                }
            }
        }
        // Keep the first MAX_GROUPS groups; extras become plain instruments.
        let mut groups = 0;
        for track in &mut self.tracks {
            if track.is_group() {
                groups += 1;
                if groups > MAX_GROUPS {
                    track.kind = TrackKind::Instrument;
                }
            }
        }
        // Output buses point at a surviving group or return. Nesting is
        // allowed; self-links and cycles are cleared (a loaded file must not
        // feed audio back into itself).
        let bus_ids: Vec<u64> = self
            .tracks
            .iter()
            .filter(|t| t.is_group() || t.is_return())
            .map(|t| t.id)
            .collect();
        let group_ids: Vec<u64> = self
            .tracks
            .iter()
            .filter(|t| t.is_group())
            .map(|t| t.id)
            .collect();
        let all_ids: Vec<u64> = self.tracks.iter().map(|t| t.id).collect();
        let edges: Vec<(u64, Option<u64>, Vec<u64>)> = self
            .tracks
            .iter()
            .map(|t| {
                let lane_enabled = |return_id: u64| {
                    t.send_automation
                        .iter()
                        .any(|lane| lane.return_id == return_id && lane.lane.enabled)
                };
                let mut sends: Vec<u64> = t
                    .sends
                    .iter()
                    .filter(|send| send.level > 0.0 || lane_enabled(send.return_id))
                    .map(|send| send.return_id)
                    .collect();
                sends.extend(
                    t.send_automation
                        .iter()
                        .filter(|lane| {
                            lane.lane.enabled
                                && !t.sends.iter().any(|send| send.return_id == lane.return_id)
                        })
                        .map(|lane| lane.return_id),
                );
                (t.id, t.output_bus, sends)
            })
            .collect();
        let reaches = |edges: &[(u64, Option<u64>, Vec<u64>)], from: u64, target: u64| {
            let mut stack = vec![from];
            let mut seen: Vec<u64> = Vec::new();
            while let Some(id) = stack.pop() {
                if id == target {
                    return true;
                }
                // Shared downstream nodes must not be re-explored: a valid
                // diamond graph would otherwise be mistaken for a cycle.
                if seen.contains(&id) {
                    continue;
                }
                seen.push(id);
                if let Some((_, bus, sends)) = edges.iter().find(|(edge, _, _)| *edge == id) {
                    if let Some(bus) = bus {
                        stack.push(*bus);
                    }
                    stack.extend(sends);
                }
            }
            false
        };
        let mut edges = edges;
        for track in &mut self.tracks {
            let track = &mut **track;
            let instrument = !track.is_group() && !track.is_return();
            let invalid = track.output_bus.is_some_and(|id| {
                id == track.id
                    || !bus_ids.contains(&id)
                    || reaches(&edges, id, track.id)
                    // Instruments feed groups; returns are fed by sends.
                    || (instrument && !group_ids.contains(&id))
            });
            if invalid {
                invalid_output_buses += 1;
                track.output_bus = None;
                // Keep the edge snapshot current so clearing one node of a
                // hand-edited A <-> B cycle does not also clear the other.
                if let Some(edge) = edges.iter_mut().find(|edge| edge.0 == track.id) {
                    edge.1 = None;
                }
            }
        }
        for track in &mut self.tracks {
            let track = &mut **track;
            // Sidechain sources must be other existing tracks.
            let own_id = track.id;
            let clear_invalid = |cfg: &mut ClapPluginConfig| {
                if cfg
                    .sidechain_track_id
                    .is_some_and(|id| id == own_id || !all_ids.contains(&id))
                {
                    cfg.sidechain_track_id = None;
                }
            };
            if let Some(cfg) = &mut track.clap_instrument {
                clear_invalid(cfg);
            }
            for cfg in &mut track.clap_effects {
                clear_invalid(cfg);
            }
            // Env followers of a deleted track keep their (now dangling)
            // source id: the engine reads a missing source as silence.
            // Clearing to `None` would silently switch the follower to
            // self-following.
        }
        for cfg in &mut self.master_effects {
            if cfg
                .sidechain_track_id
                .is_some_and(|id| !all_ids.contains(&id))
            {
                cfg.sidechain_track_id = None;
            }
        }
        let return_ids: Vec<u64> = self
            .tracks
            .iter()
            .filter(|t| t.is_return())
            .map(|t| t.id)
            .collect();
        // MIDI Learn mappings are sanitized last, once track IDs, plug-ins,
        // modulators, and returns are final: validating earlier would check
        // shapes that later shrink (or IDs that later get reassigned).
        for mapping in &mut self.midi_mappings {
            mapping.source.channel = mapping.source.channel.min(15);
            match &mut mapping.source.kind {
                MidiLearnSourceKind::Cc(cc) | MidiLearnSourceKind::Note(cc) => {
                    *cc = (*cc).min(127);
                }
            }
            if !mapping.min.is_finite() {
                mapping.min = 0.0;
            }
            if !mapping.max.is_finite() {
                mapping.max = 1.0;
            }
            mapping.min = mapping.min.clamp(0.0, 1.0);
            mapping.max = mapping.max.clamp(0.0, 1.0);
            if mapping.max < mapping.min {
                std::mem::swap(&mut mapping.min, &mut mapping.max);
            }
        }
        let mut seen_sources = Vec::new();
        self.midi_mappings.retain(|mapping| {
            let keep = !seen_sources.contains(&mapping.source);
            seen_sources.push(mapping.source);
            keep
        });
        self.midi_mappings.truncate(MAX_MIDI_MAPPINGS);
        let track_shapes: Vec<(u64, bool, usize, usize, Vec<u64>)> = self
            .tracks
            .iter()
            .map(|track| {
                (
                    track.id,
                    track.clap_instrument.is_some(),
                    track.clap_effects.len(),
                    track.modulators.len(),
                    std::iter::once(track.clap_instrument.as_ref().map(|cfg| cfg.uid))
                        .chain(track.clap_effects.iter().map(|cfg| Some(cfg.uid)))
                        .flatten()
                        .collect(),
                )
            })
            .collect();
        let master_effect_count = self.master_effects.len();
        self.midi_mappings.retain(|mapping| {
            // Master-rack parameters: slot n = master insert n - 1 (the
            // master bus is not a track, so it has no entry below).
            if let MidiLearnTarget::ClapParam {
                track_id: MASTER_BUS_ID,
                slot,
                plugin_uid,
                ..
            } = mapping.target
            {
                return if plugin_uid != 0 {
                    master_effect_uids.contains(&plugin_uid)
                } else {
                    (1..=master_effect_count).contains(&usize::from(slot))
                };
            }
            let Some(track_id) = midi_target_track_id(&mapping.target) else {
                return true;
            };
            let Some(&(_, has_instrument, effects, modulators, ref chain_uids)) =
                track_shapes.iter().find(|(id, ..)| *id == track_id)
            else {
                return false;
            };
            match &mapping.target {
                MidiLearnTarget::TrackSend { return_id, .. } => return_ids.contains(return_id),
                MidiLearnTarget::TrackMacro { mod_index, .. } => {
                    usize::from(*mod_index) < modulators
                }
                MidiLearnTarget::ClapParam {
                    slot, plugin_uid, ..
                } => {
                    if *plugin_uid != 0 {
                        chain_uids.contains(plugin_uid)
                    } else if *slot == 0 {
                        has_instrument
                    } else {
                        usize::from(*slot) <= effects
                    }
                }
                _ => true,
            }
        });
        for track in &mut self.tracks {
            let sends_before = track.sends.len();
            let mut seen = Vec::new();
            track.sends.retain(|send| {
                let keep = return_ids.contains(&send.return_id) && !seen.contains(&send.return_id);
                seen.push(send.return_id);
                keep
            });
            missing_send_targets += sends_before - track.sends.len();
            for send in &mut track.sends {
                send.level = if send.level.is_finite() {
                    send.level.clamp(0.0, 1.0)
                } else {
                    0.0
                };
            }
            let auto_before = track.send_automation.len();
            let mut seen = Vec::new();
            track.send_automation.retain(|lane| {
                let keep = return_ids.contains(&lane.return_id) && !seen.contains(&lane.return_id);
                seen.push(lane.return_id);
                keep
            });
            track.send_automation.truncate(MAX_RETURNS);
            missing_send_targets += auto_before - track.send_automation.len();
            for auto in &mut track.send_automation {
                auto.lane.sanitize(0.0..=1.0);
            }
        }

        for marker in &mut self.markers {
            if repair_unique_id(&mut marker.id, &mut seen_ids, &mut next_fresh) {
                id_repairs += 1;
            }
            if marker.name.trim().is_empty() {
                marker.name = "Marker".into();
            }
        }
        self.markers.sort_by_key(|m| m.tick);
        if id_repairs > 0 {
            notes.push(format!(
                "reassigned {id_repairs} zero/duplicate entity ID(s)"
            ));
        }
        if orphan_param_lanes > 0 {
            notes.push(format!(
                "stripped {orphan_param_lanes} orphan param automation lane(s)"
            ));
        }
        if truncated_mod_targets > 0 {
            notes.push(format!(
                "truncated {truncated_mod_targets} excess modulator target(s)"
            ));
        }
        if invalid_output_buses > 0 {
            notes.push(format!(
                "cleared {invalid_output_buses} invalid output bus assignment(s)"
            ));
        }
        if missing_send_targets > 0 {
            notes.push(format!(
                "stripped {missing_send_targets} send(s) to missing returns"
            ));
        }
        self.ensure_valid_next_id();
        // Older files have no plug-in uids: assign them and bind every lane,
        // modulator target and MIDI mapping to the plug-in at its slot.
        self.normalize_derived_state();
        // Format 3: legacy master Delay/Reverb switches become rack plug-ins.
        // Inserted after references are bound (so existing inserts keep
        // their automation), then normalized for uids and slots.
        if let Some(note) = self.migrate_master_builtin_fx() {
            notes.push(note);
            self.normalize_plugin_refs();
        }
        (self, notes)
    }

    /// Replaces every non-finite float in the project with a finite
    /// fallback. `serde_json` serializes NaN/infinity as `null`, which
    /// fails to deserialize back into `f32`/`f64` fields — one corrupt
    /// volume or param lane would brick the whole saved project (and any
    /// recovery snapshot). Idempotent; safe to call before serializing.
    /// Returns how many non-finite floats were replaced.
    pub fn sanitize_floats_for_save(&mut self) -> usize {
        fn finite32(value: &mut f32, fallback: f32) -> bool {
            if !value.is_finite() {
                *value = fallback;
                true
            } else {
                false
            }
        }
        fn finite64(value: &mut f64, fallback: f64) -> bool {
            if !value.is_finite() {
                *value = fallback;
                true
            } else {
                false
            }
        }
        fn sanitize_lane(lane: &mut AutomationLane) -> usize {
            let mut repaired = 0usize;
            for point in &mut lane.points {
                repaired += usize::from(finite32(&mut point.value, 0.0));
                repaired += usize::from(finite32(&mut point.curve, 0.0));
            }
            repaired
        }
        fn sanitize_audio_clip(clip: &mut AudioClip) -> usize {
            let mut repaired = usize::from(finite64(&mut clip.offset_secs, 0.0));
            repaired += usize::from(finite32(&mut clip.gain, 1.0));
            repaired += usize::from(finite32(&mut clip.detune_cents, 0.0));
            clip.pitch_semitones = clip.pitch_semitones.clamp(-24, 24);
            clip.detune_cents = clip.detune_cents.clamp(-100.0, 100.0);
            if clip
                .source_window_secs
                .is_some_and(|secs| !secs.is_finite())
            {
                clip.source_window_secs = None;
                repaired += 1;
            }
            for marker in &mut clip.warp_markers {
                repaired += usize::from(finite64(&mut marker.source_secs, clip.offset_secs));
            }
            for take in &mut clip.takes {
                repaired += usize::from(finite64(&mut take.offset_secs, 0.0));
            }
            repaired
        }
        let mut repaired = 0usize;

        if !self.transport.bpm.is_finite() {
            self.transport.bpm = DEFAULT_BPM;
            repaired += 1;
        }
        for point in &mut self.tempo_points {
            repaired += finite64(&mut point.bpm, DEFAULT_BPM) as usize;
        }
        repaired += finite32(&mut self.master_volume, default_master_volume()) as usize;
        repaired += sanitize_lane(&mut self.master_volume_automation);
        for param in &mut self.master_param_automation {
            repaired += finite64(&mut param.min, 0.0) as usize;
            if !param.max.is_finite() {
                param.max = param.min + 1.0;
                repaired += 1;
            }
            repaired += sanitize_lane(&mut param.lane);
        }
        repaired += [
            self.master_delay.time_ms,
            self.master_delay.feedback,
            self.master_delay.mix,
            self.master_reverb.size,
            self.master_reverb.damping,
            self.master_reverb.mix,
        ]
        .iter()
        .filter(|value| !value.is_finite())
        .count();
        self.master_delay = self.master_delay.sanitized();
        self.master_reverb = self.master_reverb.sanitized();
        for track in &mut self.tracks {
            repaired += finite32(&mut track.volume, 0.8) as usize;
            repaired += finite32(&mut track.pan, 0.0) as usize;
            repaired += finite32(&mut track.input_trim_db, 0.0) as usize;
            repaired += finite32(&mut track.stereo_width, 1.0) as usize;
            repaired += finite32(&mut track.patch.gain, 0.25) as usize;
            repaired += [
                track.patch.adsr.attack_secs,
                track.patch.adsr.decay_secs,
                track.patch.adsr.sustain_level,
                track.patch.adsr.release_secs,
                track.filter.cutoff_hz,
                track.filter.resonance,
            ]
            .iter()
            .filter(|value| !value.is_finite())
            .count();
            track.patch.adsr = track.patch.adsr.sanitized();
            track.filter = track.filter.sanitized();
            for send in &mut track.sends {
                repaired += finite32(&mut send.level, 0.0) as usize;
            }
            repaired += sanitize_lane(&mut track.volume_automation);
            repaired += sanitize_lane(&mut track.pan_automation);
            for lane in &mut track.send_automation {
                repaired += sanitize_lane(&mut lane.lane);
            }
            for lane in &mut track.param_automation {
                repaired += finite64(&mut lane.min, 0.0) as usize;
                if !lane.max.is_finite() {
                    lane.max = lane.min + 1.0;
                    repaired += 1;
                }
                repaired += sanitize_lane(&mut lane.lane);
            }
            for modulator in &mut track.modulators {
                match &mut modulator.source {
                    ModSource::Lfo {
                        rate_hz,
                        sync_beats,
                        phase,
                        ..
                    } => {
                        repaired += finite32(rate_hz, 1.0) as usize;
                        repaired += finite32(phase, 0.0) as usize;
                        if sync_beats.is_some_and(|beats| !beats.is_finite()) {
                            *sync_beats = None;
                            repaired += 1;
                        }
                    }
                    ModSource::EnvFollower {
                        attack_ms,
                        release_ms,
                        ..
                    } => {
                        repaired += finite32(attack_ms, 10.0) as usize;
                        repaired += finite32(release_ms, 100.0) as usize;
                    }
                    ModSource::Macro { value } => repaired += finite32(value, 0.0) as usize,
                }
                for target in &mut modulator.targets {
                    repaired += finite32(&mut target.depth, 0.0) as usize;
                }
            }
            for cfg in &mut track.note_fx {
                match cfg {
                    NoteFxConfig::Arpeggiator { gate, .. } => {
                        repaired += finite32(gate, 0.5) as usize
                    }
                    NoteFxConfig::NoteChance { probability, .. } => {
                        repaired += finite32(probability, 1.0) as usize
                    }
                    NoteFxConfig::Chord { .. } | NoteFxConfig::ScaleEnforcer { .. } => {}
                }
            }
            for clip in &mut track.audio_clips {
                repaired += sanitize_audio_clip(clip);
            }
            if let Some(frozen) = &mut track.frozen {
                repaired += sanitize_audio_clip(frozen);
            }
        }
        for mapping in &mut self.midi_mappings {
            repaired += finite32(&mut mapping.min, 0.0) as usize;
            repaired += finite32(&mut mapping.max, 1.0) as usize;
        }
        repaired
    }

    /// Serializes this project to pretty-printed JSON. A sanitized clone
    /// is serialized so non-finite floats can never be written as `null`
    /// (which the loader would reject, bricking the project).
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        let mut sanitized = self.clone();
        sanitized.sanitize_floats_for_save();
        sanitized.format_version = CURRENT_FORMAT_VERSION;
        serde_json::to_string_pretty(&sanitized)
    }

    /// Estimates expanded loop note/control/audio-schedule sizes without
    /// allocating them. Rejects projects whose tiling would hang or exhaust
    /// memory when the sequence or audio schedule is prepared.
    pub fn validate_loop_budgets(&self) -> Result<(), String> {
        let mut note_events: u128 = 0;
        let mut control_events: u128 = 0;
        let mut audio_entries: u128 = 0;
        let max_iterations = u128::from(MAX_LOOP_ITERATIONS_PER_CLIP);

        for track in &self.tracks {
            if !track.is_frozen() {
                for clip in &track.clips {
                    if clip.length_ticks == 0 || clip.muted {
                        continue;
                    }
                    let cycle = if clip.looped {
                        clip.loop_cycle_ticks()
                    } else {
                        clip.length_ticks.max(1)
                    };
                    let iterations: u128 = if clip.looped {
                        u128::from(clip.length_ticks.div_ceil(cycle).max(1))
                    } else {
                        1
                    };
                    if iterations > max_iterations {
                        return Err(format!(
                            "looped MIDI clip on track {} expands to {iterations} repetitions (max {MAX_LOOP_ITERATIONS_PER_CLIP})",
                            track.id
                        ));
                    }
                    let (notes_in_cycle, controls_in_cycle) = clip.cycle_event_counts(cycle);
                    let (notes_in_cycle, controls_in_cycle) =
                        (u128::from(notes_in_cycle), u128::from(controls_in_cycle));
                    note_events = note_events.saturating_add(
                        notes_in_cycle.saturating_mul(iterations).saturating_mul(2),
                    );
                    if note_events > MAX_COMPILED_NOTE_EVENTS as u128 {
                        return Err(format!(
                            "project expands to more than {MAX_COMPILED_NOTE_EVENTS} compiled note events"
                        ));
                    }
                    control_events =
                        control_events.saturating_add(controls_in_cycle.saturating_mul(iterations));
                    if control_events > MAX_COMPILED_CONTROL_EVENTS as u128 {
                        return Err(format!(
                            "project expands to more than {MAX_COMPILED_CONTROL_EVENTS} compiled control events"
                        ));
                    }
                }
            }

            for clip in track.playback_audio_clips() {
                if clip.length_ticks == 0 || clip.muted {
                    continue;
                }
                let cycle = clip.loop_cycle_ticks();
                let iterations: u128 = if clip.looped {
                    u128::from(clip.length_ticks.div_ceil(cycle).max(1))
                } else {
                    1
                };
                if iterations > max_iterations {
                    return Err(format!(
                        "looped audio clip on track {} expands to {iterations} repetitions (max {MAX_LOOP_ITERATIONS_PER_CLIP})",
                        track.id
                    ));
                }
                audio_entries = audio_entries.saturating_add(iterations);
                if audio_entries > MAX_SCHEDULED_AUDIO_CLIPS as u128 {
                    return Err(format!(
                        "project expands to more than {MAX_SCHEDULED_AUDIO_CLIPS} scheduled audio clips"
                    ));
                }
            }
        }
        Ok(())
    }

    /// Compiled note events (on + off) one note of `clip` costs: two per
    /// loop repetition, the same accounting as
    /// [`Self::validate_loop_budgets`]. `0` for clips that compile to nothing
    /// (muted or empty).
    fn note_event_multiplier(clip: &Clip) -> u128 {
        if clip.length_ticks == 0 || clip.muted {
            return 0;
        }
        let iterations = if clip.looped {
            u128::from(clip.length_ticks.div_ceil(clip.loop_cycle_ticks()).max(1))
        } else {
            1
        };
        iterations * 2
    }

    /// Compiled note events of one track (frozen tracks compile nothing).
    fn track_note_events(track: &Track) -> u128 {
        if track.is_frozen() {
            return 0;
        }
        track
            .clips
            .iter()
            .map(|clip| {
                let cycle = if clip.looped {
                    clip.loop_cycle_ticks()
                } else {
                    clip.length_ticks.max(1)
                };
                let (notes, _) = clip.cycle_event_counts(cycle);
                u128::from(notes).saturating_mul(Self::note_event_multiplier(clip))
            })
            .fold(0, u128::saturating_add)
    }

    /// Compiled note events the whole project produces today.
    #[must_use]
    pub fn compiled_note_events(&self) -> u128 {
        self.tracks
            .iter()
            .map(|t| Self::track_note_events(t))
            .fold(0, u128::saturating_add)
    }

    /// Whether adding `extra` compiled note events keeps the project within
    /// [`MAX_COMPILED_NOTE_EVENTS`]. Growth operations check this *before*
    /// allocating anything, so an oversized request never builds (or
    /// half-applies) its result. A project already over budget cannot grow
    /// further but stays editable otherwise.
    #[must_use]
    pub fn note_events_fit(&self, extra: u128) -> bool {
        extra == 0
            || self.compiled_note_events().saturating_add(extra) <= MAX_COMPILED_NOTE_EVENTS as u128
    }

    /// Budget check for an edit that turned `before` into `self`: `Err`
    /// when this edit pushed a project that was saveable past the
    /// playback/save budgets ([`Self::validate_loop_budgets`]). An edit
    /// on a project that was already over budget is not blamed (so the
    /// user can still delete material to get back under it). Editors
    /// reject such an edit as a whole instead of committing a project
    /// that can no longer be saved.
    pub fn edit_budget_error(&self, before: &Self) -> Result<(), String> {
        match self.validate_loop_budgets() {
            Ok(()) => Ok(()),
            Err(err) if before.validate_loop_budgets().is_ok() => Err(err),
            Err(_) => Ok(()),
        }
    }

    /// Longest looped length for one MIDI clip that keeps the project-wide
    /// compiled note/control totals (see [`Self::validate_loop_budgets`])
    /// within budget, given the clip's per-cycle note/control counts.
    /// Minimizes the per-clip iteration cap and the remaining project
    /// budget over every other clip; at least one iteration is always
    /// allowed (a looped clip of length >= 1 expands to one cycle).
    fn midi_loop_length_cap(&self, track_id: u64, clip: &Clip) -> u64 {
        let clip_id = clip.id;
        let cycle = clip.loop_cycle_ticks();
        let (notes_in_cycle, controls_in_cycle) = clip.cycle_event_counts(cycle);
        let mut other_notes: u128 = 0;
        let mut other_controls: u128 = 0;
        for track in &self.tracks {
            if track.is_frozen() {
                continue;
            }
            for clip in &track.clips {
                if (track.id == track_id && clip.id == clip_id)
                    || clip.length_ticks == 0
                    || clip.muted
                {
                    continue;
                }
                let other_cycle = if clip.looped {
                    clip.loop_cycle_ticks()
                } else {
                    clip.length_ticks.max(1)
                };
                let iterations: u128 = if clip.looped {
                    u128::from(clip.length_ticks.div_ceil(other_cycle).max(1))
                } else {
                    1
                };
                let (notes, controls) = clip.cycle_event_counts(other_cycle);
                other_notes = other_notes.saturating_add(u128::from(notes) * iterations * 2);
                other_controls = other_controls.saturating_add(u128::from(controls) * iterations);
            }
        }
        let mut max_iterations = u128::from(MAX_LOOP_ITERATIONS_PER_CLIP);
        let per_cycle_notes = u128::from(notes_in_cycle) * 2;
        if let Some(allowed) = (MAX_COMPILED_NOTE_EVENTS as u128)
            .saturating_sub(other_notes)
            .checked_div(per_cycle_notes)
        {
            max_iterations = max_iterations.min(allowed);
        }
        let per_cycle_controls = u128::from(controls_in_cycle);
        if let Some(allowed) = (MAX_COMPILED_CONTROL_EVENTS as u128)
            .saturating_sub(other_controls)
            .checked_div(per_cycle_controls)
        {
            max_iterations = max_iterations.min(allowed);
        }
        cycle
            .max(1)
            .saturating_mul(max_iterations.max(1).min(u128::from(u64::MAX)) as u64)
    }

    /// Longest looped length for one audio clip that keeps the project-wide
    /// scheduled-audio total (see [`Self::validate_loop_budgets`]) within
    /// budget. Minimizes the per-clip iteration cap and the remaining
    /// project budget over every other clip; at least one iteration is
    /// always allowed.
    fn audio_loop_length_cap(&self, track_id: u64, clip_id: u64, cycle: u64) -> u64 {
        let mut other_entries: u128 = 0;
        for track in &self.tracks {
            for clip in track.playback_audio_clips() {
                if (track.id == track_id && clip.id == clip_id)
                    || clip.length_ticks == 0
                    || clip.muted
                {
                    continue;
                }
                let iterations: u128 = if clip.looped {
                    u128::from(clip.length_ticks.div_ceil(clip.loop_cycle_ticks()).max(1))
                } else {
                    1
                };
                other_entries = other_entries.saturating_add(iterations);
            }
        }
        let remaining = (MAX_SCHEDULED_AUDIO_CLIPS as u128).saturating_sub(other_entries);
        let max_iterations = u128::from(MAX_LOOP_ITERATIONS_PER_CLIP)
            .min(remaining)
            .max(1);
        cycle
            .max(1)
            .saturating_mul(max_iterations.min(u128::from(u64::MAX)) as u64)
    }

    /// Converts song-absolute warp marker ticks (format < 2) to
    /// clip-relative offsets. Markers before their clip's start (invalid in
    /// the old format too) are dropped.
    fn migrate_warp_markers_to_clip_relative(&mut self) {
        for track in &mut self.tracks {
            if track
                .audio_clips
                .iter()
                .chain(&track.frozen)
                .all(|c| c.warp_markers.is_empty())
            {
                continue;
            }
            let track = &mut **track;
            for clip in track.audio_clips.iter_mut().chain(track.frozen.iter_mut()) {
                let start = clip.start_tick;
                clip.warp_markers.retain_mut(|marker| {
                    match marker.offset_ticks.checked_sub(start) {
                        Some(offset) => {
                            marker.offset_ticks = offset;
                            true
                        }
                        None => false,
                    }
                });
            }
        }
    }

    /// Parses a project from JSON and sanitizes all fields, IDs, and playback state.
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        Ok(Self::from_json_with_report(json)?.0)
    }

    /// Like [`Self::from_json`], but also returns the repair notes
    /// collected while sanitizing (empty for a clean load; a silent
    /// legacy `format_version` 0 upgrade is not a repair). Files with a
    /// `format_version` newer than [`CURRENT_FORMAT_VERSION`] are
    /// rejected so they cannot be silently downgraded on re-save.
    pub fn from_json_with_report(json: &str) -> Result<(Self, Vec<String>), serde_json::Error> {
        let parsed: Self = serde_json::from_str(json)?;
        if parsed.format_version > CURRENT_FORMAT_VERSION {
            return Err(<serde_json::Error as serde::de::Error>::custom(format!(
                "project file requires a newer version of OverDAW                  (format_version {}, current {})",
                parsed.format_version, CURRENT_FORMAT_VERSION
            )));
        }
        let (sanitized, notes) = parsed.sanitized_with_report();
        // Playback budgets are deliberately NOT enforced here: an
        // over-budget project must load so it can be repaired (safe-mode
        // editing). The UI refuses to prepare playback for it instead
        // (see `validate_loop_budgets` callers in daw-ui).
        Ok((sanitized, notes))
    }

    /// Writes pretty-printed JSON to `path`.
    pub fn save_to_file(&self, path: &Path) -> std::io::Result<()> {
        self.save_to_file_with_overwrite(path, true)
    }

    /// Publishes a complete project file, optionally requiring a new destination.
    pub fn save_to_file_with_overwrite(&self, path: &Path, overwrite: bool) -> std::io::Result<()> {
        // Playback budgets are not a serialization gate: an over-budget
        // project (e.g. one kept after recording) must remain saveable so
        // the work is never forced into deletion. Playback preparation is
        // where the budgets are enforced.
        let json = self
            .to_json_pretty()
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        crate::file_io::write_atomically(path, json.as_bytes(), overwrite)
    }

    /// Reads and sanitizes a saved project file from `path`.
    pub fn load_from_file(path: &Path) -> std::io::Result<Self> {
        Ok(Self::load_from_file_with_report(path)?.0)
    }

    /// Like [`Self::load_from_file`], but also returns repair notes.
    pub fn load_from_file_with_report(path: &Path) -> std::io::Result<(Self, Vec<String>)> {
        let json = std::fs::read_to_string(path)?;
        Self::from_json_with_report(&json)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    /// Allocates a globally unique positive identifier within this project.
    pub fn allocate_id(&mut self) -> u64 {
        let id = self.next_id.max(1);
        self.next_id = id.saturating_add(1);
        id
    }

    /// Builds a ready-to-play 4-bar demo project (15,360 ticks at 960 PPQ).
    #[must_use]
    pub fn demo_4bar() -> Self {
        let sig = TimeSignature::FOUR_FOUR;
        let bar_ticks = sig.ticks_per_bar();
        let beat = u64::from(PPQ);
        let eighth = beat / 2;
        let total_ticks = 4 * bar_ticks;

        // Four-bar progression: Cm -> Ab -> Eb -> G (bass + warm pad + arp pulse).
        let bar_roots_and_triads: [(u8, [u8; 3]); 4] = [
            (48, [60, 63, 67]), // C3 bass, C4-Eb4-G4
            (44, [56, 60, 63]), // Ab2 bass, Ab3-C4-Eb4
            (51, [58, 63, 67]), // Eb3 bass, Bb3-Eb4-G4
            (43, [55, 59, 62]), // G2 bass, G3-B3-D4
        ];

        let mut next_id = 1_u64;
        let mut alloc = || {
            let id = next_id;
            next_id += 1;
            id
        };

        let track_id = alloc();
        let clip_id = alloc();
        let mut notes = Vec::new();

        for (bar_idx, (bass, triad)) in bar_roots_and_triads.iter().enumerate() {
            let bar_start = (bar_idx as u64) * bar_ticks;

            // Root bass pulse on beats 1 and 3.
            notes.push(MidiNote {
                id: alloc(),
                pitch: *bass,
                velocity: 108,
                start_tick: bar_start,
                duration_ticks: beat * 2 - 40,
            });

            notes.push(MidiNote {
                id: alloc(),
                pitch: *bass,
                velocity: 96,
                start_tick: bar_start + beat * 2,
                duration_ticks: beat * 2 - 40,
            });

            // Arpeggiated 8th-note chord figure across all 8 eighth-notes of each bar.
            // Note the final note in bar 4 ends exactly on `total_ticks` to exercise
            // sample-accurate loop-end NoteOff handling.
            for step in 0..8_u64 {
                let pitch = match step % 4 {
                    0 => triad[0],
                    1 => triad[1],
                    2 => triad[2],
                    _ => triad[1] + 12,
                };
                let start_tick = bar_start + step * eighth;
                let duration_ticks = if bar_idx == 3 && step == 7 {
                    total_ticks - start_tick
                } else {
                    eighth - 60
                };
                notes.push(MidiNote {
                    id: alloc(),
                    pitch,
                    velocity: if step % 2 == 0 { 92 } else { 76 },
                    start_tick,
                    duration_ticks,
                });
            }
        }

        let clip = Clip {
            trimmed_notes: Vec::new(),
            offset_ticks: 0,
            id: clip_id,
            name: "4-Bar Synth Groove".to_owned(),
            start_tick: 0,
            length_ticks: total_ticks,
            notes,
            control_events: Vec::new(),
            looped: false,
            loop_length_ticks: None,
            takes: Vec::new(),
            active_take: 0,
            muted: false,
            color: None,
        };

        let track = Track {
            id: track_id,
            name: "Lead Synth".to_owned(),
            volume: 0.8,
            pan: 0.0,
            muted: false,
            solo: false,
            armed: true,
            monitor_input: true,
            patch: SynthPatch::default(),
            filter: FilterParams::default(),
            clips: vec![clip],
            audio_clips: Vec::new(),
            frozen: None,
            clap_instrument: None,
            clap_effects: Vec::new(),
            legacy_clap_effect: None,
            kind: TrackKind::Instrument,
            output_bus: None,
            sends: Vec::new(),
            send_automation: Vec::new(),
            color: Some(0),
            volume_automation: AutomationLane::default(),
            pan_automation: AutomationLane::default(),
            param_automation: Vec::new(),
            input_trim_db: 0.0,
            phase_invert: false,
            stereo_width: 1.0,
            modulators: Vec::new(),
            note_fx: Vec::new(),
            midi_input_port: None,
            midi_input_channel: None,
            midi_output_port: None,
            midi_output_channel: 0,
            input_source: TrackInputSource::Midi,
        };

        Self {
            name: "OverDAW Starter".to_owned(),
            format_version: CURRENT_FORMAT_VERSION,
            transport: TransportState {
                playing: false,
                bpm: DEFAULT_BPM,
                loop_region: LoopRegion::bars(0, 4, sig, true),
                punch_region: crate::time::PunchRegion::default(),
                time_signature: sig,
                playhead_tick: 0,
            },
            tracks: vec![track.into()],
            tempo_points: Vec::new(),
            next_id,
            master_volume: default_master_volume(),
            master_delay: MasterDelayParams::default(),
            master_reverb: MasterReverbParams::default(),
            master_effects: Vec::new(),
            markers: Vec::new(),
            master_mono: false,
            master_volume_automation: AutomationLane::default(),
            master_param_automation: Vec::new(),
            midi_mappings: Vec::new(),
        }
    }

    /// Looks up a track by ID.
    #[must_use]
    pub fn track(&self, track_id: u64) -> Option<&Track> {
        self.tracks.iter().find(|t| t.id == track_id).map(|t| &**t)
    }

    /// Looks up a mutable track by ID.
    pub fn track_mut(&mut self, track_id: u64) -> Option<&mut Track> {
        self.tracks
            .iter_mut()
            .find(|t| t.id == track_id)
            .map(|t| &mut **t)
    }

    /// Looks up a clip by `(track_id, clip_id)`.
    #[must_use]
    pub fn clip(&self, track_id: u64, clip_id: u64) -> Option<&Clip> {
        self.track(track_id)?.clips.iter().find(|c| c.id == clip_id)
    }

    /// Looks up a mutable clip by `(track_id, clip_id)`.
    pub fn clip_mut(&mut self, track_id: u64, clip_id: u64) -> Option<&mut Clip> {
        self.track_mut(track_id)
            .filter(|t| !t.is_frozen())?
            .clips
            .iter_mut()
            .find(|c| c.id == clip_id)
    }

    /// Left-trims MIDI clip `(track_id, clip_id)` to `next`, allocating
    /// materialised loop-repeat IDs from the project counter so they stay
    /// globally unique (a clip-local counter could mint IDs already used by
    /// another track).
    pub fn trim_clip_left(&mut self, track_id: u64, clip_id: u64, next: u64) -> bool {
        let Some(track) = self
            .tracks
            .iter_mut()
            .find(|t| t.id == track_id && !t.is_frozen())
        else {
            return false;
        };
        let Some(clip) = track.clips.iter_mut().find(|c| c.id == clip_id) else {
            return false;
        };
        let next_id = &mut self.next_id;
        clip.trim_left_with(next, &mut || {
            let id = (*next_id).max(1);
            *next_id = id.saturating_add(1);
            id
        });
        true
    }

    /// Appends a new instrument track and returns its unique ID.
    pub fn add_track(&mut self, name: impl Into<String>) -> Option<u64> {
        if self.tracks.len() >= MAX_TRACKS {
            return None;
        }
        let id = self.allocate_id();
        let color = self.next_track_color();
        self.tracks.push(Shared::new(Track {
            id,
            name: name.into(),
            volume: 0.8,
            pan: 0.0,
            muted: false,
            solo: false,
            armed: false,
            monitor_input: true,
            patch: SynthPatch::default(),
            filter: FilterParams::default(),
            clips: Vec::new(),
            audio_clips: Vec::new(),
            frozen: None,
            clap_instrument: None,
            clap_effects: Vec::new(),
            legacy_clap_effect: None,
            kind: TrackKind::Instrument,
            output_bus: None,
            sends: Vec::new(),
            send_automation: Vec::new(),
            color: Some(color),
            volume_automation: AutomationLane::default(),
            pan_automation: AutomationLane::default(),
            param_automation: Vec::new(),
            input_trim_db: 0.0,
            phase_invert: false,
            stereo_width: 1.0,
            modulators: Vec::new(),
            note_fx: Vec::new(),
            midi_input_port: None,
            midi_input_channel: None,
            midi_output_port: None,
            midi_output_channel: 0,
            input_source: TrackInputSource::Midi,
        }));
        Some(id)
    }

    /// Number of return tracks.
    #[must_use]
    pub fn return_count(&self) -> usize {
        self.tracks.iter().filter(|t| t.is_return()).count()
    }

    /// Appends a return track (a send-effect bus). `None` at the track or return limit.
    pub fn add_return_track(&mut self, name: impl Into<String>) -> Option<u64> {
        if self.return_count() >= MAX_RETURNS {
            return None;
        }
        let id = self.add_track(name)?;
        let track = self.track_mut(id)?;
        track.kind = TrackKind::Return;
        track.monitor_input = false;
        track.volume = 1.0;
        Some(id)
    }

    /// Number of group (submix) tracks.
    #[must_use]
    pub fn group_count(&self) -> usize {
        self.tracks.iter().filter(|t| t.is_group()).count()
    }

    /// Appends a group bus track. `None` at the track or group limit.
    pub fn add_group_track(&mut self, name: impl Into<String>) -> Option<u64> {
        if self.group_count() >= MAX_GROUPS {
            return None;
        }
        let id = self.add_track(name)?;
        let track = self.track_mut(id)?;
        track.kind = TrackKind::Group;
        track.monitor_input = false;
        track.volume = 1.0;
        Some(id)
    }

    /// Routes a track's output into a group or return bus (`None` = Master).
    /// Instrument tracks may target groups; groups and returns may nest into
    /// either kind. Cycles are rejected.
    pub fn set_output_bus(&mut self, track_id: u64, group_id: Option<u64>) -> bool {
        let Some(source) = self.track(track_id) else {
            return false;
        };
        if let Some(target_id) = group_id {
            let Some(target) = self.track(target_id) else {
                return false;
            };
            if target_id == track_id || !(target.is_group() || target.is_return()) {
                return false;
            }
            // Instruments still feed groups (sends handle returns); buses
            // may nest into either bus kind.
            if !source.is_group() && !source.is_return() && !target.is_group() {
                return false;
            }
            // The new edge must not close a loop through the target's
            // output bus or sends.
            if self.routing_reaches(target_id, track_id) {
                return false;
            }
        }
        let Some(track) = self.track_mut(track_id) else {
            return false;
        };
        if track.output_bus == group_id {
            return false;
        }
        track.output_bus = group_id;
        true
    }

    /// Bus ids `track_id` may route its output into without creating a
    /// cycle: groups for instruments, groups and returns for buses.
    #[must_use]
    pub fn output_bus_targets(&self, track_id: u64) -> Vec<u64> {
        let Some(source) = self.track(track_id) else {
            return Vec::new();
        };
        self.tracks
            .iter()
            .filter(|target| target.id != track_id)
            .filter(|target| {
                if source.is_group() || source.is_return() {
                    target.is_group() || target.is_return()
                } else {
                    target.is_group()
                }
            })
            .filter(|target| !self.routing_reaches(target.id, track_id))
            .map(|target| target.id)
            .collect()
    }

    /// Whether `from` reaches `target` through output-bus or send edges.
    fn routing_reaches(&self, from: u64, target: u64) -> bool {
        let mut stack = vec![from];
        let mut seen: Vec<u64> = Vec::new();
        while let Some(id) = stack.pop() {
            if id == target {
                return true;
            }
            // Shared downstream nodes are only walked once: fan-out is not a
            // cycle, and re-exploring it grows exponentially.
            if seen.contains(&id) {
                continue;
            }
            seen.push(id);
            if let Some(track) = self.track(id) {
                if let Some(bus) = track.output_bus {
                    stack.push(bus);
                }
                for send in &track.sends {
                    if Self::send_carries_audio(track, send) {
                        stack.push(send.return_id);
                    }
                }
                // Automated sends may have no static entry (the fader sits
                // at zero, which removes `TrackSend`).
                for lane in &track.send_automation {
                    if lane.lane.enabled
                        && !track
                            .sends
                            .iter()
                            .any(|send| send.return_id == lane.return_id)
                    {
                        stack.push(lane.return_id);
                    }
                }
            }
        }
        false
    }

    /// Whether a send can contribute signal, either through its static level
    /// or through an enabled automation lane.
    fn send_carries_audio(track: &Track, send: &TrackSend) -> bool {
        send.level > 0.0
            || track
                .send_automation
                .iter()
                .any(|lane| lane.return_id == send.return_id && lane.lane.enabled)
    }

    /// Return ids `track_id` may send to without closing a routing cycle.
    #[must_use]
    pub fn send_targets(&self, track_id: u64) -> Vec<u64> {
        self.tracks
            .iter()
            .filter(|target| target.is_return() && target.id != track_id)
            .filter(|target| !self.routing_reaches(target.id, track_id))
            .map(|target| target.id)
            .collect()
    }

    /// Automation lanes of a track: volume, pan, sends, then every parameter lane.
    fn automation_lanes_mut(track: &mut Track) -> Vec<&mut AutomationLane> {
        let mut lanes: Vec<&mut AutomationLane> =
            vec![&mut track.volume_automation, &mut track.pan_automation];
        for send in &mut track.send_automation {
            lanes.push(&mut send.lane);
        }
        for param in &mut track.param_automation {
            lanes.push(&mut param.lane);
        }
        lanes
    }

    /// Moves automation points inside `[span_start, span_end)` on
    /// `from_track` to `to_track`, shifted by `delta_ticks` (clip-move follow).
    pub fn carry_automation_on_move(
        &mut self,
        from_track: u64,
        to_track: u64,
        span_start: u64,
        span_end: u64,
        delta_ticks: i64,
    ) {
        let mut new_lanes = std::collections::HashMap::new();
        let allowed = self.transferable_param_keys(
            from_track,
            to_track,
            span_start,
            span_end,
            &mut new_lanes,
        );
        let moved = self.take_automation_in_span_filtered(
            from_track,
            span_start,
            span_end,
            delta_ticks,
            (from_track != to_track).then_some(&allowed),
        );
        self.insert_automation_points(to_track, moved);
    }

    /// Parameter-lane keys that may move `from_track -> to_track` for points
    /// inside the span: the destination slot must host the same plug-in, and
    /// creating a new destination lane must stay within `MAX_PARAM_LANES`
    /// after accounting for lanes already allocated earlier in the batch.
    fn transferable_param_keys(
        &self,
        from_track: u64,
        to_track: u64,
        span_start: u64,
        span_end: u64,
        new_lanes: &mut std::collections::HashMap<u64, HashSet<(u8, u32)>>,
    ) -> HashSet<(u8, u32)> {
        let mut allowed = HashSet::new();
        let Some(src) = self.track(from_track) else {
            return allowed;
        };
        if from_track == to_track {
            for param in &src.param_automation {
                allowed.insert((param.slot, param.param_id));
            }
            return allowed;
        }
        let Some(dst) = self.track(to_track) else {
            return allowed;
        };
        let dst_keys: HashSet<(u8, u32)> = dst
            .param_automation
            .iter()
            .map(|param| (param.slot, param.param_id))
            .collect();
        let projected = new_lanes.entry(to_track).or_default();
        for param in &src.param_automation {
            if !param
                .lane
                .points
                .iter()
                .any(|point| (span_start..span_end).contains(&point.tick))
            {
                continue;
            }
            let key = (param.slot, param.param_id);
            let src_plugin = src.plugin_id_at_slot(param.slot);
            let dst_plugin = dst.plugin_id_at_slot(param.slot);
            if src_plugin.is_none() || src_plugin != dst_plugin {
                continue;
            }
            if dst_keys.contains(&key) {
                allowed.insert(key);
                continue;
            }
            if dst.param_automation.len() + projected.len() >= MAX_PARAM_LANES {
                continue;
            }
            projected.insert(key);
            allowed.insert(key);
        }
        allowed
    }

    /// Moves automation for several clip moves at once
    /// (`(from_track, to_track, span_start, span_end, delta_ticks)` each):
    /// every source span is extracted first, then all destination points
    /// are inserted in a second pass. Per-clip `carry_automation_on_move`
    /// calls would shift Clip A's already-moved points a second time when
    /// Clip B's span overlaps them. Parameter points the destination cannot
    /// accept are left on the source track rather than drained and dropped.
    pub fn carry_automation_batch(&mut self, moves: &[(u64, u64, u64, u64, i64)]) {
        let mut new_lanes: std::collections::HashMap<u64, HashSet<(u8, u32)>> =
            std::collections::HashMap::new();
        let mut staged: Vec<(u64, Vec<AutomationTransfer>)> = Vec::new();
        for &(from_track, to_track, span_start, span_end, delta_ticks) in moves {
            let allowed = self.transferable_param_keys(
                from_track,
                to_track,
                span_start,
                span_end,
                &mut new_lanes,
            );
            let points = self.take_automation_in_span_filtered(
                from_track,
                span_start,
                span_end,
                delta_ticks,
                (from_track != to_track).then_some(&allowed),
            );
            staged.push((to_track, points));
        }
        for (to_track, points) in staged {
            self.insert_automation_points(to_track, points);
        }
    }

    /// Copies automation points inside `[span_start, span_end)` from
    /// `from_track` to `to_track`, shifted by `delta_ticks` (clip duplicate).
    pub fn duplicate_automation_in_span(
        &mut self,
        from_track: u64,
        to_track: u64,
        span_start: u64,
        span_end: u64,
        delta_ticks: i64,
    ) {
        let Some(track) = self.track(from_track) else {
            return;
        };
        let mut copied: Vec<AutomationTransfer> = Vec::new();
        let mut collect = |lane: &AutomationLane, key: AutoLaneKey, template: Option<ParamLane>| {
            for point in &lane.points {
                if (span_start..span_end).contains(&point.tick) {
                    copied.push(AutomationTransfer {
                        key: key.clone(),
                        template: template.clone(),
                        enabled: lane.enabled,
                        point: AutomationPoint {
                            tick: point.tick.saturating_add_signed(delta_ticks),
                            ..*point
                        },
                        source_track: from_track,
                    });
                }
            }
        };
        collect(&track.volume_automation, AutoLaneKey::Volume, None);
        collect(&track.pan_automation, AutoLaneKey::Pan, None);
        for send in &track.send_automation {
            collect(
                &send.lane,
                AutoLaneKey::Send {
                    return_id: send.return_id,
                },
                None,
            );
        }
        for param in &track.param_automation {
            collect(
                &param.lane,
                AutoLaneKey::Param {
                    slot: param.slot,
                    param_id: param.param_id,
                },
                Some(param.clone()),
            );
        }
        self.insert_automation_points(to_track, copied);
    }

    /// Removes automation points inside `[span_start, span_end)` on a track
    /// (clip delete/cut follow).
    pub fn remove_automation_in_span(&mut self, track_id: u64, span_start: u64, span_end: u64) {
        if let Some(track) = self.track_mut(track_id) {
            for lane in Self::automation_lanes_mut(track) {
                lane.points
                    .retain(|p| !(span_start..span_end).contains(&p.tick));
            }
        }
    }

    pub fn take_automation_in_span(
        &mut self,
        from_track: u64,
        span_start: u64,
        span_end: u64,
        delta_ticks: i64,
    ) -> Vec<AutomationTransfer> {
        self.take_automation_in_span_filtered(from_track, span_start, span_end, delta_ticks, None)
    }

    fn take_automation_in_span_filtered(
        &mut self,
        from_track: u64,
        span_start: u64,
        span_end: u64,
        delta_ticks: i64,
        allowed_params: Option<&HashSet<(u8, u32)>>,
    ) -> Vec<AutomationTransfer> {
        let mut moved = Vec::new();
        let Some(track) = self.track_mut(from_track) else {
            return moved;
        };
        #[allow(clippy::too_many_arguments)]
        fn take(
            lane: &mut AutomationLane,
            key: AutoLaneKey,
            template: Option<ParamLane>,
            span_start: u64,
            span_end: u64,
            delta_ticks: i64,
            source_track: u64,
            out: &mut Vec<AutomationTransfer>,
        ) {
            let enabled = lane.enabled;
            let mut keep = Vec::new();
            for point in lane.points.drain(..) {
                if (span_start..span_end).contains(&point.tick) {
                    out.push(AutomationTransfer {
                        key: key.clone(),
                        template: template.clone(),
                        enabled,
                        point: AutomationPoint {
                            tick: point.tick.saturating_add_signed(delta_ticks),
                            ..point
                        },
                        source_track,
                    });
                } else {
                    keep.push(point);
                }
            }
            lane.points = keep;
        }
        take(
            &mut track.volume_automation,
            AutoLaneKey::Volume,
            None,
            span_start,
            span_end,
            delta_ticks,
            from_track,
            &mut moved,
        );
        take(
            &mut track.pan_automation,
            AutoLaneKey::Pan,
            None,
            span_start,
            span_end,
            delta_ticks,
            from_track,
            &mut moved,
        );
        for send in &mut track.send_automation {
            take(
                &mut send.lane,
                AutoLaneKey::Send {
                    return_id: send.return_id,
                },
                None,
                span_start,
                span_end,
                delta_ticks,
                from_track,
                &mut moved,
            );
        }
        for param in &mut track.param_automation {
            if let Some(allowed) = allowed_params
                && !allowed.contains(&(param.slot, param.param_id))
            {
                continue;
            }
            let key = AutoLaneKey::Param {
                slot: param.slot,
                param_id: param.param_id,
            };
            let template = param.clone();
            take(
                &mut param.lane,
                key,
                Some(template),
                span_start,
                span_end,
                delta_ticks,
                from_track,
                &mut moved,
            );
        }
        moved
    }

    pub fn insert_automation_points(&mut self, to_track: u64, points: Vec<AutomationTransfer>) {
        // A plug-in parameter point only transfers to another track when
        // both tracks host the same plug-in at that slot; otherwise the
        // destination lane would drive an unrelated parameter. Same-track
        // transfers always land.
        let target_is_return = self.track(to_track).is_some_and(Track::is_return);
        let mut allowed: Vec<bool> = Vec::with_capacity(points.len());
        for transfer in &points {
            let ok = match &transfer.key {
                AutoLaneKey::Param { slot, .. } if transfer.source_track != to_track => {
                    let src = self
                        .track(transfer.source_track)
                        .and_then(|track| track.plugin_id_at_slot(*slot));
                    let dst = self
                        .track(to_track)
                        .and_then(|track| track.plugin_id_at_slot(*slot));
                    src.is_some() && src == dst
                }
                AutoLaneKey::Send { return_id } => {
                    !target_is_return && !self.routing_reaches(*return_id, to_track)
                }
                _ => true,
            };
            allowed.push(ok);
        }
        let Some(track) = self.track_mut(to_track) else {
            return;
        };
        for (transfer, ok) in points.into_iter().zip(allowed) {
            if !ok {
                continue;
            }
            let AutomationTransfer {
                key,
                template,
                enabled,
                point,
                ..
            } = transfer;
            let lane = match &key {
                AutoLaneKey::Volume => Some(&mut track.volume_automation),
                AutoLaneKey::Pan => Some(&mut track.pan_automation),
                AutoLaneKey::Send { return_id } => {
                    let existing = track
                        .send_automation
                        .iter_mut()
                        .find(|send| send.return_id == *return_id);
                    match existing {
                        Some(send) => Some(&mut send.lane),
                        None => {
                            if track.send_automation.len() >= MAX_RETURNS {
                                continue;
                            }
                            track.send_automation.push(SendLane {
                                return_id: *return_id,
                                lane: AutomationLane::default(),
                            });
                            Some(&mut track.send_automation.last_mut().unwrap().lane)
                        }
                    }
                }
                AutoLaneKey::Param { slot, param_id } => {
                    let existing = track
                        .param_automation
                        .iter_mut()
                        .find(|param| param.slot == *slot && param.param_id == *param_id);
                    match existing {
                        Some(param) => Some(&mut param.lane),
                        None => {
                            if track.param_automation.len() >= MAX_PARAM_LANES {
                                continue;
                            }
                            let mut lane_template = template.unwrap_or_default();
                            lane_template.slot = *slot;
                            lane_template.param_id = *param_id;
                            // The template's uid names the source track's
                            // plug-in instance; the destination may host a
                            // different instance of the same plug-in, so
                            // leave it unbound and let normalization rebind
                            // by slot instead of dropping the lane.
                            lane_template.plugin_uid = 0;
                            lane_template.lane = AutomationLane::default();
                            track.param_automation.push(lane_template);
                            Some(&mut track.param_automation.last_mut().unwrap().lane)
                        }
                    }
                }
            };
            if let Some(lane) = lane {
                if enabled {
                    lane.enabled = true;
                }
                // Preserve the transferred point's curve bend (insert_point
                // would otherwise reset/replace it with a straight segment).
                let index = lane.insert_point(point.tick, point.value);
                lane.points[index].curve = point.curve;
            }
        }
        for lane in Self::automation_lanes_mut(track) {
            lane.points.sort_by_key(|p| p.tick);
        }
    }

    /// Sets whether `track_id`'s send to `return_id` taps pre-fader.
    pub fn set_send_pre_fader(&mut self, track_id: u64, return_id: u64, pre_fader: bool) -> bool {
        let Some(track) = self.track_mut(track_id) else {
            return false;
        };
        let Some(send) = track
            .sends
            .iter_mut()
            .find(|send| send.return_id == return_id)
        else {
            return false;
        };
        if send.pre_fader == pre_fader {
            return false;
        }
        send.pre_fader = pre_fader;
        true
    }

    /// Sets `track_id`'s send to `return_id` (removing it at 0). `false` if either id is
    /// invalid, the target is not a return track, or the send would close a
    /// routing cycle (`Return -> Group -> Return`).
    pub fn set_send_level(&mut self, track_id: u64, return_id: u64, level: f32) -> bool {
        if track_id == return_id || !self.track(return_id).is_some_and(Track::is_return) {
            return false;
        }
        let level = if level.is_finite() {
            level.clamp(0.0, 1.0)
        } else {
            0.0
        };
        // A zero level removes the send and carries no signal, so it may
        // always be applied (even while unwinding an existing cycle).
        if level > 0.0 && self.routing_reaches(return_id, track_id) {
            return false;
        }
        let Some(track) = self.track_mut(track_id).filter(|t| !t.is_return()) else {
            return false;
        };
        track.set_send(return_id, level);
        true
    }

    /// The least-used palette slot (lowest first), so new tracks step through the palette
    /// and fill gaps left by deleted tracks.
    pub fn next_track_color(&self) -> u8 {
        let mut used = [0_usize; TRACK_COLOR_COUNT as usize];
        for track in &self.tracks {
            if let Some(color) = track.color.filter(|&c| c < TRACK_COLOR_COUNT) {
                used[usize::from(color)] += 1;
            }
        }
        (0..TRACK_COLOR_COUNT)
            .min_by_key(|&c| used[usize::from(c)])
            .unwrap_or(0)
    }

    /// Renames `track_id` to a non-empty trimmed name. Returns `true` if changed.
    pub fn rename_track(&mut self, track_id: u64, name: impl Into<String>) -> bool {
        let candidate = name.into();
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Some(track) = self.track_mut(track_id) else {
            return false;
        };
        if track.name == trimmed {
            return false;
        }
        track.name = trimmed.to_owned();
        true
    }

    /// Moves `track_id` to position `index` (clamped to the last slot). Returns `true` if
    /// the order changed.
    pub fn move_track(&mut self, track_id: u64, index: usize) -> bool {
        let Some(from) = self.tracks.iter().position(|t| t.id == track_id) else {
            return false;
        };
        let to = index.min(self.tracks.len() - 1);
        if from == to {
            return false;
        }
        let track = self.tracks.remove(from);
        self.tracks.insert(to, track);
        true
    }

    /// Copies `track_id` (settings, plug-ins, clips, and notes, all with fresh ids) into a
    /// new, unarmed track right after it. `None` at the track limit or for an unknown id.
    pub fn duplicate_track(&mut self, track_id: u64) -> Option<u64> {
        if self.tracks.len() >= MAX_TRACKS {
            return None;
        }
        let pos = self.tracks.iter().position(|t| t.id == track_id)?;
        if self.tracks[pos].is_return() && self.return_count() >= MAX_RETURNS {
            return None;
        }
        if self.tracks[pos].is_group() && self.group_count() >= MAX_GROUPS {
            return None;
        }
        // Budget preflight before cloning and re-identifying every note.
        if !self.note_events_fit(Self::track_note_events(&self.tracks[pos])) {
            return None;
        }
        let mut copy = Track::clone(&self.tracks[pos]);
        copy.id = self.allocate_id();
        copy.name = format!("{} copy", copy.name);
        copy.armed = false;
        for clip in &mut copy.clips {
            clip.id = self.allocate_id();
            clip.reassign_note_ids(|| self.allocate_id());
        }
        for clip in copy.audio_clips.iter_mut().chain(&mut copy.frozen) {
            clip.id = self.allocate_id();
        }
        let id = copy.id;
        self.tracks.insert(pos + 1, copy.into());
        Some(id)
    }

    /// Remaps learned macro targets on `track_id` when modulator order
    /// changes: `map(old_index)` gives the new index, or `None` when that
    /// modulator was removed (the mapping is dropped).
    pub fn remap_midi_mod_indices(&mut self, track_id: u64, map: impl Fn(u8) -> Option<u8>) {
        self.midi_mappings
            .retain_mut(|mapping| match &mut mapping.target {
                MidiLearnTarget::TrackMacro {
                    track_id: owner,
                    mod_index,
                } if *owner == track_id => match map(*mod_index) {
                    Some(new_index) => {
                        *mod_index = new_index;
                        true
                    }
                    None => false,
                },
                _ => true,
            });
    }

    /// Deletes `track_id`, refusing to delete the last non-return track (a
    /// project must keep at least one instrument track). Returns `true` if removed.
    pub fn delete_track(&mut self, track_id: u64) -> bool {
        let Some(pos) = self.tracks.iter().position(|t| t.id == track_id) else {
            return false;
        };
        // Never leave the project trackless — including when the sole track
        // is a Return (an all-Return project can load, so the kind-based
        // guards below must not be the only protection).
        if self.tracks.len() <= 1 {
            return false;
        }
        if !self.tracks[pos].is_return()
            && self.tracks.iter().filter(|t| !t.is_return()).count() <= 1
        {
            return false;
        }
        if self.tracks[pos].kind == TrackKind::Instrument
            && self
                .tracks
                .iter()
                .filter(|t| t.kind == TrackKind::Instrument)
                .count()
                <= 1
        {
            return false;
        }
        self.tracks.remove(pos);
        // Drop learn mappings that target the deleted track, and send
        // mappings that point at it as their return.
        self.midi_mappings.retain(|mapping| {
            midi_target_track_id(&mapping.target) != Some(track_id)
                && !matches!(
                    &mapping.target,
                    MidiLearnTarget::TrackSend { return_id, .. } if *return_id == track_id
                )
        });
        for track in &mut self.tracks {
            if track.sends.iter().any(|send| send.return_id == track_id) {
                track.sends.retain(|send| send.return_id != track_id);
            }
            track
                .send_automation
                .retain(|lane| lane.return_id != track_id);
            if track.output_bus == Some(track_id) {
                track.output_bus = None;
            }
            let clear_ref = |cfg: &mut ClapPluginConfig| {
                if cfg.sidechain_track_id == Some(track_id) {
                    cfg.sidechain_track_id = None;
                }
            };
            if let Some(cfg) = &mut track.clap_instrument {
                clear_ref(cfg);
            }
            for cfg in &mut track.clap_effects {
                clear_ref(cfg);
            }
            // Env followers of the deleted track keep the dangling id:
            // the engine reads a missing source as silence (0.0), never
            // as self-follow (which is reserved for an explicit `None`).
        }
        for cfg in &mut self.master_effects {
            if cfg.sidechain_track_id == Some(track_id) {
                cfg.sidechain_track_id = None;
            }
        }
        true
    }

    /// Imports parsed Standard MIDI tracks into the project up to `MAX_TRACKS`.
    ///
    /// Returns the IDs of the newly created tracks.
    pub fn import_midi(&mut self, imported: ImportedMidi) -> Vec<u64> {
        // Budget preflight: an import that could not be saved changes
        // nothing (no tempo/meter adoption, no partial tracks).
        let imported_notes: u128 = imported
            .tracks
            .iter()
            .map(|track| track.notes.len() as u128)
            .fold(0, u128::saturating_add);
        if !self.note_events_fit(imported_notes.saturating_mul(2)) {
            return Vec::new();
        }
        // Existing audio is musical content too: adopting the imported tempo
        // would retime its clips and fades even when there are no MIDI notes.
        let has_musical_content = self.tracks.iter().any(|t| {
            t.frozen.is_some()
                || !t.audio_clips.is_empty()
                || t.clips.iter().any(|c| !c.notes.is_empty())
        });
        if !has_musical_content && let Some(signature) = imported.time_signature {
            self.transport.time_signature = signature;
        }
        if !has_musical_content
            && self.tempo_points.is_empty()
            && let Some(bpm) = imported.bpm
        {
            let before = self.tempo_map();
            self.transport.bpm = clamp_bpm(bpm);
            self.tempo_points = imported.tempo_points;
            self.retime_audio_for_tempo(&before);
        }

        let bar_ticks = self.transport.time_signature.ticks_per_bar().max(1);
        let mut created_tracks = Vec::new();

        for imp_track in imported.tracks {
            if self.tracks.len() >= MAX_TRACKS {
                break;
            }
            let Some(tid) = self.add_track(imp_track.name) else {
                break;
            };
            let bars = imp_track.length_ticks.div_ceil(bar_ticks).max(1);
            let clip_len = bars * bar_ticks;
            if let Some(cid) = self.add_clip(tid, "MIDI Import", 0, clip_len) {
                for note in imp_track.notes {
                    let _ = self.add_note(
                        tid,
                        cid,
                        note.pitch,
                        note.velocity,
                        note.start_tick,
                        note.duration_ticks,
                    );
                }
                for point in imp_track.control_events {
                    let _ = self.add_control_point(tid, cid, point.kind, point.tick, point.value);
                }
            }
            created_tracks.push(tid);
        }

        created_tracks
    }

    /// Adds a MIDI clip to `track_id` at `[start_tick, start_tick + length_ticks)` and returns its ID.
    pub fn add_clip(
        &mut self,
        track_id: u64,
        name: impl Into<String>,
        start_tick: u64,
        length_ticks: u64,
    ) -> Option<u64> {
        if !self.track(track_id)?.accepts_clips() {
            return None;
        }
        let clip_id = self.allocate_id();
        let track = self.track_mut(track_id)?;
        track.clips.push(Clip {
            trimmed_notes: Vec::new(),
            offset_ticks: 0,
            id: clip_id,
            name: name.into(),
            start_tick,
            length_ticks: length_ticks.max(1),
            notes: Vec::new(),
            control_events: Vec::new(),
            looped: false,
            loop_length_ticks: None,
            takes: Vec::new(),
            active_take: 0,
            muted: false,
            color: None,
        });
        Some(clip_id)
    }

    /// Moves a clip's timeline start tick. Returns `true` if the value changed.
    pub fn move_clip(&mut self, track_id: u64, clip_id: u64, start_tick: u64) -> bool {
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return false;
        };
        if clip.start_tick == start_tick {
            return false;
        }
        clip.start_tick = start_tick;
        true
    }

    /// Resizes a clip's length in ticks (clamped `>= 1`). Returns `true` if changed.
    pub fn resize_clip(&mut self, track_id: u64, clip_id: u64, length_ticks: u64) -> bool {
        if self.track(track_id).is_some_and(|track| track.is_frozen()) {
            return false;
        }
        let Some(clip) = self.clip(track_id, clip_id) else {
            return false;
        };
        let cap = if clip.looped {
            Some(self.midi_loop_length_cap(track_id, clip))
        } else {
            None
        };
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return false;
        };
        let clamped = match cap {
            Some(cap) => length_ticks.max(1).min(cap),
            None => length_ticks.max(1),
        };
        if clip.length_ticks == clamped {
            return false;
        }
        clip.length_ticks = clamped;
        true
    }

    /// Deletes a clip by ID from `track_id`. Returns `true` if a clip was removed.
    pub fn delete_clip(&mut self, track_id: u64, clip_id: u64) -> bool {
        let Some(track) = self.track_mut(track_id).filter(|t| !t.is_frozen()) else {
            return false;
        };
        let before = track.clips.len();
        track.clips.retain(|c| c.id != clip_id);
        track.clips.len() != before
    }

    /// Looks up an audio clip by `(track_id, clip_id)`.
    #[must_use]
    pub fn audio_clip(&self, track_id: u64, clip_id: u64) -> Option<&AudioClip> {
        self.track(track_id)?
            .audio_clips
            .iter()
            .find(|c| c.id == clip_id)
    }

    /// Looks up a mutable audio clip by `(track_id, clip_id)`.
    pub fn audio_clip_mut(&mut self, track_id: u64, clip_id: u64) -> Option<&mut AudioClip> {
        self.track_mut(track_id)
            .filter(|t| !t.is_frozen())?
            .audio_clips
            .iter_mut()
            .find(|c| c.id == clip_id)
    }

    /// Appends an audio clip to `track_id` and returns its unique clip ID.
    pub fn add_audio_clip(
        &mut self,
        track_id: u64,
        name: impl Into<String>,
        file_path: impl Into<String>,
        start_tick: u64,
        length_ticks: u64,
    ) -> Option<u64> {
        if !self.track(track_id)?.accepts_clips() {
            return None;
        }
        let clip_id = self.allocate_id();
        let track = self.track_mut(track_id)?;
        track.audio_clips.push(AudioClip {
            id: clip_id,
            name: name.into(),
            file_path: file_path.into(),
            start_tick,
            length_ticks: length_ticks.max(1),
            source_window_secs: None,
            follow_tempo: false,
            offset_secs: 0.0,
            gain: default_audio_clip_gain(),
            fade_in_ticks: 0,
            fade_out_ticks: 0,
            fade_in_curve: FadeCurve::EqualPower,
            fade_out_curve: FadeCurve::EqualPower,
            looped: false,
            loop_length_ticks: None,
            takes: Vec::new(),
            active_take: 0,
            muted: false,
            color: None,
            warp_markers: Vec::new(),
            pitch_semitones: 0,
            detune_cents: 0.0,
            stretch_mode: StretchMode::Spectral,
        });
        Some(clip_id)
    }

    /// Moves an audio clip to a new start tick position. Returns `true` if changed.
    pub fn move_audio_clip(&mut self, track_id: u64, clip_id: u64, start_tick: u64) -> bool {
        let tempo = self.tempo_map();
        let Some(clip) = self.audio_clip_mut(track_id, clip_id) else {
            return false;
        };
        if clip.start_tick == start_tick {
            return false;
        }
        clip.retime(&tempo, &tempo, start_tick);
        true
    }

    /// Resizes an audio clip's timeline duration in ticks (clamped `>= 1`). Returns `true` if changed.
    pub fn resize_audio_clip(&mut self, track_id: u64, clip_id: u64, length_ticks: u64) -> bool {
        if self.track(track_id).is_some_and(|track| track.is_frozen()) {
            return false;
        }
        let Some(clip) = self.audio_clip(track_id, clip_id) else {
            return false;
        };
        let cap = if clip.looped {
            Some(self.audio_loop_length_cap(track_id, clip_id, clip.loop_cycle_ticks()))
        } else {
            None
        };
        let Some(clip) = self.audio_clip_mut(track_id, clip_id) else {
            return false;
        };
        let clamped = match cap {
            Some(cap) => length_ticks.max(1).min(cap),
            None => length_ticks.max(1),
        };
        if clip.length_ticks == clamped {
            return false;
        }
        clip.set_length_ticks(clamped);
        true
    }

    /// Updates an audio clip's linear gain (`0.0..=2.0`). Returns `true` if changed.
    pub fn set_audio_clip_gain(&mut self, track_id: u64, clip_id: u64, gain: f32) -> bool {
        let clamped = sanitize_audio_clip_gain(gain);
        let Some(clip) = self.audio_clip_mut(track_id, clip_id) else {
            return false;
        };
        if (clip.gain - clamped).abs() <= 1e-6 {
            return false;
        }
        clip.gain = clamped;
        true
    }

    /// Toggles pattern looping on a MIDI clip. Enabling for the first time
    /// captures the current length as the loop cycle. Returns `true` if changed.
    pub fn set_clip_looped(&mut self, track_id: u64, clip_id: u64, looped: bool) -> bool {
        if self.track(track_id).is_some_and(|track| track.is_frozen()) {
            return false;
        }
        let Some(clip) = self.clip(track_id, clip_id) else {
            return false;
        };
        if clip.looped == looped {
            return false;
        }
        let cap = if looped {
            self.midi_loop_length_cap(track_id, clip)
        } else {
            0
        };
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return false;
        };
        if clip.looped == looped {
            return false;
        }
        clip.looped = looped;
        if looped && clip.loop_length_ticks.is_none() {
            clip.loop_length_ticks = Some(clip.length_ticks.max(1));
        }
        if looped && clip.length_ticks > cap {
            clip.length_ticks = cap.max(1);
        }
        true
    }

    /// Toggles pattern looping on an audio clip (see [`Self::set_clip_looped`]).
    pub fn set_audio_clip_looped(&mut self, track_id: u64, clip_id: u64, looped: bool) -> bool {
        let tempo = self.tempo_map();
        if self.track(track_id).is_some_and(|track| track.is_frozen()) {
            return false;
        }
        let Some(clip) = self.audio_clip(track_id, clip_id) else {
            return false;
        };
        if clip.looped == looped {
            return false;
        }
        let cap = if looped {
            self.audio_loop_length_cap(track_id, clip_id, clip.loop_cycle_ticks())
        } else {
            0
        };
        let Some(clip) = self.audio_clip_mut(track_id, clip_id) else {
            return false;
        };
        if clip.looped == looped {
            return false;
        }
        clip.looped = looped;
        if looped && clip.loop_length_ticks.is_none() {
            clip.loop_length_ticks = Some(clip.length_ticks.max(1));
        }
        if looped && clip.length_ticks > cap {
            clip.set_length_ticks(cap.max(1));
        }
        if looped && clip.source_window_secs.is_none() {
            // Canonical invariant: a looped clip's `duration_secs` is the
            // source window of one cycle (now the full length).
            clip.source_window_secs = Some(clip.source_duration_secs(&tempo));
        }
        true
    }

    /// Activates MIDI take `index`, mirroring its notes/control events onto
    /// the clip. Returns `true` if the active take changed.
    pub fn set_midi_clip_take(&mut self, track_id: u64, clip_id: u64, index: usize) -> bool {
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return false;
        };
        if index >= clip.takes.len() || clip.active_take == index {
            return false;
        }
        // Preserve edits made to the outgoing take before mirroring the new
        // one onto the clip, or switching away and back would lose them.
        let outgoing = clip.active_take.min(clip.takes.len() - 1);
        clip.takes[outgoing].notes = clip.notes.clone();
        clip.takes[outgoing].control_events = clip.control_events.clone();
        clip.active_take = index;
        // The hidden head belongs to the outgoing take's content. Carrying it
        // across would inject the old take's notes into the new one when the
        // left edge is extended again. The source offset goes with it: take
        // notes are clip-local, so a stale offset would slide them earlier.
        clip.trimmed_notes.clear();
        clip.offset_ticks = 0;
        let take = clip.takes[index].clone();
        clip.notes = take.notes;
        clip.control_events = take.control_events;
        true
    }

    /// Activates audio take `index`, mirroring its file/offset onto the clip.
    /// Returns `true` if the active take changed.
    pub fn set_audio_clip_take(&mut self, track_id: u64, clip_id: u64, index: usize) -> bool {
        let tempo = self.tempo_map();
        let Some(clip) = self.audio_clip_mut(track_id, clip_id) else {
            return false;
        };
        if index >= clip.takes.len() || clip.active_take == index {
            return false;
        }
        // Preserve edits made to the outgoing take before mirroring the new
        // one onto the clip.
        let outgoing = clip.active_take.min(clip.takes.len() - 1);
        clip.takes[outgoing].file_path = clip.file_path.clone();
        clip.takes[outgoing].offset_secs = clip.offset_secs;
        let old_file = clip.takes[outgoing].file_path.clone();
        let old_offset = clip.takes[outgoing].offset_secs;
        clip.active_take = index;
        clip.file_path.clone_from(&clip.takes[index].file_path);
        clip.offset_secs = clip.takes[index].offset_secs;
        if clip.file_path != old_file {
            // Warp pins describe the previous file; never apply them to a
            // different recording.
            clip.warp_markers.clear();
        } else if clip.offset_secs != old_offset {
            let delta = clip.offset_secs - old_offset;
            let window_end = if clip.looped {
                clip.start_tick.saturating_add(clip.loop_cycle_ticks())
            } else {
                clip.end_tick()
            };
            let window_secs = clip.source_duration_secs(&tempo);
            for marker in &mut clip.warp_markers {
                marker.source_secs += delta;
            }
            let start = clip.start_tick;
            clip.warp_markers.retain(|marker| {
                marker.offset_ticks > 0
                    && start.saturating_add(marker.offset_ticks) < window_end
                    && marker.source_secs >= clip.offset_secs
                    && marker.source_secs < clip.offset_secs + window_secs
            });
        }
        true
    }

    /// Swipe-comp: within `[start_tick, end_tick)` of MIDI clip `clip_id`,
    /// activate take `take` (splitting the clip at the range bounds).
    /// Returns `true` if the clip changed. One undo step at the UI layer.
    pub fn comp_midi_take_range(
        &mut self,
        track_id: u64,
        clip_id: u64,
        take: usize,
        start_tick: u64,
        end_tick: u64,
    ) -> bool {
        let Some(mut original) = self.clip(track_id, clip_id).cloned() else {
            return false;
        };
        if self.track(track_id).is_some_and(|t| t.is_frozen()) {
            return false;
        }
        if take >= original.takes.len() || original.takes.is_empty() {
            return false;
        }
        // Comping the already-active take over a sub-range needs no split.
        if take == original.active_take {
            return false;
        }
        // The clip's visible notes/controls are authoritative: sync them
        // into the active take snapshot before slicing, or the comp would
        // resurrect stale take contents over recent edits.
        let sync_index = original.active_take.min(original.takes.len() - 1);
        original.takes[sync_index].notes.clone_from(&original.notes);
        original.takes[sync_index]
            .control_events
            .clone_from(&original.control_events);
        // Looped patterns must be unrolled before range slicing so later
        // cycles comp with their repetitions intact.
        {
            let mut nid = self.next_id.max(1);
            original.materialize_loop(&mut || {
                let id = nid;
                nid = nid.saturating_add(1);
                id
            });
            self.next_id = nid;
        }
        let clip_start = original.start_tick;
        let clip_end = clip_start.saturating_add(original.length_ticks);
        let range_start = start_tick.clamp(clip_start, clip_end);
        let range_end = end_tick.clamp(range_start, clip_end);
        if range_end <= range_start {
            return false;
        }
        let local_start = range_start - clip_start;
        let local_end = range_end - clip_start;
        let sliced_takes = |from: u64, to: u64| -> Vec<MidiTake> {
            original
                .takes
                .iter()
                .map(|t| MidiTake {
                    name: t.name.clone(),
                    notes: Self::notes_in_range(&t.notes, from, to),
                    control_events: Self::controls_in_range(&t.control_events, from, to),
                })
                .collect()
        };
        let mut next_id = self.next_id.max(1);
        let mut allocate = || {
            let id = next_id;
            next_id = next_id.saturating_add(1);
            id
        };
        // Split into [before, rest) then [middle, after).
        let mut pieces: Vec<(Clip, u64, u64)> = Vec::new(); // (clip, local_from, local_to)
        let (head, tail) = if local_start > 0 {
            let (l, r) = Self::split_midi_at(&mut allocate, &original, local_start);
            pieces.push((l, 0, local_start));
            (r, local_start)
        } else {
            (original.clone(), 0)
        };
        let middle_id = if local_end < original.length_ticks {
            let (mid, right) = Self::split_midi_at(&mut allocate, &head, local_end - tail);
            let mid_id = mid.id;
            pieces.push((mid, local_start, local_end));
            pieces.push((right, local_end, original.length_ticks));
            mid_id
        } else {
            let id = head.id;
            pieces.push((head, local_start, local_end));
            id
        };
        let orig_active = original.active_take;
        let Some(track) = self.track_mut(track_id) else {
            return false;
        };
        let Some(pos) = track.clips.iter().position(|c| c.id == clip_id) else {
            return false;
        };
        let mut new_pieces: Vec<Clip> = Vec::with_capacity(pieces.len());
        for (piece_index, (mut clip, from, to)) in pieces.into_iter().enumerate() {
            clip.takes = sliced_takes(from, to);
            clip.active_take = orig_active.min(clip.takes.len().saturating_sub(1));
            // Sibling pieces share the sliced takes' note/control IDs;
            // freshly spawned pieces get globally unique ones.
            if piece_index > 0 {
                clip.reassign_note_ids(&mut allocate);
            }
            new_pieces.push(clip);
        }
        track.clips.splice(pos..pos + 1, new_pieces.drain(..));
        self.next_id = next_id;
        // Activate the comped take on the middle piece (mirrors its notes in).
        if take != orig_active {
            self.set_midi_clip_take(track_id, middle_id, take);
        }
        true
    }

    /// Swipe-comp for audio clips: see [`Project::comp_midi_take_range`].
    pub fn comp_audio_take_range(
        &mut self,
        track_id: u64,
        clip_id: u64,
        take: usize,
        start_tick: u64,
        end_tick: u64,
    ) -> bool {
        let Some(mut original) = self.audio_clip(track_id, clip_id).cloned() else {
            return false;
        };
        if self.track(track_id).is_some_and(|t| t.is_frozen()) {
            return false;
        }
        if take >= original.takes.len() || original.takes.is_empty() {
            return false;
        }
        // Comping the already-active take over a sub-range needs no split.
        if take == original.active_take {
            return false;
        }
        // The clip's visible file/offset are authoritative: sync them into
        // the active take before slicing, matching the MIDI comp.
        let sync_index = original.active_take.min(original.takes.len() - 1);
        original.takes[sync_index]
            .file_path
            .clone_from(&original.file_path);
        original.takes[sync_index].offset_secs = original.offset_secs;
        let clip_start = original.start_tick;
        let clip_end = clip_start.saturating_add(original.length_ticks);
        let range_start = start_tick.clamp(clip_start, clip_end);
        let range_end = end_tick.clamp(range_start, clip_end);
        if range_end <= range_start {
            return false;
        }
        let tempo = self.tempo_map();
        // Take offsets shift by the source distance from the clip start to
        // the piece start. Use the wrapped position: on a looped clip a
        // cycle-aligned piece restarts at the window start, so a boundary
        // there must not shift takes by a whole cycle (unlike
        // `source_secs_between`, whose interval-end unwraps boundaries).
        let offset_delta = |abs_from: u64, abs_to: u64| {
            (original.source_secs_at_tick(abs_to, &tempo)
                - original.source_secs_at_tick(abs_from, &tempo))
            .max(0.0)
        };
        let sliced_takes = |piece_start: u64| -> Vec<AudioTake> {
            let delta = offset_delta(clip_start, piece_start);
            original
                .takes
                .iter()
                .map(|t| AudioTake {
                    name: t.name.clone(),
                    file_path: t.file_path.clone(),
                    offset_secs: (t.offset_secs + delta).max(0.0),
                })
                .collect()
        };
        let mut next_id = self.next_id.max(1);
        let mut allocate = || {
            let id = next_id;
            next_id = next_id.saturating_add(1);
            id
        };
        let mut pieces: Vec<(AudioClip, u64)> = Vec::new(); // (clip, absolute start)
        let mut middle_ids: Vec<u64> = Vec::new();
        if range_start > clip_start {
            for piece in Self::audio_slice_pieces(
                &mut allocate,
                &original,
                clip_start,
                range_start,
                &tempo,
                original.id,
            ) {
                {
                    let start_tick = piece.start_tick;
                    pieces.push((piece, start_tick));
                }
            }
        }
        let middle_first_id = if pieces.is_empty() {
            original.id
        } else {
            allocate()
        };
        for piece in Self::audio_slice_pieces(
            &mut allocate,
            &original,
            range_start,
            range_end,
            &tempo,
            middle_first_id,
        ) {
            middle_ids.push(piece.id);
            {
                let start_tick = piece.start_tick;
                pieces.push((piece, start_tick));
            }
        }
        if range_end < clip_end {
            let rest_first_id = allocate();
            for piece in Self::audio_slice_pieces(
                &mut allocate,
                &original,
                range_end,
                clip_end,
                &tempo,
                rest_first_id,
            ) {
                {
                    let start_tick = piece.start_tick;
                    pieces.push((piece, start_tick));
                }
            }
        }
        let piece_count = pieces.len();
        for (index, (piece, _)) in pieces.iter_mut().enumerate() {
            if index > 0 {
                piece.fade_in_ticks = 0;
            }
            if index + 1 < piece_count {
                piece.fade_out_ticks = 0;
            }
        }
        let orig_active = original.active_take;
        let Some(track) = self.track_mut(track_id) else {
            return false;
        };
        let Some(pos) = track.audio_clips.iter().position(|c| c.id == clip_id) else {
            return false;
        };
        let mut new_pieces: Vec<AudioClip> = pieces
            .into_iter()
            .map(|(mut clip, abs_start)| {
                clip.takes = sliced_takes(abs_start);
                clip.active_take = orig_active.min(clip.takes.len().saturating_sub(1));
                clip
            })
            .collect();
        track.audio_clips.splice(pos..pos + 1, new_pieces.drain(..));
        self.next_id = next_id;
        // Mirror the comped take onto every piece overlapping the range.
        // `set_audio_clip_take` shifts warp pins with the chosen take's
        // offset and prunes pins outside the new window, so loop takes on
        // the same file keep their warps aligned.
        for middle_id in middle_ids {
            self.set_audio_clip_take(track_id, middle_id, take);
        }
        true
    }

    /// Indices of notes targeted by a transform (`note_ids` empty = all).
    fn targeted_indices(clip: &Clip, note_ids: &[u64]) -> Vec<usize> {
        if note_ids.is_empty() {
            (0..clip.notes.len()).collect()
        } else {
            let wanted: HashSet<u64> = note_ids.iter().copied().collect();
            clip.notes
                .iter()
                .enumerate()
                .filter(|(_, note)| wanted.contains(&note.id))
                .map(|(idx, _)| idx)
                .collect()
        }
    }

    /// Chop: split targeted notes longer than `step_ticks` into sequential
    /// step-sized slices. Returns the number of notes chopped.
    pub fn chop_notes(
        &mut self,
        track_id: u64,
        clip_id: u64,
        note_ids: &[u64],
        step_ticks: u64,
    ) -> usize {
        let step = step_ticks.max(1);
        // Pre-count (overflow-safe) before allocating any id or note: a
        // long note chopped at a tiny step can ask for billions of slices.
        let (fresh_needed, multiplier) = {
            let Some(clip) = self.clip(track_id, clip_id) else {
                return 0;
            };
            if self.track(track_id).is_some_and(Track::is_frozen) {
                return 0;
            }
            let targeted: HashSet<usize> =
                Self::targeted_indices(clip, note_ids).into_iter().collect();
            let needed: u128 = clip
                .notes
                .iter()
                .enumerate()
                .filter(|(idx, note)| targeted.contains(idx) && note.duration_ticks > step)
                .map(|(_, note)| u128::from(note.duration_ticks.div_ceil(step)) - 1)
                .fold(0, u128::saturating_add);
            (needed, Self::note_event_multiplier(clip))
        };
        // Refuse (project unchanged) when the slices could never be saved,
        // even in a muted clip that does not count toward playback today.
        if fresh_needed > MAX_COMPILED_NOTE_EVENTS as u128
            || !self.note_events_fit(fresh_needed.saturating_mul(multiplier))
        {
            return 0;
        }
        let fresh_needed = fresh_needed as usize;
        let mut fresh: Vec<u64> = (0..fresh_needed).map(|_| self.allocate_id()).collect();
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return 0;
        };
        let targeted: HashSet<usize> = Self::targeted_indices(clip, note_ids).into_iter().collect();
        let mut chopped = 0_usize;
        let mut out: Vec<MidiNote> = Vec::with_capacity(clip.notes.len() + fresh_needed);
        for (idx, note) in std::mem::take(&mut clip.notes).into_iter().enumerate() {
            if targeted.contains(&idx) && note.duration_ticks > step {
                chopped += 1;
                let mut remaining = note.duration_ticks;
                let mut start = note.start_tick;
                let mut first = true;
                while remaining > 0 {
                    let dur = remaining.min(step);
                    out.push(MidiNote {
                        id: if first {
                            note.id
                        } else {
                            fresh.pop().unwrap_or(0)
                        },
                        start_tick: start,
                        duration_ticks: dur,
                        ..note
                    });
                    first = false;
                    start = start.saturating_add(dur);
                    remaining -= dur;
                }
            } else {
                out.push(note);
            }
        }
        clip.notes = out;
        chopped
    }

    /// Strum: offset chord voices (same start) by `idx * |spread_ticks|`
    /// (pitch-ascending for positive spread, descending for negative),
    /// keeping end ticks aligned. Returns notes moved.
    pub fn strum_notes(
        &mut self,
        track_id: u64,
        clip_id: u64,
        note_ids: &[u64],
        spread_ticks: i64,
    ) -> usize {
        if spread_ticks == 0 {
            return 0;
        }
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return 0;
        };
        let targeted: HashSet<usize> = Self::targeted_indices(clip, note_ids).into_iter().collect();
        // Group targeted indices by start tick.
        let mut groups: Vec<(u64, Vec<usize>)> = Vec::new();
        for &idx in &targeted {
            let start = clip.notes[idx].start_tick;
            match groups.iter_mut().find(|(s, _)| *s == start) {
                Some((_, members)) => members.push(idx),
                None => groups.push((start, vec![idx])),
            }
        }
        let mut moved = 0_usize;
        for (_, mut members) in groups {
            if members.len() < 2 {
                continue;
            }
            members.sort_by_key(|&idx| clip.notes[idx].pitch);
            if spread_ticks < 0 {
                members.reverse();
            }
            let spread = spread_ticks.unsigned_abs();
            for (voice, &idx) in members.iter().enumerate() {
                if voice == 0 {
                    continue;
                }
                let note = &mut clip.notes[idx];
                let end = note.end_tick();
                let shifted = note.start_tick.saturating_add((voice as u64) * spread);
                if shifted < end {
                    note.start_tick = shifted;
                    note.duration_ticks = end - shifted;
                    moved += 1;
                }
            }
        }
        moved
    }

    /// Time-scale targeted notes by `num/den` about the earliest targeted
    /// start (Double-speed = 1/2 duration, Half-speed = 2/1). Returns notes scaled.
    pub fn scale_notes_time(
        &mut self,
        track_id: u64,
        clip_id: u64,
        note_ids: &[u64],
        num: u64,
        den: u64,
    ) -> usize {
        if den == 0 || num == 0 {
            return 0;
        }
        let bar_ticks = self.transport.time_signature.ticks_per_bar().max(1);
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return 0;
        };
        let targeted = Self::targeted_indices(clip, note_ids);
        let Some(anchor) = targeted.iter().map(|&idx| clip.notes[idx].start_tick).min() else {
            return 0;
        };
        let full_selection = note_ids.is_empty() || targeted.len() == clip.notes.len();
        let scale = |value: u64| -> u64 {
            ((u128::from(value) * u128::from(num)) / u128::from(den)) as u64
        };
        for &idx in &targeted {
            let note = &mut clip.notes[idx];
            note.start_tick = anchor.saturating_add(scale(note.start_tick - anchor));
            note.duration_ticks = scale(note.duration_ticks).max(1);
        }
        if clip.looped && full_selection {
            // Scale the pattern cycle with the notes and keep the same
            // repetition count, so compiled repetitions match editor lengths.
            // A partial selection must not resize the clip's loop: the
            // untargeted notes still define the cycle.
            let old_cycle = clip.loop_cycle_ticks();
            let new_cycle = scale(old_cycle).max(1);
            let old_length = clip.length_ticks.max(1);
            let scaled_len = (u128::from(old_length) * u128::from(new_cycle)
                + u128::from(old_cycle) / 2)
                / u128::from(old_cycle);
            clip.loop_length_ticks = Some(new_cycle);
            clip.length_ticks = u64::try_from(scaled_len)
                .unwrap_or(u64::MAX)
                .max(1)
                .min(loop_max_length(new_cycle));
        }
        // Lengthen the clip to the next bar line when scaling pushed a note
        // past its end, so the scaled notes stay inside/playable. Looped
        // clips extend to a whole number of (scaled) cycles instead — but
        // only when the whole pattern was scaled.
        if let Some(max_end) = targeted.iter().map(|&idx| clip.notes[idx].end_tick()).max()
            && max_end > clip.length_ticks
            && (!clip.looped || full_selection)
        {
            clip.length_ticks = if clip.looped {
                let cycle = clip.loop_cycle_ticks();
                max_end
                    .div_ceil(cycle)
                    .saturating_mul(cycle)
                    .min(loop_max_length(cycle))
            } else {
                max_end.div_ceil(bar_ticks) * bar_ticks
            };
        }
        targeted.len()
    }

    /// Mirror targeted notes' positions within their span. Returns notes moved.
    pub fn reverse_notes(&mut self, track_id: u64, clip_id: u64, note_ids: &[u64]) -> usize {
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return 0;
        };
        let targeted = Self::targeted_indices(clip, note_ids);
        let (Some(span_start), Some(span_end)) = (
            targeted.iter().map(|&i| clip.notes[i].start_tick).min(),
            targeted.iter().map(|&i| clip.notes[i].end_tick()).max(),
        ) else {
            return 0;
        };
        for &idx in &targeted {
            let note = &mut clip.notes[idx];
            note.start_tick = span_start + (span_end - note.end_tick());
        }
        targeted.len()
    }

    /// Mirror targeted pitches about the selection's midpoint pitch.
    /// Returns notes inverted.
    pub fn invert_notes(&mut self, track_id: u64, clip_id: u64, note_ids: &[u64]) -> usize {
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return 0;
        };
        let targeted = Self::targeted_indices(clip, note_ids);
        let (Some(lo), Some(hi)) = (
            targeted.iter().map(|&i| clip.notes[i].pitch).min(),
            targeted.iter().map(|&i| clip.notes[i].pitch).max(),
        ) else {
            return 0;
        };
        for &idx in &targeted {
            let note = &mut clip.notes[idx];
            note.pitch =
                (i16::from(lo) + i16::from(hi) - i16::from(note.pitch)).clamp(0, 127) as u8;
        }
        targeted.len()
    }

    /// Deletes an audio clip by ID from `track_id`. Returns `true` if removed.
    pub fn delete_audio_clip(&mut self, track_id: u64, clip_id: u64) -> bool {
        let Some(track) = self.track_mut(track_id).filter(|t| !t.is_frozen()) else {
            return false;
        };
        let before = track.audio_clips.len();
        track.audio_clips.retain(|c| c.id != clip_id);
        track.audio_clips.len() != before
    }

    /// Adds a sanitized MIDI note into `(track_id, clip_id)` and returns its unique note ID.
    pub fn add_note(
        &mut self,
        track_id: u64,
        clip_id: u64,
        pitch: u8,
        velocity: u8,
        start_tick: u64,
        duration_ticks: u64,
    ) -> Option<u64> {
        let note_id = self.allocate_id();
        let clip = self.clip_mut(track_id, clip_id)?;
        clip.notes.push(MidiNote {
            id: note_id,
            pitch: pitch.min(127),
            velocity: velocity.clamp(1, 127),
            start_tick,
            duration_ticks: duration_ticks.max(1),
        });
        Some(note_id)
    }

    /// Moves a note to `(start_tick, pitch)` (`pitch` clamped to `0..=127`). Returns `true` if changed.
    pub fn move_note(
        &mut self,
        track_id: u64,
        clip_id: u64,
        note_id: u64,
        start_tick: u64,
        pitch: u8,
    ) -> bool {
        let pitch = pitch.min(127);
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return false;
        };
        let Some(note) = clip.notes.iter_mut().find(|n| n.id == note_id) else {
            return false;
        };
        if note.start_tick == start_tick && note.pitch == pitch {
            return false;
        }
        note.start_tick = start_tick;
        note.pitch = pitch;
        true
    }

    /// Resizes a note's `duration_ticks` (clamped `>= 1`). Returns `true` if changed.
    pub fn resize_note(
        &mut self,
        track_id: u64,
        clip_id: u64,
        note_id: u64,
        duration_ticks: u64,
    ) -> bool {
        let duration_ticks = duration_ticks.max(1);
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return false;
        };
        let Some(note) = clip.notes.iter_mut().find(|n| n.id == note_id) else {
            return false;
        };
        if note.duration_ticks == duration_ticks {
            return false;
        }
        note.duration_ticks = duration_ticks;
        true
    }

    /// Sets a note's velocity (`1..=127`). Returns `true` if changed.
    pub fn set_note_velocity(
        &mut self,
        track_id: u64,
        clip_id: u64,
        note_id: u64,
        velocity: u8,
    ) -> bool {
        let velocity = velocity.clamp(1, 127);
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return false;
        };
        let Some(note) = clip.notes.iter_mut().find(|n| n.id == note_id) else {
            return false;
        };
        if note.velocity == velocity {
            return false;
        }
        note.velocity = velocity;
        true
    }

    /// Deletes all notes in `note_ids` from `(track_id, clip_id)`. Returns count removed.
    pub fn delete_notes(&mut self, track_id: u64, clip_id: u64, note_ids: &[u64]) -> usize {
        if note_ids.is_empty() {
            return 0;
        }
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return 0;
        };
        let before = clip.notes.len();
        clip.notes.retain(|n| !note_ids.contains(&n.id));
        let removed = before - clip.notes.len();
        if removed > 0 {
            // Also drop the hidden heads of deleted notes, or untrimming would bring them back.
            clip.trimmed_notes.retain(|n| !note_ids.contains(&n.id));
        }
        removed
    }

    /// Adds (or updates, when a point of the same `kind` already sits at `tick`) a
    /// controller point in `(track_id, clip_id)` and returns its ID.
    pub fn add_control_point(
        &mut self,
        track_id: u64,
        clip_id: u64,
        kind: MidiControlKind,
        tick: u64,
        value: i16,
    ) -> Option<u64> {
        if !kind.is_persistable() {
            return None;
        }
        let value = kind.clamp_value(value);
        {
            let clip = self.clip_mut(track_id, clip_id)?;
            if let Some(point) = clip
                .control_events
                .iter_mut()
                .find(|p| p.kind == kind && p.tick == tick)
            {
                point.value = value;
                return Some(point.id);
            }
        }
        let id = self.allocate_id();
        let clip = self.clip_mut(track_id, clip_id)?;
        clip.control_events.push(MidiControlPoint {
            id,
            tick,
            kind,
            value,
        });
        clip.control_events
            .sort_by_key(|p| (p.tick, p.kind.order_key()));
        Some(id)
    }

    /// Moves a controller point to `(tick, value)`. If another point of the same
    /// kind already occupies `tick`, that point is replaced (the moved point keeps
    /// its ID). Returns `true` if changed.
    pub fn move_control_point(
        &mut self,
        track_id: u64,
        clip_id: u64,
        point_id: u64,
        tick: u64,
        value: i16,
    ) -> bool {
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return false;
        };
        let Some(index) = clip.control_events.iter().position(|p| p.id == point_id) else {
            return false;
        };
        let kind = clip.control_events[index].kind;
        let value = kind.clamp_value(value);
        if clip.control_events[index].tick == tick && clip.control_events[index].value == value {
            return false;
        }
        if let Some(other) = clip
            .control_events
            .iter()
            .position(|p| p.id != point_id && p.kind == kind && p.tick == tick)
        {
            clip.control_events.remove(other);
        }
        let index = clip
            .control_events
            .iter()
            .position(|p| p.id == point_id)
            .unwrap_or(0);
        clip.control_events[index].tick = tick;
        clip.control_events[index].value = value;
        clip.control_events
            .sort_by_key(|p| (p.tick, p.kind.order_key()));
        true
    }

    /// Deletes controller points in `point_ids` from `(track_id, clip_id)`. Returns count removed.
    pub fn delete_control_points(
        &mut self,
        track_id: u64,
        clip_id: u64,
        point_ids: &[u64],
    ) -> usize {
        if point_ids.is_empty() {
            return 0;
        }
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return 0;
        };
        let before = clip.control_events.len();
        clip.control_events.retain(|p| !point_ids.contains(&p.id));
        before - clip.control_events.len()
    }

    /// Transposes every note in `(track_id, clip_id)` by `semitones` (clamped to `0..=127`).
    pub fn transpose_clip(&mut self, track_id: u64, clip_id: u64, semitones: i8) -> bool {
        if semitones == 0 {
            return false;
        }
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return false;
        };
        let shift = i16::from(semitones);
        let mut changed = false;
        for note in &mut clip.notes {
            let next_pitch = (i16::from(note.pitch) + shift).clamp(0, 127) as u8;
            if next_pitch != note.pitch {
                note.pitch = next_pitch;
                changed = true;
            }
        }
        changed
    }

    /// Transposes only the notes whose IDs appear in `note_ids` by `semitones` (clamped to `0..=127`).
    pub fn transpose_notes(
        &mut self,
        track_id: u64,
        clip_id: u64,
        note_ids: &[u64],
        semitones: i8,
    ) -> bool {
        if semitones == 0 || note_ids.is_empty() {
            return false;
        }
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return false;
        };
        let shift = i16::from(semitones);
        let mut changed = false;
        for note in &mut clip.notes {
            if !note_ids.contains(&note.id) {
                continue;
            }
            let next_pitch = (i16::from(note.pitch) + shift).clamp(0, 127) as u8;
            if next_pitch != note.pitch {
                note.pitch = next_pitch;
                changed = true;
            }
        }
        changed
    }

    /// Merges two or more MIDI clips on one track into a single clip spanning all of them,
    /// keeping exactly what was audible: notes past a clip's end are dropped and notes
    /// that overrun it are shortened. The earliest clip keeps its ID and name.
    /// Returns the joined clip's ID, or `None` if fewer than two of `clip_ids` are found.
    pub fn join_clips(&mut self, track_id: u64, clip_ids: &[u64]) -> Option<u64> {
        // A frozen track plays its render; editing the hidden source clips
        // would silently desync it (same guard as every other clip edit).
        if self.track(track_id).is_some_and(|t| t.is_frozen()) {
            return None;
        }
        let mut nid = self.next_id.max(1);
        let track = self.track_mut(track_id)?;
        let mut picked: Vec<Clip> = track
            .clips
            .iter()
            .filter(|clip| clip_ids.contains(&clip.id))
            .cloned()
            .collect();
        if picked.len() < 2 {
            return None;
        }
        picked.sort_by_key(|clip| (clip.start_tick, clip.id));
        // Looped clips contribute every repetition, not just the pattern.
        for clip in &mut picked {
            clip.materialize_loop(&mut || {
                let id = nid;
                nid = nid.saturating_add(1);
                id
            });
        }
        let start = picked[0].start_tick;
        let end = picked
            .iter()
            .map(|clip| clip.start_tick.saturating_add(clip.length_ticks))
            .max()
            .unwrap_or(start);
        let mut notes = Vec::new();
        let mut control_events = Vec::new();
        for clip in &picked {
            let shift = clip.start_tick - start;
            for point in clip
                .control_events
                .iter()
                .filter(|p| p.tick < clip.length_ticks)
            {
                control_events.push(MidiControlPoint {
                    tick: point.tick.saturating_add(shift),
                    ..*point
                });
            }
            for note in clip
                .notes
                .iter()
                .filter(|n| n.start_tick < clip.length_ticks)
            {
                notes.push(MidiNote {
                    start_tick: note.start_tick.saturating_add(shift),
                    duration_ticks: note
                        .duration_ticks
                        .min(clip.length_ticks - note.start_tick)
                        .max(1),
                    ..*note
                });
            }
        }
        notes.sort_by_key(|note| (note.start_tick, note.pitch));
        control_events.sort_by_key(|p| (p.tick, p.kind.order_key()));
        let keep = picked[0].id;
        track
            .clips
            .retain(|clip| clip.id == keep || !clip_ids.contains(&clip.id));
        let joined = track.clips.iter_mut().find(|clip| clip.id == keep)?;
        joined.length_ticks = (end - start).max(1);
        joined.notes = notes;
        joined.control_events = control_events;
        joined.takes.clear();
        joined.active_take = 0;
        joined.trimmed_notes.clear();
        joined.offset_ticks = 0;
        // A joined clip is no longer the earliest clip's loop: keeping its
        // cycle would silently drop every note past the old cycle length.
        joined.looped = false;
        joined.loop_length_ticks = None;
        self.next_id = self.next_id.max(nid);
        Some(keep)
    }

    /// Makes notes play back-to-back: each targeted note ends where the next targeted note
    /// (of any pitch) begins. Chord notes share an end. The last notes keep their length.
    /// Targets `note_ids`, or every note in the clip when it is empty.
    /// Returns how many notes changed.
    pub fn legato_notes(&mut self, track_id: u64, clip_id: u64, note_ids: &[u64]) -> usize {
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return 0;
        };
        let targeted = |note: &MidiNote| note_ids.is_empty() || note_ids.contains(&note.id);
        let mut starts: Vec<u64> = clip
            .notes
            .iter()
            .filter(|n| targeted(n))
            .map(|n| n.start_tick)
            .collect();
        starts.sort_unstable();
        starts.dedup();
        let mut changed = 0;
        for note in clip.notes.iter_mut().filter(|n| targeted(n)) {
            let next = starts.partition_point(|&start| start <= note.start_tick);
            let Some(&next_start) = starts.get(next) else {
                continue;
            };
            let duration = next_start - note.start_tick;
            if note.duration_ticks != duration {
                note.duration_ticks = duration;
                changed += 1;
            }
        }
        changed
    }

    /// Adds small, repeatable variation so programmed parts sound less mechanical: starts move
    /// by up to `±timing_ticks` (kept inside the clip) and velocities by up to `±velocity`.
    /// `seed` picks the variation, so the same seed gives the same result.
    /// Targets `note_ids`, or every note in the clip when it is empty.
    /// Returns how many notes changed.
    pub fn humanize_notes(
        &mut self,
        track_id: u64,
        clip_id: u64,
        note_ids: &[u64],
        timing_ticks: u64,
        velocity: u8,
        seed: u64,
    ) -> usize {
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return 0;
        };
        let last_start = clip.length_ticks.saturating_sub(1);
        let mut changed = 0;
        for note in &mut clip.notes {
            if !note_ids.is_empty() && !note_ids.contains(&note.id) {
                continue;
            }
            let mut rng = splitmix64(seed ^ note.id.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let mut offset = |range: u64| -> i64 {
                rng = splitmix64(rng);
                let span = range.saturating_mul(2).saturating_add(1);
                (rng % span) as i64 - range as i64
            };
            let start = note
                .start_tick
                .saturating_add_signed(offset(timing_ticks))
                .min(last_start);
            let vel = (i64::from(note.velocity) + offset(u64::from(velocity))).clamp(1, 127) as u8;
            if (start, vel) != (note.start_tick, note.velocity) {
                note.start_tick = start;
                note.velocity = vel;
                changed += 1;
            }
        }
        changed
    }

    /// Removes all notes inside `(track_id, clip_id)`. Returns `true` if the clip was non-empty.
    pub fn clear_clip(&mut self, track_id: u64, clip_id: u64) -> bool {
        let Some(clip) = self.clip_mut(track_id, clip_id) else {
            return false;
        };
        if clip.notes.is_empty()
            && clip.trimmed_notes.is_empty()
            && clip.control_events.is_empty()
            && clip.takes.is_empty()
        {
            return false;
        }
        clip.notes.clear();
        clip.trimmed_notes.clear();
        clip.control_events.clear();
        // Takes hold full-pattern snapshots; leaving them would resurrect
        // every note on the next sanitize/take switch.
        clip.takes.clear();
        clip.active_take = 0;
        true
    }

    /// Notes clipped to clip-local `[from, to)`, rebased to start at 0.
    fn notes_in_range(notes: &[MidiNote], from: u64, to: u64) -> Vec<MidiNote> {
        notes
            .iter()
            .filter_map(|note| {
                let start = note.start_tick.max(from);
                let end = note.end_tick().min(to);
                (start < end).then(|| MidiNote {
                    start_tick: start - from,
                    duration_ticks: end - start,
                    ..*note
                })
            })
            .collect()
    }

    /// Control points in clip-local `[from, to)`, rebased to start at 0.
    fn controls_in_range(points: &[MidiControlPoint], from: u64, to: u64) -> Vec<MidiControlPoint> {
        points
            .iter()
            .filter(|point| point.tick >= from && point.tick < to)
            .map(|point| MidiControlPoint {
                tick: point.tick - from,
                ..*point
            })
            .collect()
    }

    /// Source position at the end of `[from, to)`: a `to` landing exactly
    /// on a loop-cycle boundary evaluates at the cycle end instead of
    /// wrapping back to the cycle start.
    fn source_secs_at_interval_end(clip: &AudioClip, tempo: &TempoMap, from: u64, to: u64) -> f64 {
        if clip.looped && to > from && to > clip.start_tick {
            let cycle = clip.loop_cycle_ticks().max(1);
            let rel = to.saturating_sub(clip.start_tick);
            if rel.is_multiple_of(cycle) {
                return clip.source_secs_at_cycle_offset(cycle, tempo);
            }
        }
        clip.source_secs_at_tick(to, tempo)
    }

    /// One unlooped slice of `clip` covering `[from, to)`: source offset is
    /// the warp-aware position at `from`, takes ride the same slip.
    fn audio_unlooped_slice(
        clip: &AudioClip,
        from: u64,
        to: u64,
        tempo: &TempoMap,
        id: u64,
    ) -> AudioClip {
        let mut piece = clip.clone();
        piece.id = id;
        piece.start_tick = from;
        piece.looped = false;
        piece.loop_length_ticks = None;
        piece.set_length_ticks(to.saturating_sub(from).max(1));
        piece.offset_secs = clip.source_secs_at_tick(from, tempo);
        let delta = piece.offset_secs - clip.offset_secs;
        if clip.follow_tempo || !clip.warp_markers.is_empty() {
            piece.source_window_secs = Some(
                (Self::source_secs_at_interval_end(clip, tempo, from, to) - piece.offset_secs)
                    .max(0.0),
            );
        }
        piece.takes = clip
            .takes
            .iter()
            .map(|take| AudioTake {
                name: take.name.clone(),
                file_path: take.file_path.clone(),
                offset_secs: (take.offset_secs + delta).max(0.0),
            })
            .collect();
        piece.active_take = if piece.takes.is_empty() {
            0
        } else {
            clip.active_take.min(piece.takes.len() - 1)
        };
        piece.warp_markers = rebase_warp_markers(clip, from, to);
        piece
    }

    /// A cycle-aligned looped piece of `clip` covering `[from, to)`: the
    /// window restarts at `from`, first-cycle warp pins shift with it.
    fn audio_looped_piece(clip: &AudioClip, from: u64, to: u64, id: u64) -> AudioClip {
        let cycle = clip.loop_cycle_ticks();
        let mut piece = clip.clone();
        piece.id = id;
        piece.start_tick = from;
        piece.looped = true;
        piece.loop_length_ticks = Some(cycle);
        piece.set_length_ticks(to.saturating_sub(from).max(1));
        piece.offset_secs = clip.offset_secs;
        piece.active_take = if piece.takes.is_empty() {
            0
        } else {
            clip.active_take.min(piece.takes.len() - 1)
        };
        // First-cycle pins keep their in-cycle offset at the new start.
        piece
            .warp_markers
            .retain(|marker| marker.offset_ticks > 0 && marker.offset_ticks < cycle);
        piece
    }

    /// Slices `[from, to)` of `clip` into pieces that preserve repetitions:
    /// a leading partial phase becomes an unlooped slice, and the remainder
    /// (starting on a cycle boundary) stays looped. Inner piece boundaries
    /// get no fades; outer fades stay with the first/last piece.
    fn audio_slice_pieces(
        allocate: &mut impl FnMut() -> u64,
        clip: &AudioClip,
        from: u64,
        to: u64,
        tempo: &TempoMap,
        first_id: u64,
    ) -> Vec<AudioClip> {
        if from >= to {
            return Vec::new();
        }
        let mut pieces = if !clip.looped {
            vec![Self::audio_unlooped_slice(clip, from, to, tempo, first_id)]
        } else {
            let cycle = clip.loop_cycle_ticks();
            let phase = from.saturating_sub(clip.start_tick) % cycle;
            if phase == 0 {
                vec![Self::audio_looped_piece(clip, from, to, first_id)]
            } else {
                let boundary = from.saturating_add(cycle - phase);
                let mut out = vec![Self::audio_unlooped_slice(
                    clip,
                    from,
                    to.min(boundary),
                    tempo,
                    first_id,
                )];
                if to > boundary {
                    out.push(Self::audio_looped_piece(clip, boundary, to, allocate()));
                }
                out
            }
        };
        let piece_count = pieces.len();
        for (index, piece) in pieces.iter_mut().enumerate() {
            if index > 0 {
                piece.fade_in_ticks = 0;
            }
            if index + 1 < piece_count {
                piece.fade_out_ticks = 0;
            }
        }
        pieces
    }

    /// Splits a MIDI clip at clip-local `cut`: left keeps IDs, right gets
    /// fresh ones. Looped clips are materialised first so every repetition
    /// survives; takes are sliced with their halves.
    fn split_midi_at(allocate: &mut impl FnMut() -> u64, clip: &Clip, cut: u64) -> (Clip, Clip) {
        let mut full = clip.clone();
        full.materialize_loop(allocate);
        let original_length = full.length_ticks;

        let mut left = full.clone();
        left.length_ticks = cut;
        left.notes = Self::notes_in_range(&full.notes, 0, cut);
        left.control_events = Self::controls_in_range(&full.control_events, 0, cut);
        left.takes = full
            .takes
            .iter()
            .map(|take| MidiTake {
                name: take.name.clone(),
                notes: Self::notes_in_range(&take.notes, 0, cut),
                control_events: Self::controls_in_range(&take.control_events, 0, cut),
            })
            .collect();
        left.active_take = if left.takes.is_empty() {
            0
        } else {
            full.active_take.min(left.takes.len() - 1)
        };
        left.looped = false;
        left.loop_length_ticks = None;

        let mut right = full;
        right.id = allocate();
        right.start_tick = clip.start_tick.saturating_add(cut);
        right.length_ticks = original_length - cut;
        right.notes = Self::notes_in_range(&right.notes.clone(), cut, original_length);
        for note in &mut right.notes {
            note.id = allocate();
        }
        right.control_events =
            Self::controls_in_range(&right.control_events.clone(), cut, original_length);
        for point in &mut right.control_events {
            point.id = allocate();
        }
        right.takes = right
            .takes
            .iter()
            .map(|take| MidiTake {
                name: take.name.clone(),
                notes: Self::notes_in_range(&take.notes, cut, original_length),
                control_events: Self::controls_in_range(&take.control_events, cut, original_length),
            })
            .collect();
        for take in &mut right.takes {
            for note in &mut take.notes {
                note.id = allocate();
            }
            for point in &mut take.control_events {
                point.id = allocate();
            }
        }
        right.trimmed_notes.clear();
        right.active_take = if right.takes.is_empty() {
            0
        } else {
            clip.active_take.min(right.takes.len() - 1)
        };
        right.offset_ticks = 0;
        right.looped = false;
        right.loop_length_ticks = None;
        (left, right)
    }

    /// Splits an audio clip at absolute `cut_tick` into pieces that preserve
    /// loop repetitions. The leftmost piece keeps the clip ID.
    fn split_audio_at(
        allocate: &mut impl FnMut() -> u64,
        clip: &AudioClip,
        cut: u64,
        tempo: &TempoMap,
    ) -> Vec<AudioClip> {
        let mut pieces =
            Self::audio_slice_pieces(allocate, clip, clip.start_tick, cut, tempo, clip.id);
        let rest_first_id = allocate();
        let mut rest =
            Self::audio_slice_pieces(allocate, clip, cut, clip.end_tick(), tempo, rest_first_id);
        pieces.append(&mut rest);
        let piece_count = pieces.len();
        for (index, piece) in pieces.iter_mut().enumerate() {
            if index > 0 {
                piece.fade_in_ticks = 0;
            }
            if index + 1 < piece_count {
                piece.fade_out_ticks = 0;
            }
        }
        pieces
    }

    /// Splits the MIDI clip at absolute `cut_tick`, returning the right
    /// half's ID (the left half keeps `clip_id`). Looped clips are
    /// materialised so both halves keep exactly what was audible, and takes
    /// are sliced with their halves so each can comp independently.
    pub fn split_midi_clip(&mut self, track_id: u64, clip_id: u64, cut_tick: u64) -> Option<u64> {
        let clip = self.clip(track_id, clip_id)?.clone();
        let cut = cut_tick.checked_sub(clip.start_tick)?;
        if cut == 0 || cut >= clip.length_ticks {
            return None;
        }
        let mut next_id = self.next_id.max(1);
        let mut allocate = || {
            let id = next_id;
            next_id = next_id.saturating_add(1);
            id
        };
        let (left, right) = Self::split_midi_at(&mut allocate, &clip, cut);
        let right_id = right.id;
        let track = self.track_mut(track_id).filter(|t| !t.is_frozen())?;
        let pos = track.clips.iter().position(|c| c.id == clip_id)?;
        track.clips[pos] = left;
        track.clips.push(right);
        self.next_id = next_id;
        Some(right_id)
    }

    /// Splits the audio clip at absolute `cut_tick`, returning the piece IDs
    /// (leftmost first). Used by the UI clip split so looped clips keep
    /// their repetitions instead of unlooping into silence.
    pub fn split_audio_clip(
        &mut self,
        track_id: u64,
        clip_id: u64,
        cut_tick: u64,
    ) -> Option<Vec<u64>> {
        let tempo = self.tempo_map();
        let clip = self.audio_clip(track_id, clip_id)?.clone();
        if cut_tick <= clip.start_tick || cut_tick >= clip.end_tick() {
            return None;
        }
        let mut next_id = self.next_id.max(1);
        let mut allocate = || {
            let id = next_id;
            next_id = next_id.saturating_add(1);
            id
        };
        let pieces = Self::split_audio_at(&mut allocate, &clip, cut_tick, &tempo);
        let ids: Vec<u64> = pieces.iter().map(|piece| piece.id).collect();
        let track = self.track_mut(track_id).filter(|t| !t.is_frozen())?;
        let pos = track.audio_clips.iter().position(|c| c.id == clip_id)?;
        track.audio_clips.splice(pos..pos + 1, pieces);
        self.next_id = next_id;
        Some(ids)
    }

    /// Left-trims (or extends) an audio clip so it starts at `next_start`.
    ///
    /// Looped clips trimmed inward are replaced by slice pieces
    /// ([`Self::audio_slice_pieces`]): a partial lead-in stays unlooped at
    /// its in-cycle phase and the cycle-aligned remainder keeps looping
    /// from the original offset — shifting `offset_secs` on a still-looped
    /// clip would replay the wrong window every cycle. Outward extension
    /// of a looped clip is only clean by whole cycles (phase preserved),
    /// or by backing into source before the loop window when available
    /// (prepended as an unlooped piece). Non-looped clips slip `offset_secs`
    /// along the warp curve, prune markers at/before `next_start`, and
    /// keep the remaining warped `duration_secs`.
    ///
    /// Returns the ID of the piece that keeps the original clip ID (the
    /// first piece when trimming inward, the looped remainder when
    /// extending outward), or `None` when the trim is invalid (frozen
    /// track, missing clip, `next_start` outside the clip, or an outward
    /// extension beyond the available source).
    pub fn trim_audio_clip_start(
        &mut self,
        track_id: u64,
        clip_id: u64,
        next_start: u64,
    ) -> Option<u64> {
        let tempo = self.tempo_map();
        let clip = self.audio_clip(track_id, clip_id)?.clone();
        if self.track(track_id).is_some_and(|t| t.is_frozen()) {
            return None;
        }
        let start = clip.start_tick;
        let end = clip.end_tick();
        if next_start >= end || next_start == start {
            return None;
        }
        let mut next_id = self.next_id.max(1);
        let mut allocate = || {
            let id = next_id;
            next_id = next_id.saturating_add(1);
            id
        };

        if clip.looped && next_start > start {
            let mut pieces =
                Self::audio_slice_pieces(&mut allocate, &clip, next_start, end, &tempo, clip.id);
            // The original fade-in is trimmed away with the removed audio;
            // inner boundaries already have their fades zeroed by slicing.
            if let Some(first) = pieces.first_mut() {
                let elapsed = next_start.saturating_sub(start);
                first.fade_in_ticks = first.fade_in_ticks.saturating_sub(elapsed);
            }
            let first_id = pieces.first().map(|piece| piece.id)?;
            let track = self.track_mut(track_id)?;
            let pos = track.audio_clips.iter().position(|c| c.id == clip_id)?;
            track.audio_clips.splice(pos..pos + 1, pieces);
            self.next_id = next_id;
            return Some(first_id);
        }

        if clip.looped && next_start < start {
            let cycle = clip.loop_cycle_ticks().max(1);
            let back = start - next_start;
            if back.is_multiple_of(cycle) {
                // Whole-cycle extension: phase and offset are unchanged.
                // Clamp to whole cycles within the loop budget *before*
                // moving the start, so the clip's end stays put (letting
                // `set_length_ticks` clamp afterwards would pull the end
                // left instead).
                let allowed = loop_max_length(cycle)
                    .min(self.audio_loop_length_cap(track_id, clip_id, cycle))
                    .saturating_sub(clip.length_ticks);
                let back = back.min(allowed - allowed % cycle);
                if back == 0 {
                    return None;
                }
                let track = self.track_mut(track_id)?;
                let pos = track.audio_clips.iter().position(|c| c.id == clip_id)?;
                let extended = track.audio_clips[pos].length_ticks.saturating_add(back);
                track.audio_clips[pos].start_tick = end.saturating_sub(extended);
                track.audio_clips[pos].set_length_ticks(extended);
                debug_assert_eq!(track.audio_clips[pos].end_tick(), end);
                return Some(clip_id);
            }
            // Partial extension: back into the source before the loop
            // window, if there is enough of it. Evaluate the de-looped
            // clip's warp curve extrapolated before its start.
            let mut probe = clip.clone();
            probe.looped = false;
            probe.loop_length_ticks = None;
            probe.length_ticks = cycle;
            let candidate = probe.source_secs_at_tick(next_start, &tempo);
            if candidate < -1e-9 {
                return None;
            }
            let candidate = candidate.max(0.0);
            let back_secs = (clip.offset_secs - candidate).max(0.0);
            let prepend_id = allocate();
            let mut prepend = clip.clone();
            prepend.id = prepend_id;
            prepend.start_tick = next_start;
            prepend.looped = false;
            prepend.loop_length_ticks = None;
            prepend.set_length_ticks(back);
            // The prepended piece plays straight into the loop: the clip's
            // fade-out belongs to the clip's end, not to this seam.
            prepend.fade_out_ticks = 0;
            prepend.clamp_fades();
            prepend.offset_secs = candidate;
            if clip.follow_tempo || !clip.warp_markers.is_empty() {
                prepend.source_window_secs = Some(back_secs);
            }
            let delta = candidate - clip.offset_secs;
            for take in &mut prepend.takes {
                take.offset_secs = (take.offset_secs + delta).max(0.0);
            }
            prepend.warp_markers = rebase_warp_markers(&clip, next_start, start);
            let mut remainder = clip.clone();
            remainder.fade_in_ticks = 0;
            let track = self.track_mut(track_id)?;
            let pos = track.audio_clips.iter().position(|c| c.id == clip_id)?;
            track.audio_clips.splice(pos..pos + 1, [prepend, remainder]);
            self.next_id = next_id;
            return Some(clip_id);
        }

        // Non-looped: slip along the warp curve, prune stale markers, and
        // preserve the remaining warped duration (set_length_ticks would
        // otherwise clear it for non-follow-tempo clips).
        let new_offset = clip.source_secs_at_tick(next_start, &tempo);
        if new_offset < -1e-9 {
            return None;
        }
        let new_offset = new_offset.max(0.0);
        let end_secs = clip.offset_secs + clip.source_duration_secs(&tempo);
        let remaining_secs = (end_secs - new_offset).max(0.0);
        let retained: Vec<WarpMarker> = rebase_warp_markers(&clip, next_start, end);
        let warp_duration = (!clip.warp_markers.is_empty()
            || clip.follow_tempo
            || clip.source_window_secs.is_some())
        .then_some(remaining_secs);
        let delta = new_offset - clip.offset_secs;
        let track = self.track_mut(track_id)?;
        let target = track.audio_clips.iter_mut().find(|c| c.id == clip_id)?;
        target.start_tick = next_start;
        target.set_length_ticks(end.saturating_sub(next_start).max(1));
        target.offset_secs = new_offset;
        for take in &mut target.takes {
            take.offset_secs = (take.offset_secs + delta).max(0.0);
        }
        target.warp_markers = retained;
        if let Some(duration) = warp_duration {
            target.source_window_secs = Some(duration);
        }
        Some(clip_id)
    }

    /// Inserts `length_ticks` of silence at `at_tick`: clips straddling the
    /// point are split, and everything at/after it (clips, markers, tempo
    /// points, automation) shifts later by the inserted length.
    pub fn insert_time(&mut self, at_tick: u64, length_ticks: u64) {
        if length_ticks == 0 {
            return;
        }
        let tempo = self.tempo_map();
        // Allocate split IDs from a seeded counter (written back after the
        // track loop): the old fixed-size pool silently fell back to ID 0
        // for most right-half notes/controls, corrupting note identity.
        let mut next_id = self.next_id.max(1);
        for track_idx in 0..self.tracks.len() {
            let mut allocate = || {
                let id = next_id;
                next_id = next_id.saturating_add(1);
                id
            };
            let track = &mut *self.tracks[track_idx];

            let mut clips = Vec::new();
            for clip in std::mem::take(&mut track.clips) {
                let end = clip.start_tick.saturating_add(clip.length_ticks);
                if end <= at_tick {
                    clips.push(clip);
                } else if clip.start_tick >= at_tick {
                    let mut clip = clip;
                    clip.start_tick = clip.start_tick.saturating_add(length_ticks);
                    clips.push(clip);
                } else {
                    let (left, right) =
                        Self::split_midi_at(&mut allocate, &clip, at_tick - clip.start_tick);
                    clips.push(left);
                    let mut right = right;
                    right.start_tick = right.start_tick.saturating_add(length_ticks);
                    clips.push(right);
                }
            }
            track.clips = clips;

            let mut audio = Vec::new();
            for clip in std::mem::take(&mut track.audio_clips) {
                let end = clip.end_tick();
                if end <= at_tick {
                    audio.push(clip);
                } else if clip.start_tick >= at_tick {
                    let mut clip = clip;
                    clip.start_tick = clip.start_tick.saturating_add(length_ticks);
                    audio.push(clip);
                } else {
                    let pieces = Self::split_audio_at(&mut allocate, &clip, at_tick, &tempo);
                    for mut piece in pieces {
                        if piece.start_tick >= at_tick {
                            piece.start_tick = piece.start_tick.saturating_add(length_ticks);
                        }
                        audio.push(piece);
                    }
                }
            }
            track.audio_clips = audio;

            // Frozen render tracks the audio clips: shift it wholesale when
            // it sits at/after the insertion point. A straddle would need
            // the baked file spliced, which the model cannot do — drop the
            // freeze instead so the (split) source clips play in sync.
            if let Some(mut frozen) = track.frozen.take() {
                let frozen_end = frozen.end_tick();
                if frozen_end <= at_tick {
                    track.frozen = Some(frozen);
                } else if frozen.start_tick >= at_tick {
                    frozen.start_tick = frozen.start_tick.saturating_add(length_ticks);
                    track.frozen = Some(frozen);
                }
            }

            for lane in [&mut track.volume_automation, &mut track.pan_automation] {
                for point in &mut lane.points {
                    if point.tick >= at_tick {
                        point.tick = point.tick.saturating_add(length_ticks);
                    }
                }
            }
            for send in &mut track.send_automation {
                for point in &mut send.lane.points {
                    if point.tick >= at_tick {
                        point.tick = point.tick.saturating_add(length_ticks);
                    }
                }
            }
            for param in &mut track.param_automation {
                for point in &mut param.lane.points {
                    if point.tick >= at_tick {
                        point.tick = point.tick.saturating_add(length_ticks);
                    }
                }
            }
        }
        self.next_id = next_id;
        for point in &mut self.master_volume_automation.points {
            if point.tick >= at_tick {
                point.tick = point.tick.saturating_add(length_ticks);
            }
        }
        for param in &mut self.master_param_automation {
            for point in &mut param.lane.points {
                if point.tick >= at_tick {
                    point.tick = point.tick.saturating_add(length_ticks);
                }
            }
        }
        for marker in &mut self.markers {
            if marker.tick >= at_tick {
                marker.tick = marker.tick.saturating_add(length_ticks);
            }
        }
        self.markers.sort_by_key(|m| m.tick);
        for point in &mut self.tempo_points {
            if point.tick >= at_tick {
                point.tick = point.tick.saturating_add(length_ticks);
            }
        }
        normalize_tempo_points(&mut self.tempo_points);
    }

    /// Ripple-deletes `[start_tick, end_tick)`: content inside is removed
    /// (clips are split at both edges), everything after shifts earlier.
    pub fn delete_time(&mut self, start_tick: u64, end_tick: u64) {
        if end_tick <= start_tick {
            return;
        }
        let removed = end_tick - start_tick;
        let tempo = self.tempo_map();
        // The tempo map after deletion, precomputed so shifted
        // fixed-tempo clips can be retimed from their old start to their
        // new start while the old positions are still on the clips.
        let mut after_points: Vec<TempoPoint> = self
            .tempo_points
            .iter()
            .filter(|point| !(start_tick..end_tick).contains(&point.tick))
            .map(|point| TempoPoint {
                tick: if point.tick >= end_tick {
                    point.tick - removed
                } else {
                    point.tick
                },
                bpm: point.bpm,
            })
            .collect();
        normalize_tempo_points(&mut after_points);
        let after_tempo = TempoMap::new(self.transport.bpm, &after_points);
        let mut next_id = self.next_id.max(1);
        for track_idx in 0..self.tracks.len() {
            let mut allocate = || {
                let id = next_id;
                next_id = next_id.saturating_add(1);
                id
            };
            let track = &mut *self.tracks[track_idx];

            let mut clips = Vec::new();
            for clip in std::mem::take(&mut track.clips) {
                let clip_end = clip.start_tick.saturating_add(clip.length_ticks);
                if clip_end <= start_tick {
                    clips.push(clip);
                    continue;
                }
                if clip.start_tick >= end_tick {
                    let mut clip = clip;
                    clip.start_tick -= removed;
                    clips.push(clip);
                    continue;
                }
                // Overlapping the deleted range: keep the surviving edges.
                // Looped patterns are materialised first so later cycles
                // survive the ripple exactly as played.
                let mut clip = clip;
                clip.materialize_loop(&mut allocate);
                if clip.start_tick < start_tick {
                    let cut = start_tick - clip.start_tick;
                    let mut left = clip.clone();
                    left.length_ticks = cut;
                    left.notes = Self::notes_in_range(&clip.notes, 0, cut);
                    left.control_events = Self::controls_in_range(&clip.control_events, 0, cut);
                    left.takes = clip
                        .takes
                        .iter()
                        .map(|take| MidiTake {
                            name: take.name.clone(),
                            notes: Self::notes_in_range(&take.notes, 0, cut),
                            control_events: Self::controls_in_range(&take.control_events, 0, cut),
                        })
                        .collect();
                    left.active_take = if left.takes.is_empty() {
                        0
                    } else {
                        clip.active_take.min(left.takes.len() - 1)
                    };
                    left.looped = false;
                    left.loop_length_ticks = None;
                    clips.push(left);
                }
                if clip_end > end_tick {
                    let cut = end_tick - clip.start_tick;
                    let mut right = clip.clone();
                    if clip.start_tick >= start_tick {
                        // No left survivor: the right part keeps the clip ID.
                    } else {
                        right.id = allocate();
                    }
                    right.start_tick = end_tick - removed;
                    right.length_ticks = clip_end - end_tick;
                    right.notes = Self::notes_in_range(&clip.notes, cut, clip.length_ticks);
                    if clip.start_tick < start_tick {
                        for note in &mut right.notes {
                            note.id = allocate();
                        }
                    }
                    right.control_events =
                        Self::controls_in_range(&clip.control_events, cut, clip.length_ticks);
                    if clip.start_tick < start_tick {
                        for point in &mut right.control_events {
                            point.id = allocate();
                        }
                    }
                    right.trimmed_notes.clear();
                    right.takes = clip
                        .takes
                        .iter()
                        .map(|take| MidiTake {
                            name: take.name.clone(),
                            notes: Self::notes_in_range(&take.notes, cut, clip.length_ticks),
                            control_events: Self::controls_in_range(
                                &take.control_events,
                                cut,
                                clip.length_ticks,
                            ),
                        })
                        .collect();
                    if clip.start_tick < start_tick {
                        for take in &mut right.takes {
                            for note in &mut take.notes {
                                note.id = allocate();
                            }
                            for point in &mut take.control_events {
                                point.id = allocate();
                            }
                        }
                    }
                    right.active_take = if right.takes.is_empty() {
                        0
                    } else {
                        clip.active_take.min(right.takes.len() - 1)
                    };
                    right.offset_ticks = 0;
                    right.looped = false;
                    right.loop_length_ticks = None;
                    clips.push(right);
                }
            }
            track.clips = clips;

            let mut audio = Vec::new();
            for clip in std::mem::take(&mut track.audio_clips) {
                let clip_end = clip.end_tick();
                if clip_end <= start_tick {
                    audio.push(clip);
                    continue;
                }
                if clip.start_tick >= end_tick {
                    let mut clip = clip;
                    let new_start = clip.start_tick - removed;
                    clip.retime(&tempo, &after_tempo, new_start);
                    audio.push(clip);
                    continue;
                }
                if clip.start_tick < start_tick {
                    let mut pieces = Self::audio_slice_pieces(
                        &mut allocate,
                        &clip,
                        clip.start_tick,
                        start_tick,
                        &tempo,
                        clip.id,
                    );
                    if let Some(last) = pieces.last_mut() {
                        last.fade_out_ticks = 0;
                    }
                    audio.extend(pieces);
                }
                if clip_end > end_tick {
                    let first_id = if clip.start_tick >= start_tick {
                        clip.id
                    } else {
                        allocate()
                    };
                    let mut pieces = Self::audio_slice_pieces(
                        &mut allocate,
                        &clip,
                        end_tick,
                        clip_end,
                        &tempo,
                        first_id,
                    );
                    for piece in &mut pieces {
                        let new_start = piece.start_tick - removed;
                        piece.retime(&tempo, &after_tempo, new_start);
                    }
                    if let Some(first) = pieces.first_mut() {
                        first.fade_in_ticks = 0;
                    }
                    audio.extend(pieces);
                }
            }
            track.audio_clips = audio;

            // Frozen render tracks the audio clips: shift it wholesale when
            // it sits at/after the deleted range; drop the freeze when the
            // range touches its interior (the baked file cannot be spliced,
            // and the surviving source clips play the edited timeline).
            if let Some(mut frozen) = track.frozen.take() {
                let frozen_end = frozen.end_tick();
                if frozen_end <= start_tick {
                    track.frozen = Some(frozen);
                } else if frozen.start_tick >= end_tick {
                    let new_start = frozen.start_tick - removed;
                    frozen.retime(&tempo, &after_tempo, new_start);
                    track.frozen = Some(frozen);
                }
            }

            for lane in [&mut track.volume_automation, &mut track.pan_automation] {
                lane.points
                    .retain(|p| !(start_tick..end_tick).contains(&p.tick));
                for point in &mut lane.points {
                    if point.tick >= end_tick {
                        point.tick -= removed;
                    }
                }
            }
            for send in &mut track.send_automation {
                send.lane
                    .points
                    .retain(|p| !(start_tick..end_tick).contains(&p.tick));
                for point in &mut send.lane.points {
                    if point.tick >= end_tick {
                        point.tick -= removed;
                    }
                }
            }
            for param in &mut track.param_automation {
                param
                    .lane
                    .points
                    .retain(|p| !(start_tick..end_tick).contains(&p.tick));
                for point in &mut param.lane.points {
                    if point.tick >= end_tick {
                        point.tick -= removed;
                    }
                }
            }
        }
        self.next_id = next_id;
        self.master_volume_automation
            .points
            .retain(|p| !(start_tick..end_tick).contains(&p.tick));
        for point in &mut self.master_volume_automation.points {
            if point.tick >= end_tick {
                point.tick -= removed;
            }
        }
        for param in &mut self.master_param_automation {
            param
                .lane
                .points
                .retain(|p| !(start_tick..end_tick).contains(&p.tick));
            for point in &mut param.lane.points {
                if point.tick >= end_tick {
                    point.tick -= removed;
                }
            }
        }
        self.markers
            .retain(|marker| !(start_tick..end_tick).contains(&marker.tick));
        for marker in &mut self.markers {
            if marker.tick >= end_tick {
                marker.tick -= removed;
            }
        }
        self.tempo_points
            .retain(|point| !(start_tick..end_tick).contains(&point.tick));
        for point in &mut self.tempo_points {
            if point.tick >= end_tick {
                point.tick -= removed;
            }
        }
        normalize_tempo_points(&mut self.tempo_points);
    }

    /// Duplicates `[start_tick, end_tick)`: inserts the section length at
    /// `end_tick` and copies the section (clips sliced to the range, markers,
    /// tempo points, automation) into the inserted space.
    pub fn duplicate_time(&mut self, start_tick: u64, end_tick: u64) {
        if end_tick <= start_tick {
            return;
        }
        let len = end_tick - start_tick;
        let tempo = self.tempo_map();

        // Snapshot the section (IDs are placeholders, reassigned on insert).
        let mut midi_copies: Vec<(usize, Clip)> = Vec::new();
        let mut audio_copies: Vec<(usize, AudioClip)> = Vec::new();
        // Tracks whose frozen render overlaps the section: the baked file
        // gains no duplicated audio in the inserted space, so the freeze
        // is dropped (source clips duplicate in lockstep below).
        let mut frozen_invalidated: Vec<usize> = Vec::new();
        let mut auto_copies: Vec<(usize, u8, Option<usize>, AutomationPoint)> = Vec::new();
        let mut send_auto_copies: Vec<(usize, u64, AutomationPoint)> = Vec::new();
        let mut master_volume_copies: Vec<AutomationPoint> = Vec::new();
        let mut master_param_copies: Vec<(usize, AutomationPoint)> = Vec::new();
        for (index, track) in self.tracks.iter().enumerate() {
            let track = &**track;
            if let Some(frozen) = &track.frozen
                && frozen.start_tick < end_tick
                && frozen.end_tick() > start_tick
            {
                frozen_invalidated.push(index);
            }
            for clip in &track.clips {
                let clip_end = clip.start_tick.saturating_add(clip.length_ticks);
                let from = clip.start_tick.max(start_tick);
                let to = clip_end.min(end_tick);
                if from >= to {
                    continue;
                }
                let mut copy = clip.clone();
                copy.materialize_loop(&mut || 0);
                copy.id = 0;
                copy.start_tick = from.saturating_add(len);
                copy.length_ticks = to - from;
                copy.notes = Self::notes_in_range(
                    &copy.notes.clone(),
                    from - clip.start_tick,
                    to - clip.start_tick,
                );
                copy.control_events = Self::controls_in_range(
                    &copy.control_events.clone(),
                    from - clip.start_tick,
                    to - clip.start_tick,
                );
                copy.trimmed_notes.clear();
                copy.takes = copy
                    .takes
                    .iter()
                    .map(|take| MidiTake {
                        name: take.name.clone(),
                        notes: Self::notes_in_range(
                            &take.notes,
                            from - clip.start_tick,
                            to - clip.start_tick,
                        ),
                        control_events: Self::controls_in_range(
                            &take.control_events,
                            from - clip.start_tick,
                            to - clip.start_tick,
                        ),
                    })
                    .collect();
                copy.active_take = if copy.takes.is_empty() {
                    0
                } else {
                    clip.active_take.min(copy.takes.len() - 1)
                };
                copy.offset_ticks = 0;
                copy.looped = false;
                copy.loop_length_ticks = None;
                midi_copies.push((index, copy));
            }
            for clip in &track.audio_clips {
                let clip_end = clip.end_tick();
                let from = clip.start_tick.max(start_tick);
                let to = clip_end.min(end_tick);
                if from >= to {
                    continue;
                }
                let pieces = Self::audio_slice_pieces(&mut || 0, clip, from, to, &tempo, 0);
                let piece_count = pieces.len();
                for (piece_index, mut piece) in pieces.into_iter().enumerate() {
                    piece.id = 0;
                    piece.start_tick = piece.start_tick.saturating_add(len);
                    if piece_index == 0 && from != clip.start_tick {
                        piece.fade_in_ticks = 0;
                    }
                    if piece_index + 1 == piece_count && to != clip_end {
                        piece.fade_out_ticks = 0;
                    }
                    audio_copies.push((index, piece));
                }
            }
            for (slot, _, lane) in [
                (0_u8, None::<usize>, &track.volume_automation),
                (1_u8, None, &track.pan_automation),
            ] {
                for point in lane
                    .points
                    .iter()
                    .filter(|p| (start_tick..end_tick).contains(&p.tick))
                {
                    auto_copies.push((
                        index,
                        slot,
                        None,
                        AutomationPoint {
                            tick: point.tick.saturating_add(len),
                            ..*point
                        },
                    ));
                }
            }
            for (param_index, param) in track.param_automation.iter().enumerate() {
                for point in param
                    .lane
                    .points
                    .iter()
                    .filter(|p| (start_tick..end_tick).contains(&p.tick))
                {
                    auto_copies.push((
                        index,
                        2,
                        Some(param_index),
                        AutomationPoint {
                            tick: point.tick.saturating_add(len),
                            ..*point
                        },
                    ));
                }
            }
            for send in &track.send_automation {
                for point in send
                    .lane
                    .points
                    .iter()
                    .filter(|p| (start_tick..end_tick).contains(&p.tick))
                {
                    send_auto_copies.push((
                        index,
                        send.return_id,
                        AutomationPoint {
                            tick: point.tick.saturating_add(len),
                            ..*point
                        },
                    ));
                }
            }
        }
        master_volume_copies.extend(
            self.master_volume_automation
                .points
                .iter()
                .filter(|p| (start_tick..end_tick).contains(&p.tick))
                .map(|point| AutomationPoint {
                    tick: point.tick.saturating_add(len),
                    ..*point
                }),
        );
        for (param_index, param) in self.master_param_automation.iter().enumerate() {
            for point in param
                .lane
                .points
                .iter()
                .filter(|p| (start_tick..end_tick).contains(&p.tick))
            {
                master_param_copies.push((
                    param_index,
                    AutomationPoint {
                        tick: point.tick.saturating_add(len),
                        ..*point
                    },
                ));
            }
        }
        let marker_copies: Vec<Marker> = self
            .markers
            .iter()
            .filter(|m| (start_tick..end_tick).contains(&m.tick))
            .map(|m| Marker {
                tick: m.tick.saturating_add(len),
                ..m.clone()
            })
            .collect();
        let tempo_copies: Vec<TempoPoint> = self
            .tempo_points
            .iter()
            .filter(|p| (start_tick..end_tick).contains(&p.tick))
            .map(|p| TempoPoint {
                tick: p.tick.saturating_add(len),
                ..*p
            })
            .collect();

        self.insert_time(end_tick, len);
        for index in frozen_invalidated {
            self.tracks[index].frozen = None;
        }

        for (index, mut copy) in midi_copies {
            copy.id = self.allocate_id();
            let mut notes = std::mem::take(&mut copy.notes);
            for note in &mut notes {
                note.id = self.allocate_id();
            }
            copy.notes = notes;
            let mut points = std::mem::take(&mut copy.control_events);
            for point in &mut points {
                point.id = self.allocate_id();
            }
            copy.control_events = points;
            for take in &mut copy.takes {
                for note in &mut take.notes {
                    note.id = self.allocate_id();
                }
                for point in &mut take.control_events {
                    point.id = self.allocate_id();
                }
            }
            self.tracks[index].clips.push(copy);
        }
        for (index, mut copy) in audio_copies {
            copy.id = self.allocate_id();
            self.tracks[index].audio_clips.push(copy);
        }
        for (index, slot, param_index, point) in auto_copies {
            let track = &mut *self.tracks[index];
            let lane = match (slot, param_index) {
                (0, _) => &mut track.volume_automation,
                (1, _) => &mut track.pan_automation,
                _ => match param_index.and_then(|i| track.param_automation.get_mut(i)) {
                    Some(param) => &mut param.lane,
                    None => continue,
                },
            };
            lane.points.push(point);
            lane.points.sort_by_key(|p| p.tick);
        }
        for (index, return_id, point) in send_auto_copies {
            let track = &mut *self.tracks[index];
            let lane = if let Some(send) = track
                .send_automation
                .iter_mut()
                .find(|send| send.return_id == return_id)
            {
                &mut send.lane
            } else {
                if track.send_automation.len() >= MAX_RETURNS {
                    continue;
                }
                track.send_automation.push(SendLane {
                    return_id,
                    lane: AutomationLane::default(),
                });
                &mut track.send_automation.last_mut().unwrap().lane
            };
            lane.points.push(point);
            lane.points.sort_by_key(|p| p.tick);
        }
        self.master_volume_automation
            .points
            .extend(master_volume_copies);
        self.master_volume_automation.points.sort_by_key(|p| p.tick);
        for (param_index, point) in master_param_copies {
            if let Some(param) = self.master_param_automation.get_mut(param_index) {
                param.lane.points.push(point);
                param.lane.points.sort_by_key(|p| p.tick);
            }
        }
        for mut marker in marker_copies {
            marker.id = self.allocate_id();
            self.markers.push(marker);
        }
        self.markers.sort_by_key(|m| m.tick);
        // The copy must start at the tempo the section started at. Without
        // a point at the copy's start the copy would inherit the tempo the
        // section *ended* on, so its fixed-tempo audio (seconds-based
        // length) and its MIDI would drift against the original — the
        // same timing `delete_time` preserves by retiming. A point the
        // section has at its own start is copied to the same tick below
        // and wins (later points replace earlier ones at one tick).
        let start_bpm = tempo.bpm_at_tick(start_tick);
        if (start_bpm - tempo.bpm_at_tick(end_tick - 1)).abs() > f64::EPSILON {
            self.tempo_points.push(TempoPoint {
                tick: end_tick,
                bpm: start_bpm,
            });
        }
        self.tempo_points.extend(tempo_copies);
        normalize_tempo_points(&mut self.tempo_points);
    }

    /// Flattens all project track clips into a sorted immutable [`SequenceData`] snapshot.
    ///
    /// Includes events from all tracks regardless of `muted` or `solo` flags because the
    /// real-time audio mixer gates tracks click-free without rebuilding sequences.
    /// Notes starting at or beyond `clip.length_ticks` (or inside zero-length clips) are skipped,
    /// and note end ticks are clamped to `clip.start_tick + clip.length_ticks`.
    #[must_use]
    pub fn compile_sequence(&self) -> SequenceData {
        let mut events = Vec::new();
        let mut control_events = Vec::new();

        for track in self.tracks.iter().filter(|t| !t.is_frozen()) {
            for clip in &track.clips {
                if clip.length_ticks == 0 || clip.muted {
                    continue;
                }
                // Looped clips tile their pattern (notes + controls) every
                // cycle via the shared bounded traversal.
                let cycle = if clip.looped {
                    clip.loop_cycle_ticks()
                } else {
                    clip.length_ticks.max(1)
                };
                for (point, local) in clip.effective_control_occurrences() {
                    if control_events.len() >= MAX_COMPILED_CONTROL_EVENTS {
                        break;
                    }
                    if !point.kind.is_persistable() {
                        continue;
                    }
                    control_events.push(crate::command::ControlEvent {
                        tick: clip.start_tick.saturating_add(local),
                        track_id: track.id,
                        kind: point.kind,
                        value: point.kind.clamp_value(point.value),
                    });
                }
                for (note, occ_start, occ_end) in clip.effective_note_occurrences() {
                    if events.len() + 2 > MAX_COMPILED_NOTE_EVENTS {
                        break;
                    }
                    let velocity = note.velocity.clamp(1, 127);
                    let pitch = note.pitch.min(127);
                    let start = clip.start_tick.saturating_add(occ_start);
                    let end = clip.start_tick.saturating_add(occ_end);
                    if end <= start {
                        continue;
                    }
                    // Iterations get deterministic collision-free IDs so the
                    // index/synth never confuse overlapping repeats.
                    let iter = occ_start / cycle;
                    let note_id = if iter == 0 {
                        note.id
                    } else {
                        crate::voice::derive_note_id(
                            note.id,
                            crate::voice::NoteSalt::LoopIteration(iter),
                        )
                    };
                    events.push(NoteEvent {
                        tick: start,
                        kind: NoteEventKind::NoteOn,
                        track_id: track.id,
                        note_id,
                        pitch,
                        velocity,
                    });
                    events.push(NoteEvent {
                        tick: end,
                        kind: NoteEventKind::NoteOff,
                        track_id: track.id,
                        note_id,
                        pitch,
                        velocity: 0,
                    });
                }
            }
        }

        events.sort_by_key(|ev| {
            (
                ev.tick,
                ev.kind.sort_order(),
                ev.track_id,
                ev.pitch,
                ev.note_id,
            )
        });

        control_events.sort_by_key(|ev| (ev.tick, ev.track_id, ev.kind.order_key()));

        let automation = self
            .tracks
            .iter()
            .filter(|track| !track.is_frozen())
            .filter_map(|track| {
                let lane = |lane: &AutomationLane| {
                    if lane.is_active() {
                        lane.points.clone()
                    } else {
                        Vec::new()
                    }
                };
                let (volume, pan) = (lane(&track.volume_automation), lane(&track.pan_automation));
                let sends: Vec<crate::command::SendAutomation> = track
                    .send_automation
                    .iter()
                    .filter(|send| send.lane.is_active())
                    .map(|send| crate::command::SendAutomation {
                        return_id: send.return_id,
                        points: send.lane.points.clone(),
                    })
                    .collect();
                let params: Vec<ParamAutomation> = track
                    .param_automation
                    .iter()
                    .filter(|p| p.lane.is_active())
                    .map(|p| ParamAutomation {
                        slot: p.slot,
                        param_id: p.param_id,
                        min: p.min,
                        max: p.max,
                        stepped: p.stepped,
                        points: p.lane.points.clone(),
                    })
                    .collect();
                (!volume.is_empty() || !pan.is_empty() || !sends.is_empty() || !params.is_empty())
                    .then_some(TrackAutomation {
                        track_id: track.id,
                        volume,
                        pan,
                        sends,
                        params,
                    })
            })
            .collect();
        let master_volume = if self.master_volume_automation.is_active() {
            self.master_volume_automation.points.clone()
        } else {
            Vec::new()
        };
        let master_params: Vec<ParamAutomation> = self
            .master_param_automation
            .iter()
            .filter(|p| p.lane.is_active())
            .map(|p| ParamAutomation {
                slot: p.slot,
                param_id: p.param_id,
                min: p.min,
                max: p.max,
                stepped: p.stepped,
                points: p.lane.points.clone(),
            })
            .collect();
        SequenceData {
            events,
            control_events,
            automation,
            master_volume,
            master_params,
        }
    }
}

/// Small, fast, deterministic mixing function used to derive per-note variation.
const fn splitmix64(state: u64) -> u64 {
    let mut z = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[must_use]
pub fn midi_target_track_id(target: &MidiLearnTarget) -> Option<u64> {
    match target {
        MidiLearnTarget::TrackVolume { track_id }
        | MidiLearnTarget::TrackPan { track_id }
        | MidiLearnTarget::TrackMute { track_id }
        | MidiLearnTarget::TrackSolo { track_id }
        | MidiLearnTarget::TrackSend { track_id, .. }
        | MidiLearnTarget::TrackMacro { track_id, .. }
        | MidiLearnTarget::ClapParam { track_id, .. } => Some(*track_id),
        MidiLearnTarget::TransportPlay
        | MidiLearnTarget::TransportStop
        | MidiLearnTarget::TransportRecord
        | MidiLearnTarget::MasterVolume => None,
    }
}

fn repair_unique_id(id: &mut u64, seen_ids: &mut HashSet<u64>, next_fresh: &mut u64) -> bool {
    if *id == 0 || !seen_ids.insert(*id) {
        let assigned = *next_fresh;
        *next_fresh = next_fresh.saturating_add(1);
        *id = assigned;
        seen_ids.insert(assigned);
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_duration_stays_fixed_across_tempo_edits_and_moves() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let beat = u64::from(PPQ);
        let id = project
            .add_audio_clip(track, "Sample", "sample.wav", beat / 2, beat * 2)
            .unwrap();
        let old = project.tempo_map();
        project.tempo_points.push(TempoPoint {
            tick: beat,
            bpm: 60.0,
        });
        project.retime_audio_for_tempo(&old);
        let clip = project.audio_clip(track, id).unwrap();
        assert_eq!(clip.end_tick(), beat + beat * 3 / 4);
        assert_eq!(clip.source_window_secs, Some(1.0));

        assert!(project.move_audio_clip(track, id, 2 * beat));
        let moved = project.audio_clip(track, id).unwrap();
        assert_eq!(moved.length_ticks, beat);
        assert_eq!(moved.offset_secs, 0.0);

        let old = project.tempo_map();
        project.tempo_points.clear();
        project.retime_audio_for_tempo(&old);
        assert_eq!(
            project.audio_clip(track, id).unwrap().length_ticks,
            2 * beat
        );
    }

    fn trim_fixture() -> Clip {
        let note = |id, pitch, start_tick, duration_ticks| MidiNote {
            id,
            pitch,
            velocity: 100,
            start_tick,
            duration_ticks,
        };
        Clip {
            id: 1,
            name: "Trim".to_owned(),
            start_tick: 1_920,
            length_ticks: 3_840,
            notes: vec![note(10, 60, 0, 1_920), note(11, 64, 1_920, 960)],
            trimmed_notes: Vec::new(),
            offset_ticks: 0,
            control_events: Vec::new(),
            looped: false,
            loop_length_ticks: None,
            takes: Vec::new(),
            active_take: 0,
            muted: false,
            color: None,
        }
    }

    fn sounding(clip: &Clip) -> Vec<(u8, u64, u64)> {
        let mut notes: Vec<_> = clip
            .notes
            .iter()
            .map(|n| (n.pitch, clip.start_tick + n.start_tick, n.duration_ticks))
            .collect();
        notes.sort_unstable();
        notes
    }

    #[test]
    fn join_clips_preserves_what_was_audible() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips.clear();
        let a = project.add_clip(track, "A", 960, 960).unwrap();
        let b = project.add_clip(track, "B", 3_840, 960).unwrap();
        let other = project.add_clip(track, "Untouched", 7_680, 960).unwrap();
        project.add_note(track, a, 60, 100, 0, 1_920).unwrap(); // overruns A's end
        project.add_note(track, b, 64, 90, 480, 240).unwrap();
        let hidden = project.add_note(track, b, 67, 90, 0, 240).unwrap();
        project
            .clip_mut(track, b)
            .unwrap()
            .notes
            .iter_mut()
            .find(|n| n.id == hidden)
            .unwrap()
            .start_tick = 2_000;
        let before = project.compile_sequence();

        assert_eq!(project.join_clips(track, &[b, a]), Some(a));
        let clips = &project.tracks[0].clips;
        assert_eq!(clips.len(), 2);
        let joined = project.clip(track, a).unwrap();
        assert_eq!(
            (joined.name.as_str(), joined.start_tick, joined.length_ticks),
            ("A", 960, 3_840)
        );
        let notes: Vec<_> = joined
            .notes
            .iter()
            .map(|n| (n.pitch, n.start_tick, n.duration_ticks))
            .collect();
        assert_eq!(notes, vec![(60, 0, 960), (64, 3_360, 240)]);
        assert!(project.clip(track, other).is_some());
        assert_eq!(
            project.compile_sequence(),
            before,
            "joining must not change playback"
        );

        assert_eq!(project.join_clips(track, &[a]), None);
    }

    #[test]
    fn legato_joins_notes_and_keeps_chords_together() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips.clear();
        let clip = project.add_clip(track, "Legato", 0, 3_840).unwrap();
        let a = project.add_note(track, clip, 60, 100, 0, 120).unwrap();
        let a2 = project.add_note(track, clip, 64, 100, 0, 960).unwrap(); // chord, too long
        let b = project.add_note(track, clip, 67, 100, 480, 60).unwrap();
        let c = project.add_note(track, clip, 72, 100, 1_920, 240).unwrap();

        assert_eq!(project.legato_notes(track, clip, &[]), 3);
        let duration = |p: &Project, id| {
            p.clip(track, clip)
                .unwrap()
                .notes
                .iter()
                .find(|n| n.id == id)
                .unwrap()
                .duration_ticks
        };
        assert_eq!(duration(&project, a), 480);
        assert_eq!(duration(&project, a2), 480);
        assert_eq!(duration(&project, b), 1_440);
        assert_eq!(duration(&project, c), 240, "the last note keeps its length");
        assert_eq!(project.legato_notes(track, clip, &[]), 0, "already legato");

        // With a selection, the next note is the next *selected* one.
        assert_eq!(project.legato_notes(track, clip, &[a, c]), 1);
        assert_eq!(duration(&project, a), 1_920);
    }

    #[test]
    fn humanize_is_bounded_repeatable_and_seed_dependent() {
        let mut base = Project::demo_4bar();
        let track = base.tracks[0].id;
        let clip = base.tracks[0].clips[0].id;
        let original = base.clip(track, clip).unwrap().notes.clone();

        let run = |seed| {
            let mut p = base.clone();
            let changed = p.humanize_notes(track, clip, &[], 20, 10, seed);
            (changed, p.clip(track, clip).unwrap().notes.clone())
        };
        let (changed, notes) = run(1);
        assert!(changed > original.len() / 2);
        for (before, after) in original.iter().zip(&notes) {
            assert_eq!(before.id, after.id);
            assert_eq!(before.duration_ticks, after.duration_ticks);
            assert!(before.start_tick.abs_diff(after.start_tick) <= 20);
            assert!(before.velocity.abs_diff(after.velocity) <= 10);
            assert!((1..=127).contains(&after.velocity));
        }
        assert_eq!(run(1).1, notes, "same seed, same result");
        assert_ne!(run(2).1, notes, "a new seed varies differently");

        // Only selected notes move.
        let picked = original[0].id;
        let mut p = base.clone();
        p.humanize_notes(track, clip, &[picked], 20, 10, 3);
        let after = &p.clip(track, clip).unwrap().notes;
        assert_eq!(after[1..], original[1..]);
        assert!(base.humanize_notes(track, clip, &[], 0, 0, 9) == 0);
    }

    #[test]
    fn control_points_trim_join_and_sanitize_with_notes() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip = project.add_clip(track, "Ctrl", 960, 3_840).unwrap();
        let bend = project
            .add_control_point(track, clip, MidiControlKind::PitchBend, 0, 4096)
            .unwrap();
        let sustain = project
            .add_control_point(track, clip, MidiControlKind::ControlChange(64), 960, 127)
            .unwrap();
        project
            .add_control_point(track, clip, MidiControlKind::ControlChange(1), 1_920, 90)
            .unwrap();
        // Upsert: same kind+tick updates the value and keeps the ID.
        assert_eq!(
            project.add_control_point(track, clip, MidiControlKind::PitchBend, 0, -4096),
            Some(bend)
        );
        let points = |p: &Project| {
            p.clip(track, clip)
                .unwrap()
                .control_events
                .iter()
                .map(|pt| (pt.tick, pt.kind, pt.value))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            points(&project),
            vec![
                (0, MidiControlKind::PitchBend, -4096),
                (960, MidiControlKind::ControlChange(64), 127),
                (1_920, MidiControlKind::ControlChange(1), 90),
            ]
        );

        // Inward left trim drops points before the cut and shifts the rest.
        project.clip_mut(track, clip).unwrap().trim_left(960 + 960);
        assert_eq!(
            points(&project),
            vec![
                (0, MidiControlKind::ControlChange(64), 127),
                (960, MidiControlKind::ControlChange(1), 90),
            ]
        );
        // Extending left shifts points right, staying aligned with notes.
        project.clip_mut(track, clip).unwrap().trim_left(960);
        assert_eq!(
            points(&project),
            vec![
                (960, MidiControlKind::ControlChange(64), 127),
                (1_920, MidiControlKind::ControlChange(1), 90),
            ]
        );
        assert!(project.move_control_point(track, clip, sustain, 480, 0));
        assert_eq!(
            points(&project)[0],
            (480, MidiControlKind::ControlChange(64), 0)
        );
        assert_eq!(project.delete_control_points(track, clip, &[sustain]), 1);

        // Joining clips shifts control points with their clips.
        let other = project.add_clip(track, "Ctrl B", 4_800, 960).unwrap();
        project
            .add_control_point(track, other, MidiControlKind::PitchBend, 240, 8191)
            .unwrap();
        let joined = project.join_clips(track, &[clip, other]).unwrap();
        let joined_points: Vec<_> = project
            .clip(track, joined)
            .unwrap()
            .control_events
            .iter()
            .map(|pt| (pt.tick, pt.kind, pt.value))
            .collect();
        assert_eq!(
            joined_points,
            vec![
                (1_920, MidiControlKind::ControlChange(1), 90),
                (4_080, MidiControlKind::PitchBend, 8191),
            ]
        );

        // Sanitizing clamps values and drops channel-mode CCs.
        let mut wild = Project::demo_4bar();
        let t = wild.tracks[0].id;
        let c = wild.tracks[0].clips[0].id;
        wild.clip_mut(t, c).unwrap().control_events = vec![
            MidiControlPoint {
                id: 9001,
                tick: 0,
                kind: MidiControlKind::ControlChange(64),
                value: 999,
            },
            MidiControlPoint {
                id: 9002,
                tick: 10,
                kind: MidiControlKind::ControlChange(123),
                value: 127,
            },
            MidiControlPoint {
                id: 9003,
                tick: 20,
                kind: MidiControlKind::PitchBend,
                value: 30_000,
            },
        ];
        let mut clean = wild.sanitized();
        let kept: Vec<_> = clean.tracks[0].clips[0]
            .control_events
            .iter()
            .map(|p| (p.kind, p.value))
            .collect();
        assert_eq!(
            kept,
            vec![
                (MidiControlKind::ControlChange(64), 127),
                (MidiControlKind::PitchBend, 8191),
            ]
        );
        clean.ensure_valid_next_id();
        assert!(
            clean.next_id > 9003,
            "control point IDs stay in the global space"
        );
    }

    #[test]
    fn audio_take_switch_mirrors_file_and_offset_and_sanitizes() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "Take", "a.wav", 0, 1_920)
            .unwrap();
        project.audio_clip_mut(track, clip).unwrap().takes = vec![
            AudioTake {
                name: "Take 1".to_owned(),
                file_path: "a.wav".to_owned(),
                offset_secs: 0.0,
            },
            AudioTake {
                name: "Take 2".to_owned(),
                file_path: "b.wav".to_owned(),
                offset_secs: 1.5,
            },
        ];
        assert!(project.set_audio_clip_take(track, clip, 1));
        let ac = project.audio_clip(track, clip).unwrap();
        assert_eq!((ac.file_path.as_str(), ac.offset_secs), ("b.wav", 1.5));
        assert!(
            !project.set_audio_clip_take(track, clip, 1),
            "already active"
        );
        assert!(!project.set_audio_clip_take(track, clip, 9), "out of range");
        assert!(project.set_audio_clip_take(track, clip, 0));
        let ac = project.audio_clip(track, clip).unwrap();
        assert_eq!((ac.file_path.as_str(), ac.offset_secs), ("a.wav", 0.0));

        // Sanitizing clamps a wild active_take and drops file-less takes.
        let ac = project.audio_clip_mut(track, clip).unwrap();
        ac.active_take = 99;
        ac.takes.push(AudioTake {
            name: "Broken".to_owned(),
            file_path: "  ".to_owned(),
            offset_secs: -3.0,
        });
        let clean = project.sanitized();
        let ac = clean.audio_clip(track, clip).unwrap();
        assert_eq!(ac.takes.len(), 2);
        assert_eq!(ac.active_take, 1);
        // Clip fields are authoritative: sanitize mirrors them INTO the
        // active take instead of overwriting the clip from the stale take.
        assert_eq!((ac.file_path.as_str(), ac.offset_secs), ("a.wav", 0.0));
        assert_eq!(
            (ac.takes[1].file_path.as_str(), ac.takes[1].offset_secs),
            ("a.wav", 0.0)
        );
    }

    #[test]
    fn thinning_collapses_ramps_and_preserves_curves() {
        // Straight ramp: collapses to the two endpoints.
        let mut ramp: Vec<AutomationPoint> = (0..=100)
            .map(|i| AutomationPoint {
                tick: i * 10,
                value: i as f32 / 100.0,
                curve: 0.0,
            })
            .collect();
        thin_automation_points(&mut ramp, 0, 0.01);
        assert_eq!(ramp.len(), 2, "{ramp:?}");
        assert_eq!((ramp[0].tick, ramp[1].tick), (0, 1_000));

        // Curved gesture: the peak survives and deviation stays within epsilon.
        let mut curved: Vec<AutomationPoint> = (0..=100)
            .map(|i| AutomationPoint {
                tick: i * 10,
                value: ((i as f32 / 100.0) * std::f32::consts::PI).sin(),
                curve: 0.0,
            })
            .collect();
        let original = curved.clone();
        thin_automation_points(&mut curved, 0, 0.05);
        assert!(
            curved.len() > 2 && curved.len() < original.len(),
            "{} points",
            curved.len()
        );
        for point in &original {
            let value = automation_value(&curved, point.tick).unwrap_or(0.0);
            assert!(
                (value - point.value).abs() <= 0.05 + 1e-6,
                "deviation at {}: {value} vs {}",
                point.tick,
                point.value
            );
        }

        // Min gap: kept points stay at least the gap apart (step edges excepted).
        let mut steps: Vec<AutomationPoint> = (0..=100)
            .map(|i| AutomationPoint {
                tick: i * 10,
                value: if i < 50 { 0.0 } else { 1.0 },
                curve: 0.0,
            })
            .collect();
        thin_automation_points(&mut steps, 200, 0.01);
        for pair in steps.windows(2) {
            assert!(
                pair[1].tick - pair[0].tick >= 200 || pair[1].tick == 1_000 || pair[0].tick == 0,
                "kept points too close: {pair:?}"
            );
        }
    }

    #[test]
    fn automation_follow_moves_duplicates_and_removes_with_clips() {
        let mut project = Project::demo_4bar();
        let from = project.tracks[0].id;
        let to = project.add_track("Dest").unwrap();
        let track = project.track_mut(from).unwrap();
        track.volume_automation = AutomationLane {
            enabled: true,
            points: vec![
                AutomationPoint {
                    tick: 0,
                    value: 0.5,
                    curve: 0.0,
                },
                AutomationPoint {
                    tick: 960,
                    value: 0.8,
                    curve: 0.0,
                },
                AutomationPoint {
                    tick: 3_840,
                    value: 0.2,
                    curve: 0.0,
                },
            ],
        };

        // Move [0,1920) to the other track shifted +1920.
        project.carry_automation_on_move(from, to, 0, 1_920, 1_920);
        let ticks = |p: &Project, t: u64| -> Vec<u64> {
            p.track(t)
                .unwrap()
                .volume_automation
                .points
                .iter()
                .map(|pt| pt.tick)
                .collect()
        };
        assert_eq!(ticks(&project, from), vec![3_840]);
        assert_eq!(ticks(&project, to), vec![1_920, 2_880]);

        // Duplicate the remaining source point back onto the destination
        // (same tick as an existing point: the copy replaces its value).
        project.duplicate_automation_in_span(from, to, 3_840, 4_800, -1_920);
        assert_eq!(ticks(&project, to), vec![1_920, 2_880]);
        assert_eq!(
            project.track(to).unwrap().volume_automation.points[0].value,
            0.2
        );
        assert_eq!(ticks(&project, from), vec![3_840], "duplicate keeps source");

        // Remove the span from the destination.
        project.remove_automation_in_span(to, 1_920, 2_880);
        assert_eq!(ticks(&project, to), vec![2_880]);
    }

    #[test]
    fn param_automation_drag_to_track_without_lane_keeps_points_after_normalize() {
        let mut project = Project::demo_4bar();
        let from = project.tracks[0].id;
        let to = project.add_track("Dest").unwrap();
        for track_id in [from, to] {
            project.track_mut(track_id).unwrap().clap_instrument = Some(ClapPluginConfig {
                plugin_id: "synth".to_owned(),
                ..Default::default()
            });
        }
        project.track_mut(from).unwrap().param_automation = vec![ParamLane {
            slot: 0,
            param_id: 7,
            lane: AutomationLane {
                enabled: true,
                points: vec![
                    AutomationPoint {
                        tick: 0,
                        value: 0.5,
                        curve: 0.0,
                    },
                    AutomationPoint {
                        tick: 960,
                        value: 0.8,
                        curve: 0.0,
                    },
                ],
            },
            ..Default::default()
        }];
        project.normalize_plugin_refs();
        let src_uid = project
            .track(from)
            .unwrap()
            .clap_instrument
            .as_ref()
            .unwrap()
            .uid;
        let dst_uid = project
            .track(to)
            .unwrap()
            .clap_instrument
            .as_ref()
            .unwrap()
            .uid;
        assert!(src_uid != 0 && dst_uid != 0 && src_uid != dst_uid);
        assert_eq!(
            project.track(from).unwrap().param_automation[0].plugin_uid,
            src_uid
        );

        project.carry_automation_on_move(from, to, 0, 1_920, 0);
        // The edit-commit pass rebinds references by uid.
        project.normalize_plugin_refs();

        let dest = project.track(to).unwrap();
        assert_eq!(dest.param_automation.len(), 1, "points must not be lost");
        assert_eq!(dest.param_automation[0].plugin_uid, dst_uid);
        let ticks: Vec<u64> = dest.param_automation[0]
            .lane
            .points
            .iter()
            .map(|point| point.tick)
            .collect();
        assert_eq!(ticks, vec![0, 960]);
    }

    #[test]
    fn groups_output_buses_and_sidechain_refs_sanitize() {
        let mut project = Project::demo_4bar();
        let member = project.tracks[0].id;
        let other = project.add_track("Other").unwrap();
        let group = project.add_group_track("Bus").unwrap();
        let outer = project.add_group_track("Outer").unwrap();
        let ret = project.add_return_track("Return").unwrap();
        assert!(project.set_output_bus(member, Some(group)));
        assert!(
            project.set_output_bus(group, Some(outer)),
            "groups may nest"
        );
        assert!(
            !project.set_output_bus(outer, Some(group)),
            "nesting must not create a cycle"
        );
        assert!(
            project.set_output_bus(group, Some(ret)),
            "groups may feed a return bus"
        );
        assert!(
            !project.set_output_bus(ret, Some(group)),
            "return -> group would close a cycle through the group's send"
        );
        assert!(
            !project.set_output_bus(member, Some(other)),
            "instrument output targets a group"
        );
        assert!(
            !project.set_output_bus(member, Some(ret)),
            "instrument output targets a group (sends feed returns)"
        );
        assert!(!project.set_output_bus(member, Some(9999)));

        project.tracks[0].clap_effects = vec![ClapPluginConfig {
            bundle_path: "comp.clap".to_owned(),
            plugin_id: "org.overdaw.compressor".to_owned(),
            sidechain_track_id: Some(other),
            ..Default::default()
        }];
        let clean = project.clone().sanitized();
        assert_eq!(
            clean.track(member).unwrap().output_bus,
            Some(group),
            "valid group routing survives"
        );
        assert_eq!(
            clean.track(member).unwrap().clap_effects[0].sidechain_track_id,
            Some(other),
            "valid sidechain source survives"
        );

        // Deleting the group clears member routing; deleting the sidechain
        // source clears the reference.
        let mut project = clean;
        assert!(project.delete_track(group));
        assert_eq!(project.track(member).unwrap().output_bus, None);
        assert!(project.delete_track(other));
        assert_eq!(
            project.track(member).unwrap().clap_effects[0].sidechain_track_id,
            None
        );

        // Sanitizing also repairs dangling references from hand-edited JSON.
        let mut wild = Project::demo_4bar();
        let m = wild.tracks[0].id;
        wild.track_mut(m).unwrap().output_bus = Some(4242);
        let clean = wild.sanitized();
        assert_eq!(clean.track(m).unwrap().output_bus, None);

        // Instruments may only feed groups; a hand-edited return target is
        // cleared like the setter would reject it.
        let mut wild = Project::demo_4bar();
        let m = wild.tracks[0].id;
        let ret = wild.add_return_track("Return").unwrap();
        wild.track_mut(m).unwrap().output_bus = Some(ret);
        let clean = wild.sanitized();
        assert_eq!(
            clean.track(m).unwrap().output_bus,
            None,
            "instrument -> return output bus is invalid"
        );
    }

    #[test]
    fn looped_clip_compiles_tiled_notes_with_distinct_ids() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip = project.add_clip(track, "Loop", 0, 1_920).unwrap();
        let n1 = project.add_note(track, clip, 90, 100, 0, 240).unwrap();
        let n2 = project.add_note(track, clip, 91, 100, 480, 960).unwrap();
        assert!(project.set_clip_looped(track, clip, true));
        assert!(
            !project.set_clip_looped(track, clip, true),
            "no-op recounts"
        );
        assert_eq!(
            project.clip(track, clip).unwrap().loop_length_ticks,
            Some(1_920),
            "first enable captures the clip length as the cycle"
        );
        project.clip_mut(track, clip).unwrap().loop_length_ticks = Some(960);

        let seq = project.compile_sequence();
        let ons = |pitch: u8| -> Vec<(u64, u64)> {
            seq.events
                .iter()
                .filter(|e| e.pitch == pitch && e.kind == NoteEventKind::NoteOn && e.tick < 1_920)
                .map(|e| (e.tick, e.note_id))
                .collect()
        };
        let iter1 = crate::derive_note_id(n1, crate::NoteSalt::LoopIteration(1));
        assert_eq!(ons(90), vec![(0, n1), (960, iter1)]);
        assert_eq!(
            ons(91).iter().map(|(tick, _)| *tick).collect::<Vec<_>>(),
            vec![480, 1_440]
        );
        // The crossing note clamps to each cycle end (960, then clip end 1920).
        let offs91: Vec<u64> = seq
            .events
            .iter()
            .filter(|e| e.pitch == 91 && e.kind == NoteEventKind::NoteOff && e.tick <= 1_920)
            .map(|e| e.tick)
            .collect();
        assert_eq!(offs91, vec![960, 1_920]);
        let _ = n2;
    }

    fn section_fixture() -> (Project, u64, u64, u64, u64) {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let demo_clip = project.tracks[0].clips[0].id;
        project.tracks[0].clips[0].notes.clear();
        project.tracks[0].clips[0].control_events.clear();
        let a = project.add_clip(track, "A", 0, 3_840).unwrap();
        project.add_note(track, a, 60, 100, 0, 480).unwrap();
        project.add_note(track, a, 62, 100, 1_920, 480).unwrap();
        let b = project.add_clip(track, "B", 3_840, 3_840).unwrap();
        project.add_note(track, b, 64, 100, 0, 480).unwrap();
        let audio = project
            .add_audio_clip(track, "AU", "take.wav", 960, 3_840)
            .unwrap();
        project.tracks[0].clips.retain(|c| c.id != demo_clip);
        project.audio_clip_mut(track, audio).unwrap().offset_secs = 0.25;
        project.add_marker(1_920);
        project.add_marker(3_840);
        project.tempo_points = vec![
            TempoPoint {
                tick: 1_920,
                bpm: 100.0,
            },
            TempoPoint {
                tick: 3_840,
                bpm: 140.0,
            },
        ];
        let track_mut = project.track_mut(track).unwrap();
        track_mut.volume_automation = AutomationLane {
            enabled: true,
            points: vec![
                AutomationPoint {
                    tick: 0,
                    value: 0.5,
                    curve: 0.0,
                },
                AutomationPoint {
                    tick: 1_920,
                    value: 0.8,
                    curve: 0.0,
                },
                AutomationPoint {
                    tick: 7_680,
                    value: 0.2,
                    curve: 0.0,
                },
            ],
        };
        (project, track, a, b, audio)
    }

    #[test]
    fn insert_time_splits_straddlers_and_shifts_everything_after() {
        let (mut project, track, a, b, audio) = section_fixture();
        project.insert_time(1_920, 960);

        let clips: Vec<_> = project
            .track(track)
            .unwrap()
            .clips
            .iter()
            .map(|c| (c.start_tick, c.length_ticks))
            .collect();
        // A split at 1920 (left 0..1920, right shifted to 2880), B shifted to 4800.
        assert!(clips.contains(&(0, 1_920)), "{clips:?}");
        assert!(clips.contains(&(2_880, 1_920)), "{clips:?}");
        assert!(clips.contains(&(4_800, 3_840)), "{clips:?}");
        let _ = b;
        // Audio straddler at 1920: right half slips by 960 ticks = 0.5 s at 120 BPM.
        let audio_clips: Vec<_> = project
            .track(track)
            .unwrap()
            .audio_clips
            .iter()
            .map(|c| (c.start_tick, c.length_ticks, c.offset_secs))
            .collect();
        assert_eq!(audio_clips.len(), 2);
        assert_eq!(audio_clips[0].0, 960);
        assert_eq!(audio_clips[1].0, 2_880);
        assert!((audio_clips[1].2 - 0.75).abs() < 1e-9, "{audio_clips:?}");
        let _ = (a, audio);

        assert_eq!(
            project.markers.iter().map(|m| m.tick).collect::<Vec<_>>(),
            vec![2_880, 4_800]
        );
        assert_eq!(
            project
                .tempo_points
                .iter()
                .map(|p| p.tick)
                .collect::<Vec<_>>(),
            vec![2_880, 4_800]
        );
        let auto_ticks: Vec<u64> = project
            .track(track)
            .unwrap()
            .volume_automation
            .points
            .iter()
            .map(|p| p.tick)
            .collect();
        assert_eq!(auto_ticks, vec![0, 2_880, 8_640]);
    }

    #[test]
    fn delete_time_ripples_and_removes_inside_content() {
        let (mut project, track, _, _, audio) = section_fixture();
        project.delete_time(960, 2_880);

        let clips: Vec<_> = project
            .track(track)
            .unwrap()
            .clips
            .iter()
            .map(|c| (c.start_tick, c.length_ticks))
            .collect();
        // A edges survive: 0..960 and shifted 960..1920; B shifts to 1920.
        assert!(clips.contains(&(0, 960)), "{clips:?}");
        assert!(clips.contains(&(960, 960)), "{clips:?}");
        assert!(clips.contains(&(1_920, 3_840)), "{clips:?}");
        // The note at local 1920 fell inside the deleted range.
        let surviving_pitches: Vec<u8> = project
            .track(track)
            .unwrap()
            .clips
            .iter()
            .flat_map(|c| c.notes.iter().map(|n| n.pitch))
            .collect();
        assert_eq!(surviving_pitches, vec![60, 64]);
        let _ = audio;

        assert_eq!(
            project.markers.iter().map(|m| m.tick).collect::<Vec<_>>(),
            vec![1_920]
        );
        assert_eq!(
            project
                .tempo_points
                .iter()
                .map(|p| (p.tick, p.bpm))
                .collect::<Vec<_>>(),
            vec![(1_920, 140.0)]
        );
        let auto_ticks: Vec<u64> = project
            .track(track)
            .unwrap()
            .volume_automation
            .points
            .iter()
            .map(|p| p.tick)
            .collect();
        assert_eq!(auto_ticks, vec![0, 5_760]);
    }

    #[test]
    fn duplicate_time_copies_the_section_into_inserted_space() {
        let (mut project, track, _, b, audio) = section_fixture();
        project.duplicate_time(960, 2_880);

        // Original B shifted by the insert; the copy of A's [960,2880) slice sits at 2880.
        let clip_b = project.clip(track, b).unwrap();
        assert_eq!(clip_b.start_tick, 5_760);
        let copies: Vec<_> = project
            .track(track)
            .unwrap()
            .clips
            .iter()
            .filter(|c| c.start_tick == 2_880 && c.length_ticks == 1_920)
            .collect();
        assert_eq!(copies.len(), 1);
        assert_eq!(copies[0].notes.len(), 1);
        assert_eq!(
            (copies[0].notes[0].start_tick, copies[0].notes[0].pitch),
            (960, 62)
        );
        // Audio copy restarts the window at the slice start with no fade-out.
        let audio_copies: Vec<_> = project
            .track(track)
            .unwrap()
            .audio_clips
            .iter()
            .filter(|c| c.start_tick == 2_880)
            .collect();
        assert_eq!(audio_copies.len(), 1);
        assert_eq!(audio_copies[0].length_ticks, 1_920);
        assert_eq!(audio_copies[0].fade_out_ticks, 0);
        let _ = audio;

        assert_eq!(
            project.markers.iter().map(|m| m.tick).collect::<Vec<_>>(),
            vec![1_920, 3_840, 5_760]
        );
        assert!(
            project
                .tempo_points
                .iter()
                .any(|p| p.tick == 3_840 && p.bpm == 100.0)
        );
        let auto_ticks: Vec<u64> = project
            .track(track)
            .unwrap()
            .volume_automation
            .points
            .iter()
            .map(|p| p.tick)
            .collect();
        assert!(auto_ticks.contains(&3_840), "{auto_ticks:?}");
    }

    #[test]
    fn section_ops_allocate_unique_nonzero_ids_and_split_audio_durations() {
        // Regression test (audit P0-3 / test #2): insert/delete/duplicate on
        // a 10-note clip must never stamp duplicate ID 0 on split content.
        fn assert_ids_unique(project: &Project, track_id: u64) {
            let track = project.track(track_id).unwrap();
            let mut ids: Vec<u64> = track.clips.iter().map(|c| c.id).collect();
            for clip in &track.clips {
                ids.extend(clip.notes.iter().map(|n| n.id));
                ids.extend(clip.control_events.iter().map(|p| p.id));
            }
            ids.extend(track.audio_clips.iter().map(|c| c.id));
            assert!(ids.iter().all(|id| *id > 0), "zero id in {ids:?}");
            assert!(
                ids.iter().all(|id| *id < project.next_id),
                "id beyond next_id in {ids:?}"
            );
            let mut sorted = ids.clone();
            sorted.sort_unstable();
            sorted.dedup();
            assert_eq!(sorted.len(), ids.len(), "duplicate ids in {ids:?}");
        }
        let fixture = || {
            let mut project = Project::demo_4bar();
            let track = project.tracks[0].id;
            let demo_clip = project.tracks[0].clips[0].id;
            project.tracks[0].clips[0].notes.clear();
            let a = project.add_clip(track, "A", 0, 3_840).unwrap();
            for i in 0..10 {
                project
                    .add_note(track, a, 60 + (i % 8) as u8, 100, i * 240, 120)
                    .unwrap();
                project
                    .add_control_point(track, a, MidiControlKind::ControlChange(1), i * 240, 50)
                    .unwrap();
            }
            project.tracks[0].clips.retain(|c| c.id != demo_clip);
            (project, track, a)
        };

        let (mut project, track, _) = fixture();
        project.insert_time(960, 480);
        assert_ids_unique(&project, track);

        let (mut project, track, _) = fixture();
        project.delete_time(960, 1_920);
        assert_ids_unique(&project, track);

        let (mut project, track, _) = fixture();
        project.duplicate_time(960, 1_920);
        assert_ids_unique(&project, track);

        // Split audio halves get updated durations and clamped fades.
        let (mut project, track, _, _, audio) = section_fixture();
        {
            let clip = project.audio_clip_mut(track, audio).unwrap();
            clip.follow_tempo = true;
            clip.source_window_secs = Some(2.0);
            clip.fade_in_ticks = 3_000;
            clip.fade_out_ticks = 3_000;
        }
        project.insert_time(1_920, 960);
        let track_ref = project.track(track).unwrap();
        assert_eq!(track_ref.audio_clips.len(), 2);
        let (left, right) = (&track_ref.audio_clips[0], &track_ref.audio_clips[1]);
        assert_eq!(left.length_ticks, 960);
        assert_eq!(right.length_ticks, 2_880);
        assert!(left.fade_in_ticks <= left.length_ticks);
        assert!(right.fade_out_ticks <= right.length_ticks);
        let halves: f64 = [left.source_window_secs, right.source_window_secs]
            .iter()
            .filter_map(|d| *d)
            .sum();
        assert!(
            (halves - 2.0).abs() < 1e-9,
            "split durations sum to {halves}"
        );
    }

    #[test]
    fn take_mirror_edits_survive_reload_and_clear_stays_cleared() {
        // Regression test (audit test #5): clip notes are authoritative over
        // the active take mirror — edits must not revert on reload.
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip_id = project.tracks[0].clips[0].id;
        {
            let clip = project.clip_mut(track, clip_id).unwrap();
            clip.takes = vec![MidiTake {
                name: "Take 1".to_owned(),
                notes: clip.notes.clone(),
                control_events: clip.control_events.clone(),
            }];
            clip.active_take = 0;
        }
        let first_note = project
            .clip(track, clip_id)
            .unwrap()
            .notes
            .first()
            .unwrap()
            .id;
        let added = project.add_note(track, clip_id, 90, 100, 120, 240).unwrap();
        assert_eq!(project.delete_notes(track, clip_id, &[first_note]), 1);
        let reloaded = Project::from_json(&project.to_json_pretty().unwrap()).unwrap();
        let clip = reloaded.clip(track, clip_id).unwrap();
        assert!(
            clip.notes.iter().any(|n| n.id == added),
            "added note must survive reload"
        );
        assert!(
            !clip.notes.iter().any(|n| n.id == first_note),
            "deleted note must not resurrect from the take"
        );
        assert_eq!(clip.takes[0].notes, clip.notes, "take mirror synced");

        // Clear Clip clears takes too, so nothing resurrects.
        let mut project = reloaded;
        assert!(project.clear_clip(track, clip_id));
        let reloaded = Project::from_json(&project.to_json_pretty().unwrap()).unwrap();
        let clip = reloaded.clip(track, clip_id).unwrap();
        assert!(clip.notes.is_empty() && clip.takes.is_empty());
    }

    #[test]
    fn join_clips_clears_loop_and_section_ops_saturate_ticks() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let demo_clip = project.tracks[0].clips[0].id;
        project.tracks[0].clips[0].notes.clear();
        let a = project.add_clip(track, "A", 0, 1_920).unwrap();
        project.add_note(track, a, 60, 100, 0, 480).unwrap();
        project.add_note(track, a, 62, 100, 1_440, 480).unwrap();
        let b = project.add_clip(track, "B", 1_920, 960).unwrap();
        project.add_note(track, b, 64, 100, 0, 480).unwrap();
        project.tracks[0].clips.retain(|c| c.id != demo_clip);
        {
            let clip = project.clip_mut(track, a).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(960);
        }
        let joined_id = project.join_clips(track, &[a, b]).unwrap();
        let joined = project.clip(track, joined_id).unwrap();
        assert!(!joined.looped && joined.loop_length_ticks.is_none());
        assert_eq!(joined.length_ticks, 2_880);
        assert!(
            joined
                .notes
                .iter()
                .any(|n| n.pitch == 64 && n.start_tick == 1_920),
            "joined content past the old cycle must remain: {:?}",
            joined.notes
        );

        // Near-u64::MAX ticks saturate instead of wrapping to the song start.
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip_id = project.tracks[0].clips[0].id;
        project.clip_mut(track, clip_id).unwrap().start_tick = u64::MAX - 100;
        project.insert_time(u64::MAX - 50, 960);
        // The straddling clip splits: the left keeps its start, the right
        // half's shifted start saturates at u64::MAX instead of wrapping.
        assert!(
            project
                .track(track)
                .unwrap()
                .clips
                .iter()
                .any(|c| c.start_tick == u64::MAX),
            "shifted split half must saturate at u64::MAX"
        );
        let _ = clip_id;
    }

    #[test]
    fn master_rack_midi_mappings_survive_save_and_load() {
        let mut project = Project::demo_4bar();
        project.master_effects = vec![ClapPluginConfig {
            bundle_path: "builtin:overdaw".to_owned(),
            plugin_id: "org.overdaw.compressor".to_owned(),
            ..Default::default()
        }];
        let target = |slot| MidiLearnTarget::ClapParam {
            track_id: MASTER_BUS_ID,
            slot,
            param_id: 5,
            plugin_uid: 0,
        };
        let mapping = |cc, slot| MidiMapping {
            source: MidiControlSource {
                channel: 0,
                kind: MidiLearnSourceKind::Cc(cc),
            },
            target: target(slot),
            min: 0.0,
            max: 1.0,
            invert: false,
        };
        // Slot 1 is the compressor; slot 2 points past the rack.
        project.midi_mappings = vec![mapping(20, 1), mapping(21, 2)];
        let loaded = Project::from_json(&project.to_json_pretty().unwrap()).unwrap();
        assert_eq!(loaded.midi_mappings.len(), 1, "{:?}", loaded.midi_mappings);
        assert!(matches!(
            loaded.midi_mappings[0].target,
            MidiLearnTarget::ClapParam {
                track_id: MASTER_BUS_ID,
                slot: 1,
                ..
            }
        ));
    }

    #[test]
    fn projects_saved_before_master_reverb_load_with_it_off() {
        let json = Project::demo_4bar().to_json_pretty().unwrap();
        assert!(
            !json.contains("master_reverb"),
            "the legacy switch is never written"
        );
        let (project, notes) = Project::from_json_with_report(&json).unwrap();
        assert_eq!(project.master_reverb, MasterReverbParams::default());
        assert!(project.master_effects.is_empty() && notes.is_empty());

        let wild = MasterReverbParams {
            enabled: true,
            size: f32::NAN,
            damping: 7.0,
            mix: -1.0,
        };
        let clean = wild.sanitized();
        assert_eq!((clean.size, clean.damping, clean.mix), (0.6, 1.0, 0.0));
    }

    #[test]
    fn projects_saved_before_master_effects_load_with_none() {
        let mut value: serde_json::Value =
            serde_json::from_str(&Project::demo_4bar().to_json_pretty().unwrap()).unwrap();
        assert!(
            value
                .as_object_mut()
                .unwrap()
                .remove("master_effects")
                .is_none(),
            "the demo project serializes no master effects"
        );
        let project = Project::from_json(&value.to_string()).unwrap();
        assert!(project.master_effects.is_empty());

        // Sanitizing keeps at most MAX_TRACK_EFFECTS valid master inserts.
        let mut project = Project::demo_4bar();
        project.master_effects = (0..MAX_TRACK_EFFECTS + 2)
            .map(|i| ClapPluginConfig {
                bundle_path: format!("fx{i}.clap"),
                plugin_id: format!("test.fx{i}"),
                plugin_name: format!("FX {i}"),
                ..Default::default()
            })
            .collect();
        project.master_effects.push(ClapPluginConfig::default()); // invalid: dropped
        let clean = project.sanitized();
        assert_eq!(clean.master_effects.len(), MAX_TRACK_EFFECTS);
    }

    #[test]
    fn midi_left_trim_is_non_destructive_and_reversible() {
        let original = trim_fixture();
        let mut clip = original.clone();

        // Trim into the first note: it is cut at the new start, later notes keep song time.
        clip.trim_left(2_880);
        assert_eq!(
            (clip.start_tick, clip.length_ticks, clip.offset_ticks),
            (2_880, 2_880, 960)
        );
        assert_eq!(sounding(&clip), vec![(60, 2_880, 960), (64, 3_840, 960)]);
        assert_eq!(clip.trimmed_notes.len(), 1);

        // Past the first note entirely.
        clip.trim_left(4_320);
        assert_eq!(sounding(&clip), vec![(64, 4_320, 480)]);

        // Dragging back to the original start restores every note exactly.
        clip.trim_left(1_920);
        assert_eq!(
            (clip.start_tick, clip.length_ticks, clip.offset_ticks),
            (1_920, 3_840, 0)
        );
        assert_eq!(sounding(&clip), sounding(&original));
        assert!(clip.trimmed_notes.is_empty());
        let mut ids: Vec<_> = clip.notes.iter().map(|n| n.id).collect();
        ids.sort_unstable();
        assert_eq!(ids, vec![10, 11]);
    }

    #[test]
    fn switching_takes_does_not_resurrect_the_previous_hidden_head() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let mut clip = trim_fixture();
        let take_a = clip.notes.clone();
        clip.takes = vec![
            MidiTake {
                name: "A".to_owned(),
                notes: take_a,
                control_events: Vec::new(),
            },
            MidiTake {
                name: "B".to_owned(),
                notes: vec![MidiNote {
                    id: 20,
                    pitch: 67,
                    velocity: 90,
                    start_tick: 0,
                    duration_ticks: 1_920,
                }],
                control_events: Vec::new(),
            },
        ];
        clip.trim_left(2_880);
        assert!(!clip.trimmed_notes.is_empty(), "A has a hidden head");
        project.tracks[0].clips = vec![clip];
        let clip_id = project.tracks[0].clips[0].id;
        assert!(project.set_midi_clip_take(track, clip_id, 1));
        assert!(
            project.tracks[0].clips[0].trimmed_notes.is_empty(),
            "B must not inherit A's hidden notes"
        );
        assert_eq!(
            project.tracks[0].clips[0].offset_ticks, 0,
            "B must not inherit A's source offset"
        );

        // Extending the left edge again must not inject A's note into B, nor
        // turn B's leading edge into a phantom hidden head.
        project.tracks[0].clips[0].trim_left(2_400);
        let clip = &project.tracks[0].clips[0];
        assert!(
            clip.trimmed_notes.is_empty(),
            "B must not gain a phantom hidden head"
        );
        assert!(
            clip.notes.iter().all(|note| note.pitch != 60),
            "old take's hidden head came back"
        );
        let b_note = clip.notes.iter().find(|note| note.pitch == 67).unwrap();
        assert_eq!(
            clip.start_tick + b_note.start_tick,
            2_880,
            "take B's note must stay on its timeline position"
        );
    }

    #[test]
    fn editing_a_trimmed_note_keeps_its_hidden_head_consistent() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let mut clip = trim_fixture();
        clip.trim_left(2_880);
        project.tracks[0].clips = vec![clip];

        // Deleting the visible half also removes the hidden head.
        assert_eq!(project.delete_notes(track, 1, &[10]), 1);
        let clip = &mut project.tracks[0].clips[0];
        assert!(clip.trimmed_notes.is_empty());
        clip.trim_left(1_920);
        assert_eq!(sounding(clip), vec![(64, 3_840, 960)]);

        // Moving the visible half detaches it: untrimming keeps one note per ID.
        let mut clip = trim_fixture();
        clip.trim_left(2_880);
        clip.notes
            .iter_mut()
            .find(|n| n.id == 10)
            .unwrap()
            .start_tick += 240;
        clip.trim_left(1_920);
        let mut ids: Vec<_> = clip.notes.iter().map(|n| n.id).collect();
        ids.sort_unstable();
        assert_eq!(ids, vec![10, 11]);

        // Clearing the clip clears hidden notes too.
        let mut clip = trim_fixture();
        clip.trim_left(2_880);
        project.tracks[0].clips = vec![clip];
        assert!(project.clear_clip(track, 1));
        assert!(project.tracks[0].clips[0].trimmed_notes.is_empty());
    }

    #[test]
    fn midi_left_trim_extends_with_leading_silence() {
        let original = trim_fixture();
        let mut clip = original.clone();
        clip.trim_left(960);
        assert_eq!(
            (clip.start_tick, clip.length_ticks, clip.offset_ticks),
            (960, 4_800, 0)
        );
        assert_eq!(sounding(&clip), sounding(&original));

        // Trimming in after extending still splits relative to song time.
        clip.trim_left(2_400);
        assert_eq!(sounding(&clip), vec![(60, 2_400, 1_440), (64, 3_840, 960)]);
        clip.trim_left(1_920);
        assert_eq!(sounding(&clip), sounding(&original));
    }

    #[test]
    fn sanitize_keeps_trimmed_note_halves_linked() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let mut clip = trim_fixture();
        clip.trim_left(2_880);
        // Collide every ID with the existing track to force repair.
        clip.id = track;
        for note in clip.notes.iter_mut().chain(&mut clip.trimmed_notes) {
            note.id = if note.id == 10 { track } else { note.id };
        }
        project.tracks[0].clips = vec![clip];
        let project = project.sanitized();
        let clip = &project.tracks[0].clips[0];
        let visible = clip.notes.iter().find(|n| n.pitch == 60).unwrap();
        assert_ne!(visible.id, track);
        assert_eq!(clip.trimmed_notes[0].id, visible.id);
    }

    #[test]
    fn automation_interpolates_with_curves_and_compiles_only_read_lanes() {
        let point = |tick, value, curve| AutomationPoint { tick, value, curve };
        let points = [
            point(960, 0.2, 0.0),
            point(1_920, 1.0, 0.6),
            point(2_880, 0.0, 0.0),
        ];
        assert_eq!(automation_value(&[], 100), None);
        assert_eq!(automation_value(&points, 0), Some(0.2));
        assert_eq!(automation_value(&points, 5_000), Some(0.0));
        let mid = automation_value(&points, 1_440).unwrap();
        assert!((mid - 0.6).abs() < 1e-4, "straight segment midpoint {mid}");
        // A positive curve starts slowly: below the straight-line midpoint.
        let bent = automation_value(&points, 2_400).unwrap();
        assert!(
            bent > 0.5 && bent < 1.0,
            "falling segment, slow start {bent}"
        );

        let mut lane = AutomationLane::default();
        assert_eq!(lane.insert_point(500, 0.5), 0);
        assert_eq!(lane.insert_point(100, 0.1), 0);
        assert_eq!(lane.insert_point(500, 0.9), 1);
        assert_eq!(lane.points.len(), 2);
        lane.points.push(point(50, f32::NAN, 0.0));
        lane.points.push(point(60, 9.0, 5.0));
        lane.sanitize(0.0..=1.5);
        assert_eq!(
            lane.points,
            vec![
                point(60, 1.5, 1.0),
                point(100, 0.1, 0.0),
                point(500, 0.9, 0.0)
            ]
        );

        let mut project = Project::demo_4bar();
        project.tracks[0].volume_automation = lane.clone();
        assert!(
            project.compile_sequence().automation.is_empty(),
            "lanes start Off"
        );
        project.tracks[0].volume_automation.enabled = true;
        let compiled = project.compile_sequence();
        assert_eq!(compiled.automation.len(), 1);
        assert_eq!(compiled.automation[0].volume, lane.points);
        assert!(compiled.automation[0].pan.is_empty());
    }

    #[test]
    fn markers_stay_sorted_and_navigate() {
        let mut project = Project::default();
        let b = project.add_marker(3_840);
        let a = project.add_marker(0);
        assert_eq!(
            project.markers.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![a, b]
        );
        assert_eq!(project.markers[1].name, "Marker 1");
        assert!(project.rename_marker(a, "  Intro "));
        assert!(!project.rename_marker(a, "   "));
        assert_eq!(project.markers[0].name, "Intro");
        assert!(project.move_marker(a, 7_680));
        assert_eq!(project.markers.last().unwrap().id, a);
        assert_eq!(project.adjacent_marker(0, true).map(|m| m.id), Some(b));
        assert_eq!(project.adjacent_marker(7_680, false).map(|m| m.id), Some(b));
        assert_eq!(project.adjacent_marker(7_680, true), None);
        project.next_id = 1;
        project.ensure_valid_next_id();
        assert!(project.next_id > a.max(b));
        assert!(project.delete_marker(b));
        assert_eq!(project.markers.len(), 1);
    }

    #[test]
    fn tracks_move_and_duplicate_with_fresh_ids() {
        let mut project = Project::default();
        let a = project.tracks[0].id;
        let b = project.add_track("B").unwrap();
        let c = project.add_track("C").unwrap();
        let order = |p: &Project| p.tracks.iter().map(|t| t.id).collect::<Vec<_>>();
        assert!(project.move_track(c, 0));
        assert_eq!(order(&project), vec![c, a, b]);
        assert!(project.move_track(c, 99));
        assert_eq!(order(&project), vec![a, b, c]);
        assert!(!project.move_track(c, 2));

        let clip = project.add_clip(b, "Hook", 0, 1_920).unwrap();
        project.add_note(b, clip, 60, 100, 0, 480).unwrap();
        project.track_mut(b).unwrap().armed = true;
        let copy = project.duplicate_track(b).unwrap();
        assert_eq!(order(&project), vec![a, b, copy, c]);
        let original = project.track(b).unwrap().clone();
        let dup = project.track(copy).unwrap();
        assert_eq!(dup.name, "B copy");
        assert!(!dup.armed);
        assert_eq!(dup.clips.len(), 1);
        assert_ne!(dup.clips[0].id, original.clips[0].id);
        assert_ne!(dup.clips[0].notes[0].id, original.clips[0].notes[0].id);
        assert_eq!(dup.clips[0].notes[0].pitch, 60);
        assert_eq!(dup.color, original.color);
        while project.tracks.len() < MAX_TRACKS {
            project.add_track("filler").unwrap();
        }
        assert_eq!(project.duplicate_track(a), None);
    }

    #[test]
    fn new_tracks_step_through_colors_and_fill_gaps() {
        let mut project = Project::demo_4bar();
        let ids: Vec<u64> = (0..3)
            .map(|i| project.add_track(format!("T{i}")).unwrap())
            .collect();
        let colors = |p: &Project| p.tracks.iter().map(|t| t.color).collect::<Vec<_>>();
        // Clip IDs share the allocator, but colors still step one slot per track.
        assert_eq!(colors(&project), [Some(0), Some(1), Some(2), Some(3)]);
        assert!(project.delete_track(ids[0]));
        assert_eq!(project.add_track("Refill").unwrap(), ids[2] + 1);
        assert_eq!(project.tracks.last().unwrap().color, Some(1));
    }

    #[test]
    fn sanitize_assigns_colors_to_older_projects() {
        let mut project = Project::demo_4bar();
        project.add_track("Second").unwrap();
        for track in &mut project.tracks {
            track.color = None;
        }
        project.tracks[1].color = Some(200);
        let project = project.sanitized();
        assert_eq!(project.tracks[0].color, Some(0));
        assert_eq!(project.tracks[1].color, Some(1));
    }

    #[test]
    fn project_serializes_and_compiles_demo_sequence() {
        let project = Project::demo_4bar();
        let json = serde_json::to_string(&project).expect("serialize project");
        let round_trip: Project = serde_json::from_str(&json).expect("deserialize project");
        assert_eq!(project, round_trip);

        let seq = project.compile_sequence();
        assert!(!seq.events.is_empty());
        assert!(
            seq.events
                .iter()
                .all(|ev| ev.track_id == 1 && ev.note_id > 0)
        );
        assert!(seq.events.windows(2).all(|w| {
            (
                w[0].tick,
                w[0].kind.sort_order(),
                w[0].track_id,
                w[0].pitch,
                w[0].note_id,
            ) <= (
                w[1].tick,
                w[1].kind.sort_order(),
                w[1].track_id,
                w[1].pitch,
                w[1].note_id,
            )
        }));
    }

    #[test]
    fn muted_clips_compile_to_silence_and_legacy_json_defaults_new_fields() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        assert!(
            !project.compile_sequence().events.is_empty(),
            "demo project should compile events before muting"
        );
        for clip in &mut project.track_mut(track).unwrap().clips {
            clip.muted = true;
        }
        assert!(
            project.compile_sequence().events.is_empty(),
            "muted MIDI clips must produce zero compiled events"
        );

        // Legacy JSON without muted/input_trim_db/phase_invert/stereo_width/
        // master_mono (and without clip color) deserializes with defaults.
        let mut value: serde_json::Value =
            serde_json::from_str(&Project::demo_4bar().to_json_pretty().unwrap()).unwrap();
        let obj = value.as_object_mut().unwrap();
        obj.remove("master_mono");
        for track in obj["tracks"].as_array_mut().unwrap() {
            for field in ["input_trim_db", "phase_invert", "stereo_width"] {
                track.as_object_mut().unwrap().remove(field);
            }
            for clip in track["clips"].as_array_mut().unwrap() {
                let c = clip.as_object_mut().unwrap();
                c.remove("muted");
                c.remove("color");
            }
        }
        let loaded = Project::from_json(&value.to_string()).unwrap();
        assert!(!loaded.master_mono);
        let track = &loaded.tracks[0];
        assert_eq!(track.input_trim_db, 0.0);
        assert!(!track.phase_invert);
        assert_eq!(track.stereo_width, 1.0);
        assert!(track.clips.iter().all(|c| !c.muted && c.color.is_none()));
    }

    #[test]
    fn swipe_comp_splits_clip_and_activates_take_on_middle() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip_id = project.tracks[0].clips[0].id;
        // Give the clip two takes with distinguishable single notes.
        let mk_take = |name: &str, pitch: u8, start: u64| MidiTake {
            name: name.to_owned(),
            notes: vec![MidiNote {
                id: 900_000 + u64::from(pitch),
                pitch,
                velocity: 100,
                start_tick: start,
                duration_ticks: 240,
            }],
            control_events: Vec::new(),
        };
        {
            let clip = project.clip_mut(track, clip_id).unwrap();
            clip.takes = vec![mk_take("T1", 60, 0), mk_take("T2", 72, 2_880)];
            clip.active_take = 0;
            clip.notes = clip.takes[0].notes.clone();
        }
        let clip_start = project.clip(track, clip_id).unwrap().start_tick;
        // Comp bar 2 (ticks [clip_start+1920, +3840)) from Take 2.
        assert!(project.comp_midi_take_range(
            track,
            clip_id,
            1,
            clip_start + 1_920,
            clip_start + 3_840,
        ));
        let clips = &project.tracks[0].clips;
        assert_eq!(clips.len(), 3, "comp should split into three clips");
        assert_eq!(clips[0].active_take, 0);
        assert_eq!(clips[1].active_take, 1, "middle must carry the comped take");
        assert_eq!(clips[1].start_tick, clip_start + 1_920);
        assert_eq!(clips[1].length_ticks, 1_920);
        // Middle notes mirror Take 2's sliced note at 2880-1920=960.
        assert_eq!(clips[1].notes.len(), 1);
        assert_eq!(clips[1].notes[0].pitch, 72);
        assert_eq!(clips[1].notes[0].start_tick, 960);
        // Out-of-range comp is a no-op.
        assert!(!project.comp_midi_take_range(track, clips[0].id, 5, clip_start, clip_start + 10));
    }

    #[test]
    fn transforms_chop_strum_scale_reverse_invert() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip_id = project.add_clip(track, "Transforms", 0, 7_680).unwrap();
        let note = |project: &mut Project, pitch: u8, start: u64, dur: u64| {
            project
                .add_note(track, clip_id, pitch, 100, start, dur)
                .unwrap()
        };
        let long = note(&mut project, 60, 0, 960);
        let c1 = note(&mut project, 64, 1_920, 480);
        let c2 = note(&mut project, 67, 1_920, 480);
        let c3 = note(&mut project, 72, 1_920, 480);

        // Chop the long note into 240-tick slices.
        assert_eq!(project.chop_notes(track, clip_id, &[long], 240), 1);
        {
            let clip = project.clip(track, clip_id).unwrap();
            let slices: Vec<_> = clip
                .notes
                .iter()
                .filter(|n| n.pitch == 60)
                .map(|n| (n.start_tick, n.duration_ticks))
                .collect();
            assert_eq!(slices, vec![(0, 240), (240, 240), (480, 240), (720, 240)]);
        }
        // Strum the chord upward: voices offset, ends stay at 2400.
        assert_eq!(
            project.strum_notes(track, clip_id, &[c1, c2, c3], 120),
            3 - 1
        );
        {
            let clip = project.clip(track, clip_id).unwrap();
            let by_pitch = |p: u8| {
                clip.notes
                    .iter()
                    .find(|n| n.pitch == p && n.start_tick >= 1_920)
                    .unwrap()
            };
            assert_eq!(by_pitch(64).start_tick, 1_920);
            assert_eq!(by_pitch(67).start_tick, 2_040);
            assert_eq!(by_pitch(72).start_tick, 2_160);
            assert_eq!(by_pitch(72).end_tick(), 2_400, "ends stay aligned");
        }
        // Invert the chord about its midpoint pitch (68): 64<->72, 67->69.
        assert_eq!(project.invert_notes(track, clip_id, &[c1, c2, c3],), 3);
        {
            let clip = project.clip(track, clip_id).unwrap();
            let pitches: Vec<u8> = clip
                .notes
                .iter()
                .filter(|n| n.start_tick >= 1_920)
                .map(|n| n.pitch)
                .collect();
            assert!(pitches.contains(&72) && pitches.contains(&69) && pitches.contains(&64));
        }
        // Half-speed the long-note slices about tick 0.
        let slice_ids: Vec<u64> = project
            .clip(track, clip_id)
            .unwrap()
            .notes
            .iter()
            .filter(|n| n.start_tick >= 480)
            .map(|n| n.id)
            .collect();
        let before: Vec<u64> = slice_ids.clone();
        assert_eq!(
            project.scale_notes_time(track, clip_id, &before, 1, 2),
            before.len()
        );
        // Reverse the whole clip: span mirrors about [0, max_end].
        let all: Vec<u64> = project
            .clip(track, clip_id)
            .unwrap()
            .notes
            .iter()
            .map(|n| n.id)
            .collect();
        let span_end = project
            .clip(track, clip_id)
            .unwrap()
            .notes
            .iter()
            .map(|n| n.end_tick())
            .max()
            .unwrap();
        let first_start = project.clip(track, clip_id).unwrap().notes[0].start_tick;
        assert!(project.reverse_notes(track, clip_id, &all) > 0);
        let _ = first_start;
        let ends: Vec<u64> = project
            .clip(track, clip_id)
            .unwrap()
            .notes
            .iter()
            .map(|n| n.end_tick())
            .collect();
        assert!(ends.contains(&span_end), "span end preserved");
        // Double speed about the earliest note.
        assert!(project.scale_notes_time(track, clip_id, &[], 2, 1) > 0);
    }

    #[test]
    fn compile_sequence_enforces_clip_bounds_and_tags_ids() {
        let clip_ok = Clip {
            trimmed_notes: Vec::new(),
            offset_ticks: 0,
            id: 10,
            name: "Bounded".to_owned(),
            start_tick: 960,
            length_ticks: 960, // [960, 1920)
            notes: vec![
                // Starts inside clip, extends past clip end -> clamped to 1920.
                MidiNote {
                    id: 101,
                    pitch: 60,
                    velocity: 100,
                    start_tick: 480,
                    duration_ticks: 2_000,
                },
                // Starts exactly at clip length -> dropped.
                MidiNote {
                    id: 102,
                    pitch: 64,
                    velocity: 100,
                    start_tick: 960,
                    duration_ticks: 480,
                },
                // Starts past clip length -> dropped.
                MidiNote {
                    id: 103,
                    pitch: 67,
                    velocity: 100,
                    start_tick: 1_200,
                    duration_ticks: 480,
                },
            ],
            control_events: vec![
                MidiControlPoint {
                    id: 201,
                    tick: 240,
                    kind: MidiControlKind::ControlChange(64),
                    value: 127,
                },
                // At clip length: dropped by compile (window is [0, length)).
                MidiControlPoint {
                    id: 202,
                    tick: 960,
                    kind: MidiControlKind::PitchBend,
                    value: 4096,
                },
            ],
            looped: false,
            loop_length_ticks: None,
            takes: Vec::new(),
            active_take: 0,
            muted: false,
            color: None,
        };
        let clip_empty = Clip {
            trimmed_notes: Vec::new(),
            offset_ticks: 0,
            id: 11,
            name: "Zero".to_owned(),
            start_tick: 0,
            length_ticks: 0,
            notes: vec![MidiNote {
                id: 104,
                pitch: 72,
                velocity: 100,
                start_tick: 0,
                duration_ticks: 480,
            }],
            control_events: Vec::new(),
            looped: false,
            loop_length_ticks: None,
            takes: Vec::new(),
            active_take: 0,
            muted: false,
            color: None,
        };

        let mut project = Project::demo_4bar();
        project.tracks = vec![Shared::new(Track {
            id: 42,
            name: "Track 42".to_owned(),
            volume: 1.0,
            pan: 0.0,
            muted: false,
            solo: false,
            armed: false,
            monitor_input: true,
            patch: SynthPatch::default(),
            filter: FilterParams::default(),
            clips: vec![clip_ok, clip_empty],
            audio_clips: Vec::new(),
            frozen: None,
            clap_instrument: None,
            clap_effects: Vec::new(),
            legacy_clap_effect: None,
            kind: TrackKind::Instrument,
            output_bus: None,
            sends: Vec::new(),
            send_automation: Vec::new(),
            color: Some(0),
            volume_automation: AutomationLane::default(),
            pan_automation: AutomationLane::default(),
            param_automation: Vec::new(),
            input_trim_db: 0.0,
            phase_invert: false,
            stereo_width: 1.0,
            modulators: Vec::new(),
            note_fx: Vec::new(),
            midi_input_port: None,
            midi_input_channel: None,
            midi_output_port: None,
            midi_output_channel: 0,
            input_source: TrackInputSource::Midi,
        })];

        let seq = project.compile_sequence();
        assert_eq!(seq.events.len(), 2);
        assert_eq!(
            seq.events[0],
            NoteEvent {
                tick: 1_440,
                kind: NoteEventKind::NoteOn,
                track_id: 42,
                note_id: 101,
                pitch: 60,
                velocity: 100,
            }
        );
        assert_eq!(
            seq.events[1],
            NoteEvent {
                tick: 1_920,
                kind: NoteEventKind::NoteOff,
                track_id: 42,
                note_id: 101,
                pitch: 60,
                velocity: 0,
            }
        );
        // Only the in-range sustain point compiles, offset by the clip start;
        // the bend at exactly clip length is dropped.
        assert_eq!(
            seq.control_events,
            vec![crate::ControlEvent {
                tick: 1_200,
                track_id: 42,
                kind: MidiControlKind::ControlChange(64),
                value: 127,
            }]
        );
    }

    #[test]
    fn project_allocate_id_is_globally_unique_and_edit_helpers_work() {
        use std::collections::HashSet;

        let mut project = Project::demo_4bar();
        let mut seen_ids = HashSet::new();
        for track in &project.tracks {
            assert!(seen_ids.insert(track.id));
            for clip in &track.clips {
                assert!(seen_ids.insert(clip.id));
                for note in &clip.notes {
                    assert!(seen_ids.insert(note.id));
                }
            }
        }

        let t2 = project.add_track("Bassline").unwrap();
        assert!(seen_ids.insert(t2));
        let c2 = project.add_clip(t2, "Verse Clip", 960, 3_840).unwrap();
        assert!(seen_ids.insert(c2));
        let n1 = project.add_note(t2, c2, 200, 255, 0, 0).unwrap();
        assert!(seen_ids.insert(n1));

        // Verify clamping on add_note.
        let note = &project.clip(t2, c2).unwrap().notes[0];
        assert_eq!(note.pitch, 127);
        assert_eq!(note.velocity, 127);
        assert_eq!(note.duration_ticks, 1);

        // Move, resize, velocity, transpose, delete, and clip operations.
        assert!(project.move_note(t2, c2, n1, 480, 60));
        assert!(!project.move_note(t2, c2, n1, 480, 60)); // idempotent
        assert!(project.resize_note(t2, c2, n1, 960));
        assert!(project.set_note_velocity(t2, c2, n1, 90));
        assert!(project.transpose_clip(t2, c2, -12));
        assert_eq!(project.clip(t2, c2).unwrap().notes[0].pitch, 48);

        assert!(project.move_clip(t2, c2, 1_920));
        assert!(project.resize_clip(t2, c2, 7_680));
        assert_eq!(project.clip(t2, c2).unwrap().start_tick, 1_920);
        assert_eq!(project.clip(t2, c2).unwrap().length_ticks, 7_680);

        assert_eq!(project.delete_notes(t2, c2, &[n1]), 1);
        assert!(project.clip(t2, c2).unwrap().notes.is_empty());
        assert!(project.delete_clip(t2, c2));
        assert!(project.track(t2).unwrap().clips.is_empty());
    }

    #[test]
    fn ensure_valid_next_id_recovers_stale_counter_and_compile_includes_muted_tracks() {
        let mut project = Project::demo_4bar();
        project.next_id = 1; // Simulate stale/missing deserialized counter.
        project.ensure_valid_next_id();
        assert!(project.next_id >= 43);

        // Verify FilterParams and MasterDelayParams sanitize NaNs and extremes.
        let bad_filter = FilterParams {
            enabled: true,
            cutoff_hz: f32::NAN,
            resonance: 9.0,
        }
        .sanitized();
        assert_eq!(bad_filter.cutoff_hz, 8_000.0);
        assert_eq!(bad_filter.resonance, 0.95);

        let bad_delay = MasterDelayParams {
            enabled: true,
            time_ms: 5_000.0,
            feedback: f32::INFINITY,
            mix: -1.0,
        }
        .sanitized();
        assert_eq!(bad_delay.time_ms, 1_500.0);
        assert_eq!(bad_delay.feedback, 0.35);
        assert_eq!(bad_delay.mix, 0.0);

        // Muted tracks still compile into SequenceData so RT mixer handles Mute/Solo click-free.
        project.tracks[0].muted = true;
        let seq = project.compile_sequence();
        assert!(!seq.events.is_empty());
    }

    #[test]
    fn project_json_round_trip_sanitizes_and_resets_playing() {
        let mut project = Project::demo_4bar();
        project.transport.playing = true;
        project.transport.bpm = 999.0;
        project.master_volume = 5.0;
        project.tracks[0].pan = -4.0;
        project.tracks[0].clips[0].notes[0].velocity = 200;
        project.next_id = 1;

        let json = project.to_json_pretty().expect("serialize pretty");
        let loaded = Project::from_json(&json).expect("deserialize + sanitize");
        assert!(!loaded.transport.playing);
        assert_eq!(loaded.transport.bpm, 300.0);
        assert_eq!(loaded.master_volume, 1.5);
        assert_eq!(loaded.tracks[0].pan, -1.0);
        assert_eq!(loaded.tracks[0].clips[0].notes[0].velocity, 127);
        assert!(loaded.next_id >= 43);
    }

    #[test]
    fn track_rename_and_delete_prevent_removing_last_track() {
        let mut project = Project::demo_4bar();
        let t1 = project.tracks[0].id;
        assert!(!project.delete_track(t1)); // Cannot delete the only remaining track.

        assert!(project.rename_track(t1, "  Warm Pad  "));
        assert_eq!(project.tracks[0].name, "Warm Pad");
        assert!(!project.rename_track(t1, "   ")); // Ignores blank rename.

        let t2 = project.add_track("Bass").unwrap();
        assert_eq!(project.tracks.len(), 2);
        assert!(project.delete_track(t1));
        assert_eq!(project.tracks.len(), 1);
        assert_eq!(project.tracks[0].id, t2);
        assert!(!project.delete_track(t2));
    }

    #[test]
    fn deleting_env_follower_source_keeps_dangling_id_for_silence() {
        let mut project = Project::demo_4bar();
        let follower_track = project.tracks[0].id;
        let source = project.add_track("Source").unwrap();
        project.track_mut(follower_track).unwrap().modulators = vec![TrackModulator {
            source: ModSource::EnvFollower {
                source_track_id: Some(source),
                attack_ms: 1.0,
                release_ms: 10.0,
            },
            targets: vec![],
        }];
        assert!(project.delete_track(source));
        // The id is kept (dangling): the engine reads a missing source as
        // silence. Clearing to `None` would mean self-following instead.
        let source = project.track(follower_track).unwrap().modulators[0].source;
        assert!(matches!(
            source,
            ModSource::EnvFollower {
                source_track_id: Some(_),
                ..
            }
        ));
    }

    #[test]
    fn return_track_does_not_shield_the_last_instrument_track() {
        let mut project = Project::demo_4bar();
        let only = project.tracks[0].id;
        let reverb = project.add_return_track("Reverb").unwrap();
        assert_eq!(project.tracks.len(), 2);
        // The return track does not count as the project's instrument track.
        assert!(!project.delete_track(only));
        // ...but the return itself can always go.
        assert!(project.delete_track(reverb));
        assert!(!project.delete_track(only));
    }

    #[test]
    fn midi_import_keeps_tempo_when_project_has_audio_but_no_notes() {
        use crate::midi::{ImportedMidi, ImportedMidiTrack};

        let imported = || ImportedMidi {
            bpm: Some(90.0),
            tempo_points: Vec::new(),
            time_signature: None,
            tracks: vec![ImportedMidiTrack {
                name: "Imported".to_owned(),
                notes: Vec::new(),
                control_events: Vec::new(),
                length_ticks: 3_840,
            }],
        };

        // Audio-only project: tempo, clip length, and fades all stay intact.
        let mut project = Project::demo_4bar();
        for track in &mut project.tracks {
            for clip in &mut track.clips {
                clip.notes.clear();
            }
        }
        let track_id = project.tracks[0].id;
        let audio_id = project
            .add_audio_clip(track_id, "Take", "take.wav", 0, 3_840)
            .unwrap();
        let clip = project.audio_clip_mut(track_id, audio_id).unwrap();
        clip.fade_in_ticks = 240;
        clip.fade_out_ticks = 480;
        let bpm_before = project.transport.bpm;

        let created = project.import_midi(imported());
        assert_eq!(created.len(), 1);
        assert_eq!(project.transport.bpm, bpm_before);
        let clip = project.audio_clip(track_id, audio_id).unwrap();
        assert_eq!(clip.length_ticks, 3_840);
        assert_eq!((clip.fade_in_ticks, clip.fade_out_ticks), (240, 480));

        // Control: with no musical content at all, the imported tempo is adopted.
        let mut empty = Project::demo_4bar();
        for track in &mut empty.tracks {
            for clip in &mut track.clips {
                clip.notes.clear();
            }
        }
        empty.import_midi(imported());
        assert_eq!(empty.transport.bpm, 90.0);
    }

    #[test]
    fn sanitized_recovers_empty_tracks_zero_and_duplicate_ids() {
        let mut empty_proj = Project::demo_4bar();
        empty_proj.tracks.clear();
        empty_proj.next_id = 0;
        let recovered = empty_proj.sanitized();
        assert_eq!(recovered.tracks.len(), 1);
        assert!(recovered.tracks[0].id >= 1);
        assert!(recovered.next_id > recovered.tracks[0].id);

        // Corrupt track/clip/note/audio-clip IDs with zeros and duplicates.
        let mut corrupt = Project::demo_4bar();
        let t2 = corrupt.add_track("Dup Track").unwrap();
        let ac1 = corrupt
            .add_audio_clip(t2, "Sample", "kick.wav", 0, 0)
            .unwrap();
        let ac2 = corrupt
            .add_audio_clip(t2, "Sample 2", "snare.wav", 960, 1920)
            .unwrap();
        let _ = (ac1, ac2);

        corrupt.tracks[0].id = 0;
        corrupt.tracks[1].id = 5;
        corrupt.tracks[0].clips[0].id = 5; // collides with track 2
        corrupt.tracks[0].clips[0].notes[0].id = 0;
        corrupt.tracks[0].clips[0].notes[1].id = 5;
        corrupt.tracks[1].audio_clips[0].id = 0;
        corrupt.tracks[1].audio_clips[1].id = 5;
        corrupt.next_id = 1;

        let clean = corrupt.sanitized();
        let mut seen = HashSet::new();
        for t in &clean.tracks {
            assert!(t.id >= 1 && seen.insert(t.id));
            for c in &t.clips {
                assert!(c.id >= 1 && seen.insert(c.id));
                for n in &c.notes {
                    assert!(n.id >= 1 && seen.insert(n.id));
                }
            }
            for ac in &t.audio_clips {
                assert!(ac.id >= 1 && seen.insert(ac.id));
                assert!(ac.length_ticks >= 1);
            }
        }
        assert!(seen.iter().all(|&id| clean.next_id > id));
    }

    #[test]
    fn audio_clip_json_round_trip_and_backward_compatibility() {
        let mut project = Project::demo_4bar();
        let t1 = project.tracks[0].id;
        let ac_id = project
            .add_audio_clip(t1, "Vocal", "samples/vocal.wav", 960, 3_840)
            .unwrap();
        project.audio_clip_mut(t1, ac_id).unwrap().offset_secs = -2.0;
        project.audio_clip_mut(t1, ac_id).unwrap().gain = 9.0;

        let json = project.to_json_pretty().unwrap();
        let loaded = Project::from_json(&json).unwrap();
        let loaded_ac = loaded.audio_clip(t1, ac_id).unwrap();
        assert_eq!(loaded_ac.name, "Vocal");
        assert_eq!(loaded_ac.file_path, "samples/vocal.wav");
        assert_eq!(loaded_ac.offset_secs, 0.0);
        assert_eq!(loaded_ac.gain, 2.0);

        // Deserialize a Milestone 5A JSON payload that omits `"audio_clips"`.
        let legacy_json = r#"{
            "name": "Legacy",
            "transport": {
                "playing": false,
                "bpm": 120.0,
                "loop_region": { "start_tick": 0, "end_tick": 15360, "enabled": true },
                "time_signature": { "numerator": 4, "denominator": 4 },
                "playhead_tick": 0
            },
            "tracks": [{
                "id": 1,
                "name": "Legacy Track",
                "volume": 0.8,
                "pan": 0.0,
                "muted": false,
                "solo": false,
                "patch": {
                    "waveform": "Saw",
                    "adsr": { "attack_secs": 0.01, "decay_secs": 0.1, "sustain_level": 0.7, "release_secs": 0.2 },
                    "gain": 0.25
                },
                "clips": []
            }]
        }"#;
        let legacy = Project::from_json(legacy_json).expect("legacy 5A json must deserialize");
        assert!(legacy.tracks[0].audio_clips.is_empty());
    }

    #[test]
    fn audio_clip_edit_helpers_work_and_clamp_properly() {
        let mut project = Project::demo_4bar();
        let t1 = project.tracks[0].id;
        let ac = project
            .add_audio_clip(t1, "Loop", "loop.wav", 0, 3_840)
            .unwrap();

        assert!(project.move_audio_clip(t1, ac, 1_920));
        assert!(!project.move_audio_clip(t1, ac, 1_920));
        assert!(project.resize_audio_clip(t1, ac, 0)); // clamped >= 1
        assert_eq!(project.audio_clip(t1, ac).unwrap().length_ticks, 1);

        assert!(project.set_audio_clip_gain(t1, ac, 5.0)); // clamped to 2.0
        assert_eq!(project.audio_clip(t1, ac).unwrap().gain, 2.0);
        assert!(!project.set_audio_clip_gain(t1, ac, 2.0));

        assert!(project.delete_audio_clip(t1, ac));
        assert!(project.audio_clip(t1, ac).is_none());
    }

    #[test]
    fn clap_plugin_config_round_trip_and_sanitization() {
        let mut project = Project::demo_4bar();
        project.tracks[0].clap_instrument = Some(ClapPluginConfig {
            uid: 0,
            bundle_path: "plugins/synth.clap".to_owned(),
            plugin_id: "org.example.synth".to_owned(),
            plugin_name: "Example Synth".to_owned(),
            bypassed: false,
            isolated: false,
            state_blob: vec![1, 2, 3, 4].into(),
            sidechain_track_id: None,
        });
        project.tracks[0].clap_effects = vec![ClapPluginConfig {
            uid: 0,
            bundle_path: "   ".to_owned(),
            plugin_id: "invalid".to_owned(),
            plugin_name: "Invalid".to_owned(),
            bypassed: true,
            isolated: false,
            state_blob: Default::default(),
            sidechain_track_id: None,
        }];

        let json = project.to_json_pretty().unwrap();
        let parsed = Project::from_json(&json).unwrap();
        assert!(parsed.tracks[0].clap_instrument.is_some());
        assert_eq!(
            parsed.tracks[0]
                .clap_instrument
                .as_ref()
                .unwrap()
                .state_blob
                .as_ref(),
            &[1, 2, 3, 4]
        );
        assert!(parsed.tracks[0].clap_effects.is_empty());
    }

    #[test]
    fn param_lanes_follow_their_plugins_and_drop_when_the_slot_is_gone() {
        let mut project = Project::demo_4bar();
        let fx = |id: &str| ClapPluginConfig {
            bundle_path: "builtin:overdaw".to_owned(),
            plugin_id: id.to_owned(),
            ..Default::default()
        };
        let lane = |slot: u8, param_id: u32| ParamLane {
            plugin_uid: 0,
            slot,
            param_id,
            name: format!("P{param_id}"),
            min: 0.0,
            max: 24.0,
            stepped: false,
            lane: AutomationLane {
                enabled: true,
                points: vec![AutomationPoint {
                    tick: 0,
                    value: 2.0,
                    curve: 0.0,
                }],
            },
        };
        let track = &mut project.tracks[0];
        track.clap_effects = vec![fx("a"), fx("b")];
        // Slot 0 (no instrument), a duplicate, and slot 3 (no third effect) are dropped.
        track.param_automation = vec![lane(1, 5), lane(2, 1), lane(1, 5), lane(0, 1), lane(3, 1)];
        let mut project = project.sanitized();
        let track = &mut project.tracks[0];
        assert_eq!(
            track
                .param_automation
                .iter()
                .map(|p| (p.slot, p.param_id))
                .collect::<Vec<_>>(),
            vec![(1, 5), (2, 1)]
        );
        assert_eq!(
            track.param_automation[0].lane.points[0].value, 1.0,
            "values clamp to 0..=1"
        );
        assert!((track.param_automation[0].denormalize(0.5) - 12.0).abs() < 1e-9);

        // Removing effect 1 (slot 1) drops its lane and shifts slot 2 down.
        track.clap_effects.remove(0);
        project.normalize_plugin_refs();
        let track = &mut project.tracks[0];
        assert_eq!(
            track
                .param_automation
                .iter()
                .map(|p| (p.slot, p.param_id))
                .collect::<Vec<_>>(),
            vec![(1, 1)]
        );

        let sequence = project.compile_sequence();
        assert_eq!(sequence.automation[0].params.len(), 1);
        assert!((sequence.automation[0].params[0].value_at(0).unwrap() - 24.0).abs() < 1e-9);
    }

    #[test]
    fn single_effect_projects_load_into_the_effect_chain() {
        let mut json: serde_json::Value =
            serde_json::from_str(&Project::demo_4bar().to_json_pretty().unwrap()).unwrap();
        let track = json["tracks"][0].as_object_mut().unwrap();
        track.remove("clap_effects");
        track.remove("kind");
        track.remove("sends");
        track.insert(
            "clap_effect".into(),
            serde_json::json!({ "bundle_path": "builtin:overdaw", "plugin_id": "org.overdaw.chorus" }),
        );
        let project = Project::from_json(&json.to_string()).unwrap();
        let effects = &project.tracks[0].clap_effects;
        assert_eq!(effects.len(), 1);
        assert_eq!(effects[0].plugin_id, "org.overdaw.chorus");
        let saved = project.to_json_pretty().unwrap();
        assert!(
            !saved.contains("\"clap_effect\""),
            "the legacy field is not written back"
        );
    }

    #[test]
    fn diamond_routing_is_not_mistaken_for_a_cycle() {
        let mut project = Project::demo_4bar();
        let g1 = project.add_group_track("G1").unwrap();
        let g2 = project.add_group_track("G2").unwrap();
        let r1 = project.add_return_track("R1").unwrap();
        let r2 = project.add_return_track("R2").unwrap();
        let r3 = project.add_return_track("R3").unwrap();
        let track = project.tracks[0].id;
        assert!(project.set_output_bus(g1, Some(g2)));
        assert!(project.set_output_bus(r1, Some(r2)));
        assert!(project.set_output_bus(r2, Some(r3)));
        for bus in [g1, g2] {
            for ret in [r1, r2, r3] {
                assert!(project.set_send_level(bus, ret, 0.5));
            }
        }
        // Both groups fan out to the same return chain: acyclic, but a
        // DFS without a visited set exhausts its pop budget and reports a
        // false cycle.
        assert!(
            project.set_output_bus(track, Some(g1)),
            "valid diamond graph must not be rejected"
        );
        assert!(project.set_send_level(track, r1, 0.5));
        let clean = project.sanitized();
        assert_eq!(clean.track(track).unwrap().output_bus, Some(g1));
        assert_eq!(clean.track(g1).unwrap().output_bus, Some(g2));
        assert_eq!(clean.track(r1).unwrap().output_bus, Some(r2));
        assert_eq!(clean.track(r2).unwrap().output_bus, Some(r3));
    }

    #[test]
    fn send_that_closes_a_return_group_loop_is_rejected() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let group = project.add_group_track("Bus").unwrap();
        let ret = project.add_return_track("Return").unwrap();
        assert!(project.set_send_level(track, ret, 0.5));
        assert!(project.set_output_bus(ret, Some(group)));
        assert!(
            !project.set_send_level(group, ret, 0.5),
            "group -> return would close return -> group"
        );
        assert_eq!(project.track(group).unwrap().send_level(ret), 0.0);
        assert!(!project.send_targets(group).contains(&ret));
        assert!(project.send_targets(track).contains(&ret));
        // Zero always removes/allows: it carries no signal.
        assert!(project.set_send_level(group, ret, 0.0));
    }

    #[test]
    fn sends_only_target_return_tracks_and_are_dropped_with_them() {
        let mut project = Project::demo_4bar();
        let lead = project.tracks[0].id;
        let other = project.add_track("Other").unwrap();
        let reverb = project.add_return_track("Reverb").unwrap();
        assert!(project.track(reverb).unwrap().is_return());
        assert!(project.add_clip(reverb, "nope", 0, 960).is_none());
        assert!(
            !project.set_send_level(lead, other, 0.5),
            "sends need a return target"
        );
        assert!(!project.set_send_level(reverb, reverb, 0.5));
        assert!(project.set_send_level(lead, reverb, 0.4));
        assert_eq!(project.track(lead).unwrap().send_level(reverb), 0.4);
        assert!(project.set_send_level(lead, reverb, 0.0));
        assert!(project.track(lead).unwrap().sends.is_empty());

        project.set_send_level(lead, reverb, 2.0);
        assert_eq!(project.track(lead).unwrap().send_level(reverb), 1.0);
        let reloaded = Project::from_json(&project.to_json_pretty().unwrap()).unwrap();
        assert_eq!(reloaded.track(lead).unwrap().send_level(reverb), 1.0);

        for n in 0..MAX_RETURNS {
            let _ = project.add_return_track(format!("R{n}"));
        }
        assert_eq!(project.return_count(), MAX_RETURNS);
        assert!(project.delete_track(reverb));
        assert!(project.track(lead).unwrap().sends.is_empty());
    }

    #[test]
    fn transpose_notes_affects_only_selected_notes_and_clamps() {
        let mut project = Project::demo_4bar();
        let t1 = project.tracks[0].id;
        let c1 = project.add_clip(t1, "Chord", 0, 3_840).unwrap();
        let n1 = project.add_note(t1, c1, 60, 100, 0, 480).unwrap();
        let n2 = project.add_note(t1, c1, 64, 100, 0, 480).unwrap();
        let n3 = project.add_note(t1, c1, 127, 100, 0, 480).unwrap();

        assert!(project.transpose_notes(t1, c1, &[n1, n3], 2));
        let clip = project.clip(t1, c1).unwrap();
        assert_eq!(clip.notes.iter().find(|n| n.id == n1).unwrap().pitch, 62);
        assert_eq!(clip.notes.iter().find(|n| n.id == n2).unwrap().pitch, 64);
        assert_eq!(clip.notes.iter().find(|n| n.id == n3).unwrap().pitch, 127);
    }

    #[test]
    fn track_armed_and_monitor_input_deserialize_backward_compatibly() {
        let project = Project::demo_4bar();
        let mut value: serde_json::Value =
            serde_json::from_str(&project.to_json_pretty().unwrap()).unwrap();
        let obj = value["tracks"][0].as_object_mut().unwrap();
        obj.remove("armed");
        obj.remove("monitor_input");
        let loaded = Project::from_json(&value.to_string()).unwrap();
        assert!(!loaded.tracks[0].armed);
        assert!(loaded.tracks[0].monitor_input);
    }

    #[test]
    fn project_copies_share_every_track_they_do_not_change() {
        let mut project = Project::demo_4bar();
        let second = project.add_track("Second").unwrap();
        let snapshot = project.clone();
        project.track_mut(second).unwrap().volume = 0.25;
        assert!(Shared::ptr_eq(&project.tracks[0], &snapshot.tracks[0]));
        assert!(!Shared::ptr_eq(&project.tracks[1], &snapshot.tracks[1]));
        assert!((snapshot.tracks[1].volume - 0.8).abs() < f32::EPSILON);
    }

    #[test]
    fn looped_audio_clip_length_preserves_duration_and_retime_scales_loop() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Loop", "loop.wav", 0, 1_920)
            .unwrap();
        {
            let clip = project.audio_clip_mut(track, id).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(960);
            clip.source_window_secs = Some(2.0);
            clip.follow_tempo = true;
        }
        // Extending a looped clip adds repetitions; the window is unchanged.
        project
            .audio_clip_mut(track, id)
            .unwrap()
            .set_length_ticks(5_760);
        let clip = project.audio_clip(track, id).unwrap();
        assert_eq!(clip.source_window_secs, Some(2.0));
        assert_eq!(clip.length_ticks, 5_760);
        assert_eq!(clip.loop_length_ticks, Some(960));

        // Canonical loop duration is ONE cycle: 960 ticks at 120 BPM is
        // 0.5 s. A tempo change halves the cycle (and the total length at
        // the same repetition count), preserving the loop count.
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.follow_tempo = false;
        clip.source_window_secs = Some(0.5);
        clip.length_ticks = 1_920;
        clip.loop_length_ticks = Some(960);
        clip.retime(&TempoMap::constant(120.0), &TempoMap::constant(60.0), 0);
        assert_eq!(clip.length_ticks, 960);
        assert_eq!(clip.loop_length_ticks, Some(480));
        assert_eq!(clip.source_window_secs, Some(0.5));
    }

    #[test]
    fn looped_audio_move_preserves_length_and_repetitions() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Loop", "loop.wav", 0, 15_360)
            .unwrap();
        {
            let clip = project.audio_clip_mut(track, id).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(3_840);
            clip.source_window_secs = Some(2.0);
            clip.follow_tempo = false;
        }
        assert!(project.move_audio_clip(track, id, 240));
        let clip = project.audio_clip(track, id).unwrap();
        assert_eq!(clip.start_tick, 240);
        assert_eq!(clip.length_ticks, 15_360);
        assert_eq!(clip.loop_length_ticks, Some(3_840));
        assert_eq!(clip.source_window_secs, Some(2.0));

        // Tempo change 120 -> 60 halves cycle and total length (4 reps kept).
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.retime(
            &TempoMap::constant(120.0),
            &TempoMap::constant(60.0),
            clip.start_tick,
        );
        assert_eq!(clip.loop_length_ticks, Some(1_920));
        assert_eq!(clip.length_ticks, 7_680);
        assert_eq!(clip.source_window_secs, Some(2.0));
    }

    #[test]
    fn warped_split_offset_follows_the_warp_curve() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Warp", "w.wav", 0, 1_920)
            .unwrap();
        {
            let clip = project.audio_clip_mut(track, id).unwrap();
            clip.source_window_secs = Some(1.0);
            clip.warp_markers = vec![WarpMarker {
                source_secs: 0.75,
                offset_ticks: 960,
            }];
        }
        let ids = project.split_audio_clip(track, id, 960).unwrap();
        assert_eq!(ids.len(), 2);
        let right = project.audio_clip(track, ids[1]).unwrap();
        assert!(
            (right.offset_secs - 0.75).abs() < 1e-9,
            "right half starts at the warp pin, got {}",
            right.offset_secs
        );
    }

    #[test]
    fn section_insert_preserves_looped_midi_repetitions() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project.add_clip(track, "Loop", 0, 7_680).unwrap();
        project.add_note(track, id, 60, 100, 0, 240).unwrap();
        project.add_note(track, id, 64, 100, 960, 240).unwrap();
        {
            let clip = project.clip_mut(track, id).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(1_920);
        }
        project.insert_time(1_920, 960);
        let clips: Vec<_> = project
            .track(track)
            .unwrap()
            .clips
            .iter()
            .filter(|c| c.name == "Loop")
            .collect();
        assert_eq!(clips.len(), 2);
        assert_eq!(clips[0].notes.len(), 2, "first cycle survives left");
        assert_eq!(clips[1].start_tick, 2_880);
        assert_eq!(
            clips[1]
                .notes
                .iter()
                .map(|n| (n.start_tick, n.pitch))
                .collect::<Vec<_>>(),
            vec![
                (0, 60),
                (960, 64),
                (1920, 60),
                (2880, 64),
                (3840, 60),
                (4800, 64)
            ],
            "right half keeps cycles 2-4"
        );
    }

    #[test]
    fn half_speed_looped_note_compiles_at_scaled_length() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project.add_clip(track, "Loop", 0, 3_840).unwrap();
        let note = project.add_note(track, id, 60, 100, 0, 600).unwrap();
        {
            let clip = project.clip_mut(track, id).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(960);
        }
        assert_eq!(project.scale_notes_time(track, id, &[note], 2, 1), 1);
        let clip = project.clip(track, id).unwrap();
        assert_eq!(clip.loop_length_ticks, Some(1_920));
        assert_eq!(clip.notes[0].duration_ticks, 1_200);
        let seq = project.compile_sequence();
        let offs: Vec<u64> = seq
            .events
            .iter()
            .filter(|event| {
                event.track_id == track && event.kind == NoteEventKind::NoteOff && event.pitch == 60
            })
            .map(|event| event.tick)
            .collect();
        assert!(
            offs.contains(&1_200),
            "first repetition ends at the scaled duration: {offs:?}"
        );
    }

    #[test]
    fn looped_trim_allocates_globally_unique_ids() {
        // Audit #11: materialised repeats used a clip-local counter that
        // could mint IDs already used by another track.
        let mut project = Project::demo_4bar();
        let first_track = project.tracks[0].id;
        project.tracks[0].clips.clear();
        let second_track = project.add_track("Second").unwrap();
        let first = project.add_clip(first_track, "Loop", 0, 3_840).unwrap();
        let second = project.add_clip(second_track, "Other", 0, 3_840).unwrap();
        for i in 0..6 {
            project
                .add_note(first_track, first, 60, 100, i * 480, 240)
                .unwrap();
            project
                .add_note(second_track, second, 64, 100, i * 480, 240)
                .unwrap();
        }
        {
            let clip = project.clip_mut(first_track, first).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(960);
        }
        assert!(project.trim_clip_left(first_track, first, 480));
        let (clean, notes) = project.clone().sanitized_with_report();
        assert!(notes.is_empty(), "sanitizer repaired IDs: {notes:?}");
        let mut ids = Vec::new();
        for track in &clean.tracks {
            for clip in &track.clips {
                ids.extend(clip.notes.iter().map(|n| n.id));
                ids.extend(clip.trimmed_notes.iter().map(|n| n.id));
                for take in &clip.takes {
                    ids.extend(take.notes.iter().map(|n| n.id));
                }
            }
        }
        ids.sort_unstable();
        let unique = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), unique, "project-wide note IDs are unique");
    }

    #[test]
    fn comping_a_looped_take_keeps_warp_pins_aligned() {
        // Audit #21: the manual field copy did not shift pins with a
        // same-file take's offset.
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Loop", "rec.wav", 0, 3_840)
            .unwrap();
        {
            let clip = project.audio_clip_mut(track, id).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(1_920);
            clip.source_window_secs = Some(1.0);
            clip.warp_markers = vec![WarpMarker {
                source_secs: 0.5,
                offset_ticks: 480,
            }];
            clip.takes = vec![
                AudioTake {
                    name: "Take 1".to_owned(),
                    file_path: "rec.wav".to_owned(),
                    offset_secs: 0.0,
                },
                AudioTake {
                    name: "Take 2".to_owned(),
                    file_path: "rec.wav".to_owned(),
                    offset_secs: 8.0,
                },
            ];
            clip.active_take = 0;
        }
        assert!(project.comp_audio_take_range(track, id, 1, 1_920, 3_840));
        let clips = &project.track(track).unwrap().audio_clips;
        let middle = clips.iter().find(|c| c.start_tick == 1_920).unwrap();
        assert!((middle.offset_secs - 8.0).abs() < 1e-9);
        assert_eq!(middle.warp_markers.len(), 1);
        assert!(
            (middle.warp_markers[0].source_secs - 8.5).abs() < 1e-9,
            "pin shifted with the take: {:?}",
            middle.warp_markers
        );
    }

    #[test]
    fn audio_take_switch_clears_or_shifts_warp_markers() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Warp", "a.wav", 0, 1_920)
            .unwrap();
        {
            let clip = project.audio_clip_mut(track, id).unwrap();
            clip.source_window_secs = Some(1.0);
            clip.warp_markers = vec![WarpMarker {
                source_secs: 0.5,
                offset_ticks: 960,
            }];
            clip.takes = vec![
                AudioTake {
                    name: "Take 1".to_owned(),
                    file_path: "a.wav".to_owned(),
                    offset_secs: 0.0,
                },
                AudioTake {
                    name: "Take 2".to_owned(),
                    file_path: "b.wav".to_owned(),
                    offset_secs: 0.0,
                },
                AudioTake {
                    name: "Take 3".to_owned(),
                    file_path: "a.wav".to_owned(),
                    offset_secs: 0.25,
                },
            ];
            clip.active_take = 0;
        }
        assert!(project.set_audio_clip_take(track, id, 1));
        assert!(
            project
                .audio_clip(track, id)
                .unwrap()
                .warp_markers
                .is_empty(),
            "different file drops stale pins"
        );
        assert!(project.set_audio_clip_take(track, id, 0));
        {
            let clip = project.audio_clip_mut(track, id).unwrap();
            clip.warp_markers = vec![WarpMarker {
                source_secs: 0.5,
                offset_ticks: 960,
            }];
        }
        assert!(project.set_audio_clip_take(track, id, 2));
        let clip = project.audio_clip(track, id).unwrap();
        assert_eq!(clip.warp_markers.len(), 1);
        assert!(
            (clip.warp_markers[0].source_secs - 0.75).abs() < 1e-9,
            "same-file slip shifts pins by the offset delta"
        );
    }

    #[test]
    fn audio_comp_preserves_slipped_active_take_on_untouched_half() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Comp", "a.wav", 0, 3_840)
            .unwrap();
        {
            let clip = project.audio_clip_mut(track, id).unwrap();
            clip.offset_secs = 0.25;
            clip.takes = vec![
                AudioTake {
                    name: "Take 1".to_owned(),
                    file_path: "a.wav".to_owned(),
                    offset_secs: 0.0,
                },
                AudioTake {
                    name: "Take 2".to_owned(),
                    file_path: "b.wav".to_owned(),
                    offset_secs: 0.0,
                },
            ];
            clip.active_take = 0;
        }
        assert!(project.comp_audio_take_range(track, id, 1, 960, 1_920));
        let clips = &project.track(track).unwrap().audio_clips;
        let left = clips.iter().find(|c| c.start_tick == 0).unwrap();
        assert!(
            (left.offset_secs - 0.25).abs() < 1e-9,
            "untouched half keeps the slipped active take, got {}",
            left.offset_secs
        );
        let middle = clips.iter().find(|c| c.start_tick == 960).unwrap();
        assert_eq!(middle.file_path, "b.wav");
    }

    #[test]
    fn audio_comp_on_looped_clip_keeps_cycle_aligned_take_offsets() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "LoopComp", "a.wav", 0, 7_680)
            .unwrap();
        {
            let clip = project.audio_clip_mut(track, id).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(1_920);
            clip.takes = vec![
                AudioTake {
                    name: "Take 1".to_owned(),
                    file_path: "a.wav".to_owned(),
                    offset_secs: 0.0,
                },
                AudioTake {
                    name: "Take 2".to_owned(),
                    file_path: "b.wav".to_owned(),
                    offset_secs: 0.0,
                },
            ];
            clip.active_take = 0;
        }
        assert!(project.comp_audio_take_range(track, id, 1, 1_920, 3_840));
        let clips = &project.track(track).unwrap().audio_clips;
        let middle = clips.iter().find(|c| c.start_tick == 1_920).unwrap();
        assert_eq!(middle.file_path, "b.wav");
        assert!(
            middle.offset_secs.abs() < 1e-9,
            "comped looped piece starts at the window start, got {}",
            middle.offset_secs
        );
        let tail = clips.iter().find(|c| c.start_tick == 3_840).unwrap();
        assert!(
            tail.takes[1].offset_secs.abs() < 1e-9,
            "untouched looped remainder keeps take offsets, got {}",
            tail.takes[1].offset_secs
        );
    }

    #[test]
    fn disabling_follow_tempo_snaps_back_even_without_a_tempo_change() {
        // Audit #6: `retime` treated equal tempo maps as a pure move and
        // left the clip at its stretched tick length.
        let tempo = TempoMap::constant(120.0);
        let slow = TempoMap::constant(60.0);
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Follow", "f.wav", 0, 1_920)
            .unwrap();
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.set_follow_tempo(true, &tempo);
        assert!((clip.source_duration_secs(&tempo) - 1.0).abs() < 1e-6);
        // Follow mode keeps the musical length fixed across tempo changes.
        clip.retime(&tempo, &slow, 0);
        assert_eq!(clip.length_ticks, 1_920);
        // Leaving follow mode must recompute 1 s at the new tempo (960 ticks).
        clip.set_follow_tempo(false, &slow);
        assert_eq!(clip.length_ticks, 960);
    }

    #[test]
    fn partial_time_scale_does_not_shrink_a_looped_cycle() {
        // Audit #26: scaling one note must not resize the pattern cycle the
        // untargeted notes still live in.
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project.add_clip(track, "Loop", 0, 3_840).unwrap();
        let first = project.add_note(track, id, 60, 100, 0, 480).unwrap();
        project.add_note(track, id, 64, 100, 1_920, 480).unwrap();
        {
            let clip = project.clip_mut(track, id).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(3_840);
        }
        assert_eq!(project.scale_notes_time(track, id, &[first], 2, 1), 1);
        let clip = project.clip(track, id).unwrap();
        assert_eq!(clip.loop_length_ticks, Some(3_840));
        assert_eq!(clip.length_ticks, 3_840);
        assert_eq!(clip.notes[0].duration_ticks, 960);
        assert!(
            clip.notes
                .iter()
                .any(|n| n.pitch == 64 && n.start_tick == 1_920),
            "beat-3 note still compiles"
        );
        assert!(
            project
                .compile_sequence()
                .events
                .iter()
                .any(|e| e.pitch == 64)
        );
    }

    #[test]
    fn warp_pins_are_validated_against_the_source_window_after_offset_repair() {
        // Audit #9: pins were filtered before the offset/window were
        // sanitized, so a pin inside a shifted window could be dropped while
        // one outside it survived.
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Warp", "w.wav", 0, 1_920)
            .unwrap();
        {
            let clip = project.audio_clip_mut(track, id).unwrap();
            clip.offset_secs = 2.0;
            clip.source_window_secs = Some(1.0);
            clip.warp_markers = vec![
                WarpMarker {
                    source_secs: 0.5,
                    offset_ticks: 480,
                },
                WarpMarker {
                    source_secs: 2.5,
                    offset_ticks: 960,
                },
            ];
        }
        let clean = project.sanitized();
        let markers = &clean.audio_clip(track, id).unwrap().warp_markers;
        assert_eq!(markers.len(), 1, "{markers:?}");
        assert!((markers[0].source_secs - 2.5).abs() < 1e-9);
    }

    #[test]
    fn invalid_plugin_does_not_take_a_valid_inserts_automation_lane() {
        // Audit #9: lanes were pruned by slot after invalid effects were
        // stripped, dropping the lane of the valid insert that shifted in.
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        {
            let track = project.track_mut(track).unwrap();
            track.clap_effects = vec![
                ClapPluginConfig {
                    bundle_path: String::new(),
                    plugin_id: String::new(),
                    ..Default::default()
                },
                ClapPluginConfig {
                    bundle_path: "C:/CLAP/Valid.clap".to_owned(),
                    plugin_id: "com.example.valid".to_owned(),
                    plugin_name: "Valid".to_owned(),
                    ..Default::default()
                },
            ];
            track.param_automation = vec![ParamLane {
                plugin_uid: 0,
                slot: 2,
                param_id: 7,
                name: "Mix".to_owned(),
                min: 0.0,
                max: 1.0,
                stepped: false,
                lane: AutomationLane::default(),
            }];
        }
        let clean = project.sanitized();
        let track = clean.track(track).unwrap();
        assert_eq!(track.clap_effects.len(), 1);
        assert_eq!(track.clap_effects[0].plugin_name, "Valid");
        assert_eq!(
            track.param_automation.len(),
            1,
            "{:?}",
            track.param_automation
        );
        assert_eq!(track.param_automation[0].slot, 1);
        assert_eq!(
            track.param_automation[0].plugin_uid,
            track.clap_effects[0].uid
        );
    }

    #[test]
    fn warp_markers_outside_the_clip_window_are_dropped() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Warp", "w.wav", 0, 960)
            .unwrap();
        project.audio_clip_mut(track, id).unwrap().warp_markers = vec![
            WarpMarker {
                source_secs: 0.25,
                offset_ticks: 480,
            },
            WarpMarker {
                source_secs: 2.0,
                offset_ticks: u64::MAX,
            },
        ];
        let clean = project.sanitized();
        let markers = &clean.audio_clip(track, id).unwrap().warp_markers;
        assert_eq!(markers.len(), 1);
        assert_eq!(markers[0].offset_ticks, 480);
    }

    #[test]
    fn warp_markers_rebase_on_move_split_and_delete() {
        // Markers are clip-relative: offsets 480/1440 pin song ticks
        // 1440/2400 of a clip at 960.
        // Move: inserting time before the clip moves it; offsets unchanged.
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Warp", "w.wav", 960, 1_920)
            .unwrap();
        project.audio_clip_mut(track, id).unwrap().warp_markers = vec![
            WarpMarker {
                source_secs: 0.5,
                offset_ticks: 480,
            },
            WarpMarker {
                source_secs: 1.5,
                offset_ticks: 1_440,
            },
        ];
        project.insert_time(0, 960);
        let moved = project.audio_clip(track, id).unwrap();
        assert_eq!(moved.start_tick, 1_920);
        assert_eq!(
            moved
                .warp_markers
                .iter()
                .map(|m| m.offset_ticks)
                .collect::<Vec<_>>(),
            vec![480, 1_440]
        );

        // Split: each half keeps only the markers strictly inside it.
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Warp", "w.wav", 960, 1_920)
            .unwrap();
        project.audio_clip_mut(track, id).unwrap().warp_markers = vec![
            WarpMarker {
                source_secs: 0.5,
                offset_ticks: 480,
            },
            WarpMarker {
                source_secs: 1.5,
                offset_ticks: 1_440,
            },
        ];
        project.insert_time(1_920, 960);
        let clips: Vec<_> = project
            .track(track)
            .unwrap()
            .audio_clips
            .iter()
            .filter(|c| c.name == "Warp")
            .collect();
        assert_eq!(clips.len(), 2);
        assert_eq!(
            clips[0]
                .warp_markers
                .iter()
                .map(|m| m.offset_ticks)
                .collect::<Vec<_>>(),
            vec![480],
            "left half [960,1920) keeps its interior marker"
        );
        assert_eq!(
            clips[1]
                .warp_markers
                .iter()
                .map(|m| m.offset_ticks)
                .collect::<Vec<_>>(),
            vec![480],
            "right half (song 1920.., moved to 2880) keeps tick 2400 at offset 480"
        );

        // Delete: the surviving right edge rebases earlier, markers before
        // the deleted range are dropped.
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Warp", "w.wav", 960, 1_920)
            .unwrap();
        project.audio_clip_mut(track, id).unwrap().warp_markers = vec![
            WarpMarker {
                source_secs: 0.5,
                offset_ticks: 480,
            },
            WarpMarker {
                source_secs: 1.5,
                offset_ticks: 1_440,
            },
        ];
        project.delete_time(0, 1_920);
        let survivor = project.audio_clip(track, id).unwrap();
        assert_eq!(survivor.start_tick, 0);
        assert_eq!(
            survivor
                .warp_markers
                .iter()
                .map(|m| m.offset_ticks)
                .collect::<Vec<_>>(),
            vec![480],
            "survivor covers song [1920, 2880) now at 0: tick 2400 -> offset 480"
        );
    }

    #[test]
    fn frozen_clip_shifts_with_section_ops_and_unfreezes_on_straddle() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Src", "s.wav", 3_840, 1_920)
            .unwrap();
        let frozen_src = project.audio_clip(track, id).unwrap().clone();
        project.track_mut(track).unwrap().frozen = Some(frozen_src);
        project.insert_time(0, 960);
        let frozen = project.track(track).unwrap().frozen.as_ref().unwrap();
        assert_eq!(frozen.start_tick, 4_800, "frozen shifted with sources");

        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Src", "s.wav", 3_840, 1_920)
            .unwrap();
        let frozen_src = project.audio_clip(track, id).unwrap().clone();
        project.track_mut(track).unwrap().frozen = Some(frozen_src);
        project.delete_time(4_800, 5_760);
        assert!(
            project.track(track).unwrap().frozen.is_none(),
            "straddling delete drops the freeze rather than drifting"
        );
    }

    #[test]
    fn automation_batch_move_preserves_curves_without_double_shift() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        {
            let lane = &mut project.track_mut(track).unwrap().volume_automation;
            lane.enabled = true;
            lane.points = vec![
                AutomationPoint {
                    tick: 0,
                    value: 0.5,
                    curve: 0.5,
                },
                AutomationPoint {
                    tick: 480,
                    value: 0.6,
                    curve: -0.4,
                },
            ];
        }
        // Move [0,480) by +480 (lands at 480, inside the second move's span)
        // and [480,960) by +480. Batch extraction shifts each point once.
        project
            .carry_automation_batch(&[(track, track, 0, 480, 480), (track, track, 480, 960, 480)]);
        let points = &project.track(track).unwrap().volume_automation.points;
        assert_eq!(
            points.iter().map(|p| p.tick).collect::<Vec<_>>(),
            vec![480, 960]
        );
        assert_eq!(points[0].curve, 0.5, "curve bend preserved");
        assert_eq!(points[1].curve, -0.4, "curve bend preserved");
        assert_eq!(points[0].value, 0.5);
        assert_eq!(points[1].value, 0.6);
    }

    #[test]
    fn param_automation_transfer_requires_same_plugin_on_destination() {
        fn cfg_with_plugin(id: &str) -> ClapPluginConfig {
            ClapPluginConfig {
                plugin_id: id.to_owned(),
                ..Default::default()
            }
        }
        let mut project = Project::demo_4bar();
        let src = project.tracks[0].id;
        let same = project.add_track("Same").unwrap();
        let other = project.add_track("Other").unwrap();
        project.track_mut(src).unwrap().clap_effects = vec![cfg_with_plugin("com.example.a")];
        project.track_mut(same).unwrap().clap_effects = vec![cfg_with_plugin("com.example.a")];
        project.track_mut(other).unwrap().clap_effects = vec![cfg_with_plugin("com.example.b")];
        let mut lane = ParamLane {
            plugin_uid: 0,
            slot: 1,
            param_id: 5,
            name: "Makeup".to_owned(),
            min: 0.0,
            max: 24.0,
            stepped: false,
            lane: AutomationLane {
                enabled: true,
                points: Vec::new(),
            },
        };
        lane.lane.insert_point(0, 0.5);
        project.track_mut(src).unwrap().param_automation.push(lane);

        project.carry_automation_on_move(src, same, 0, 960, 960);
        let dest = project.track(same).unwrap();
        assert_eq!(
            dest.param_automation.len(),
            1,
            "same plug-in receives the lane"
        );
        assert_eq!(dest.param_automation[0].lane.points[0].tick, 960);

        // Re-seed the source and try the differently-hosted track: blocked.
        let mut lane = ParamLane {
            plugin_uid: 0,
            slot: 1,
            param_id: 5,
            name: "Makeup".to_owned(),
            min: 0.0,
            max: 24.0,
            stepped: false,
            lane: AutomationLane {
                enabled: true,
                points: Vec::new(),
            },
        };
        lane.lane.insert_point(0, 0.5);
        project.track_mut(src).unwrap().param_automation.push(lane);
        project.carry_automation_on_move(src, other, 0, 960, 960);
        assert!(
            project.track(other).unwrap().param_automation.is_empty(),
            "different plug-in at the slot must not inherit the lane"
        );
    }

    #[test]
    fn automation_batch_to_incompatible_plugin_keeps_source_param_points() {
        fn cfg_with_plugin(id: &str) -> ClapPluginConfig {
            ClapPluginConfig {
                plugin_id: id.to_owned(),
                ..Default::default()
            }
        }
        fn param_lane() -> ParamLane {
            let mut lane = ParamLane {
                plugin_uid: 0,
                slot: 1,
                param_id: 5,
                name: "Makeup".to_owned(),
                min: 0.0,
                max: 24.0,
                stepped: false,
                lane: AutomationLane {
                    enabled: true,
                    points: Vec::new(),
                },
            };
            lane.lane.insert_point(0, 0.5);
            lane
        }
        let mut project = Project::demo_4bar();
        let src = project.tracks[0].id;
        let other = project.add_track("Other").unwrap();
        project.track_mut(src).unwrap().clap_effects = vec![cfg_with_plugin("com.example.a")];
        project.track_mut(other).unwrap().clap_effects = vec![cfg_with_plugin("com.example.b")];
        project
            .track_mut(src)
            .unwrap()
            .param_automation
            .push(param_lane());
        {
            let lane = &mut project.track_mut(src).unwrap().volume_automation;
            lane.enabled = true;
            lane.insert_point(0, 0.7);
        }

        project.carry_automation_batch(&[(src, other, 0, 960, 960)]);

        let src_track = project.track(src).unwrap();
        assert_eq!(
            src_track.param_automation[0].lane.points[0].tick, 0,
            "non-transferable param points stay on the source"
        );
        assert!(
            src_track.volume_automation.points.is_empty(),
            "volume still transfers"
        );
        let dest = project.track(other).unwrap();
        assert!(dest.param_automation.is_empty());
        assert_eq!(dest.volume_automation.points[0].tick, 960);
    }

    #[test]
    fn automation_batch_at_lane_capacity_keeps_source_param_points() {
        fn cfg_with_plugin(id: &str) -> ClapPluginConfig {
            ClapPluginConfig {
                plugin_id: id.to_owned(),
                ..Default::default()
            }
        }
        let mut project = Project::demo_4bar();
        let src = project.tracks[0].id;
        let dest_id = project.add_track("Full").unwrap();
        project.track_mut(src).unwrap().clap_effects = vec![cfg_with_plugin("com.example.a")];
        project.track_mut(dest_id).unwrap().clap_effects = vec![cfg_with_plugin("com.example.a")];
        for i in 0..MAX_PARAM_LANES {
            project
                .track_mut(dest_id)
                .unwrap()
                .param_automation
                .push(ParamLane {
                    plugin_uid: 0,
                    slot: 1,
                    param_id: 100 + i as u32,
                    name: format!("P{i}"),
                    min: 0.0,
                    max: 1.0,
                    stepped: false,
                    lane: AutomationLane::default(),
                });
        }
        let mut lane = ParamLane {
            plugin_uid: 0,
            slot: 1,
            param_id: 5,
            name: "Makeup".to_owned(),
            min: 0.0,
            max: 24.0,
            stepped: false,
            lane: AutomationLane {
                enabled: true,
                points: Vec::new(),
            },
        };
        lane.lane.insert_point(0, 0.5);
        project.track_mut(src).unwrap().param_automation.push(lane);
        {
            let volume = &mut project.track_mut(src).unwrap().volume_automation;
            volume.enabled = true;
            volume.insert_point(0, 0.7);
        }

        project.carry_automation_batch(&[(src, dest_id, 0, 960, 960)]);

        let src_track = project.track(src).unwrap();
        assert_eq!(
            src_track.param_automation[0].lane.points[0].tick, 0,
            "lane-capacity-blocked param points stay on the source"
        );
        let dest = project.track(dest_id).unwrap();
        assert_eq!(dest.param_automation.len(), MAX_PARAM_LANES);
        assert_eq!(dest.volume_automation.points[0].tick, 960);
    }

    #[test]
    fn extreme_loop_project_is_flagged_and_valid_loop_compiles() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let extreme = project.add_clip(track, "Extreme", 0, u64::MAX).unwrap();
        project.add_note(track, extreme, 60, 100, 0, 1).unwrap();
        {
            let clip = project.clip_mut(track, extreme).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(1);
        }
        assert!(project.validate_loop_budgets().is_err());
        let json = project.to_json_pretty().unwrap();
        // Load/save are lossless even over budget (safe-mode repair); the
        // budget is a playback-preparation gate, not a serialization one.
        assert!(
            Project::from_json(&json).is_ok(),
            "over-budget project must load for safe-mode repair"
        );

        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let valid = project.add_clip(track, "Valid", 0, 3_840).unwrap();
        project.add_note(track, valid, 60, 100, 0, 480).unwrap();
        {
            let clip = project.clip_mut(track, valid).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(960);
        }
        assert!(project.validate_loop_budgets().is_ok());
        assert!(
            project
                .compile_sequence()
                .events
                .iter()
                .any(|event| event.track_id == track && event.pitch == 60)
        );
    }

    #[test]
    fn resizing_looped_clips_clamps_iterations_and_round_trips() {
        // MIDI: cycle 3840, resize far past 4096 iterations.
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip = project.add_clip(track, "Loop", 0, 3_840).unwrap();
        project.add_note(track, clip, 60, 100, 0, 480).unwrap();
        assert!(project.set_clip_looped(track, clip, true));
        assert!(project.resize_clip(track, clip, 3_840 * 5_000));
        let clip_ref = project.clip(track, clip).unwrap();
        assert_eq!(
            clip_ref.length_ticks,
            3_840 * MAX_LOOP_ITERATIONS_PER_CLIP,
            "looped MIDI resize clamps to the iteration cap"
        );
        assert!(project.validate_loop_budgets().is_ok());
        let json = project.to_json_pretty().unwrap();
        assert!(
            Project::from_json(&json).is_ok(),
            "clamped project must round-trip"
        );

        // Audio: same through resize_audio_clip.
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "Loop", "loop.wav", 0, 3_840)
            .unwrap();
        assert!(project.set_audio_clip_looped(track, clip, true));
        assert!(project.resize_audio_clip(track, clip, 3_840 * 5_000));
        let clip_ref = project.audio_clip(track, clip).unwrap();
        assert_eq!(
            clip_ref.length_ticks,
            3_840 * MAX_LOOP_ITERATIONS_PER_CLIP,
            "looped audio resize clamps to the iteration cap"
        );
        assert!(project.validate_loop_budgets().is_ok());
        let json = project.to_json_pretty().unwrap();
        assert!(
            Project::from_json(&json).is_ok(),
            "clamped audio project must round-trip"
        );
    }

    #[test]
    fn resizing_then_enabling_loop_clamps_and_round_trips() {
        // MIDI: resize huge while unlooped, then enable over a small cycle.
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip = project.add_clip(track, "Big", 0, 960).unwrap();
        project.add_note(track, clip, 60, 100, 0, 480).unwrap();
        assert!(project.resize_clip(track, clip, 960 * 5_000));
        assert_eq!(
            project.clip(track, clip).unwrap().length_ticks,
            960 * 5_000,
            "unlooped resize is not iteration-capped"
        );
        project.clip_mut(track, clip).unwrap().loop_length_ticks = Some(960);
        assert!(project.set_clip_looped(track, clip, true));
        assert_eq!(
            project.clip(track, clip).unwrap().length_ticks,
            960 * MAX_LOOP_ITERATIONS_PER_CLIP,
            "enabling loop clamps length to the iteration cap"
        );
        assert!(project.validate_loop_budgets().is_ok());
        let json = project.to_json_pretty().unwrap();
        assert!(Project::from_json(&json).is_ok());

        // Audio: same through set_audio_clip_looped.
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "Big", "big.wav", 0, 960)
            .unwrap();
        assert!(project.resize_audio_clip(track, clip, 960 * 5_000));
        project
            .audio_clip_mut(track, clip)
            .unwrap()
            .loop_length_ticks = Some(960);
        assert!(project.set_audio_clip_looped(track, clip, true));
        assert_eq!(
            project.audio_clip(track, clip).unwrap().length_ticks,
            960 * MAX_LOOP_ITERATIONS_PER_CLIP,
            "enabling audio loop clamps length to the iteration cap"
        );
        assert!(project.validate_loop_budgets().is_ok());
        let json = project.to_json_pretty().unwrap();
        assert!(Project::from_json(&json).is_ok());
    }

    #[test]
    fn loop_resize_and_enable_respect_project_wide_budgets() {
        // MIDI: a 3,840-tick cycle holding 31 notes expands past the
        // project-wide compiled-note budget well before the per-clip
        // 4,096-iteration cap. Resizing must clamp to the project budget
        // so the project stays saveable/loadable.
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip = project.add_clip(track, "Dense", 0, 3_840).unwrap();
        for index in 0..31 {
            project
                .add_note(track, clip, 60, 100, index * 120, 60)
                .unwrap();
        }
        assert!(project.set_clip_looped(track, clip, true));
        assert!(project.resize_clip(track, clip, 3_840 * 5_000));
        assert!(
            project.validate_loop_budgets().is_ok(),
            "resize must keep the project within the compiled-note budget"
        );
        let length = project.clip(track, clip).unwrap().length_ticks;
        assert!(
            length < 3_840 * MAX_LOOP_ITERATIONS_PER_CLIP,
            "31 notes/cycle cannot afford the full per-clip iteration cap"
        );
        let json = project.to_json_pretty().unwrap();
        assert!(
            Project::from_json(&json).is_ok(),
            "clamped project round-trips"
        );

        // Audio: other clips already schedule 64,000 entries, leaving
        // 1,536 of the 65,536 scheduled-audio budget for the target clip.
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        for _ in 0..16 {
            let other = project
                .add_audio_clip(track, "Filler", "filler.wav", 0, 960 * 4_000)
                .unwrap();
            let clip = project.audio_clip_mut(track, other).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(960);
        }
        assert!(project.validate_loop_budgets().is_ok());
        let target = project
            .add_audio_clip(track, "Target", "target.wav", 0, 960)
            .unwrap();
        project
            .audio_clip_mut(track, target)
            .unwrap()
            .loop_length_ticks = Some(960);
        assert!(project.resize_audio_clip(track, target, 960 * 5_000));
        // Enabling loop on the unlooped target must clamp by the remaining
        // scheduled-audio budget, not only the per-clip cap.
        assert!(project.set_audio_clip_looped(track, target, true));
        assert_eq!(
            project.audio_clip(track, target).unwrap().length_ticks,
            960 * 1_536,
            "audio loop length clamps to the remaining scheduled-clip budget"
        );
        assert!(project.validate_loop_budgets().is_ok());
    }

    #[test]
    fn over_budget_project_round_trips_losslessly_for_safe_mode() {
        // Bypass the mutators (direct fields, as a crafted/hand-edited file
        // would arrive): serialization must stay lossless so the project
        // can be opened for repair; playback preparation is gated in the
        // UI, not here.
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let extreme = project.add_clip(track, "Extreme", 0, u64::MAX).unwrap();
        project.add_note(track, extreme, 60, 100, 0, 1).unwrap();
        {
            let clip = project.clip_mut(track, extreme).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(1);
        }
        assert!(project.validate_loop_budgets().is_err());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("extreme.overdaw.json");
        project.save_to_file_with_overwrite(&path, true).unwrap();
        assert!(path.exists(), "over-budget project must still save");
        let loaded = Project::load_from_file(&path).unwrap();
        assert!(
            loaded.validate_loop_budgets().is_err(),
            "round-tripped project is still (correctly) over budget"
        );
        assert_eq!(loaded.tracks.len(), project.tracks.len());
    }

    #[test]
    fn comp_midi_active_take_is_noop_and_pieces_have_unique_ids() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip_id = project.add_clip(track, "Comp", 0, 1_920).unwrap();
        project.add_note(track, clip_id, 60, 100, 0, 480).unwrap();
        project.add_note(track, clip_id, 64, 100, 960, 480).unwrap();
        {
            let clip = project.clip_mut(track, clip_id).unwrap();
            let stale = clip.notes.clone();
            let mut take0_notes = stale.clone();
            take0_notes[0].pitch = 59; // stale snapshot, edited notes win
            clip.takes = vec![
                MidiTake {
                    name: "T1".to_owned(),
                    notes: take0_notes,
                    control_events: Vec::new(),
                },
                MidiTake {
                    name: "T2".to_owned(),
                    notes: vec![MidiNote {
                        id: 500_001,
                        pitch: 72,
                        velocity: 100,
                        start_tick: 960,
                        duration_ticks: 480,
                    }],
                    control_events: Vec::new(),
                },
            ];
            clip.active_take = 0;
            clip.notes[0].pitch = 65;
        }
        assert!(
            !project.comp_midi_take_range(track, clip_id, 0, 0, 960),
            "comping the active take is a no-op"
        );
        assert!(project.comp_midi_take_range(track, clip_id, 1, 960, 1_920));

        let track_ref = project.track(track).unwrap();
        let pieces: Vec<_> = track_ref
            .clips
            .iter()
            .filter(|c| c.start_tick < 1_920 && c.start_tick + c.length_ticks <= 1_920)
            .collect();
        assert_eq!(pieces.len(), 2);
        // Visible-note edits were synced into the active take before slicing.
        assert_eq!(pieces[0].takes[0].notes[0].pitch, 65);
        assert_eq!(pieces[1].active_take, 1);
        assert_eq!(pieces[1].notes[0].pitch, 72);
        // IDs are unique across pieces (a clip's notes and its active-take
        // mirror intentionally share ids within the same clip).
        let mut seen: std::collections::HashSet<u64> = std::collections::HashSet::new();
        for piece in &pieces {
            let mut piece_ids: std::collections::HashSet<u64> = std::collections::HashSet::new();
            piece_ids.extend(piece.notes.iter().map(|n| n.id));
            piece_ids.extend(piece.control_events.iter().map(|p| p.id));
            for take in &piece.takes {
                piece_ids.extend(take.notes.iter().map(|n| n.id));
                piece_ids.extend(take.control_events.iter().map(|p| p.id));
            }
            assert!(
                piece_ids.iter().all(|id| *id > 0),
                "zero ids in {piece_ids:?}"
            );
            assert!(
                piece_ids.is_disjoint(&seen),
                "ids shared across pieces: {:?}",
                piece_ids.intersection(&seen).collect::<Vec<_>>()
            );
            seen.extend(piece_ids);
        }
    }
    fn looped_follow_fixture() -> (Project, u64, u64) {
        let mut project = Project::default();
        let track = project.add_track("Audio").unwrap();
        let id = project
            .add_audio_clip(track, "Loop", "loop.wav", 0, 3_840)
            .unwrap();
        let tempo = project.tempo_map();
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(1_920);
        clip.source_window_secs = Some(1.0);
        clip.set_follow_tempo(false, &tempo);
        clip.follow_tempo = true;
        (project, track, id)
    }

    #[test]
    fn split_looped_follow_clip_at_half_cycle_keeps_slice_duration() {
        let (mut project, track, id) = looped_follow_fixture();
        let ids = project.split_audio_clip(track, id, 960).unwrap();
        assert_eq!(ids.len(), 3);
        let clips = &project.track(track).unwrap().audio_clips;
        let lead = &clips[0];
        assert!(lead.looped);
        assert!((lead.offset_secs - 0.0).abs() < 1e-9);
        assert_eq!(lead.source_window_secs, Some(1.0));
        let tail = &clips[1];
        assert!(!tail.looped);
        assert_eq!(tail.start_tick, 960);
        assert!(
            (tail.offset_secs - 0.5).abs() < 1e-9,
            "got {}",
            tail.offset_secs
        );
        assert_eq!(tail.source_window_secs, Some(0.5));
        let rest = &clips[2];
        assert!(rest.looped);
        assert_eq!(rest.start_tick, 1_920);
        assert!((rest.offset_secs - 0.0).abs() < 1e-9);
        assert_eq!(rest.source_window_secs, Some(1.0));
    }

    #[test]
    fn split_looped_warped_clip_at_half_cycle_keeps_warp_duration() {
        let (mut project, track, id) = looped_follow_fixture();
        project.audio_clip_mut(track, id).unwrap().warp_markers = vec![WarpMarker {
            offset_ticks: 960,
            source_secs: 0.75,
        }];
        let _ids = project.split_audio_clip(track, id, 960).unwrap();
        let clips = &project.track(track).unwrap().audio_clips;
        let tail = &clips[1];
        assert_eq!(tail.start_tick, 960);
        assert!(
            (tail.offset_secs - 0.75).abs() < 1e-9,
            "got {}",
            tail.offset_secs
        );
        assert_eq!(tail.source_window_secs, Some(0.25));
    }

    #[test]
    fn trim_looped_audio_inward_slices_into_partial_and_loop() {
        let mut project = Project::default();
        let track = project.add_track("Audio").unwrap();
        let id = project
            .add_audio_clip(track, "Loop", "loop.wav", 0, 7_680)
            .unwrap();
        {
            let clip = project.audio_clip_mut(track, id).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(1_920);
            clip.source_window_secs = Some(1.0);
            clip.follow_tempo = true;
        }
        assert_eq!(project.trim_audio_clip_start(track, id, 960), Some(id));
        let clips = &project.track(track).unwrap().audio_clips;
        assert_eq!(clips.len(), 2, "{clips:?}");
        assert!(!clips[0].looped);
        assert_eq!(clips[0].start_tick, 960);
        assert!((clips[0].offset_secs - 0.5).abs() < 1e-9);
        assert_eq!(clips[0].source_window_secs, Some(0.5));
        assert!(clips[1].looped);
        assert_eq!(clips[1].start_tick, 1_920);
        assert!((clips[1].offset_secs - 0.0).abs() < 1e-9);
        assert_eq!(clips[1].source_window_secs, Some(1.0));
        assert_eq!(clips[1].length_ticks, 7_680 - 1_920);
    }

    #[test]
    fn trim_warped_non_follow_clip_past_marker_prunes_and_keeps_duration() {
        let mut project = Project::default();
        let track = project.add_track("Audio").unwrap();
        let id = project
            .add_audio_clip(track, "Warp", "warp.wav", 0, 3_840)
            .unwrap();
        {
            let clip = project.audio_clip_mut(track, id).unwrap();
            clip.source_window_secs = Some(2.0);
            clip.follow_tempo = false;
            clip.warp_markers = vec![
                WarpMarker {
                    offset_ticks: 960,
                    source_secs: 0.75,
                },
                WarpMarker {
                    offset_ticks: 2_880,
                    source_secs: 1.75,
                },
            ];
        }
        assert_eq!(project.trim_audio_clip_start(track, id, 1_920), Some(id));
        let clip = project.audio_clip(track, id).unwrap();
        assert!(
            (clip.offset_secs - 1.25).abs() < 1e-9,
            "got {}",
            clip.offset_secs
        );
        assert_eq!(clip.warp_markers.len(), 1);
        assert_eq!(
            clip.warp_markers[0].offset_ticks, 960,
            "song tick 2880 relative to the new start 1920"
        );
        assert_eq!(clip.source_window_secs, Some(0.75));
    }

    #[test]
    fn trim_warped_non_follow_clip_past_last_marker_keeps_duration_twice() {
        let mut project = Project::default();
        let track = project.add_track("Audio").unwrap();
        let id = project
            .add_audio_clip(track, "Warp", "warp.wav", 0, 3_840)
            .unwrap();
        {
            let clip = project.audio_clip_mut(track, id).unwrap();
            clip.source_window_secs = Some(2.0);
            clip.follow_tempo = false;
            clip.warp_markers = vec![
                WarpMarker {
                    offset_ticks: 960,
                    source_secs: 0.75,
                },
                WarpMarker {
                    offset_ticks: 2_880,
                    source_secs: 1.75,
                },
            ];
        }
        // Trimming to the last marker retains no markers, but the remaining
        // warped duration (2.0 - 1.75) must survive.
        assert_eq!(project.trim_audio_clip_start(track, id, 2_880), Some(id));
        let clip = project.audio_clip(track, id).unwrap();
        assert_eq!(
            clip.source_window_secs,
            Some(0.25),
            "first trim past the last marker keeps the warped duration"
        );
        // A second left-trim on the resulting tail keeps it again
        // (240 ticks into the tail: source 1.875, remaining 0.125s).
        assert_eq!(project.trim_audio_clip_start(track, id, 3_120), Some(id));
        let clip = project.audio_clip(track, id).unwrap();
        assert_eq!(
            clip.source_window_secs,
            Some(0.125),
            "second trim keeps the warped duration"
        );
    }

    #[test]
    fn shifted_warp_markers_round_trip_losslessly() {
        let snapshot = vec![
            WarpMarker {
                offset_ticks: 960,
                source_secs: 0.75,
            },
            WarpMarker {
                offset_ticks: 2_880,
                source_secs: 1.75,
            },
        ];
        let shifted = shifted_warp_markers(&snapshot, 1.25);
        assert_eq!(
            shifted[0].offset_ticks, 960,
            "tick pins do not move on slip"
        );
        assert_eq!(shifted[0].source_secs, 2.0);
        assert_eq!(shifted[1].source_secs, 3.0);
        // Dragging back left recomputes from the same snapshot: lossless.
        let back = shifted_warp_markers(&shifted, -1.25);
        assert_eq!(back, snapshot);
        let unchanged = shifted_warp_markers(&snapshot, 0.0);
        assert_eq!(unchanged, snapshot);
    }
    #[test]
    fn non_finite_floats_never_serialize_as_null() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.track_mut(track).unwrap().volume = f32::NAN;
        project.tracks[0].param_automation.push(ParamLane {
            plugin_uid: 0,
            slot: 1,
            param_id: 7,
            name: "Gain".to_owned(),
            min: f64::NAN,
            max: f64::INFINITY,
            stepped: false,
            lane: AutomationLane::default(),
        });
        let clip_id = project
            .add_audio_clip(track, "Take", "take.wav", 0, 960)
            .unwrap();
        let clip = project.audio_clip_mut(track, clip_id).unwrap();
        clip.gain = f32::NAN;
        clip.offset_secs = f64::INFINITY;
        clip.source_window_secs = Some(f64::NAN);

        let json = project.to_json_pretty().unwrap();
        let reloaded = Project::from_json(&json).unwrap();
        let track_ref = reloaded.track(track).unwrap();
        assert!(track_ref.volume.is_finite());
        assert!(
            track_ref
                .param_automation
                .iter()
                .all(|lane| lane.min.is_finite() && lane.max.is_finite()),
            "surviving param lanes are finite (orphan lanes may be dropped)"
        );
        let clip_ref = reloaded.audio_clip(track, clip_id).unwrap();
        assert!(clip_ref.gain.is_finite());
        assert!(clip_ref.offset_secs.is_finite());
    }
    #[test]
    fn trim_unwarped_follow_tempo_clip_updates_duration() {
        let mut project = Project::default();
        let track = project.add_track("Audio").unwrap();
        let id = project
            .add_audio_clip(track, "Take", "take.wav", 0, 3_840)
            .unwrap();
        {
            let clip = project.audio_clip_mut(track, id).unwrap();
            clip.follow_tempo = true;
            clip.source_window_secs = Some(2.0);
        }
        assert_eq!(project.trim_audio_clip_start(track, id, 1_920), Some(id));
        let clip = project.audio_clip(track, id).unwrap();
        assert!(
            (clip.offset_secs - 1.0).abs() < 1e-9,
            "got {}",
            clip.offset_secs
        );
        assert_eq!(clip.source_window_secs, Some(1.0));
    }
    #[test]
    fn legacy_project_without_format_version_upgrades_silently() {
        let json = Project::demo_4bar().to_json_pretty().unwrap();
        let stamp = format!("\"format_version\": {CURRENT_FORMAT_VERSION}");
        assert!(json.contains(&stamp), "stamped on save");
        let legacy = json.replace(&format!("{stamp},\n"), "");
        assert!(!legacy.contains("format_version"));
        let (loaded, notes) = Project::from_json_with_report(&legacy).unwrap();
        assert!(
            notes.is_empty(),
            "a legacy format upgrade alone is not a repair: {notes:?}"
        );
        assert_eq!(loaded.format_version, CURRENT_FORMAT_VERSION);
        let resaved = loaded.to_json_pretty().unwrap();
        assert!(resaved.contains(&stamp));
    }

    #[test]
    fn whole_span_loop_window_migrates_only_from_old_formats() {
        // 120 BPM: 960 ticks = 0.5 s. A looped clip of 4 cycles.
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Loop", "l.wav", 0, 3_840)
            .unwrap();
        let clip = project.audio_clip_mut(track, id).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(960);
        // Pre-invariant shape: the window holds the whole arranged span.
        clip.source_window_secs = Some(2.0);
        let json = project.to_json_pretty().unwrap();
        let stamp = format!("\"format_version\": {CURRENT_FORMAT_VERSION}");
        let old = json.replace(&stamp, "\"format_version\": 1");
        let migrated = Project::from_json(&old).unwrap();
        assert_eq!(
            migrated.audio_clip(track, id).unwrap().source_window_secs,
            Some(0.5),
            "format 1: divided by repetitions"
        );
        // Under format 2 the window is canonical: never second-guessed.
        let kept = Project::from_json(&json).unwrap();
        assert_eq!(
            kept.audio_clip(track, id).unwrap().source_window_secs,
            Some(2.0)
        );
    }

    #[test]
    fn format_1_absolute_warp_markers_load_clip_relative() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Warp", "w.wav", 960, 1_920)
            .unwrap();
        project.audio_clip_mut(track, id).unwrap().warp_markers = vec![WarpMarker {
            source_secs: 0.5,
            offset_ticks: 480,
        }];
        let json = project.to_json_pretty().unwrap();
        // A format-1 file stored the song tick under `clip_tick`.
        let legacy = json
            .replace(
                &format!("\"format_version\": {CURRENT_FORMAT_VERSION}"),
                "\"format_version\": 1",
            )
            .replace("\"offset_ticks\": 480", "\"clip_tick\": 1440");
        assert!(legacy.contains("\"clip_tick\": 1440"));
        let loaded = Project::from_json(&legacy).unwrap();
        let clip = loaded.audio_clip(track, id).unwrap();
        assert_eq!(clip.warp_markers[0].offset_ticks, 480);
        // Current-format files round-trip unchanged.
        let reloaded = Project::from_json(&json).unwrap();
        assert_eq!(
            reloaded.audio_clip(track, id).unwrap().warp_markers[0].offset_ticks,
            480
        );
    }

    #[test]
    fn future_format_version_is_rejected() {
        let json = Project::demo_4bar().to_json_pretty().unwrap();
        let future = json.replace(
            &format!("\"format_version\": {CURRENT_FORMAT_VERSION}"),
            "\"format_version\": 999",
        );
        let err = Project::from_json_with_report(&future).unwrap_err();
        assert!(
            err.to_string().contains("newer version of OverDAW"),
            "clear version error: {err}"
        );
        assert!(Project::from_json(&future).is_err());
    }

    #[test]
    fn sanitized_with_report_records_repairs() {
        let mut project = Project::demo_4bar();
        // Duplicate track ID (the added track takes tracks[0]'s id).
        let first_id = project.tracks[0].id;
        let second = project.add_track("Second").unwrap();
        project.track_mut(second).unwrap().id = first_id;
        // Invalid output bus.
        project.tracks[0].output_bus = Some(999_999);
        // MAX_TRACKS + 2 tracks.
        while project.tracks.len() < MAX_TRACKS + 2 {
            let mut extra = project.tracks[0].clone();
            extra.id = 100_000 + project.tracks.len() as u64;
            project.tracks.push(extra);
        }
        let (clean, notes) = project.sanitized_with_report();
        assert_eq!(clean.tracks.len(), MAX_TRACKS);
        assert!(
            notes.iter().any(|n| n.contains("truncated")),
            "truncation noted: {notes:?}"
        );
        assert!(
            notes.iter().any(|n| n.contains("zero/duplicate")),
            "duplicate IDs noted: {notes:?}"
        );
        assert!(
            notes.iter().any(|n| n.contains("output bus")),
            "invalid bus noted: {notes:?}"
        );
        // IDs are unique and nonzero after repair.
        let mut ids: Vec<u64> = clean.tracks.iter().map(|t| t.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), clean.tracks.len());
        assert!(ids.iter().all(|&id| id > 0));
    }
    #[test]
    fn state_blob_serializes_as_base64_string() {
        for len in [0_usize, 1, 2, 3, 1024] {
            let data: Vec<u8> = (0..len)
                .map(|i| {
                    if i % 97 == 0 {
                        0
                    } else if i % 89 == 0 {
                        0xFF
                    } else {
                        (i * 31 % 256) as u8
                    }
                })
                .collect();
            let config = ClapPluginConfig {
                bundle_path: "x.clap".to_owned(),
                plugin_id: "p".to_owned(),
                state_blob: data.clone().into(),
                ..Default::default()
            };
            let json = serde_json::to_string(&config).unwrap();
            assert!(
                json.contains("\"state_blob\":\""),
                "len {len} serializes as a string: {json}"
            );
            assert!(!json.contains("\"state_blob\":["));
            if len == 1024 {
                let legacy_len = serde_json::to_string(&data).unwrap().len();
                assert!(
                    json.len() < legacy_len,
                    "base64 ({}) smaller than legacy array ({legacy_len})",
                    json.len()
                );
            }
            let back: ClapPluginConfig = serde_json::from_str(&json).unwrap();
            assert_eq!(&*back.state_blob, data.as_slice(), "len {len} round-trips");
        }
    }

    #[test]
    fn state_blob_deserializes_legacy_integer_array() {
        let legacy =
            r#"{"bundle_path":"x.clap","plugin_id":"p","state_blob":[79,68,83,76,0,255,42]}"#;
        let config: ClapPluginConfig = serde_json::from_str(legacy).unwrap();
        assert_eq!(&*config.state_blob, &[79, 68, 83, 76, 0, 255, 42]);
        let resaved = serde_json::to_string(&config).unwrap();
        assert!(
            resaved.contains("\"state_blob\":\"T0RTTAD/Kg==\""),
            "re-serializes as base64: {resaved}"
        );
    }

    fn point(tick: u64, value: f32) -> AutomationPoint {
        AutomationPoint {
            tick,
            value,
            curve: 0.0,
        }
    }

    fn active_lane(points: Vec<AutomationPoint>) -> AutomationLane {
        AutomationLane {
            enabled: true,
            points,
        }
    }

    fn valid_master_effect() -> ClapPluginConfig {
        ClapPluginConfig {
            bundle_path: "test.clap".to_owned(),
            plugin_id: "org.test.effect".to_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn send_and_master_automation_round_trip_and_compile() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let ret = project.add_return_track("Delay").unwrap();
        project
            .track_mut(track)
            .unwrap()
            .send_automation
            .push(SendLane {
                return_id: ret,
                lane: active_lane(vec![point(0, 0.0), point(960, 1.0)]),
            });
        project.master_volume_automation = active_lane(vec![point(0, 1.0), point(1_920, 0.0)]);
        project.master_effects.push(valid_master_effect());
        project.master_param_automation.push(ParamLane {
            plugin_uid: 0,
            slot: 1,
            param_id: 7,
            name: "Mix".to_owned(),
            min: 0.0,
            max: 1.0,
            stepped: false,
            lane: active_lane(vec![point(0, 0.25)]),
        });

        let json = project.to_json_pretty().unwrap();
        let back: Project = serde_json::from_str(&json).unwrap();
        assert_eq!(
            back.track(track).unwrap().send_automation,
            project.track(track).unwrap().send_automation
        );
        assert_eq!(
            back.master_volume_automation,
            project.master_volume_automation
        );
        assert_eq!(
            back.master_param_automation,
            project.master_param_automation
        );

        let sequence = project.compile_sequence();
        let track_auto = sequence
            .automation
            .iter()
            .find(|a| a.track_id == track)
            .expect("track automation");
        assert_eq!(track_auto.sends.len(), 1);
        assert_eq!(track_auto.sends[0].return_id, ret);
        assert_eq!(sequence.master_volume.len(), 2);
        assert_eq!(sequence.master_params.len(), 1);
    }

    #[test]
    fn deleting_a_return_cleans_send_automation() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let ret = project.add_return_track("Reverb").unwrap();
        project
            .track_mut(track)
            .unwrap()
            .send_automation
            .push(SendLane {
                return_id: ret,
                lane: active_lane(vec![point(0, 0.5)]),
            });
        project.track_mut(track).unwrap().sends.push(TrackSend {
            return_id: ret,
            level: 0.5,
            pre_fader: false,
        });
        assert!(project.delete_track(ret));
        let track = project.track(track).unwrap();
        assert!(track.send_automation.is_empty());
        assert!(track.sends.is_empty());
    }

    #[test]
    fn sanitize_strips_orphan_master_param_automation() {
        let mut project = Project::demo_4bar();
        project.master_effects.push(valid_master_effect());
        project.master_param_automation.push(ParamLane {
            plugin_uid: 0,
            slot: 1,
            param_id: 1,
            name: "A".to_owned(),
            min: 0.0,
            max: 1.0,
            stepped: false,
            lane: active_lane(vec![point(0, 0.5)]),
        });
        project.master_param_automation.push(ParamLane {
            plugin_uid: 0,
            slot: 2,
            param_id: 1,
            name: "B".to_owned(),
            min: 0.0,
            max: 1.0,
            stepped: false,
            lane: active_lane(vec![point(0, 0.5)]),
        });
        let (project, _) = project.sanitized_with_report();
        assert_eq!(project.master_param_automation.len(), 1);
        assert_eq!(project.master_param_automation[0].slot, 1);
    }

    #[test]
    fn punch_region_round_trips_and_repairs_invalid_out_bounds() {
        let mut project = Project::demo_4bar();
        let bar = project.transport.time_signature.ticks_per_bar();
        project.transport.punch_region = crate::time::PunchRegion {
            punch_in: true,
            punch_out: true,
            start_tick: bar,
            end_tick: 0,
        };
        let json = project.to_json_pretty().unwrap();
        let back: Project = serde_json::from_str(&json).unwrap();
        assert!(back.transport.punch_region.punch_out);
        let (project, _) = project.sanitized_with_report();
        assert_eq!(project.transport.punch_region.start_tick, bar);
        assert_eq!(project.transport.punch_region.end_tick, bar * 2);
        assert!(project.transport.punch_region.is_valid());
    }

    #[test]
    fn midi_mappings_round_trip_and_clean_up_with_their_track() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let _other = project.add_track("Other").unwrap();
        let ret = project.add_return_track("Delay").unwrap();
        project.midi_mappings.push(MidiMapping {
            source: MidiControlSource {
                channel: 3,
                kind: MidiLearnSourceKind::Cc(74),
            },
            target: MidiLearnTarget::TrackSend {
                track_id: track,
                return_id: ret,
            },
            min: 0.0,
            max: 1.0,
            invert: false,
        });
        project.midi_mappings.push(MidiMapping {
            source: MidiControlSource {
                channel: 0,
                kind: MidiLearnSourceKind::Note(60),
            },
            target: MidiLearnTarget::TrackVolume { track_id: track },
            min: 0.0,
            max: 1.0,
            invert: true,
        });
        let json = project.to_json_pretty().unwrap();
        let back: Project = serde_json::from_str(&json).unwrap();
        assert_eq!(back.midi_mappings, project.midi_mappings);
        assert!(back.midi_mappings[1].invert);

        assert!(project.delete_track(track));
        assert!(project.midi_mappings.is_empty());
    }

    #[test]
    fn midi_channels_are_clamped_on_load() {
        let mut project = Project::demo_4bar();
        project.tracks[0].midi_input_channel = Some(200);
        project.tracks[0].midi_output_channel = 200;
        project.midi_mappings.push(MidiMapping {
            source: MidiControlSource {
                channel: 200,
                kind: MidiLearnSourceKind::Cc(1),
            },
            target: MidiLearnTarget::MasterVolume,
            min: 0.0,
            max: 1.0,
            invert: false,
        });
        let (project, _) = project.sanitized_with_report();
        assert_eq!(project.tracks[0].midi_input_channel, Some(15));
        assert_eq!(project.tracks[0].midi_output_channel, 15);
        assert_eq!(project.midi_mappings[0].source.channel, 15);
    }

    #[test]
    fn midi_mapping_cc_and_range_clamped_on_load() {
        let mut project = Project::demo_4bar();
        let mapping = |channel, kind, min, max| MidiMapping {
            source: MidiControlSource { channel, kind },
            target: MidiLearnTarget::MasterVolume,
            min,
            max,
            invert: false,
        };
        project.midi_mappings = vec![
            mapping(0, MidiLearnSourceKind::Cc(200), f32::NAN, 2.0),
            mapping(1, MidiLearnSourceKind::Note(255), -0.5, f32::INFINITY),
            mapping(2, MidiLearnSourceKind::Cc(7), 0.8, 0.2),
        ];
        let (project, _) = project.sanitized_with_report();
        assert_eq!(project.midi_mappings.len(), 3);
        assert_eq!(
            project.midi_mappings[0].source.kind,
            MidiLearnSourceKind::Cc(127)
        );
        assert_eq!(project.midi_mappings[0].min, 0.0);
        assert_eq!(project.midi_mappings[0].max, 1.0);
        assert_eq!(
            project.midi_mappings[1].source.kind,
            MidiLearnSourceKind::Note(127)
        );
        assert_eq!(project.midi_mappings[1].min, 0.0);
        assert_eq!(project.midi_mappings[1].max, 1.0);
        // min > max swaps after clamping into 0..=1.
        assert_eq!(project.midi_mappings[2].min, 0.2);
        assert_eq!(project.midi_mappings[2].max, 0.8);
    }

    #[test]
    fn delete_return_track_removes_tracksend_mappings() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let ret = project.add_return_track("Delay").unwrap();
        project.midi_mappings.push(MidiMapping {
            source: MidiControlSource {
                channel: 0,
                kind: MidiLearnSourceKind::Cc(74),
            },
            target: MidiLearnTarget::TrackSend {
                track_id: track,
                return_id: ret,
            },
            min: 0.0,
            max: 1.0,
            invert: false,
        });
        assert!(project.delete_track(ret));
        assert!(
            project.midi_mappings.is_empty(),
            "send mapping to the deleted return must be dropped"
        );
    }

    #[test]
    fn orphan_clap_param_mapping_stripped_after_invalid_plugin_removed() {
        let mut project = Project::demo_4bar();
        let track_id = project.tracks[0].id;
        let fx = |id: &str, bundle: &str| ClapPluginConfig {
            bundle_path: bundle.to_owned(),
            plugin_id: id.to_owned(),
            ..Default::default()
        };
        project.tracks[0].clap_effects = vec![fx("bad", ""), fx("good", "builtin:overdaw")];
        for (channel, slot) in [(0_u8, 1_u8), (1, 2)] {
            project.midi_mappings.push(MidiMapping {
                source: MidiControlSource {
                    channel,
                    kind: MidiLearnSourceKind::Cc(10),
                },
                target: MidiLearnTarget::ClapParam {
                    plugin_uid: 0,
                    track_id,
                    slot,
                    param_id: 3,
                },
                min: 0.0,
                max: 1.0,
                invert: false,
            });
        }
        let (project, _) = project.sanitized_with_report();
        assert_eq!(project.tracks[0].clap_effects.len(), 1);
        let slots: Vec<u8> = project
            .midi_mappings
            .iter()
            .filter_map(|mapping| match mapping.target {
                MidiLearnTarget::ClapParam { slot, .. } => Some(slot),
                _ => None,
            })
            .collect();
        assert_eq!(slots, vec![1], "slot-2 mapping orphaned by the strip");
    }

    #[test]
    fn remap_midi_helpers_follow_slot_and_modulator_changes() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let other = project.add_track("Other").unwrap();
        let fx = |id: &str| ClapPluginConfig {
            plugin_id: id.to_owned(),
            ..Default::default()
        };
        project.track_mut(track).unwrap().clap_effects = vec![fx("a"), fx("b")];
        project.track_mut(other).unwrap().clap_effects = vec![fx("c")];
        let push = |channel: u8, target: MidiLearnTarget| MidiMapping {
            source: MidiControlSource {
                channel,
                kind: MidiLearnSourceKind::Cc(1),
            },
            target,
            min: 0.0,
            max: 1.0,
            invert: false,
        };
        project.midi_mappings = vec![
            push(
                0,
                MidiLearnTarget::ClapParam {
                    plugin_uid: 0,
                    track_id: track,
                    slot: 1,
                    param_id: 9,
                },
            ),
            push(
                1,
                MidiLearnTarget::ClapParam {
                    plugin_uid: 0,
                    track_id: track,
                    slot: 2,
                    param_id: 9,
                },
            ),
            push(
                2,
                MidiLearnTarget::TrackMacro {
                    track_id: track,
                    mod_index: 0,
                },
            ),
            push(
                3,
                MidiLearnTarget::ClapParam {
                    plugin_uid: 0,
                    track_id: other,
                    slot: 1,
                    param_id: 9,
                },
            ),
        ];
        // Bind the mappings to the plug-ins at their slots, then remove
        // slot 1's plug-in: its mapping dies; slot 2 shifts down to 1.
        project.normalize_plugin_refs();
        project.track_mut(track).unwrap().clap_effects.remove(0);
        project.normalize_plugin_refs();
        let slots: Vec<(u64, u8)> = project
            .midi_mappings
            .iter()
            .filter_map(|mapping| match mapping.target {
                MidiLearnTarget::ClapParam { track_id, slot, .. } => Some((track_id, slot)),
                _ => None,
            })
            .collect();
        assert_eq!(slots, vec![(track, 1), (other, 1)]);
        project.remap_midi_mod_indices(track, |_| None);
        assert!(
            project
                .midi_mappings
                .iter()
                .all(|m| !matches!(m.target, MidiLearnTarget::TrackMacro { .. })),
            "removed modulator's macro mapping must be dropped"
        );
    }

    #[test]
    fn old_audio_clip_json_defaults_pitch_and_stretch_fields() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project
            .add_audio_clip(track, "Loop", "loop.wav", 0, 1_920)
            .unwrap();
        let clip = project.track(track).unwrap().audio_clips[0].clone();
        let mut value = serde_json::to_value(&clip).unwrap();
        let object = value.as_object_mut().unwrap();
        object.remove("pitch_semitones");
        object.remove("detune_cents");
        object.remove("stretch_mode");
        let loaded: AudioClip = serde_json::from_value(value).unwrap();
        assert_eq!(loaded.pitch_semitones, 0);
        assert_eq!(loaded.detune_cents, 0.0);
        assert_eq!(loaded.stretch_mode, StretchMode::Spectral);
        assert!(!loaded.has_pitch_shift());
        let json = serde_json::to_string(&loaded).unwrap();
        assert!(!json.contains("pitch_semitones"));
        assert!(!json.contains("detune_cents"));
        assert!(json.contains("\"stretch_mode\":\"Spectral\""));
    }

    #[test]
    fn audio_clip_pitch_and_detune_are_clamped_on_load() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project
            .add_audio_clip(track, "Loop", "loop.wav", 0, 1_920)
            .unwrap();
        {
            let clip = &mut project.track_mut(track).unwrap().audio_clips[0];
            clip.pitch_semitones = 100;
            clip.detune_cents = 500.0;
        }
        let (project, _) = project.sanitized_with_report();
        let clip = &project.track(track).unwrap().audio_clips[0];
        assert_eq!(clip.pitch_semitones, 24);
        assert_eq!(clip.detune_cents, 100.0);
        assert!((clip.total_pitch_semitones() - 25.0).abs() < 1e-4);
    }

    #[test]
    fn time_edits_shift_send_and_master_automation() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let ret = project.add_return_track("Delay").unwrap();
        project
            .track_mut(track)
            .unwrap()
            .send_automation
            .push(SendLane {
                return_id: ret,
                lane: active_lane(vec![point(0, 0.0), point(960, 1.0)]),
            });
        project.master_volume_automation = active_lane(vec![point(0, 1.0), point(960, 0.5)]);
        project.master_param_automation.push(ParamLane {
            plugin_uid: 0,
            slot: 1,
            param_id: 1,
            name: "Mix".to_owned(),
            min: 0.0,
            max: 1.0,
            stepped: false,
            lane: active_lane(vec![point(0, 0.0), point(960, 1.0)]),
        });

        project.insert_time(480, 480);
        {
            let view = project.track(track).unwrap();
            assert_eq!(view.send_automation[0].lane.points[0].tick, 0);
            assert_eq!(view.send_automation[0].lane.points[1].tick, 1_440);
        }
        assert_eq!(project.master_volume_automation.points[1].tick, 1_440);
        assert_eq!(
            project.master_param_automation[0].lane.points[1].tick,
            1_440
        );

        project.delete_time(480, 960);
        {
            let view = project.track(track).unwrap();
            assert_eq!(
                view.send_automation[0].lane.points,
                vec![point(0, 0.0), point(960, 1.0)]
            );
        }
        assert_eq!(
            project.master_volume_automation.points,
            vec![point(0, 1.0), point(960, 0.5)]
        );
        assert_eq!(
            project.master_param_automation[0].lane.points,
            vec![point(0, 0.0), point(960, 1.0)]
        );

        project.duplicate_time(0, 960);
        let track = project.track(track).unwrap();
        assert!(track.send_automation[0].lane.points.len() >= 3);
        assert!(project.master_volume_automation.points.len() >= 3);
        assert!(project.master_param_automation[0].lane.points.len() >= 3);
        assert!(
            track.send_automation[0]
                .lane
                .points
                .iter()
                .any(|p| p.tick == 960 && p.value == 0.0),
            "duplicated point lands one section later"
        );
    }

    #[test]
    fn group_only_project_gains_an_instrument_track() {
        let mut project = Project::demo_4bar();
        let group = project.add_group_track("Bus").unwrap();
        let ret = project.add_return_track("Verb").unwrap();
        project.tracks.retain(|t| t.id == group || t.id == ret);
        assert!(project.tracks.iter().all(|t| t.is_group() || t.is_return()));
        let (clean, notes) = project.sanitized_with_report();
        assert!(
            clean.tracks.iter().any(|t| t.kind == TrackKind::Instrument),
            "a bus-only project must get an instrument track"
        );
        assert!(notes.iter().any(|n| n.contains("bus-only")), "{notes:?}");
        assert!(clean.tracks.len() <= MAX_TRACKS);
    }

    #[test]
    fn excess_buses_are_demoted_without_adding_a_track() {
        // MAX_RETURNS + 1 returns and nothing else: the extra return is
        // demoted to an instrument, so no fresh track is needed.
        let mut project = Project::demo_4bar();
        let first = project.tracks[0].id;
        let mut ids = Vec::new();
        for i in 0..MAX_RETURNS {
            ids.push(project.add_return_track(format!("R{i}")).unwrap());
        }
        let extra: Track = (*project.tracks[0]).clone();
        project.tracks.retain(|t| t.id != first);
        let mut demoted = extra;
        demoted.kind = TrackKind::Return;
        demoted.id = 999_999;
        project.tracks.push(Shared::new(demoted));
        let count = project.tracks.len();
        let clean = project.sanitized();
        assert_eq!(clean.tracks.len(), count, "no extra track pushed");
        assert_eq!(clean.return_count(), MAX_RETURNS);
        assert_eq!(
            clean
                .tracks
                .iter()
                .filter(|t| t.kind == TrackKind::Instrument)
                .count(),
            1
        );
    }

    #[test]
    fn unsupported_time_signature_denominator_falls_back_to_quarters() {
        for (bad, expect) in [(3_u8, 4_u8), (0, 4), (6, 4), (64, 4), (8, 8), (32, 32)] {
            let mut project = Project::demo_4bar();
            project.transport.time_signature.denominator = bad;
            let clean = project.sanitized();
            assert_eq!(clean.transport.time_signature.denominator, expect, "{bad}");
        }
    }

    #[test]
    fn invalid_duplicate_param_lane_does_not_shadow_a_valid_one() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let lane = |min: f64, max: f64| ParamLane {
            slot: 1,
            plugin_uid: 0,
            param_id: 7,
            name: "Cutoff".into(),
            min,
            max,
            stepped: false,
            lane: AutomationLane::default(),
        };
        {
            let t = project.track_mut(track).unwrap();
            t.clap_effects.push(ClapPluginConfig {
                plugin_id: "fx".into(),
                bundle_path: "fx.clap".into(),
                ..Default::default()
            });
            // First lane is invalid (max < min) and dropped; the valid one
            // with the same key must survive.
            t.param_automation = vec![lane(1.0, 0.0), lane(0.0, 1.0)];
        }
        project.master_effects.push(ClapPluginConfig {
            plugin_id: "mfx".into(),
            bundle_path: "fx.clap".into(),
            ..Default::default()
        });
        project.master_param_automation = vec![lane(1.0, 0.0), lane(0.0, 1.0)];
        let clean = project.sanitized();
        let t = clean.track(track).unwrap();
        assert_eq!(t.param_automation.len(), 1);
        assert_eq!(t.param_automation[0].max, 1.0);
        assert_eq!(clean.master_param_automation.len(), 1);
        assert_eq!(clean.master_param_automation[0].max, 1.0);
    }

    #[test]
    fn next_id_never_reuses_an_existing_plugin_uid() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let high = project.next_id + 1_000;
        project.track_mut(track).unwrap().clap_effects = vec![ClapPluginConfig {
            plugin_id: "fx".into(),
            uid: high,
            ..Default::default()
        }];
        project.master_effects = vec![ClapPluginConfig {
            plugin_id: "mfx".into(),
            uid: high + 5,
            ..Default::default()
        }];
        project.ensure_valid_next_id();
        assert!(project.next_id > high + 5);
        // A second effect with uid 0 gets a fresh uid that cannot collide.
        project
            .track_mut(track)
            .unwrap()
            .clap_effects
            .push(ClapPluginConfig {
                plugin_id: "fx2".into(),
                ..Default::default()
            });
        project.normalize_plugin_refs();
        let effects = &project.track(track).unwrap().clap_effects;
        assert_eq!(effects[0].uid, high, "existing identity kept");
        assert_ne!(effects[1].uid, high);
        assert_ne!(effects[1].uid, 0);
    }

    /// Looped (4 cycles of 1,920 ticks) warped clip: one pin at 960 ticks
    /// into each cycle maps to 0.75 s of a 1 s source window.
    fn looped_warped_clip(length: u64) -> (Project, u64, u64) {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Loop", "loop.wav", 0, 1_920)
            .unwrap();
        {
            let clip = project.audio_clip_mut(track, id).unwrap();
            clip.source_window_secs = Some(1.0);
            clip.looped = true;
            clip.loop_length_ticks = Some(1_920);
            clip.set_length_ticks(length);
            clip.warp_markers = vec![WarpMarker {
                source_secs: 0.75,
                offset_ticks: 960,
            }];
        }
        (project, track, id)
    }

    #[test]
    fn splitting_a_looped_warped_clip_keeps_pins_in_every_cycle() {
        // (cut tick, expected piece-relative pin offset): cycle zero, cycle
        // one, and the last cycle.
        for cut in [480_u64, 1_920 + 480, 3 * 1_920 + 480] {
            let (mut project, track, id) = looped_warped_clip(4 * 1_920);
            let ids = project.split_audio_clip(track, id, cut).unwrap();
            let right = project.audio_clip(track, ids[1]).unwrap();
            assert!(!right.looped, "partial cycle becomes an unlooped slice");
            assert_eq!(
                right.warp_markers,
                vec![WarpMarker {
                    source_secs: 0.75,
                    offset_ticks: 480
                }],
                "pin of the cycle containing tick {cut} survives"
            );
            assert!(
                (right.offset_secs - 0.375).abs() < 1e-9,
                "slice starts mid-segment on the warp curve, got {}",
                right.offset_secs
            );
        }
    }

    #[test]
    fn looped_rebase_handles_boundaries_and_partial_last_cycle() {
        let (project, track, id) = looped_warped_clip(3 * 1_920 + 1_240);
        let clip = project.audio_clip(track, id).unwrap().clone();
        // Partial last cycle: pin at 5,760 + 960 still lies inside the clip.
        assert_eq!(
            rebase_warp_markers(&clip, 6_000, clip.end_tick()),
            vec![WarpMarker {
                source_secs: 0.75,
                offset_ticks: 720
            }]
        );
        // A range crossing a cycle boundary keeps markers strictly
        // increasing in both axes (the repeat would run source backwards).
        let crossing = rebase_warp_markers(&clip, 2_400, 5_000);
        assert_eq!(
            crossing,
            vec![WarpMarker {
                source_secs: 0.75,
                offset_ticks: 480
            }]
        );
        // Exactly on a pin is excluded (the piece starts there).
        assert!(rebase_warp_markers(&clip, 2_880, 3_840).is_empty());
        // Non-looped clips are unchanged by the cycle logic.
        let mut flat = clip.clone();
        flat.looped = false;
        flat.loop_length_ticks = None;
        assert_eq!(rebase_warp_markers(&flat, 2_400, 5_000), Vec::new());
        assert_eq!(rebase_warp_markers(&flat, 480, 1_920).len(), 1);
    }

    #[test]
    fn comping_a_later_cycle_of_a_looped_warped_clip_keeps_its_pin() {
        let (mut project, track, id) = looped_warped_clip(4 * 1_920);
        {
            let clip = project.audio_clip_mut(track, id).unwrap();
            clip.takes = vec![
                AudioTake {
                    name: "1".into(),
                    file_path: "loop.wav".into(),
                    offset_secs: 0.0,
                },
                // A second loop pass of the same recording (same file and
                // window): its pins still apply after the comp.
                AudioTake {
                    name: "2".into(),
                    file_path: "loop.wav".into(),
                    offset_secs: 0.0,
                },
            ];
        }
        assert!(project.comp_audio_take_range(track, id, 1, 2_400, 3_000));
        let with_pin = project
            .track(track)
            .unwrap()
            .audio_clips
            .iter()
            .filter(|c| c.start_tick >= 1_920 && c.start_tick < 3_840 && !c.looped)
            .all(|c| {
                let pin = 1_920 + 960;
                !(c.start_tick < pin && c.end_tick() > pin)
                    || c.warp_markers
                        .iter()
                        .any(|m| c.start_tick + m.offset_ticks == pin)
            });
        assert!(with_pin, "every unlooped piece spanning the pin keeps it");
        let middle = project
            .track(track)
            .unwrap()
            .audio_clips
            .iter()
            .find(|c| c.start_tick == 2_400)
            .unwrap()
            .clone();
        assert_eq!(middle.active_take, 1);
        assert_eq!(middle.warp_markers.len(), 1, "cycle-one pin kept");
    }

    #[test]
    fn whole_cycle_left_extension_clamped_by_loop_budget_keeps_the_end() {
        let cycle = 1_920_u64;
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Loop", "loop.wav", 10 * cycle, cycle)
            .unwrap();
        {
            let clip = project.audio_clip_mut(track, id).unwrap();
            clip.source_window_secs = Some(1.0);
            clip.looped = true;
            clip.loop_length_ticks = Some(cycle);
            clip.set_length_ticks((MAX_LOOP_ITERATIONS_PER_CLIP - 1) * cycle);
        }
        let end = project.audio_clip(track, id).unwrap().end_tick();
        // Ask for two more cycles; only one fits the per-clip budget.
        assert_eq!(
            project.trim_audio_clip_start(track, id, 8 * cycle),
            Some(id)
        );
        let clip = project.audio_clip(track, id).unwrap();
        assert_eq!(clip.end_tick(), end, "end stays put");
        assert_eq!(clip.start_tick, 9 * cycle);
        // Already at the budget: no change at all.
        assert_eq!(project.trim_audio_clip_start(track, id, 7 * cycle), None);
    }

    #[test]
    fn partial_left_extension_of_a_looped_clip_has_no_seam_fade_out() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Loop", "loop.wav", 1_920, 1_920)
            .unwrap();
        {
            let clip = project.audio_clip_mut(track, id).unwrap();
            clip.source_window_secs = Some(1.0);
            clip.offset_secs = 0.5;
            clip.looped = true;
            clip.loop_length_ticks = Some(1_920);
            clip.set_length_ticks(3_840);
            clip.fade_out_ticks = 200;
        }
        assert_eq!(project.trim_audio_clip_start(track, id, 1_440), Some(id));
        let clips = &project.track(track).unwrap().audio_clips;
        let prepend = clips.iter().find(|c| c.start_tick == 1_440).unwrap();
        assert_eq!(prepend.fade_out_ticks, 0, "no fade-out at the splice seam");
        let remainder = clips.iter().find(|c| c.id == id).unwrap();
        assert_eq!(remainder.fade_out_ticks, 200, "clip end keeps its fade");
        assert_eq!(prepend.end_tick(), remainder.start_tick);
    }

    #[test]
    fn duplicating_a_tempo_changing_section_keeps_fixed_tempo_audio_timing() {
        let mut project = Project::demo_4bar();
        project.transport.bpm = 120.0;
        project.tempo_points = vec![TempoPoint {
            tick: 1_920,
            bpm: 60.0,
        }];
        let track = project.tracks[0].id;
        // One second of fixed-tempo audio at 120 BPM (1,920 ticks).
        let id = project
            .add_audio_clip(track, "Vox", "vox.wav", 0, 1_920)
            .unwrap();
        project.audio_clip_mut(track, id).unwrap().follow_tempo = false;
        let original_secs = {
            let tempo = project.tempo_map();
            project
                .audio_clip(track, id)
                .unwrap()
                .source_duration_secs(&tempo)
        };
        project.duplicate_time(0, 3_840);
        let tempo = project.tempo_map();
        assert_eq!(
            tempo.bpm_at_tick(3_840),
            120.0,
            "copy starts at the section's tempo"
        );
        assert_eq!(
            tempo.bpm_at_tick(5_760),
            60.0,
            "and changes where the original did"
        );
        assert_eq!(
            tempo.bpm_at_tick(7_680),
            60.0,
            "material after resumes as before"
        );
        let copy = project
            .track(track)
            .unwrap()
            .audio_clips
            .iter()
            .find(|c| c.start_tick == 3_840)
            .unwrap()
            .clone();
        let copy_secs = tempo.tick_to_seconds(copy.end_tick()) - tempo.tick_to_seconds(3_840);
        assert!(
            (copy_secs - original_secs).abs() < 1e-9,
            "copy plays {copy_secs} s, original {original_secs} s"
        );
        // A section that already starts with a tempo point needs no extra one.
        let mut project = Project::demo_4bar();
        project.tempo_points = vec![
            TempoPoint {
                tick: 960,
                bpm: 90.0,
            },
            TempoPoint {
                tick: 1_920,
                bpm: 60.0,
            },
        ];
        project.duplicate_time(960, 1_920);
        let ticks: Vec<u64> = project.tempo_points.iter().map(|p| p.tick).collect();
        assert_eq!(ticks, vec![960, 1_920, 2_880]);
    }

    #[test]
    fn join_clips_refuses_frozen_tracks() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let a = project.tracks[0].clips[0].id;
        let b = project.add_clip(track, "B", 15_360, 960).unwrap();
        let frozen_id = project.allocate_id();
        let mut frozen = project
            .add_audio_clip(track, "F", "frozen.wav", 0, 960)
            .and_then(|id| project.audio_clip(track, id).cloned())
            .unwrap();
        frozen.id = frozen_id;
        {
            let t = project.track_mut(track).unwrap();
            t.audio_clips.clear();
            t.frozen = Some(frozen);
        }
        let before = project.clone();
        assert_eq!(project.join_clips(track, &[a, b]), None);
        assert_eq!(project, before, "frozen sources untouched");
    }

    #[test]
    fn oversized_chop_is_refused_before_allocating() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip = project.tracks[0].clips[0].id;
        let note = project.tracks[0].clips[0].notes[0].id;
        // A note lasting ~u64::MAX/2 ticks chopped at 1 tick would need
        // ~9e18 slices: refused instantly, nothing allocated or changed.
        project.clip_mut(track, clip).unwrap().notes[0].duration_ticks = u64::MAX / 2;
        let before = project.clone();
        assert_eq!(project.chop_notes(track, clip, &[note], 1), 0);
        assert_eq!(project, before);
        // Just past the budget (counting loop repeats) is refused too.
        let mut project = Project::demo_4bar();
        let half = MAX_COMPILED_NOTE_EVENTS as u64 / 2;
        project.clip_mut(track, clip).unwrap().notes[0].duration_ticks = half;
        let before = project.clone();
        assert_eq!(project.chop_notes(track, clip, &[note], 1), 0);
        assert_eq!(project, before);
        assert!(project.validate_loop_budgets().is_ok());
        // An ordinary chop still works.
        let mut project = Project::demo_4bar();
        assert_eq!(project.chop_notes(track, clip, &[note], 60), 1);
    }

    #[test]
    fn duplicate_track_and_midi_import_preflight_the_note_budget() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip = project.tracks[0].clips[0].id;
        let template = project.tracks[0].clips[0].notes[0];
        let notes: Vec<MidiNote> = (0..70_000_u64)
            .map(|i| MidiNote {
                id: 1_000_000 + i,
                start_tick: i % 3_840,
                ..template
            })
            .collect();
        {
            let c = project.clip_mut(track, clip).unwrap();
            c.looped = false;
            c.notes = notes.clone();
        }
        project.ensure_valid_next_id();
        assert!(project.validate_loop_budgets().is_ok());
        let before = project.clone();
        assert_eq!(project.duplicate_track(track), None, "copy would not fit");
        assert_eq!(project, before);

        let imported = crate::ImportedMidi {
            tracks: vec![crate::midi::ImportedMidiTrack {
                name: "Dense".into(),
                notes,
                control_events: Vec::new(),
                length_ticks: 3_840,
            }],
            bpm: Some(90.0),
            tempo_points: Vec::new(),
            time_signature: None,
        };
        assert!(project.import_midi(imported).is_empty());
        assert_eq!(project, before, "nothing adopted, no partial tracks");
    }
}
````

### FILE `crates/daw-core/src/command.rs` (1690 lines, 62.5 KB)

````rust
//! Lock-free command, sequence snapshot, and atomic telemetry types exchanged
//! between the UI thread and the real-time audio callback thread.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::intervals::Intervals;
use crate::model::{
    AdsrParams, AutomationPoint, FilterParams, MAX_TRACKS, MidiControlKind, SynthPatch, Waveform,
};
use crate::time::{DEFAULT_BPM, TimeSignature};

/// Nanoseconds on a process-wide monotonic clock shared by the UI, MIDI, and audio threads.
///
/// Used to place timestamped MIDI input on the engine timeline. Call once from the UI
/// thread at startup so the real-time thread never initializes the epoch.
#[must_use]
pub fn monotonic_ns() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    u64::try_from(EPOCH.get_or_init(Instant::now).elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// Sequencer event type. `NoteOff` sorts before `NoteOn` at identical ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NoteEventKind {
    NoteOff,
    NoteOn,
}

impl NoteEventKind {
    /// Deterministic sort key ensuring `NoteOff` is processed before `NoteOn` on the same tick.
    #[must_use]
    pub const fn sort_order(self) -> u8 {
        match self {
            Self::NoteOff => 0,
            Self::NoteOn => 1,
        }
    }
}

/// Pre-sorted MIDI event inside a [`SequenceData`] snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteEvent {
    pub tick: u64,
    pub kind: NoteEventKind,
    pub track_id: u64,
    pub note_id: u64,
    pub pitch: u8,
    pub velocity: u8,
}

/// One sequencer controller event (sustain / mod / expression / pitch bend) in a
/// [`SequenceData`] snapshot, sorted by `(tick, track_id, kind)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlEvent {
    pub tick: u64,
    pub track_id: u64,
    pub kind: MidiControlKind,
    /// `0..=127` for CC, `-8192..=8191` for PitchBend.
    pub value: i16,
}

/// Immutable sequence snapshot allocated on the UI thread and swapped into the engine.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SequenceData {
    pub events: Vec<NoteEvent>,
    /// Expressive controller events merged by the sequencer at exact sample offsets.
    #[serde(default)]
    pub control_events: Vec<ControlEvent>,
    /// Volume / pan automation for tracks whose lanes are in Read.
    #[serde(default)]
    pub automation: Vec<TrackAutomation>,
    /// Master fader automation in Read.
    #[serde(default)]
    pub master_volume: Vec<AutomationPoint>,
    /// Master insert plug-in parameter lanes in Read.
    #[serde(default)]
    pub master_params: Vec<ParamAutomation>,
}

/// One track's active automation (an empty list leaves that parameter on its fader).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TrackAutomation {
    pub track_id: u64,
    pub volume: Vec<AutomationPoint>,
    pub pan: Vec<AutomationPoint>,
    /// Send-level automation lanes in Read.
    #[serde(default)]
    pub sends: Vec<SendAutomation>,
    /// Plug-in parameter lanes in Read.
    #[serde(default)]
    pub params: Vec<ParamAutomation>,
}

/// One return send's automation as the engine plays it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SendAutomation {
    pub return_id: u64,
    pub points: Vec<AutomationPoint>,
}

/// One plug-in parameter's automation as the engine plays it (points normalized `0..=1`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ParamAutomation {
    /// `0` = instrument, `n` = insert effect `n - 1`.
    pub slot: u8,
    pub param_id: u32,
    pub min: f64,
    pub max: f64,
    pub stepped: bool,
    pub points: Vec<AutomationPoint>,
}

impl ParamAutomation {
    /// The plug-in value at `tick`, or `None` without points.
    #[must_use]
    pub fn value_at(&self, tick: u64) -> Option<f64> {
        let norm = crate::automation_value(&self.points, tick)?;
        let value = self.min + f64::from(norm.clamp(0.0, 1.0)) * (self.max - self.min);
        Some(if self.stepped { value.round() } else { value })
    }
}

#[derive(Debug, Clone)]
pub struct PreparedSequence {
    pub sequence: Box<SequenceData>,
    pub notes: SequenceNoteIndex,
    pub controls: ControlChaseIndex,
}

impl PreparedSequence {
    pub fn new(sequence: SequenceData) -> Self {
        let notes = SequenceNoteIndex::new(&sequence);
        let controls = ControlChaseIndex::new(&sequence.control_events);
        Self {
            sequence: Box::new(sequence),
            notes,
            controls,
        }
    }
}

/// Control events between chase checkpoints.
pub const CHASE_CHECKPOINT_EVENTS: usize = 4_096;

/// Checkpointed "latest controller value per (track, controller)" index,
/// built off the audio thread, so chasing controllers at a seek, play start
/// or loop wrap costs at most [`CHASE_CHECKPOINT_EVENTS`] steps instead of
/// a scan back through every earlier control event in the song.
#[derive(Debug, Default)]
pub struct ControlChaseIndex {
    /// Dense key (distinct `(track, controller)`) of each control event.
    event_keys: Vec<u32>,
    key_count: usize,
    /// `checkpoints[c * key_count + k]` = 1 + index of the latest event with
    /// key `k` among `events[..c * CHASE_CHECKPOINT_EVENTS]` (0 = none).
    checkpoints: Vec<u32>,
    /// Audio-thread scratch, preallocated to `key_count` (never grows).
    latest: Vec<u32>,
    fired: Vec<u32>,
}

impl Clone for ControlChaseIndex {
    fn clone(&self) -> Self {
        Self {
            event_keys: self.event_keys.clone(),
            key_count: self.key_count,
            checkpoints: self.checkpoints.clone(),
            latest: self.latest.clone(),
            // Keep the RT scratch preallocated: cloning a Vec only preserves
            // length, and `fired` is intentionally length 0 between chases.
            fired: Vec::with_capacity(self.key_count),
        }
    }
}

impl ControlChaseIndex {
    /// Builds the index for tick-sorted `events` (allocates; UI thread).
    #[must_use]
    pub fn new(events: &[ControlEvent]) -> Self {
        let key_of = |ev: &ControlEvent| {
            let kind = match ev.kind {
                MidiControlKind::ControlChange(cc) => u16::from(cc),
                MidiControlKind::PitchBend => 128,
            };
            (ev.track_id, kind)
        };
        let mut keys: HashMap<(u64, u16), u32> = HashMap::new();
        let event_keys: Vec<u32> = events
            .iter()
            .map(|ev| {
                let next = keys.len() as u32;
                *keys.entry(key_of(ev)).or_insert(next)
            })
            .collect();
        let key_count = keys.len();
        let checkpoint_count = events.len() / CHASE_CHECKPOINT_EVENTS + 1;
        let mut checkpoints = vec![0_u32; checkpoint_count * key_count];
        let mut running = vec![0_u32; key_count];
        for c in 1..checkpoint_count {
            let from = (c - 1) * CHASE_CHECKPOINT_EVENTS;
            for (i, &key) in event_keys
                .iter()
                .enumerate()
                .skip(from)
                .take(CHASE_CHECKPOINT_EVENTS)
            {
                running[key as usize] = i as u32 + 1;
            }
            checkpoints[c * key_count..(c + 1) * key_count].copy_from_slice(&running);
        }
        Self {
            event_keys,
            key_count,
            checkpoints,
            latest: vec![0; key_count],
            fired: Vec::with_capacity(key_count),
        }
    }

    /// Whether the index was built for `events` (same length).
    #[must_use]
    pub fn covers(&self, events: &[ControlEvent]) -> bool {
        self.event_keys.len() == events.len()
    }

    /// Visits, in event order, the latest event per `(track, controller)`
    /// strictly before `events[before]`, optionally only for `track`.
    /// Real-time safe: no allocation, at most one checkpoint span scanned.
    pub fn visit_latest_before(
        &mut self,
        events: &[ControlEvent],
        before: usize,
        track: Option<u64>,
        mut visit: impl FnMut(ControlEvent),
    ) {
        let before = before.min(self.event_keys.len()).min(events.len());
        if self.key_count == 0 {
            return;
        }
        let checkpoint = before / CHASE_CHECKPOINT_EVENTS;
        let base = checkpoint * self.key_count;
        self.latest
            .copy_from_slice(&self.checkpoints[base..base + self.key_count]);
        let from = checkpoint * CHASE_CHECKPOINT_EVENTS;
        for i in from..before {
            self.latest[self.event_keys[i] as usize] = i as u32 + 1;
        }
        self.fired.clear();
        for &slot in &self.latest {
            if slot != 0 {
                let index = slot - 1;
                if track.is_none_or(|t| events[index as usize].track_id == t) {
                    self.fired.push(index);
                }
            }
        }
        self.fired.sort_unstable();
        for &index in &self.fired {
            visit(events[index as usize]);
        }
    }
}

/// Note spans indexed before publication to the audio thread.
#[derive(Debug, Clone, Default)]
pub struct SequenceNoteIndex {
    spans: Intervals<(NoteEvent, u64)>,
    by_id: HashMap<(u64, u64), (NoteEvent, u64)>,
}

impl SequenceNoteIndex {
    pub fn new(sequence: &SequenceData) -> Self {
        let mut starts = HashMap::new();
        let mut by_id = HashMap::new();
        let mut spans = Vec::new();
        for &event in &sequence.events {
            let key = (event.track_id, event.note_id);
            match event.kind {
                NoteEventKind::NoteOn => {
                    starts.insert(key, event);
                }
                NoteEventKind::NoteOff => {
                    if let Some(start) = starts.remove(&key) {
                        spans.push((start.tick, event.tick, (start, event.tick)));
                        by_id.insert(key, (start, event.tick));
                    }
                }
            }
        }
        Self {
            spans: Intervals::new(spans),
            by_id,
        }
    }

    pub fn visit(&self, start_tick: u64, end_tick: u64, mut visitor: impl FnMut(NoteEvent, u64)) {
        self.spans
            .visit(start_tick, end_tick, |&(event, end)| visitor(event, end));
    }

    pub fn note(&self, track_id: u64, note_id: u64) -> Option<(NoteEvent, u64)> {
        self.by_id.get(&(track_id, note_id)).copied()
    }
}

/// Memory-mapped stereo channels backing a [`DecodedAudio`] whose PCM
/// lives in temp files instead of heap buffers (streamed long clips).
/// Implemented engine-side (the mapping itself stays out of daw-core);
/// dropping the last handle unmaps and removes the backing files.
pub trait MappedChannels: Send + Sync {
    fn left(&self) -> &[f32];
    fn right(&self) -> &[f32];
    fn frames(&self) -> usize;
}

/// Immutable decoded stereo PCM buffer and downsampled peak envelope shared via `Arc`.
///
/// PCM is either owned in heap vectors or memory-mapped from temp files
/// (see [`MappedChannels`]); use [`DecodedAudio::left_slice`] /
/// [`DecodedAudio::right_slice`] rather than dereferencing fields.
#[derive(Clone)]
pub struct DecodedAudio {
    pub sample_rate: u32,
    left: Vec<f32>,
    right: Vec<f32>,
    /// Precomputed min/max waveform peak bins across the clip (`-1.0..=1.0`).
    pub peaks: Vec<(f32, f32)>,
    mapped: Option<std::sync::Arc<dyn MappedChannels>>,
}

impl std::fmt::Debug for DecodedAudio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecodedAudio")
            .field("sample_rate", &self.sample_rate)
            .field("frames", &self.frame_count())
            .field("peaks", &self.peaks.len())
            .field("mapped", &self.mapped.is_some())
            .finish()
    }
}

impl PartialEq for DecodedAudio {
    fn eq(&self, other: &Self) -> bool {
        self.sample_rate == other.sample_rate
            && self.peaks == other.peaks
            && self.left_slice() == other.left_slice()
            && self.right_slice() == other.right_slice()
    }
}

impl DecodedAudio {
    /// Builds an owned (heap) decoded buffer.
    pub fn from_channels(
        sample_rate: u32,
        left: Vec<f32>,
        right: Vec<f32>,
        peaks: Vec<(f32, f32)>,
    ) -> Self {
        Self {
            sample_rate,
            left,
            right,
            peaks,
            mapped: None,
        }
    }

    /// Builds a buffer backed by memory-mapped temp-file channels.
    pub fn from_mapped(
        sample_rate: u32,
        peaks: Vec<(f32, f32)>,
        channels: std::sync::Arc<dyn MappedChannels>,
    ) -> Self {
        Self {
            sample_rate,
            left: Vec::new(),
            right: Vec::new(),
            peaks,
            mapped: Some(channels),
        }
    }

    /// Whether the PCM is memory-mapped rather than heap-owned.
    #[must_use]
    pub fn is_mapped(&self) -> bool {
        self.mapped.is_some()
    }

    /// Left channel samples (mapped or owned).
    #[must_use]
    pub fn left_slice(&self) -> &[f32] {
        match &self.mapped {
            Some(mapped) => mapped.left(),
            None => &self.left,
        }
    }

    /// Right channel samples (mapped or owned).
    #[must_use]
    pub fn right_slice(&self) -> &[f32] {
        match &self.mapped {
            Some(mapped) => mapped.right(),
            None => &self.right,
        }
    }

    /// Total number of stereo sample frames stored in this buffer.
    #[must_use]
    pub fn frame_count(&self) -> usize {
        match &self.mapped {
            Some(mapped) => mapped.frames(),
            None => self.left.len().min(self.right.len()),
        }
    }

    /// Total duration of this decoded buffer in seconds.
    #[must_use]
    pub fn duration_secs(&self) -> f64 {
        (self.frame_count() as f64) / f64::from(self.sample_rate.max(1))
    }

    /// Approximate footprint in bytes for cache budgeting: reserved
    /// capacity of owned buffers; for mapped audio the logical PCM size
    /// (evicting the entry unmaps it, so this is the pressure it would
    /// exert if resident).
    #[must_use]
    pub fn approx_bytes(&self) -> usize {
        let pcm = match &self.mapped {
            Some(mapped) => mapped.frames() * 2 * std::mem::size_of::<f32>(),
            None => {
                self.left.capacity() * std::mem::size_of::<f32>()
                    + self.right.capacity() * std::mem::size_of::<f32>()
            }
        };
        pcm + self.peaks.capacity() * std::mem::size_of::<(f32, f32)>()
    }
}

/// Resolved audio clip entry inside an [`AudioClipSchedule`] snapshot.
#[derive(Debug, Clone)]
pub struct ScheduledAudioClip {
    pub track_id: u64,
    pub clip_id: u64,
    pub start_tick: u64,
    pub end_tick: u64,
    pub offset_secs: f64,
    pub gain: f32,
    /// Fade lengths in ticks (equal-power curve).
    pub fade_in_ticks: u64,
    pub fade_out_ticks: u64,
    pub fade_in_curve: crate::model::FadeCurve,
    pub fade_out_curve: crate::model::FadeCurve,
    /// Source playback rate multiplier (1.0 = natural). Repitch mode uses
    /// this to shift pitch and speed together without an offline render.
    pub playback_rate: f64,
    pub buffer: Arc<DecodedAudio>,
}

/// Immutable snapshot of all playable audio clips allocated on the UI thread.
#[derive(Debug, Clone, Default)]
pub struct AudioClipSchedule {
    pub clips: Vec<ScheduledAudioClip>,
}

/// Schedule indexed separately for each track, with no allocation during overlap queries.
#[derive(Debug, Clone, Default)]
pub struct PreparedAudioClips {
    tracks: HashMap<u64, Intervals<ScheduledAudioClip>>,
}

impl PreparedAudioClips {
    pub fn new(schedule: AudioClipSchedule) -> Self {
        let mut tracks: HashMap<u64, Vec<_>> = HashMap::new();
        for clip in schedule.clips {
            tracks
                .entry(clip.track_id)
                .or_default()
                .push((clip.start_tick, clip.end_tick, clip));
        }
        Self {
            tracks: tracks
                .into_iter()
                .map(|(track_id, clips)| (track_id, Intervals::new(clips)))
                .collect(),
        }
    }

    pub fn visit(
        &self,
        track_id: u64,
        start_tick: u64,
        end_tick: u64,
        visitor: impl FnMut(&ScheduledAudioClip),
    ) {
        if let Some(track) = self.tracks.get(&track_id) {
            track.visit(start_tick, end_tick, visitor);
        }
    }
}

/// Lock-free hardware MIDI input event pushed from the OS MIDI callback thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveMidiEvent {
    NoteOn { pitch: u8, velocity: u8 },
    NoteOff { pitch: u8 },
    ControlChange { cc: u8, value: u8 },
    PitchBend(i16),
    AllNotesOff,
}

/// A hardware MIDI event tagged with its input port and channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaggedMidiEvent {
    pub port_index: u8,
    pub channel: u8,
    pub event: LiveMidiEvent,
}

/// One outgoing 3-byte MIDI message for a hardware output port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MidiOutPacket {
    pub port_index: u8,
    pub bytes: [u8; 3],
    pub len: u8,
}

/// Commands sent from the UI thread to the real-time audio engine via `rtrb`.
// Fixed-size `Copy` payloads (modulators/note-FX) are deliberate: boxing
// them would allocate on send and deallocate on the audio thread.
#[derive(Debug, Clone)]
pub enum Command {
    /// Trigger a live note on `track_id` (on-screen keyboard / QWERTY / piano roll audition).
    NoteOn {
        track_id: u64,
        pitch: u8,
        velocity: u8,
    },
    /// Release a live note on `track_id`.
    NoteOff {
        track_id: u64,
        pitch: u8,
    },
    /// Immediately release all live and sequencer voices across all tracks.
    AllNotesOff,
    /// Start or pause sequencer playback at the current playhead.
    SetPlaying(bool),
    SetPlayingAcknowledged {
        playing: bool,
        generation: u64,
    },
    /// Stop sequencer playback, release sequencer notes, and rewind playhead to loop start (or 0).
    StopAndRewind {
        generation: u64,
    },
    /// Move the sequencer playhead to a specific PPQ tick.
    SeekTick {
        tick: u64,
        generation: u64,
    },
    /// Enable the playback metronome click and set its linear level (`0.0..=1.0`).
    SetMetronome {
        enabled: bool,
        gain: f32,
    },
    /// Play `beats` metronome clicks while stopped, then start playback on the exact
    /// frame the count-in ends (`0` starts playback immediately).
    StartCountIn {
        beats: u32,
    },
    /// Abort a pending count-in without starting playback.
    CancelCountIn,
    /// Update tempo in BPM.
    SetBpm(f64),
    /// Replaces the precomputed song tempo map.
    SwapTempoMap(crate::TempoMap),
    SetTimeSignature(TimeSignature),
    /// Enable or disable transport looping.
    SetLoopEnabled(bool),
    /// Set loop bounds in PPQ ticks (`[start_tick, end_tick)`).
    SetLoopRange {
        start_tick: u64,
        end_tick: u64,
    },
    /// Set master output linear volume (`0.0..=1.5`).
    SetMasterVolume(f32),
    /// Create or synchronize a track DSP channel strip inside the engine mixer.
    UpsertTrack {
        frozen: bool,
        track_id: u64,
        patch: SynthPatch,
        volume: f32,
        pan: f32,
        muted: bool,
        solo: bool,
        filter: FilterParams,
    },
    /// Sets a track's kind/routing: return or group bus membership, its output
    /// bus, and its sends (`(return_id, level, pre_fader)`, zero ids unused).
    /// Fixed-size so the audio thread never allocates.
    SetTrackRouting {
        track_id: u64,
        kind: crate::model::TrackKind,
        output_bus: Option<u64>,
        /// Boxed (128 bytes); retired through [`Garbage::Sends`].
        sends: Box<TrackSendTable>,
    },
    /// Remove a track DSP channel strip from the engine mixer.
    RemoveTrack {
        track_id: u64,
    },
    /// Set per-track linear fader volume (`0.0..=1.5`).
    SetTrackVolume {
        track_id: u64,
        volume: f32,
    },
    /// Set per-track stereo pan (`-1.0..=1.0`).
    SetTrackPan {
        track_id: u64,
        pan: f32,
    },
    /// Set per-track mute flag (click-free mixer gate).
    SetTrackMute {
        track_id: u64,
        muted: bool,
    },
    /// Set per-track solo flag (click-free mixer gate).
    SetTrackSolo {
        track_id: u64,
        solo: bool,
    },
    /// Restrict live MIDI input to a port mask and optional channel.
    SetTrackMidiInput {
        track_id: u64,
        port_mask: u8,
        channel: Option<u8>,
    },
    /// Route this track's notes/CCs to a hardware MIDI output.
    SetTrackMidiOutput {
        track_id: u64,
        port_index: Option<u8>,
        channel: u8,
    },
    /// Include this track in live MIDI input routing (multiple tracks may arm).
    SetTrackMidiArmed {
        track_id: u64,
        armed: bool,
    },
    /// CCs already consumed by MIDI Learn, so they do not also reach instruments.
    SetConsumedMidiCcs {
        /// Boxed (256 bytes) to keep `Command` small; retired through
        /// [`Garbage::MidiCcMask`] after the audio thread copies it.
        mask_by_channel: Box<[[u64; 2]; 16]>,
    },
    /// Switch active oscillator waveform for `track_id`.
    SetTrackWaveform {
        track_id: u64,
        waveform: Waveform,
    },
    /// Update synth ADSR envelope parameters for `track_id`.
    SetTrackAdsr {
        track_id: u64,
        adsr: AdsrParams,
    },
    /// Update per-voice patch gain for `track_id`.
    SetTrackGain {
        track_id: u64,
        gain: f32,
    },
    /// Update per-track low-pass filter settings.
    SetTrackFilter {
        track_id: u64,
        filter: FilterParams,
    },
    /// Set a track's pre-fader utility: input trim (dB), phase invert, stereo width.
    SetTrackUtility {
        track_id: u64,
        trim_db: f32,
        phase_invert: bool,
        stereo_width: f32,
    },
    /// Enable or disable the master mono compatibility check.
    SetMasterMono(bool),
    /// Replace a track's host modulators. Fixed-size `Copy` payload so the
    /// audio thread never allocates or deallocates handling it.
    SetTrackModulators {
        track_id: u64,
        /// Boxed (~350 bytes) to keep `Command` small; retired through
        /// [`Garbage::Modulators`] after the audio thread copies it.
        modulators: Box<TrackModulatorSet>,
    },
    /// Replace a track's pre-instrument note-FX chain configuration.
    /// Fixed-size `Copy` payload, same RT guarantee as above.
    SetTrackNoteFx {
        track_id: u64,
        note_fx: [Option<crate::model::NoteFxConfig>; crate::model::MAX_NOTE_FX],
    },
    /// Swap a newly compiled sequence into the engine; the old one is returned via [`Garbage`].
    SwapSequence(Box<SequenceData>),
    /// The audio thread swaps contents with the boxed sequence in place and
    /// retires the box (now holding the old sequence) via [`Garbage`].
    SwapPreparedSequence(Box<PreparedSequence>),
    /// Swap a newly built audio clip schedule into the engine; the old one is returned via [`Garbage`].
    SwapAudioClips(Box<AudioClipSchedule>),
    SwapPreparedAudioClips(Box<PreparedAudioClips>),
    /// Audition a decoded file straight to the master mix (sample browser):
    /// `Some` starts playback from the first frame, `None` stops. A replaced
    /// buffer is retired through [`Garbage::PreviewAudio`].
    PreviewAudio(Option<Arc<DecodedAudio>>),
    /// Audition (sample-preview) gain, linear `0.0..=1.5` (UX Batch 2).
    SetPreviewGain(f32),
    /// A larger buffer for a growable plug-in-delay-compensation line the
    /// audio thread asked for (allocated here, swapped in there; the old
    /// buffer comes back as [`Garbage::DelayBuffer`]).
    GrowDelayLine {
        slot: u16,
        line: u8,
        buffer: Box<Vec<[f32; 2]>>,
    },
}

/// Stereo peak snapshot for a single track slot (`track_id == 0` indicates unused slot).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TrackPeakSnapshot {
    pub track_id: u64,
    pub peak_left: f32,
    pub peak_right: f32,
}

/// Snapshot of real-time engine telemetry read by the UI thread.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TelemetrySnapshot {
    /// Monotonic count of audio sample frames rendered by the engine.
    pub sample_position: u64,
    /// Current song/loop cursor in sample frames.
    pub playhead_sample: u64,
    /// Current song/loop cursor converted to PPQ ticks.
    pub playhead_tick: u64,
    /// True while sequencer playback is running.
    pub playing: bool,
    /// True while transport loop wrapping is enabled.
    pub loop_enabled: bool,
    /// Active engine BPM.
    pub bpm: f64,
    /// Active output sample rate in Hz.
    pub sample_rate: u32,
    /// Peak linear amplitude on master left channel since the previous UI reset.
    pub peak_left: f32,
    /// Peak linear amplitude on master right channel since the previous UI reset.
    pub peak_right: f32,
    /// Total currently active (non-idle) synth voices across all tracks.
    pub active_voices: u16,
    /// Number of retired objects leaked under catastrophic backpressure.
    pub leaked_garbage_count: u64,
    /// Monotonic seek/stop generation most recently applied by the audio thread.
    pub applied_seek_generation: u64,
    /// Post-fader stereo peaks per track slot (`track_id == 0` when unused).
    pub track_peaks: [TrackPeakSnapshot; MAX_TRACKS],
    /// Metronome count-in beats still to play (`0` when no count-in is running).
    pub count_in_beats_left: u32,
    /// [`monotonic_ns`] when `playhead_sample` was published.
    pub published_at_ns: u64,
    /// Frames in the most recently rendered audio callback (approximate output delay).
    pub block_frames: u32,
    /// Plug-in delay compensation applied to the whole mix: what is heard lags the
    /// playhead by this many frames.
    pub output_latency_frames: u32,
    /// A plug-in chain is longer than the mixer compensates for, so it plays late.
    pub latency_capped: bool,
    /// Highest audio-callback load since the previous UI read: render time divided by the
    /// time the buffer lasts (`1.0` means the engine only just kept up).
    pub dsp_load: f32,
    /// Callbacks that took longer to render than their buffer lasts (likely audible dropouts).
    pub overruns: u64,
    /// BS.1770-4 gated integrated loudness of the master bus in LUFS
    /// (`f32::NEG_INFINITY` until programme material passes the −70 gate).
    pub integrated_lufs: f32,
    /// 3 s short-term loudness in LUFS.
    pub short_term_lufs: f32,
    /// 400 ms momentary loudness in LUFS.
    pub momentary_lufs: f32,
    /// Bitmask of pitches triggered on the selected track since the previous
    /// UI read: `[0..64]` in `[0]`, `[64..128]` in `[1]`.
    pub triggered_pitches: [u64; 2],
}

impl TelemetrySnapshot {
    /// Returns the `(peak_left, peak_right)` pair for `track_id` (`(0.0, 0.0)` if absent).
    #[must_use]
    pub fn track_peak(&self, track_id: u64) -> (f32, f32) {
        if track_id == 0 {
            return (0.0, 0.0);
        }
        for slot in &self.track_peaks {
            if slot.track_id == track_id {
                return (slot.peak_left, slot.peak_right);
            }
        }
        (0.0, 0.0)
    }
}

#[derive(Debug)]
struct AtomicTrackPeak {
    track_id: AtomicU64,
    peak_left_bits: AtomicU32,
    peak_right_bits: AtomicU32,
}

impl AtomicTrackPeak {
    fn new() -> Self {
        Self {
            track_id: AtomicU64::new(0),
            peak_left_bits: AtomicU32::new(0),
            peak_right_bits: AtomicU32::new(0),
        }
    }
}

/// Number of mono samples in the selected-track oscilloscope snapshot.
pub const SCOPE_SAMPLES: usize = 128;

/// Capacity of the selected-track analyzer ring (the newest samples feed
/// the UI spectrum analyzer).
pub const ANALYZER_SAMPLES: usize = 4096;

/// Lock-free atomic telemetry bridge between the audio thread and UI thread.
///
/// The audio thread publishes the latest playhead/transport state and accumulates
/// master + per-track stereo peak transients via lock-free max-CAS. The UI thread
/// reads the latest snapshot and atomically resets peaks with `swap(0)`.
#[derive(Debug)]
pub struct SharedTelemetry {
    publication: AtomicU64,
    sample_position: AtomicU64,
    playhead_sample: AtomicU64,
    playhead_tick: AtomicU64,
    playing: AtomicBool,
    loop_enabled: AtomicBool,
    bpm_bits: AtomicU64,
    sample_rate: AtomicU32,
    peak_left_bits: AtomicU32,
    peak_right_bits: AtomicU32,
    active_voices: AtomicU16,
    leaked_garbage_count: AtomicU64,
    applied_seek_generation: AtomicU64,
    track_peaks: [AtomicTrackPeak; MAX_TRACKS],
    count_in_beats_left: AtomicU32,
    published_at_ns: AtomicU64,
    block_frames: AtomicU32,
    output_latency_frames: AtomicU32,
    latency_capped: AtomicBool,
    dsp_load_bits: AtomicU32,
    overruns: AtomicU64,
    loudness_momentary_bits: AtomicU32,
    loudness_short_term_bits: AtomicU32,
    loudness_integrated_bits: AtomicU32,
    selected_track_id: AtomicU64,
    triggered_pitches_lo: AtomicU64,
    triggered_pitches_hi: AtomicU64,
    scope_seq: AtomicU32,
    scope_samples: [AtomicU32; SCOPE_SAMPLES],
    /// Track whose signal fills `analyzer_samples` (`0` = none yet).
    analyzer_track_id: AtomicU64,
    /// Total samples ever published to the analyzer ring (write cursor).
    /// Monotonic across track switches, so a reader can detect a writer
    /// that lapped it.
    analyzer_written: AtomicU64,
    /// Cursor up to which slots may be mid-write (`>= analyzer_written`).
    /// Raised before samples are stored, seqlock-style, so a reader that
    /// observed an overwritten slot is guaranteed to see the claim.
    analyzer_claimed: AtomicU64,
    /// Cursor at which the current track's samples begin.
    analyzer_start: AtomicU64,
    /// Odd while a track switch is being published (seqlock): readers
    /// retry instead of pairing one track's id with another's history.
    analyzer_switch_seq: AtomicU32,
    analyzer_samples: [AtomicU32; ANALYZER_SAMPLES],
    /// Per mixer slot: `(track id, bitmask of plug-ins whose
    /// start_processing failed)`, bit 0 = instrument, bit n = insert n-1.
    /// Republished every block; read by the device chain.
    plugin_failures: [(AtomicU64, AtomicU32); MAX_TRACKS],
    /// Master-rack inserts whose start_processing failed (bit n = insert n).
    master_plugin_failures: AtomicU32,
}

impl Default for SharedTelemetry {
    fn default() -> Self {
        Self::new(48_000, DEFAULT_BPM, true)
    }
}

impl SharedTelemetry {
    /// Initializes shared telemetry with startup audio parameters.
    #[must_use]
    pub fn new(sample_rate: u32, bpm: f64, loop_enabled: bool) -> Self {
        Self {
            publication: AtomicU64::new(0),
            sample_position: AtomicU64::new(0),
            playhead_sample: AtomicU64::new(0),
            playhead_tick: AtomicU64::new(0),
            playing: AtomicBool::new(false),
            loop_enabled: AtomicBool::new(loop_enabled),
            bpm_bits: AtomicU64::new(bpm.to_bits()),
            sample_rate: AtomicU32::new(sample_rate.max(1)),
            peak_left_bits: AtomicU32::new(0),
            peak_right_bits: AtomicU32::new(0),
            active_voices: AtomicU16::new(0),
            leaked_garbage_count: AtomicU64::new(0),
            applied_seek_generation: AtomicU64::new(0),
            track_peaks: std::array::from_fn(|_| AtomicTrackPeak::new()),
            count_in_beats_left: AtomicU32::new(0),
            published_at_ns: AtomicU64::new(0),
            block_frames: AtomicU32::new(0),
            output_latency_frames: AtomicU32::new(0),
            latency_capped: AtomicBool::new(false),
            dsp_load_bits: AtomicU32::new(0),
            overruns: AtomicU64::new(0),
            loudness_momentary_bits: AtomicU32::new(f32::NEG_INFINITY.to_bits()),
            loudness_short_term_bits: AtomicU32::new(f32::NEG_INFINITY.to_bits()),
            loudness_integrated_bits: AtomicU32::new(f32::NEG_INFINITY.to_bits()),
            selected_track_id: AtomicU64::new(0),
            triggered_pitches_lo: AtomicU64::new(0),
            triggered_pitches_hi: AtomicU64::new(0),
            scope_seq: AtomicU32::new(0),
            scope_samples: std::array::from_fn(|_| AtomicU32::new(0)),
            analyzer_track_id: AtomicU64::new(0),
            analyzer_written: AtomicU64::new(0),
            analyzer_claimed: AtomicU64::new(0),
            analyzer_start: AtomicU64::new(0),
            analyzer_switch_seq: AtomicU32::new(0),
            plugin_failures: std::array::from_fn(|_| (AtomicU64::new(0), AtomicU32::new(0))),
            master_plugin_failures: AtomicU32::new(0),
            analyzer_samples: std::array::from_fn(|_| AtomicU32::new(0)),
        }
    }

    /// Records one audio callback's load (render time / buffer duration).
    pub fn record_dsp_load(&self, load: f32) {
        if !load.is_finite() {
            return;
        }
        atomic_max_f32(&self.dsp_load_bits, load.max(0.0));
        if load > 1.0 {
            self.overruns.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Publishes audio-block state and max-merges master + per-track peak amplitudes atomically.
    /// Latency and loudness are published inside the same seqlock window
    /// (`extras`), so a reader never sees them from a different block than
    /// the playhead.
    #[allow(clippy::too_many_arguments)]
    pub fn publish(
        &self,
        sample_position: u64,
        playhead_sample: u64,
        playhead_tick: u64,
        playing: bool,
        loop_enabled: bool,
        bpm: f64,
        sample_rate: u32,
        peak_left: f32,
        peak_right: f32,
        active_voices: u16,
        applied_seek_generation: u64,
        track_peaks: &[TrackPeakSnapshot],
        timing: (u32, u64, u32),
        extras: TelemetryBlockExtras,
    ) {
        self.publication.fetch_add(1, Ordering::Relaxed);
        // Seqlock writer: the odd generation must be visible before any payload store.
        std::sync::atomic::fence(Ordering::Release);
        self.publish_timing(timing.0, timing.1, timing.2);
        self.playhead_sample
            .store(playhead_sample, Ordering::Relaxed);
        self.playhead_tick.store(playhead_tick, Ordering::Relaxed);
        self.playing.store(playing, Ordering::Relaxed);
        self.loop_enabled.store(loop_enabled, Ordering::Relaxed);
        self.bpm_bits.store(bpm.to_bits(), Ordering::Relaxed);
        self.sample_rate.store(sample_rate, Ordering::Relaxed);
        self.active_voices.store(active_voices, Ordering::Relaxed);
        self.applied_seek_generation
            .store(applied_seek_generation, Ordering::Relaxed);
        self.output_latency_frames
            .store(extras.output_latency_frames, Ordering::Relaxed);
        self.latency_capped
            .store(extras.latency_capped, Ordering::Relaxed);
        self.loudness_momentary_bits
            .store(extras.momentary_lufs.to_bits(), Ordering::Relaxed);
        self.loudness_short_term_bits
            .store(extras.short_term_lufs.to_bits(), Ordering::Relaxed);
        self.loudness_integrated_bits
            .store(extras.integrated_lufs.to_bits(), Ordering::Relaxed);

        atomic_max_f32(&self.peak_left_bits, peak_left);
        atomic_max_f32(&self.peak_right_bits, peak_right);

        for (slot_idx, atomic_slot) in self.track_peaks.iter().enumerate() {
            if let Some(tp) = track_peaks.get(slot_idx).filter(|tp| tp.track_id != 0) {
                let prev_id = atomic_slot.track_id.load(Ordering::Relaxed);
                if prev_id != tp.track_id {
                    atomic_slot.peak_left_bits.store(0, Ordering::Relaxed);
                    atomic_slot.peak_right_bits.store(0, Ordering::Relaxed);
                    atomic_slot.track_id.store(tp.track_id, Ordering::Relaxed);
                }
                atomic_max_f32(&atomic_slot.peak_left_bits, tp.peak_left);
                atomic_max_f32(&atomic_slot.peak_right_bits, tp.peak_right);
            } else {
                atomic_slot.track_id.store(0, Ordering::Relaxed);
                atomic_slot.peak_left_bits.store(0, Ordering::Relaxed);
                atomic_slot.peak_right_bits.store(0, Ordering::Relaxed);
            }
        }

        self.sample_position
            .store(sample_position, Ordering::Release);
        self.publication.fetch_add(1, Ordering::Release);
    }

    /// Publishes timing details used for count-in display and timestamped MIDI recording.
    fn publish_timing(&self, count_in_beats_left: u32, published_at_ns: u64, block_frames: u32) {
        self.count_in_beats_left
            .store(count_in_beats_left, Ordering::Relaxed);
        self.published_at_ns
            .store(published_at_ns, Ordering::Relaxed);
        self.block_frames.store(block_frames, Ordering::Relaxed);
    }

    /// Increments the atomic leak counter when overflow fallback cannot retain a retired item.
    pub fn record_leaked_garbage(&self) {
        self.leaked_garbage_count.fetch_add(1, Ordering::Relaxed);
    }

    /// Sets the track whose pitches/signal the UI is visualising (UI thread).
    pub fn set_selected_track_id(&self, track_id: u64) {
        self.selected_track_id.store(track_id, Ordering::Relaxed);
    }

    /// The currently selected track id (`0` = none).
    #[must_use]
    pub fn get_selected_track_id(&self) -> u64 {
        self.selected_track_id.load(Ordering::Relaxed)
    }

    /// Records a triggered pitch (audio thread, lock-free) for the next
    /// [`Self::read_and_reset_peaks`] snapshot.
    pub fn record_triggered_pitch(&self, pitch: u8) {
        let pitch = pitch.min(127);
        if pitch < 64 {
            self.triggered_pitches_lo
                .fetch_or(1_u64 << pitch, Ordering::Relaxed);
        } else {
            self.triggered_pitches_hi
                .fetch_or(1_u64 << (pitch - 64), Ordering::Relaxed);
        }
    }

    /// Publishes a mono oscilloscope snapshot (audio thread, single writer,
    /// seqlock — same pattern as `daw-plugins` `LiveExtra`).
    pub fn publish_scope(&self, mono: &[f32]) {
        let seq = self.scope_seq.load(Ordering::Relaxed);
        self.scope_seq.store(seq.wrapping_add(1), Ordering::Release);
        std::sync::atomic::fence(Ordering::Release);
        for (index, slot) in self.scope_samples.iter().enumerate() {
            let value = mono
                .get(index)
                .copied()
                .filter(|v| v.is_finite())
                .unwrap_or(0.0);
            slot.store(value.to_bits(), Ordering::Relaxed);
        }
        std::sync::atomic::fence(Ordering::Release);
        self.scope_seq.store(seq.wrapping_add(2), Ordering::Release);
    }

    /// Reads the latest oscilloscope snapshot (UI thread). Returns `false`
    /// without touching `out` consistently if a publish was in flight.
    pub fn read_scope(&self, out: &mut [f32; SCOPE_SAMPLES]) -> bool {
        let before = self.scope_seq.load(Ordering::Acquire);
        if before & 1 == 1 {
            return false;
        }
        for (index, slot) in self.scope_samples.iter().enumerate() {
            out[index] = f32::from_bits(slot.load(Ordering::Relaxed));
        }
        std::sync::atomic::fence(Ordering::Acquire);
        self.scope_seq.load(Ordering::Relaxed) == before
    }

    /// Appends the selected track's mono post-fader samples to the analyzer
    /// ring (audio thread; lock- and allocation-free, single writer).
    /// Switching tracks restarts the ring's history for the new track.
    pub fn push_analyzer<I>(&self, track_id: u64, samples: I)
    where
        I: IntoIterator<Item = f32>,
        I::IntoIter: ExactSizeIterator,
    {
        let samples = samples.into_iter();
        let mut written = self.analyzer_written.load(Ordering::Relaxed);
        if self.analyzer_track_id.load(Ordering::Relaxed) != track_id {
            // Seqlock-publish (track, start) as one unit: a reader can
            // never pair the new id with the old track's history (or miss
            // an A -> B -> A switch, which a bare id check would).
            let seq = self.analyzer_switch_seq.load(Ordering::Relaxed);
            self.analyzer_switch_seq
                .store(seq.wrapping_add(1), Ordering::Relaxed);
            std::sync::atomic::fence(Ordering::Release);
            self.analyzer_track_id.store(track_id, Ordering::Relaxed);
            self.analyzer_start.store(written, Ordering::Relaxed);
            self.analyzer_switch_seq
                .store(seq.wrapping_add(2), Ordering::Release);
        }
        // Claim the slots about to be overwritten before touching them.
        self.analyzer_claimed.store(
            written.wrapping_add(samples.len() as u64),
            Ordering::Relaxed,
        );
        std::sync::atomic::fence(Ordering::Release);
        for sample in samples {
            let value = if sample.is_finite() { sample } else { 0.0 };
            self.analyzer_samples[(written % ANALYZER_SAMPLES as u64) as usize]
                .store(value.to_bits(), Ordering::Relaxed);
            written = written.wrapping_add(1);
        }
        self.analyzer_written.store(written, Ordering::Release);
    }

    /// Copies the newest `out.len()` analyzer samples (oldest first) and
    /// returns the track they belong to and the (monotonic) write cursor,
    /// or `None` when fewer samples than requested exist for the current
    /// track, a track switch raced the read, or the writer overwrote part
    /// of the copied window while it was being read (a consistent window
    /// is simply read again on the next UI frame).
    /// Publishes which plug-ins failed to start on mixer slot `slot`
    /// (audio thread; lock-free). `track_id` 0 clears the slot.
    pub fn publish_plugin_failures(&self, slot: usize, track_id: u64, mask: u32) {
        if let Some((id, bits)) = self.plugin_failures.get(slot) {
            id.store(track_id, Ordering::Relaxed);
            bits.store(mask, Ordering::Relaxed);
        }
    }

    /// Publishes the master rack's failed-start mask (audio thread).
    pub fn publish_master_plugin_failures(&self, mask: u32) {
        self.master_plugin_failures.store(mask, Ordering::Relaxed);
    }

    /// Whether plug-in `role_bit` (0 = instrument, n = insert n-1) on
    /// `track_id` (or [`crate::MASTER_BUS_ID`], where bit n = insert n)
    /// refused to start processing and is passing audio through.
    #[must_use]
    pub fn plugin_failed(&self, track_id: u64, role_bit: u32) -> bool {
        if role_bit >= 32 {
            return false;
        }
        if track_id == crate::MASTER_BUS_ID {
            return self.master_plugin_failures.load(Ordering::Relaxed) & (1 << role_bit) != 0;
        }
        self.plugin_failures.iter().any(|(id, bits)| {
            track_id != 0
                && id.load(Ordering::Relaxed) == track_id
                && bits.load(Ordering::Relaxed) & (1 << role_bit) != 0
        })
    }

    pub fn read_analyzer(&self, out: &mut [f32]) -> Option<(u64, u64)> {
        let len = out.len().min(ANALYZER_SAMPLES) as u64;
        let seq = self.analyzer_switch_seq.load(Ordering::Acquire);
        if seq & 1 == 1 {
            return None;
        }
        let track = self.analyzer_track_id.load(Ordering::Relaxed);
        let start = self.analyzer_start.load(Ordering::Relaxed);
        let written = self.analyzer_written.load(Ordering::Acquire);
        if track == 0 || written.saturating_sub(start) < len {
            return None;
        }
        let first = written - len;
        for (index, slot) in out.iter_mut().take(len as usize).enumerate() {
            let position = ((first + index as u64) % ANALYZER_SAMPLES as u64) as usize;
            *slot = f32::from_bits(self.analyzer_samples[position].load(Ordering::Relaxed));
        }
        std::sync::atomic::fence(Ordering::Acquire);
        let switched = self.analyzer_switch_seq.load(Ordering::Relaxed) != seq;
        // Slot `first` is reused once the writer claims `first + capacity`.
        let lapped =
            self.analyzer_claimed.load(Ordering::Relaxed) > first + ANALYZER_SAMPLES as u64;
        (!switched && !lapped).then_some((track, written))
    }

    /// Reads the newest state snapshot and atomically resets master + track peak holds to `0.0`.
    #[must_use]
    pub fn read_and_reset_peaks(&self) -> TelemetrySnapshot {
        let peak_left = f32::from_bits(self.peak_left_bits.swap(0, Ordering::AcqRel));
        let peak_right = f32::from_bits(self.peak_right_bits.swap(0, Ordering::AcqRel));

        let mut track_peaks = [TrackPeakSnapshot::default(); MAX_TRACKS];
        for (i, slot) in self.track_peaks.iter().enumerate() {
            let track_id = slot.track_id.load(Ordering::Acquire);
            if track_id != 0 {
                let peak_left = f32::from_bits(slot.peak_left_bits.swap(0, Ordering::AcqRel));
                let peak_right = f32::from_bits(slot.peak_right_bits.swap(0, Ordering::AcqRel));
                // The slot was reassigned mid-read: these peaks may belong to the new track.
                if slot.track_id.load(Ordering::Acquire) == track_id {
                    track_peaks[i] = TrackPeakSnapshot {
                        track_id,
                        peak_left,
                        peak_right,
                    };
                }
            }
        }

        let dsp_load = f32::from_bits(self.dsp_load_bits.swap(0, Ordering::AcqRel));
        let triggered_pitches = [
            self.triggered_pitches_lo.swap(0, Ordering::AcqRel),
            self.triggered_pitches_hi.swap(0, Ordering::AcqRel),
        ];
        loop {
            let generation = self.publication.load(Ordering::Acquire);
            if generation & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let snapshot = TelemetrySnapshot {
                sample_position: self.sample_position.load(Ordering::Relaxed),
                playhead_sample: self.playhead_sample.load(Ordering::Relaxed),
                playhead_tick: self.playhead_tick.load(Ordering::Relaxed),
                playing: self.playing.load(Ordering::Relaxed),
                loop_enabled: self.loop_enabled.load(Ordering::Relaxed),
                bpm: f64::from_bits(self.bpm_bits.load(Ordering::Relaxed)),
                sample_rate: self.sample_rate.load(Ordering::Relaxed),
                peak_left,
                peak_right,
                active_voices: self.active_voices.load(Ordering::Relaxed),
                leaked_garbage_count: self.leaked_garbage_count.load(Ordering::Relaxed),
                applied_seek_generation: self.applied_seek_generation.load(Ordering::Relaxed),
                track_peaks,
                count_in_beats_left: self.count_in_beats_left.load(Ordering::Relaxed),
                published_at_ns: self.published_at_ns.load(Ordering::Relaxed),
                block_frames: self.block_frames.load(Ordering::Relaxed),
                output_latency_frames: self.output_latency_frames.load(Ordering::Relaxed),
                latency_capped: self.latency_capped.load(Ordering::Relaxed),
                dsp_load,
                overruns: self.overruns.load(Ordering::Relaxed),
                integrated_lufs: f32::from_bits(
                    self.loudness_integrated_bits.load(Ordering::Relaxed),
                ),
                short_term_lufs: f32::from_bits(
                    self.loudness_short_term_bits.load(Ordering::Relaxed),
                ),
                momentary_lufs: f32::from_bits(
                    self.loudness_momentary_bits.load(Ordering::Relaxed),
                ),
                triggered_pitches,
            };
            std::sync::atomic::fence(Ordering::Acquire);
            if self.publication.load(Ordering::Relaxed) == generation {
                return snapshot;
            }
        }
    }
}

/// One track's fixed-size modulator table as sent to the audio thread.
pub type TrackModulatorSet =
    [Option<crate::model::FixedTrackModulator>; crate::model::MAX_MODULATORS];

/// A track's `(return id, level, pre-fader)` sends as sent to the audio thread.
pub type TrackSendTable = [(u64, f32, bool); crate::model::MAX_RETURNS];

/// Per-block values published with [`SharedTelemetry::publish`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TelemetryBlockExtras {
    /// See [`TelemetrySnapshot::output_latency_frames`].
    pub output_latency_frames: u32,
    pub latency_capped: bool,
    pub momentary_lufs: f32,
    pub short_term_lufs: f32,
    pub integrated_lufs: f32,
}

#[inline]
fn atomic_max_f32(atom: &AtomicU32, value: f32) {
    let v = if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    };
    if v == 0.0 {
        return;
    }

    let target_bits = v.to_bits();
    let mut cur_bits = atom.load(Ordering::Relaxed);
    loop {
        if f32::from_bits(cur_bits) >= v {
            break;
        }
        match atom.compare_exchange_weak(cur_bits, target_bits, Ordering::AcqRel, Ordering::Relaxed)
        {
            Ok(_) => break,
            Err(actual) => cur_bits = actual,
        }
    }
}

/// Heap-allocated objects retired by the audio thread for safe deallocation on the UI thread.
#[derive(Debug)]
pub enum Garbage {
    TempoMap(crate::TempoMap),
    Sequence(Box<SequenceData>),
    PreparedSequence(Box<PreparedSequence>),
    /// A consumed [`Command::SetTrackModulators`] payload.
    Modulators(Box<TrackModulatorSet>),
    /// A consumed [`Command::SetConsumedMidiCcs`] payload.
    MidiCcMask(Box<[[u64; 2]; 16]>),
    /// A consumed [`Command::SetTrackRouting`] send table.
    Sends(Box<TrackSendTable>),
    /// The buffer a [`Command::GrowDelayLine`] replaced.
    DelayBuffer(Box<Vec<[f32; 2]>>),
    AudioClips(Box<AudioClipSchedule>),
    PreparedAudioClips(Box<PreparedAudioClips>),
    /// A preview (audition) buffer replaced or finished on the audio thread.
    PreviewAudio(Arc<DecodedAudio>),
}

#[cfg(test)]
mod tests {
    #[test]
    fn chase_index_matches_a_brute_force_scan() {
        let mut state = 12_345_u32;
        let mut rand = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        let mut events: Vec<ControlEvent> = (0..20_000_u64)
            .map(|i| {
                let r = rand();
                ControlEvent {
                    tick: i * 3,
                    track_id: u64::from(r % 5) + 1,
                    kind: if r % 7 == 0 {
                        MidiControlKind::PitchBend
                    } else {
                        MidiControlKind::ControlChange((r % 4) as u8 + 1)
                    },
                    value: (r % 128) as i16,
                }
            })
            .collect();
        events.sort_by_key(|e| e.tick);
        let mut index = ControlChaseIndex::new(&events);
        for before in [0, 1, 4_095, 4_096, 4_097, 8_192, 12_345, 19_999, 20_000] {
            for track in [None, Some(3)] {
                let mut expected: Vec<usize> = Vec::new();
                let mut seen = std::collections::HashSet::new();
                for (i, ev) in events[..before].iter().enumerate().rev() {
                    if track.is_some_and(|t| ev.track_id != t) {
                        continue;
                    }
                    if seen.insert((ev.track_id, format!("{:?}", ev.kind))) {
                        expected.push(i);
                    }
                }
                expected.reverse();
                let mut got = Vec::new();
                index.visit_latest_before(&events, before, track, |ev| got.push(ev));
                let want: Vec<ControlEvent> = expected.iter().map(|&i| events[i]).collect();
                assert_eq!(got, want, "before={before} track={track:?}");
            }
        }
    }

    #[test]
    fn cloned_chase_index_keeps_scratch_capacity() {
        let events: Vec<ControlEvent> = (0..32_u64)
            .map(|i| ControlEvent {
                tick: i,
                track_id: 1,
                kind: MidiControlKind::ControlChange((i % 4) as u8),
                value: i as i16,
            })
            .collect();
        let index = ControlChaseIndex::new(&events);
        let cloned = index.clone();
        assert!(
            cloned.fired.capacity() >= cloned.key_count,
            "cloning must not drop the allocation-free chase scratch"
        );
    }

    #[test]
    fn chase_index_cost_is_bounded_by_one_checkpoint_span() {
        let events: Vec<ControlEvent> = (0..250_000_u64)
            .map(|i| ControlEvent {
                tick: i,
                track_id: i % 8 + 1,
                kind: MidiControlKind::ControlChange((i % 16) as u8),
                value: (i % 128) as i16,
            })
            .collect();
        let mut index = ControlChaseIndex::new(&events);
        let start = std::time::Instant::now();
        let mut fired = 0;
        for _ in 0..100 {
            index.visit_latest_before(&events, 249_999, None, |_| fired += 1);
        }
        let per_chase = start.elapsed() / 100;
        assert_eq!(fired, 100 * 8 * 2, "8 tracks x 2 controllers each");
        // Debug build budget; release is far below the 50 µs target.
        assert!(
            per_chase < std::time::Duration::from_millis(2),
            "{per_chase:?}"
        );
    }

    use super::*;

    #[test]
    fn triggered_pitches_bitmask_and_scope_round_trip() {
        let telemetry = SharedTelemetry::default();
        telemetry.set_selected_track_id(42);
        assert_eq!(telemetry.get_selected_track_id(), 42);
        for pitch in [0_u8, 36, 63, 64, 127] {
            telemetry.record_triggered_pitch(pitch);
        }
        let snap = telemetry.read_and_reset_peaks();
        assert_eq!(
            snap.triggered_pitches[0],
            (1_u64 << 0) | (1_u64 << 36) | (1_u64 << 63)
        );
        assert_eq!(snap.triggered_pitches[1], (1_u64 << 0) | (1_u64 << 63));
        // Read-and-clear: second read sees no pitches.
        assert_eq!(telemetry.read_and_reset_peaks().triggered_pitches, [0, 0]);

        let mut mono = [0.0_f32; SCOPE_SAMPLES];
        mono[0] = 0.5;
        mono[127] = -0.25;
        telemetry.publish_scope(&mono);
        let mut out = [9.0_f32; SCOPE_SAMPLES];
        assert!(telemetry.read_scope(&mut out));
        assert_eq!(out[0], 0.5);
        assert_eq!(out[127], -0.25);
        // Short publishes zero the tail rather than leaving stale samples.
        telemetry.publish_scope(&[1.0, 2.0]);
        assert!(telemetry.read_scope(&mut out));
        assert_eq!(&out[2..], &[0.0_f32; SCOPE_SAMPLES - 2][..]);
    }

    #[test]
    fn dsp_load_keeps_the_peak_until_read_and_counts_overruns() {
        let telemetry = SharedTelemetry::default();
        telemetry.record_dsp_load(0.4);
        telemetry.record_dsp_load(1.3);
        telemetry.record_dsp_load(0.2);
        telemetry.record_dsp_load(f32::NAN);
        let snap = telemetry.read_and_reset_peaks();
        assert!((snap.dsp_load - 1.3).abs() < 1e-6);
        assert_eq!(snap.overruns, 1);
        let snap = telemetry.read_and_reset_peaks();
        assert_eq!(snap.dsp_load, 0.0);
        assert_eq!(snap.overruns, 1);
    }

    #[test]
    fn shared_telemetry_tracks_max_peaks_and_resets_atomically() {
        let telemetry = SharedTelemetry::new(48_000, 120.0, true);
        let t_peaks_1 = [
            TrackPeakSnapshot {
                track_id: 1,
                peak_left: 0.4,
                peak_right: 0.9,
            },
            TrackPeakSnapshot {
                track_id: 2,
                peak_left: 0.7,
                peak_right: 0.2,
            },
        ];
        let t_peaks_2 = [
            TrackPeakSnapshot {
                track_id: 1,
                peak_left: 0.6,
                peak_right: 0.3,
            },
            TrackPeakSnapshot {
                track_id: 2,
                peak_left: 0.5,
                peak_right: 0.55,
            },
        ];

        telemetry.publish(
            512,
            512,
            20,
            true,
            true,
            124.5,
            48_000,
            0.25,
            0.80,
            3,
            1,
            &t_peaks_1,
            (0, 0, 0),
            TelemetryBlockExtras::default(),
        );
        telemetry.publish(
            1024,
            1024,
            40,
            true,
            true,
            124.5,
            48_000,
            0.65,
            0.40,
            2,
            2,
            &t_peaks_2,
            (0, 0, 0),
            TelemetryBlockExtras {
                output_latency_frames: 64,
                latency_capped: true,
                momentary_lufs: -14.0,
                short_term_lufs: -15.0,
                integrated_lufs: -16.0,
            },
        );

        let snap = telemetry.read_and_reset_peaks();
        assert_eq!(snap.sample_position, 1024);
        assert_eq!(
            (
                snap.output_latency_frames,
                snap.latency_capped,
                snap.integrated_lufs
            ),
            (64, true, -16.0)
        );
        assert_eq!(snap.playhead_tick, 40);
        assert_eq!(snap.bpm, 124.5);
        assert_eq!(snap.active_voices, 2);
        assert_eq!(snap.applied_seek_generation, 2);
        assert!((snap.peak_left - 0.65).abs() < 1e-6);
        assert!((snap.peak_right - 0.80).abs() < 1e-6);

        assert!((snap.track_peak(1).0 - 0.6).abs() < 1e-6);
        assert!((snap.track_peak(1).1 - 0.9).abs() < 1e-6);
        assert!((snap.track_peak(2).0 - 0.7).abs() < 1e-6);
        assert!((snap.track_peak(2).1 - 0.55).abs() < 1e-6);
        assert_eq!(snap.track_peak(99), (0.0, 0.0));

        // Next read without new audio blocks sees zeroed master and per-track peaks.
        let snap2 = telemetry.read_and_reset_peaks();
        assert_eq!(snap2.peak_left, 0.0);
        assert_eq!(snap2.peak_right, 0.0);
        assert_eq!(snap2.track_peak(1), (0.0, 0.0));
        assert_eq!(snap2.track_peak(2), (0.0, 0.0));
    }
}

#[cfg(test)]
mod size_tests {
    #[test]
    fn command_stays_small_enough_to_copy_per_event() {
        // Every NoteOn / fader tick moves a whole `Command` through the
        // 2048-slot ring; bulk payloads are boxed to keep it small.
        assert!(
            std::mem::size_of::<super::Command>() <= 64,
            "Command is {} bytes",
            std::mem::size_of::<super::Command>()
        );
    }

    #[test]
    fn analyzer_ring_returns_newest_samples_for_the_current_track() {
        let telemetry = crate::command::SharedTelemetry::default();
        let mut out = [0.0_f32; 4];
        assert_eq!(telemetry.read_analyzer(&mut out), None, "empty ring");
        telemetry.push_analyzer(7, (0..3).map(|i| i as f32));
        assert_eq!(telemetry.read_analyzer(&mut out), None, "not enough yet");
        telemetry.push_analyzer(
            7,
            (3..(crate::command::ANALYZER_SAMPLES as i32 + 10)).map(|i| i as f32),
        );
        let total = crate::command::ANALYZER_SAMPLES as u64 + 10;
        assert_eq!(telemetry.read_analyzer(&mut out), Some((7, total)));
        let newest = total as f32;
        assert_eq!(
            out,
            [newest - 4.0, newest - 3.0, newest - 2.0, newest - 1.0]
        );
        // Switching tracks discards the previous track's history.
        telemetry.push_analyzer(9, [f32::NAN, 1.0]);
        assert_eq!(telemetry.read_analyzer(&mut out), None);
        let mut two = [5.0_f32; 2];
        assert_eq!(telemetry.read_analyzer(&mut two), Some((9, total + 2)));
        assert_eq!(two, [0.0, 1.0], "non-finite samples stored as silence");
        // A -> B -> A with the same sample count still restarts history.
        telemetry.push_analyzer(7, [0.5; 2]);
        assert_eq!(
            telemetry.read_analyzer(&mut out),
            None,
            "only 2 of 4 for track 7"
        );
    }

    #[test]
    fn analyzer_reader_rejects_a_window_the_writer_is_lapping() {
        use std::sync::atomic::Ordering;
        let telemetry = crate::command::SharedTelemetry::default();
        let cap = crate::command::ANALYZER_SAMPLES;
        telemetry.push_analyzer(3, (0..cap).map(|i| i as f32));
        let mut window = vec![0.0_f32; cap];
        assert!(telemetry.read_analyzer(&mut window).is_some());
        // Simulate the writer having claimed (and begun overwriting) the
        // oldest slot of the window without publishing yet.
        telemetry
            .analyzer_claimed
            .store(cap as u64 + 1, Ordering::Relaxed);
        assert_eq!(telemetry.read_analyzer(&mut window), None, "torn window");
        // A shorter window that the claim does not reach is still fine.
        let mut recent = vec![0.0_f32; cap / 2];
        assert!(telemetry.read_analyzer(&mut recent).is_some());
        // A switch in progress (odd sequence) makes readers back off.
        telemetry.analyzer_switch_seq.store(1, Ordering::Relaxed);
        assert_eq!(telemetry.read_analyzer(&mut recent), None);
    }

    #[test]
    fn analyzer_concurrent_reads_never_mix_tracks() {
        // Writer alternates two tracks whose samples encode their id; every
        // successful read must contain one track's values only.
        let telemetry = std::sync::Arc::new(crate::command::SharedTelemetry::default());
        let writer = {
            let telemetry = std::sync::Arc::clone(&telemetry);
            std::thread::spawn(move || {
                for round in 0..2_000_u32 {
                    let track = if round % 2 == 0 { 1 } else { 2 };
                    for _ in 0..3 {
                        telemetry.push_analyzer(track, std::iter::repeat_n(track as f32, 700));
                    }
                }
            })
        };
        let mut out = vec![0.0_f32; 1_024];
        let mut good = 0;
        while !writer.is_finished() {
            if let Some((track, _)) = telemetry.read_analyzer(&mut out) {
                assert!(
                    out.iter().all(|&s| s == track as f32),
                    "read mixed tracks for {track}"
                );
                good += 1;
            }
        }
        writer.join().unwrap();
        let _ = good;
    }

    #[test]
    fn plugin_failure_flags_are_per_track_and_role() {
        let telemetry = crate::command::SharedTelemetry::default();
        telemetry.publish_plugin_failures(3, 42, 0b101);
        assert!(telemetry.plugin_failed(42, 0), "instrument");
        assert!(!telemetry.plugin_failed(42, 1));
        assert!(telemetry.plugin_failed(42, 2), "insert 2");
        assert!(!telemetry.plugin_failed(7, 0), "other tracks unaffected");
        telemetry.publish_plugin_failures(3, 0, 0);
        assert!(
            !telemetry.plugin_failed(42, 0),
            "cleared when the slot empties"
        );
        telemetry.publish_master_plugin_failures(0b10);
        assert!(telemetry.plugin_failed(crate::MASTER_BUS_ID, 1));
        assert!(!telemetry.plugin_failed(crate::MASTER_BUS_ID, 0));
        assert!(!telemetry.plugin_failed(42, 40), "out-of-range bit");
    }
}
````

### FILE `crates/daw-core/src/history.rs` (557 lines, 19.4 KB)

````rust
//! Coalesced project-level Undo/Redo history stack.
//!
//! Snapshots normalize transient playback fields (`transport.playing` and
//! `transport.playhead_tick`) so live playback never interferes with edit history,
//! and restoring a snapshot preserves the caller's live transport playback state.

use std::collections::VecDeque;

use crate::model::{Project, Track};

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

    /// Labels for the stored undo steps, oldest first: what each step changed on the way
    /// to the next stored state (the last one leads to `current`).
    #[must_use]
    pub fn undo_labels(&self, current: &Project) -> Vec<String> {
        let len = self.undo_stack.len();
        (0..len)
            .map(|i| {
                let after = if i + 1 < len {
                    &self.undo_stack[i + 1]
                } else {
                    current
                };
                describe_change(&self.undo_stack[i], after)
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
                let before = if i + 1 < len {
                    &self.redo_stack[i + 1]
                } else {
                    current
                };
                describe_change(before, &self.redo_stack[i])
            })
            .collect()
    }

    fn push_normalized(&mut self, snapshot: Project) {
        if self.undo_stack.len() >= self.capacity {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(snapshot);
    }
}

/// Short description of what changed from `before` to `after`, for undo history labels.
#[must_use]
pub fn describe_change(before: &Project, after: &Project) -> String {
    if let Some(label) = count_change(before.tracks.len(), after.tracks.len(), "Track") {
        return label;
    }
    let track_ids = |p: &Project| p.tracks.iter().map(|t| t.id).collect::<Vec<_>>();
    if track_ids(before) != track_ids(after) {
        return "Reorder Tracks".to_owned();
    }
    if before.markers != after.markers {
        return count_change(before.markers.len(), after.markers.len(), "Marker")
            .unwrap_or_else(|| "Edit Marker".to_owned());
    }
    let (bt, at) = (&before.transport, &after.transport);
    let project_label = if bt.bpm != at.bpm || before.tempo_points != after.tempo_points {
        Some("Change Tempo")
    } else if bt.time_signature != at.time_signature {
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
        0 => "Edit Project".to_owned(),
        1 => changes.remove(0),
        _ => "Edit Several Tracks".to_owned(),
    }
}

fn count_change(before: usize, after: usize, noun: &str) -> Option<String> {
    match after.cmp(&before) {
        std::cmp::Ordering::Greater => Some(format!("Add {noun}")),
        std::cmp::Ordering::Less => Some(format!("Delete {noun}")),
        std::cmp::Ordering::Equal => None,
    }
}

fn describe_track_change(b: &Track, a: &Track) -> String {
    let name = &a.name;
    if b.name != a.name {
        return "Rename Track".to_owned();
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

        // Undoing reverts directly to initial 0.8 volume.
        let reverted = history.undo(&project).unwrap();
        assert_eq!(reverted.tracks[0].volume, 0.8);
    }
}
````

### FILE `crates/daw-core/src/tempo.rs` (471 lines, 17.6 KB)

````rust
//! Step tempo changes and conversions between song ticks and elapsed time.
//! Tick and sample conversions that take a sample rate return zero at a rate of zero.

use serde::{Deserialize, Serialize};

use crate::time::{self, PPQ, clamp_bpm};

/// A tempo that takes effect at `tick` and lasts until the next tempo change.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TempoPoint {
    pub tick: u64,
    pub bpm: f64,
}

/// Sorts points by tick, drops tick zero, and clamps BPM with [`clamp_bpm`].
/// The last point in the input wins when ticks are duplicated.
pub fn normalize_tempo_points(points: &mut Vec<TempoPoint>) {
    points.retain(|point| point.tick != 0);
    points.sort_by_key(|point| point.tick);
    points.dedup_by(|later, earlier| {
        if later.tick != earlier.tick {
            return false;
        }
        *earlier = *later;
        true
    });
    for point in points {
        point.bpm = clamp_bpm(point.bpm);
    }
}

/// An immutable tempo map with precomputed segment times and allocation-free lookups.
#[derive(Debug, Clone, PartialEq)]
pub struct TempoMap {
    base_bpm: f64,
    changes: Vec<Segment>,
}

#[derive(Debug, Clone, PartialEq)]
struct Segment {
    tick: u64,
    bpm: f64,
    // Measuring from the first change lets sample conversion use the legacy
    // arithmetic through that change, including at half-sample ties.
    elapsed_seconds: f64,
}

impl Segment {
    fn elapsed_seconds_at(&self, tick: u64) -> f64 {
        self.elapsed_seconds + tick_duration(tick - self.tick, self.bpm, 1.0)
    }

    fn unrounded_start_sample(&self, sample_rate: f64, first_sample: f64) -> f64 {
        first_sample + self.elapsed_seconds * sample_rate
    }
}

struct TickPosition {
    anchor_tick: u64,
    offset_ticks: f64,
    next_tick: Option<u64>,
}

impl TempoMap {
    /// Builds a map with `bpm` at tick zero and normalized tempo points after it.
    /// Points that repeat the active tempo create no change in the map.
    #[must_use]
    pub fn new(bpm: f64, points: &[TempoPoint]) -> Self {
        let mut map = Self::constant(bpm);
        let mut points = points.to_vec();
        normalize_tempo_points(&mut points);

        let mut active_bpm = map.base_bpm;
        for point in points {
            if point.bpm == active_bpm {
                continue;
            }
            let elapsed_seconds = map
                .changes
                .last()
                .map_or(0.0, |previous| previous.elapsed_seconds_at(point.tick));
            map.changes.push(Segment {
                tick: point.tick,
                bpm: point.bpm,
                elapsed_seconds,
            });
            active_bpm = point.bpm;
        }
        map
    }

    /// Builds a constant tempo map without allocating.
    #[must_use]
    pub fn constant(bpm: f64) -> Self {
        Self {
            base_bpm: clamp_bpm(bpm),
            changes: Vec::new(),
        }
    }

    /// Returns the clamped tempo at tick zero.
    #[must_use]
    pub fn base_bpm(&self) -> f64 {
        self.base_bpm
    }

    /// Returns whether the base tempo applies throughout the map.
    #[must_use]
    pub fn is_constant(&self) -> bool {
        self.changes.is_empty()
    }

    /// Returns the tempo active at `tick`.
    #[must_use]
    pub fn bpm_at_tick(&self, tick: u64) -> f64 {
        self.change_at_tick(tick)
            .map_or(self.base_bpm, |change| change.bpm)
    }

    /// Returns the tempo active at `sample`, using rounded change boundaries.
    /// When changes share a sample, the last one takes effect there.
    /// A zero sample rate returns the base tempo.
    #[must_use]
    pub fn bpm_at_sample(&self, sample: u64, sample_rate: u32) -> f64 {
        if self.is_constant() || sample_rate == 0 {
            return self.base_bpm;
        }
        let rate = f64::from(sample_rate);
        let first_sample = self.first_change_time(rate);
        let index = self.change_index_at_sample(sample, rate, first_sample);
        index
            .checked_sub(1)
            .map_or(self.base_bpm, |i| self.changes[i].bpm)
    }

    /// Returns elapsed song time in seconds at `tick`.
    #[must_use]
    pub fn tick_to_seconds(&self, tick: u64) -> f64 {
        match self.change_at_tick(tick) {
            Some(change) => self.first_change_time(1.0) + change.elapsed_seconds_at(tick),
            None => tick_duration(tick, self.base_bpm, 1.0),
        }
    }

    /// Converts a fractional tick position to elapsed seconds.
    pub fn tick_to_seconds_f64(&self, tick: f64) -> f64 {
        let tick = tick.clamp(0.0, u64::MAX as f64);
        if !tick.is_finite() {
            return 0.0;
        }
        let whole = tick as u64;
        self.tick_to_seconds(whole)
            + (tick - whole as f64) * 60.0 / (self.bpm_at_tick(whole) * f64::from(PPQ))
    }

    /// Converts elapsed song time to the nearest tick.
    pub fn seconds_to_tick(&self, seconds: f64) -> u64 {
        if !seconds.is_finite() || seconds <= 0.0 {
            return 0;
        }
        let first = self.first_change_time(1.0);
        let index = self
            .changes
            .partition_point(|change| first + change.elapsed_seconds <= seconds);
        let (tick, bpm, start) = index.checked_sub(1).map_or((0, self.base_bpm, 0.0), |i| {
            let change = &self.changes[i];
            (change.tick, change.bpm, first + change.elapsed_seconds)
        });
        tick.saturating_add(((seconds - start) * bpm * f64::from(PPQ) / 60.0).round() as u64)
    }

    /// Converts a song tick to the nearest sample offset.
    #[must_use]
    pub fn tick_to_sample(&self, tick: u64, sample_rate: u32) -> u64 {
        let Some(change) = self.change_at_tick(tick) else {
            return time::tick_to_sample(tick, self.base_bpm, sample_rate);
        };
        let rate = f64::from(sample_rate);
        (self.first_change_time(rate) + change.elapsed_seconds_at(tick) * rate).round() as u64
    }

    /// Converts a sample offset to the nearest song tick.
    /// A sample on a rounded tempo boundary returns the tick of the last change there.
    #[must_use]
    pub fn sample_to_tick(&self, sample: u64, sample_rate: u32) -> u64 {
        if self.is_constant() {
            return time::sample_to_tick(sample, self.base_bpm, sample_rate);
        }
        let position = self.tick_position_at_sample(sample, sample_rate);
        position
            .anchor_tick
            .saturating_add(position.offset_ticks.round() as u64)
            .min(position.next_tick.unwrap_or(u64::MAX))
    }

    /// Converts a sample offset to the floored song tick.
    /// A sample on a rounded tempo boundary returns the tick of the last change there.
    #[must_use]
    pub fn sample_to_tick_floor(&self, sample: u64, sample_rate: u32) -> u64 {
        if self.is_constant() {
            return time::sample_to_tick_floor(sample, self.base_bpm, sample_rate);
        }
        let position = self.tick_position_at_sample(sample, sample_rate);
        position
            .anchor_tick
            .saturating_add(position.offset_ticks.floor() as u64)
            .min(position.next_tick.map_or(u64::MAX, |tick| tick - 1))
    }

    /// Converts a sample offset to a fractional song tick, anchored at rounded tempo boundaries.
    #[must_use]
    pub fn sample_to_tick_f64(&self, sample: u64, sample_rate: u32) -> f64 {
        let position = self.tick_position_at_sample(sample, sample_rate);
        let tick = position.anchor_tick as f64 + position.offset_ticks;
        position
            .next_tick
            .map_or(tick, |next| tick.min(next as f64))
    }

    /// Returns the next rounded tempo change sample strictly after `after_sample`.
    /// A zero sample rate has no change samples.
    #[must_use]
    pub fn next_change_sample(&self, after_sample: u64, sample_rate: u32) -> Option<u64> {
        if self.is_constant() || sample_rate == 0 {
            return None;
        }
        let rate = f64::from(sample_rate);
        let first_sample = self.first_change_time(rate);
        let index = self.change_index_at_sample(after_sample, rate, first_sample);
        self.changes
            .get(index)
            .map(|change| change.unrounded_start_sample(rate, first_sample).round() as u64)
    }

    fn change_at_tick(&self, tick: u64) -> Option<&Segment> {
        let index = self.changes.partition_point(|change| change.tick <= tick);
        index.checked_sub(1).map(|i| &self.changes[i])
    }

    fn first_change_time(&self, units_per_second: f64) -> f64 {
        self.changes.first().map_or(0.0, |change| {
            tick_duration(change.tick, self.base_bpm, units_per_second)
        })
    }

    // The partition ends at the first change strictly after the sample.
    fn change_index_at_sample(&self, sample: u64, sample_rate: f64, first_sample: f64) -> usize {
        self.changes.partition_point(|change| {
            let boundary = change.unrounded_start_sample(sample_rate, first_sample);
            boundary.round() as u64 <= sample
        })
    }

    fn tick_position_at_sample(&self, sample: u64, sample_rate: u32) -> TickPosition {
        if sample_rate == 0 {
            return TickPosition {
                anchor_tick: 0,
                offset_ticks: 0.0,
                next_tick: None,
            };
        }
        let rate = f64::from(sample_rate);
        let first_sample = self.first_change_time(rate);
        let index = self.change_index_at_sample(sample, rate, first_sample);
        let next_tick = self.changes.get(index).map(|change| change.tick);

        let Some(active) = index.checked_sub(1).map(|i| &self.changes[i]) else {
            return TickPosition {
                anchor_tick: 0,
                offset_ticks: samples_to_ticks(sample as f64, self.base_bpm, rate),
                next_tick,
            };
        };

        let exact_sample = active.unrounded_start_sample(rate, first_sample);
        let rounded_sample = exact_sample.round();
        let samples_since_change = sample - rounded_sample as u64;
        let offset_ticks = if samples_since_change == 0 {
            0.0
        } else {
            // Subtract the integer boundary first to preserve small offsets at large samples.
            let elapsed_samples = samples_since_change as f64 + (rounded_sample - exact_sample);
            samples_to_ticks(elapsed_samples, active.bpm, rate)
        };
        TickPosition {
            anchor_tick: active.tick,
            offset_ticks,
            next_tick,
        }
    }
}

fn tick_duration(ticks: u64, bpm: f64, units_per_second: f64) -> f64 {
    (ticks as f64) * units_per_second * 60.0 / (bpm * f64::from(PPQ))
}

fn samples_to_ticks(samples: f64, bpm: f64, sample_rate: f64) -> f64 {
    samples * bpm * f64::from(PPQ) / (sample_rate * 60.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::{DEFAULT_BPM, MAX_BPM, MIN_BPM};

    fn point(tick: u64, bpm: f64) -> TempoPoint {
        TempoPoint { tick, bpm }
    }

    #[test]
    fn normalizes_points_and_preserves_the_base_tempo() {
        let mut points = vec![
            point(200, 999.0),
            point(0, 150.0),
            point(90, 88.0),
            point(150, f64::NAN),
            point(90, 5.0),
            point(100, f64::INFINITY),
        ];
        let map = TempoMap::new(140.0, &points);
        normalize_tempo_points(&mut points);
        assert_eq!(
            points,
            [
                point(90, MIN_BPM),
                point(100, DEFAULT_BPM),
                point(150, DEFAULT_BPM),
                point(200, MAX_BPM),
            ]
        );
        let serialized = serde_json::to_string(&points).unwrap();
        assert_eq!(
            serde_json::from_str::<Vec<TempoPoint>>(&serialized).unwrap(),
            points
        );

        assert_eq!(map.base_bpm(), 140.0);
        assert_eq!(map.bpm_at_tick(89), 140.0);
        assert_eq!(map.bpm_at_tick(90), MIN_BPM);
        assert_eq!(map.bpm_at_tick(100), DEFAULT_BPM);
        assert_eq!(map.bpm_at_tick(200), MAX_BPM);

        let rate = 48_000;
        assert_eq!(
            map.next_change_sample(map.tick_to_sample(100, rate), rate),
            Some(map.tick_to_sample(200, rate))
        );
    }

    #[test]
    fn switches_at_rounded_boundaries_and_accumulates_unrounded_time() {
        let map = TempoMap::new(120.0, &[point(69, 200.0), point(70, 96.0)]);
        let rate = 24_000;
        // The first change is at 862.5 samples. The next is 7.5 samples later.
        assert_eq!(map.tick_to_sample(69, rate), 863);
        assert_eq!(map.tick_to_sample(70, rate), 870);
        assert!((map.tick_to_seconds(70) - 870.0 / f64::from(rate)).abs() < 1e-12);
        assert_eq!(map.bpm_at_sample(862, rate), 120.0);
        assert_eq!(map.bpm_at_sample(863, rate), 200.0);
        assert_eq!(map.bpm_at_sample(869, rate), 200.0);
        assert_eq!(map.bpm_at_sample(870, rate), 96.0);
        assert_eq!(map.next_change_sample(862, rate), Some(863));
        assert_eq!(map.next_change_sample(863, rate), Some(870));
        assert_eq!(map.next_change_sample(870, rate), None);
        for (sample, tick) in [(863, 69), (870, 70)] {
            assert_eq!(map.sample_to_tick(sample, rate), tick);
            assert_eq!(map.sample_to_tick_floor(sample, rate), tick);
            assert_eq!(map.sample_to_tick_f64(sample, rate), tick as f64);
        }
        assert_eq!(map.sample_to_tick_floor(862, rate), 68);
        assert_eq!(map.sample_to_tick_floor(869, rate), 69);
        assert!((map.sample_to_tick_f64(864, rate) - 69.2).abs() < 1e-12);
    }

    #[test]
    fn uses_the_last_change_at_a_shared_sample() {
        let map = TempoMap::new(120.0, &[point(1, 60.0), point(2, 240.0), point(30, 120.0)]);
        let rate = 100;
        assert_eq!(map.tick_to_sample(1, rate), 0);
        assert_eq!(map.tick_to_sample(2, rate), 0);
        assert_eq!(map.bpm_at_tick(0), 120.0);
        assert_eq!(map.bpm_at_sample(0, rate), 240.0);
        assert_eq!(map.sample_to_tick(0, rate), 2);
        assert_eq!(map.sample_to_tick_floor(0, rate), 2);
        assert_eq!(map.sample_to_tick_f64(0, rate), 2.0);
        assert_eq!(map.next_change_sample(0, rate), Some(1));
        assert_eq!(map.next_change_sample(1, rate), None);
    }

    #[test]
    fn handles_zero_sample_rate() {
        let map = TempoMap::new(115.0, &[point(1, 85.0)]);
        assert_eq!(map.tick_to_sample(20, 0), 0);
        assert_eq!(map.sample_to_tick(20, 0), 0);
        assert_eq!(map.sample_to_tick_floor(20, 0), 0);
        assert_eq!(map.sample_to_tick_f64(20, 0), 0.0);
        assert_eq!(map.bpm_at_sample(20, 0), 115.0);
        assert_eq!(map.next_change_sample(0, 0), None);
    }

    #[test]
    fn constant_map_matches_legacy_integer_conversions() {
        for bpm in [20.0, 120.0, 123.456, 300.0, f64::NAN, 600.0] {
            let map = TempoMap::new(bpm, &[point(0, 140.0), point(90, bpm)]);
            assert_eq!(map, TempoMap::constant(bpm));
            assert!(map.is_constant());
            for rate in [0, 1, 44_100, 48_000, u32::MAX] {
                assert_eq!(map.next_change_sample(0, rate), None);
                for position in [0, 1, 69, 176, 3_840, u64::MAX] {
                    assert_eq!(
                        map.tick_to_sample(position, rate),
                        time::tick_to_sample(position, bpm, rate)
                    );
                    assert_eq!(
                        map.sample_to_tick(position, rate),
                        time::sample_to_tick(position, bpm, rate)
                    );
                    assert_eq!(
                        map.sample_to_tick_floor(position, rate),
                        time::sample_to_tick_floor(position, bpm, rate)
                    );
                }
            }
        }
    }

    #[test]
    fn conversions_are_monotone_and_nearest_ticks_round_trip() {
        let points = [point(2_137, 42.9), point(4_015, 275.6), point(4_016, 87.2)];
        let map = TempoMap::new(129.7, &points);
        for rate in [8_000, 44_100, 48_000, 192_000] {
            let mut previous_sample = 0;
            for tick in 0..=5_000 {
                let sample = map.tick_to_sample(tick, rate);
                assert!(sample >= previous_sample);
                assert_eq!(map.sample_to_tick(sample, rate), tick);
                previous_sample = sample;
            }
            for point in points {
                let boundary = map.tick_to_sample(point.tick, rate);
                assert_eq!(map.sample_to_tick_floor(boundary, rate), point.tick);
                assert_eq!(map.sample_to_tick_f64(boundary, rate), point.tick as f64);
            }
        }
        for rate in [1, 100, 44_100] {
            let mut previous = (0, 0, 0.0);
            for sample in 0..=map.tick_to_sample(5_000, rate) {
                let nearest = map.sample_to_tick(sample, rate);
                let floor = map.sample_to_tick_floor(sample, rate);
                let fractional = map.sample_to_tick_f64(sample, rate);
                assert!(nearest >= previous.0);
                assert!(floor >= previous.1);
                assert!(fractional >= previous.2);
                previous = (nearest, floor, fractional);
            }
        }
    }

    #[test]
    fn keeps_large_integer_tick_anchors_and_small_sample_offsets() {
        let tick = (1_u64 << 53) + 5;
        let rate = 48_000;
        let map = TempoMap::new(120.0, &[point(tick, 60.0)]);
        let boundary = map.tick_to_sample(tick, rate);
        assert_eq!(map.bpm_at_sample(boundary - 1, rate), 120.0);
        assert_eq!(map.bpm_at_sample(boundary, rate), 60.0);
        assert_eq!(map.sample_to_tick(boundary, rate), tick);
        assert_eq!(map.sample_to_tick_floor(boundary, rate), tick);
        assert_eq!(map.sample_to_tick_floor(boundary + 50, rate), tick + 1);
    }
}
````

### FILE `crates/daw-core/src/time.rs` (701 lines, 23.0 KB)

````rust
//! Musical timing math: PPQ ticks, beats/bars, sample positions, and loop wrapping.

use core::fmt;
use serde::{Deserialize, Serialize};

/// Pulses per quarter note (ticks per beat).
pub const PPQ: u32 = 960;

/// Default project tempo in beats per minute.
pub const DEFAULT_BPM: f64 = 120.0;

/// Minimum allowed tempo in beats per minute.
pub const MIN_BPM: f64 = 20.0;

/// Maximum allowed tempo in beats per minute.
pub const MAX_BPM: f64 = 300.0;

/// Musical meter expressed as beats per bar and beat note value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeSignature {
    pub numerator: u8,
    pub denominator: u8,
}

impl Default for TimeSignature {
    fn default() -> Self {
        Self {
            numerator: 4,
            denominator: 4,
        }
    }
}

impl TimeSignature {
    /// Standard 4/4 common time.
    pub const FOUR_FOUR: Self = Self {
        numerator: 4,
        denominator: 4,
    };

    /// Number of PPQ ticks per beat in this time signature.
    #[must_use]
    pub fn ticks_per_beat(self) -> u64 {
        let denom = u64::from(self.denominator.max(1));
        (u64::from(PPQ) * 4) / denom
    }

    /// Number of PPQ ticks per bar in this time signature.
    #[must_use]
    pub fn ticks_per_bar(self) -> u64 {
        u64::from(self.numerator.max(1)) * self.ticks_per_beat()
    }
}

/// Human-readable 1-based bar/beat position with 0-based sub-beat ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusicalPosition {
    pub bar: u32,
    pub beat: u32,
    pub tick: u32,
}

impl fmt::Display for MusicalPosition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}:{}:{:03}", self.bar, self.beat, self.tick)
    }
}

/// Loop transport bounds in PPQ ticks (`[start_tick, end_tick)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopRegion {
    pub enabled: bool,
    pub start_tick: u64,
    pub end_tick: u64,
}

impl Default for LoopRegion {
    fn default() -> Self {
        Self::bars(0, 4, TimeSignature::FOUR_FOUR, true)
    }
}

/// Automatic punch-in / punch-out bounds in PPQ ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PunchRegion {
    #[serde(default)]
    pub punch_in: bool,
    #[serde(default)]
    pub punch_out: bool,
    #[serde(default)]
    pub start_tick: u64,
    #[serde(default)]
    pub end_tick: u64,
}

impl PunchRegion {
    #[must_use]
    pub const fn is_valid(self) -> bool {
        self.end_tick > self.start_tick
    }
}

impl LoopRegion {
    /// Creates a loop spanning `[start_bar, end_bar)` (0-based bar indices).
    #[must_use]
    pub fn bars(start_bar: u32, end_bar: u32, sig: TimeSignature, enabled: bool) -> Self {
        let bar_ticks = sig.ticks_per_bar();
        let mut start_tick = u64::from(start_bar).saturating_mul(bar_ticks);
        let end_tick =
            u64::from(end_bar.max(start_bar.saturating_add(1))).saturating_mul(bar_ticks);
        if end_tick <= start_tick {
            // Saturated at u64::MAX: shift the start down so the region
            // stays non-empty instead of collapsing to zero length.
            start_tick = end_tick.saturating_sub(bar_ticks.max(1));
        }
        Self {
            enabled,
            start_tick,
            end_tick,
        }
    }

    /// Returns `true` when the loop covers a non-empty tick range.
    #[must_use]
    pub fn is_valid(self) -> bool {
        self.end_tick > self.start_tick
    }

    /// Length of the loop region in ticks (`0` if invalid).
    #[must_use]
    pub fn length_ticks(self) -> u64 {
        self.end_tick.saturating_sub(self.start_tick)
    }
}

/// Musical grid division used for timeline and piano roll snapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum GridDivision {
    Bar,
    Beat,
    Eighth,
    EighthTriplet,
    #[default]
    Sixteenth,
    SixteenthTriplet,
    ThirtySecond,
    Off,
}

impl GridDivision {
    /// Grid step duration in PPQ ticks for `sig` (`1` tick when [`Self::Off`]).
    #[must_use]
    pub fn ticks(self, sig: TimeSignature) -> u64 {
        match self {
            Self::Bar => sig.ticks_per_bar().max(1),
            Self::Beat => sig.ticks_per_beat().max(1),
            Self::Eighth => (u64::from(PPQ) / 2).max(1),
            Self::EighthTriplet => (u64::from(PPQ) / 3).max(1),
            Self::Sixteenth => (u64::from(PPQ) / 4).max(1),
            Self::SixteenthTriplet => (u64::from(PPQ) / 6).max(1),
            Self::ThirtySecond => (u64::from(PPQ) / 8).max(1),
            Self::Off => 1,
        }
    }

    /// Whether this is a triplet subdivision (swing does not apply to it).
    #[must_use]
    pub const fn is_triplet(self) -> bool {
        matches!(self, Self::EighthTriplet | Self::SixteenthTriplet)
    }

    /// Compact label suitable for UI toolbars.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Bar => "Bar",
            // One beat of the time signature: a quarter in 4/4, an eighth in 6/8.
            Self::Beat => "Beat",
            Self::Eighth => "1/8",
            Self::EighthTriplet => "1/8T",
            Self::Sixteenth => "1/16",
            Self::SixteenthTriplet => "1/16T",
            Self::ThirtySecond => "1/32",
            Self::Off => "Off",
        }
    }
}

/// Snaps `tick` to the nearest multiple of `step` (returns `tick` unchanged if `step <= 1`).
#[must_use]
pub const fn snap_tick(tick: u64, step: u64) -> u64 {
    if step <= 1 {
        return tick;
    }
    let rounded = (tick as u128 + (step as u128) / 2) / (step as u128) * (step as u128);
    if rounded > u64::MAX as u128 {
        u64::MAX
    } else {
        rounded as u64
    }
}

/// Quantizes `tick` to `step` with `swing` in `0.0..=1.0`.
/// Odd grid subdivisions shift later by `swing * (step / 3)` (0.0 = straight 50/50, 1.0 = triplet 2:1).
#[must_use]
pub fn snap_tick_with_swing(tick: u64, step: u64, swing: f32) -> u64 {
    if step <= 1 || !swing.is_finite() || swing <= 0.0 {
        return snap_tick(tick, step);
    }
    let swing = swing.min(1.0);
    // u128 math keeps even the widest step / latest tick overflow-safe.
    let step128 = u128::from(step);
    let delay = ((step as f64 / 3.0) * f64::from(swing)).round() as u128;
    let period = step128 * 2;
    let tick128 = u128::from(tick);
    let pair_start = (tick128 / period) * period;
    // Candidates in ascending order; on a distance tie the later line wins
    // (matching `snap_tick`'s round-half-up behaviour).
    let mut candidates = [
        pair_start.saturating_sub(period) + step128 + delay,
        pair_start,
        pair_start + step128 + delay,
        pair_start + period,
    ];
    if pair_start == 0 {
        candidates[0] = pair_start;
    }
    let mut best = candidates[0];
    let mut best_dist = tick128.abs_diff(best);
    for &candidate in &candidates[1..] {
        let dist = tick128.abs_diff(candidate);
        if dist <= best_dist {
            best = candidate;
            best_dist = dist;
        }
    }
    best.min(u128::from(u64::MAX)) as u64
}

/// Floors `tick` down to the previous multiple of `step` (returns `tick` unchanged if `step <= 1`).
#[must_use]
pub const fn snap_tick_floor(tick: u64, step: u64) -> u64 {
    if step <= 1 {
        return tick;
    }
    (tick / step) * step
}

/// Clamps BPM to `[MIN_BPM, MAX_BPM]`, falling back to `DEFAULT_BPM` for non-finite values.
#[must_use]
pub fn clamp_bpm(bpm: f64) -> f64 {
    if !bpm.is_finite() {
        return DEFAULT_BPM;
    }
    bpm.clamp(MIN_BPM, MAX_BPM)
}

/// Exact floating-point samples per quarter-note beat.
#[must_use]
pub fn samples_per_beat(bpm: f64, sample_rate: u32) -> f64 {
    if sample_rate == 0 {
        return 0.0;
    }
    let bpm = clamp_bpm(bpm);
    (f64::from(sample_rate) * 60.0) / bpm
}

/// Exact floating-point samples per PPQ tick.
#[must_use]
pub fn samples_per_tick(bpm: f64, sample_rate: u32) -> f64 {
    samples_per_beat(bpm, sample_rate) / f64::from(PPQ)
}

/// Converts a musical tick position to the nearest integer sample offset.
#[must_use]
pub fn tick_to_sample(tick: u64, bpm: f64, sample_rate: u32) -> u64 {
    if sample_rate == 0 {
        return 0;
    }
    let bpm = clamp_bpm(bpm);
    let samples = (tick as f64) * f64::from(sample_rate) * 60.0 / (bpm * f64::from(PPQ));
    if samples <= 0.0 || !samples.is_finite() {
        0
    } else {
        samples.round() as u64
    }
}

/// Converts an integer sample position to the nearest PPQ tick.
#[must_use]
pub fn sample_to_tick(sample: u64, bpm: f64, sample_rate: u32) -> u64 {
    if sample_rate == 0 {
        return 0;
    }
    let bpm = clamp_bpm(bpm);
    let ticks = (sample as f64) * bpm * f64::from(PPQ) / (f64::from(sample_rate) * 60.0);
    if ticks <= 0.0 || !ticks.is_finite() {
        0
    } else {
        ticks.round() as u64
    }
}

/// Converts an integer sample position to the floored PPQ tick (never rounds forward early).
#[must_use]
pub fn sample_to_tick_floor(sample: u64, bpm: f64, sample_rate: u32) -> u64 {
    if sample_rate == 0 {
        return 0;
    }
    let bpm = clamp_bpm(bpm);
    let ticks = (sample as f64) * bpm * f64::from(PPQ) / (f64::from(sample_rate) * 60.0);
    if ticks <= 0.0 || !ticks.is_finite() {
        0
    } else {
        ticks.floor() as u64
    }
}

/// Converts an integer sample position to fractional quarter-note beats.
#[must_use]
pub fn sample_to_beat_f64(sample: u64, bpm: f64, sample_rate: u32) -> f64 {
    let spb = samples_per_beat(bpm, sample_rate);
    if spb <= 0.0 {
        0.0
    } else {
        (sample as f64) / spb
    }
}

/// Converts a PPQ tick to 1-based bar/beat and 0-based sub-beat tick.
#[must_use]
pub fn tick_to_musical_position(tick: u64, sig: TimeSignature) -> MusicalPosition {
    let ticks_per_beat = sig.ticks_per_beat().max(1);
    let ticks_per_bar = sig.ticks_per_bar().max(1);

    let bar_index = tick / ticks_per_bar;
    let tick_in_bar = tick % ticks_per_bar;
    let beat_index = tick_in_bar / ticks_per_beat;
    let sub_tick = tick_in_bar % ticks_per_beat;

    MusicalPosition {
        bar: (bar_index as u32).saturating_add(1),
        beat: (beat_index as u32).saturating_add(1),
        tick: sub_tick as u32,
    }
}

/// Converts a sample position directly to a 1-based [`MusicalPosition`].
#[must_use]
pub fn sample_to_musical_position(
    sample: u64,
    bpm: f64,
    sample_rate: u32,
    sig: TimeSignature,
) -> MusicalPosition {
    let tick = sample_to_tick_floor(sample, bpm, sample_rate);
    tick_to_musical_position(tick, sig)
}

/// Wraps `tick` into `[loop_start_tick, loop_end_tick)` when the range is valid.
#[must_use]
pub fn wrap_tick_in_loop(tick: u64, loop_start_tick: u64, loop_end_tick: u64) -> u64 {
    if loop_end_tick <= loop_start_tick || tick < loop_start_tick {
        return tick;
    }
    let len = loop_end_tick - loop_start_tick;
    loop_start_tick + ((tick - loop_start_tick) % len)
}

/// Wraps `sample` into `[loop_start_sample, loop_end_sample)` when the range is valid.
#[must_use]
pub fn wrap_sample_in_loop(sample: u64, loop_start_sample: u64, loop_end_sample: u64) -> u64 {
    if loop_end_sample <= loop_start_sample || sample < loop_start_sample {
        return sample;
    }
    let len = loop_end_sample - loop_start_sample;
    loop_start_sample + ((sample - loop_start_sample) % len)
}

/// One contiguous sample segment produced when splitting an audio buffer across a loop boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentStep {
    /// Song sample index at the beginning of this segment.
    pub seg_start_sample: u64,
    /// Number of contiguous frames to render before either buffer end or loop wrap.
    pub frames: u64,
    /// Transport sample cursor after this segment finishes (already wrapped if `hit_loop_end`).
    pub next_cursor_sample: u64,
    /// True when this segment ends exactly at `loop_end_sample` and wraps to `loop_start_sample`.
    pub hit_loop_end: bool,
}

/// Computes the next contiguous segment of `remaining_frames` starting from `cursor_sample`.
///
/// Repeatedly calling this with `cursor_sample = step.next_cursor_sample` and
/// `remaining_frames -= step.frames` splits any audio callback buffer across zero, one, or
/// multiple loop boundaries without allocating memory.
#[must_use]
pub fn next_loop_segment(
    cursor_sample: u64,
    remaining_frames: u64,
    loop_start_sample: u64,
    loop_end_sample: u64,
    loop_enabled: bool,
) -> SegmentStep {
    if remaining_frames == 0 {
        return SegmentStep {
            seg_start_sample: cursor_sample,
            frames: 0,
            next_cursor_sample: cursor_sample,
            hit_loop_end: false,
        };
    }

    if !loop_enabled || loop_end_sample <= loop_start_sample {
        return SegmentStep {
            seg_start_sample: cursor_sample,
            frames: remaining_frames,
            next_cursor_sample: cursor_sample.saturating_add(remaining_frames),
            hit_loop_end: false,
        };
    }

    let effective_cursor = if cursor_sample >= loop_end_sample {
        wrap_sample_in_loop(cursor_sample, loop_start_sample, loop_end_sample)
    } else {
        cursor_sample
    };

    let until_loop_end = loop_end_sample - effective_cursor;
    if remaining_frames < until_loop_end {
        SegmentStep {
            seg_start_sample: effective_cursor,
            frames: remaining_frames,
            next_cursor_sample: effective_cursor + remaining_frames,
            hit_loop_end: false,
        }
    } else {
        SegmentStep {
            seg_start_sample: effective_cursor,
            frames: until_loop_end,
            next_cursor_sample: loop_start_sample,
            hit_loop_end: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_sample_round_trip_at_standard_rates() {
        // 120 BPM at 48 kHz = 24,000 samples/beat = 25 samples/tick (exact).
        assert_eq!(samples_per_beat(120.0, 48_000), 24_000.0);
        assert_eq!(samples_per_tick(120.0, 48_000), 25.0);
        assert_eq!(tick_to_sample(0, 120.0, 48_000), 0);
        assert_eq!(tick_to_sample(u64::from(PPQ), 120.0, 48_000), 24_000);
        assert_eq!(
            tick_to_sample(4 * 4 * u64::from(PPQ), 120.0, 48_000),
            384_000
        );
        assert_eq!(sample_to_tick(384_000, 120.0, 48_000), 15_360);

        // Non-integer samples/tick round-trip (123 BPM at 44.1 kHz).
        for tick in [0_u64, 120, 480, 960, 3_840, 15_360] {
            let sample = tick_to_sample(tick, 123.0, 44_100);
            assert_eq!(sample_to_tick(sample, 123.0, 44_100), tick);
        }
    }

    #[test]
    fn guards_zero_sample_rate_and_extreme_bpm() {
        assert_eq!(tick_to_sample(960, 120.0, 0), 0);
        assert_eq!(sample_to_tick(48_000, 120.0, 0), 0);
        assert_eq!(sample_to_beat_f64(48_000, 120.0, 0), 0.0);
        assert_eq!(clamp_bpm(f64::NAN), DEFAULT_BPM);
        assert_eq!(clamp_bpm(f64::INFINITY), DEFAULT_BPM);
        assert_eq!(clamp_bpm(5.0), MIN_BPM);
        assert_eq!(clamp_bpm(999.0), MAX_BPM);
    }

    #[test]
    fn musical_position_formatting_and_boundaries() {
        let sig = TimeSignature::FOUR_FOUR;
        assert_eq!(sig.ticks_per_beat(), 960);
        assert_eq!(sig.ticks_per_bar(), 3_840);

        assert_eq!(
            tick_to_musical_position(0, sig),
            MusicalPosition {
                bar: 1,
                beat: 1,
                tick: 0
            }
        );
        assert_eq!(
            tick_to_musical_position(960, sig),
            MusicalPosition {
                bar: 1,
                beat: 2,
                tick: 0
            }
        );
        assert_eq!(
            tick_to_musical_position(3_840, sig),
            MusicalPosition {
                bar: 2,
                beat: 1,
                tick: 0
            }
        );
        assert_eq!(
            tick_to_musical_position(15_359, sig),
            MusicalPosition {
                bar: 4,
                beat: 4,
                tick: 959
            }
        );
        assert_eq!(
            tick_to_musical_position(15_359, sig).to_string(),
            "04:4:959"
        );
    }

    #[test]
    fn loop_wrapping_edge_cases() {
        assert_eq!(wrap_sample_in_loop(0, 0, 384_000), 0);
        assert_eq!(wrap_sample_in_loop(383_999, 0, 384_000), 383_999);
        assert_eq!(wrap_sample_in_loop(384_000, 0, 384_000), 0);
        assert_eq!(wrap_sample_in_loop(384_512, 0, 384_000), 512);
        assert_eq!(wrap_sample_in_loop(100_000, 10_000, 50_000), 20_000);

        // Pre-loop and degenerate loop range guards.
        assert_eq!(wrap_sample_in_loop(500, 1_000, 2_000), 500);
        assert_eq!(wrap_sample_in_loop(500, 1_000, 1_000), 500);
        assert_eq!(wrap_tick_in_loop(15_360, 0, 15_360), 0);
    }

    #[test]
    fn next_loop_segment_splits_buffer_at_exact_boundary() {
        // Buffer of 512 frames starting 200 frames before loop end (384_000).
        let step1 = next_loop_segment(383_800, 512, 0, 384_000, true);
        assert_eq!(
            step1,
            SegmentStep {
                seg_start_sample: 383_800,
                frames: 200,
                next_cursor_sample: 0,
                hit_loop_end: true,
            }
        );

        let step2 = next_loop_segment(
            step1.next_cursor_sample,
            512 - step1.frames,
            0,
            384_000,
            true,
        );
        assert_eq!(
            step2,
            SegmentStep {
                seg_start_sample: 0,
                frames: 312,
                next_cursor_sample: 312,
                hit_loop_end: false,
            }
        );
    }

    #[test]
    fn next_loop_segment_handles_exact_end_and_multiple_wraps() {
        // Buffer lands directly on loop end.
        let exact = next_loop_segment(383_488, 512, 0, 384_000, true);
        assert_eq!(exact.frames, 512);
        assert!(exact.hit_loop_end);
        assert_eq!(exact.next_cursor_sample, 0);

        // Buffer larger than loop length [100, 200) wraps cleanly multiple times.
        let mut cursor = 150;
        let mut remaining = 260;
        let mut segments = Vec::new();
        while remaining > 0 {
            let step = next_loop_segment(cursor, remaining, 100, 200, true);
            segments.push(step);
            remaining -= step.frames;
            cursor = step.next_cursor_sample;
        }
        assert_eq!(segments.len(), 4);
        assert_eq!(segments[0].frames, 50); // [150, 200)
        assert!(segments[0].hit_loop_end);
        assert_eq!(segments[1].frames, 100); // [100, 200)
        assert!(segments[1].hit_loop_end);
        assert_eq!(segments[2].frames, 100); // [100, 200)
        assert!(segments[2].hit_loop_end);
        assert_eq!(segments[3].frames, 10); // [100, 110)
        assert!(!segments[3].hit_loop_end);
        assert_eq!(cursor, 110);
    }

    #[test]
    fn next_loop_segment_handles_cursor_past_loop_end_and_disabled_loop() {
        let wrapped = next_loop_segment(400_000, 256, 0, 384_000, true);
        assert_eq!(wrapped.seg_start_sample, 16_000);
        assert_eq!(wrapped.frames, 256);
        assert_eq!(wrapped.next_cursor_sample, 16_256);
        assert!(!wrapped.hit_loop_end);

        let linear = next_loop_segment(383_800, 512, 0, 384_000, false);
        assert_eq!(linear.seg_start_sample, 383_800);
        assert_eq!(linear.frames, 512);
        assert_eq!(linear.next_cursor_sample, 384_312);
        assert!(!linear.hit_loop_end);
    }

    #[test]
    fn grid_division_ticks_and_snap_helpers() {
        let sig = TimeSignature::FOUR_FOUR;
        assert_eq!(GridDivision::Bar.ticks(sig), 3_840);
        assert_eq!(GridDivision::Beat.ticks(sig), 960);
        assert_eq!(GridDivision::Eighth.ticks(sig), 480);
        assert_eq!(GridDivision::EighthTriplet.ticks(sig), 320);
        assert_eq!(GridDivision::Sixteenth.ticks(sig), 240);
        assert_eq!(GridDivision::SixteenthTriplet.ticks(sig), 160);
        assert_eq!(GridDivision::ThirtySecond.ticks(sig), 120);
        assert_eq!(GridDivision::Off.ticks(sig), 1);

        // Nearest snap edge cases.
        assert_eq!(snap_tick(0, 240), 0);
        assert_eq!(snap_tick(119, 240), 0);
        assert_eq!(snap_tick(120, 240), 240);
        assert_eq!(snap_tick(239, 240), 240);
        assert_eq!(snap_tick(500, 0), 500);
        assert_eq!(snap_tick(500, 1), 500);

        // Floor snap edge cases.
        assert_eq!(snap_tick_floor(0, 240), 0);
        assert_eq!(snap_tick_floor(239, 240), 0);
        assert_eq!(snap_tick_floor(240, 240), 240);
        assert_eq!(snap_tick_floor(479, 240), 240);
        assert_eq!(snap_tick_floor(479, 0), 479);
    }

    #[test]
    fn triplet_grids_divide_the_beat_by_three_without_swing() {
        let sig = TimeSignature::FOUR_FOUR;
        assert_eq!(GridDivision::EighthTriplet.ticks(sig), 320);
        assert_eq!(GridDivision::SixteenthTriplet.ticks(sig), 160);
        assert_eq!(GridDivision::EighthTriplet.label(), "1/8T");
        assert_eq!(GridDivision::SixteenthTriplet.label(), "1/16T");
        assert!(GridDivision::EighthTriplet.is_triplet());
        assert!(GridDivision::SixteenthTriplet.is_triplet());
        assert!(!GridDivision::Eighth.is_triplet());
        assert!(!GridDivision::Off.is_triplet());
        // Three triplet steps fit exactly in one beat.
        assert_eq!(
            3 * GridDivision::EighthTriplet.ticks(sig),
            sig.ticks_per_beat()
        );
        assert_eq!(
            6 * GridDivision::SixteenthTriplet.ticks(sig),
            sig.ticks_per_beat()
        );
    }

    #[test]
    fn swing_snap_matches_straight_snap_at_zero_and_triplets_at_full() {
        for tick in (0_u64..2_000).step_by(37) {
            assert_eq!(snap_tick_with_swing(tick, 240, 0.0), snap_tick(tick, 240));
            assert_eq!(snap_tick_with_swing(tick, 240, -1.0), snap_tick(tick, 240));
            assert_eq!(snap_tick_with_swing(tick, 1, 1.0), tick);
        }
        // Step 240 (1/16), swing 1.0: odd slots land on the triplet position.
        assert_eq!(snap_tick_with_swing(0, 240, 1.0), 0);
        assert_eq!(snap_tick_with_swing(240, 240, 1.0), 320);
        assert_eq!(snap_tick_with_swing(480, 240, 1.0), 480);
        assert_eq!(snap_tick_with_swing(720, 240, 1.0), 800);
        assert_eq!(snap_tick_with_swing(960, 240, 1.0), 960);
        // Half swing delays odd slots by half of step/3 = 40 ticks.
        assert_eq!(snap_tick_with_swing(240, 240, 0.5), 280);
        // Swing above 1.0 clamps to full swing.
        assert_eq!(snap_tick_with_swing(240, 240, 9.0), 320);
    }

    #[test]
    fn swing_snap_is_monotonic_and_overflow_safe() {
        let mut previous = 0;
        for tick in 0_u64..5_000 {
            let snapped = snap_tick_with_swing(tick, 240, 0.75);
            assert!(snapped >= previous, "not monotonic at {tick}");
            previous = snapped;
        }
        // Near the top of the tick range (and with a huge step) nothing wraps.
        let _ = snap_tick_with_swing(u64::MAX, 240, 1.0);
        let _ = snap_tick_with_swing(u64::MAX - 10, 240, 0.5);
        let _ = snap_tick_with_swing(u64::MAX, u64::MAX, 1.0);
        let _ = snap_tick_with_swing(123, u64::MAX, 0.5);
    }
}
````

### FILE `crates/daw-core/src/midi.rs` (858 lines, 32.5 KB)

````rust
//! Standard MIDI File (`.mid`) import and export using `midly`.

use core::fmt;
use std::collections::{HashMap, VecDeque};
use std::path::Path;

use midly::num::{u4, u7, u15, u24, u28};
use midly::{Format, Header, MetaMessage, MidiMessage, Smf, Timing, TrackEvent, TrackEventKind};

use crate::model::{ClapPluginConfig, MidiControlKind, MidiControlPoint, MidiNote, Project, Track};
use crate::tempo::{TempoPoint, normalize_tempo_points};
use crate::time::{DEFAULT_BPM, PPQ, TimeSignature, clamp_bpm};

/// A parsed MIDI track ready to import into a [`Project`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedMidiTrack {
    pub name: String,
    pub notes: Vec<MidiNote>,
    pub control_events: Vec<MidiControlPoint>,
    pub length_ticks: u64,
}

/// Parsed contents of a Standard MIDI File rescaled to OverDAW's `960` PPQ.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedMidi {
    pub bpm: Option<f64>,
    pub tempo_points: Vec<TempoPoint>,
    /// First time-signature meta event, when present.
    pub time_signature: Option<TimeSignature>,
    pub tracks: Vec<ImportedMidiTrack>,
}

/// Errors encountered while reading, parsing, or writing `.mid` files.
#[derive(Debug)]
pub enum MidiFileError {
    Io(std::io::Error),
    Parse(midly::Error),
    UnsupportedTimecodeTiming,
}

impl fmt::Display for MidiFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "MIDI file I/O error: {err}"),
            Self::Parse(err) => write!(f, "invalid Standard MIDI File: {err}"),
            Self::UnsupportedTimecodeTiming => {
                write!(
                    f,
                    "SMPTE timecode MIDI timing is unsupported (requires PPQ metrical)"
                )
            }
        }
    }
}

impl std::error::Error for MidiFileError {}

impl From<std::io::Error> for MidiFileError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<midly::Error> for MidiFileError {
    fn from(value: midly::Error) -> Self {
        Self::Parse(value)
    }
}

/// Parses raw `.mid` bytes (SMF Format 0 or 1, Metrical PPQ) and rescales ticks to `PPQ = 960`.
pub fn import_midi_bytes(bytes: &[u8]) -> Result<ImportedMidi, MidiFileError> {
    let smf = Smf::parse(bytes)?;
    let source_ppq = match smf.header.timing {
        Timing::Metrical(tpqn) => u64::from(tpqn.as_int()).max(1),
        Timing::Timecode(_, _) => return Err(MidiFileError::UnsupportedTimecodeTiming),
    };

    let mut bpm: Option<f64> = None;
    let mut tempo_points = Vec::new();
    let mut time_signature: Option<TimeSignature> = None;
    let mut tracks = Vec::new();
    let mut temp_note_id = 1_u64;

    for (track_idx, raw_track) in smf.tracks.iter().enumerate() {
        let mut abs_src_tick = 0_u64;
        let mut track_name: Option<String> = None;
        let mut open_notes: HashMap<(u8, u8), VecDeque<(u64, u8)>> = HashMap::new();
        let mut notes = Vec::new();
        let mut control_events = Vec::new();
        // Parallel channel tags (aligned with the pushes above) so a
        // multi-channel Format 0 track can split per channel afterwards.
        let mut note_channels: Vec<u8> = Vec::new();
        let mut control_channels: Vec<u8> = Vec::new();
        let mut channel_has_events = [false; 16];

        for ev in raw_track {
            abs_src_tick = abs_src_tick.saturating_add(u64::from(ev.delta.as_int()));
            let tick = rescale_tick(abs_src_tick, source_ppq);

            match ev.kind {
                TrackEventKind::Meta(MetaMessage::Tempo(us_per_beat)) => {
                    let us = us_per_beat.as_int();
                    if us > 0 {
                        let tempo = clamp_bpm(60_000_000.0 / f64::from(us));
                        if tick == 0 {
                            bpm = Some(tempo);
                        } else {
                            tempo_points.push(TempoPoint { tick, bpm: tempo });
                        }
                    }
                }
                TrackEventKind::Meta(MetaMessage::TimeSignature(
                    numerator,
                    denominator_pow,
                    _,
                    _,
                )) => {
                    if time_signature.is_none() {
                        let numerator = numerator.clamp(1, 32);
                        let denominator = 1_u8 << denominator_pow.min(5);
                        time_signature = Some(TimeSignature {
                            numerator,
                            denominator,
                        });
                    }
                }
                TrackEventKind::Meta(MetaMessage::TrackName(name_bytes)) => {
                    let decoded = String::from_utf8_lossy(name_bytes).trim().to_owned();
                    if !decoded.is_empty() {
                        track_name = Some(decoded);
                    }
                }
                TrackEventKind::Midi { channel, message } => {
                    let ch = channel.as_int();
                    match message {
                        MidiMessage::NoteOn { key, vel } if vel.as_int() > 0 => {
                            if let Some(slot) = channel_has_events.get_mut(usize::from(ch)) {
                                *slot = true;
                            }
                            open_notes
                                .entry((ch, key.as_int()))
                                .or_default()
                                .push_back((tick, vel.as_int()));
                        }
                        MidiMessage::NoteOn { key, .. } | MidiMessage::NoteOff { key, .. } => {
                            if let Some((start_tick, velocity)) = open_notes
                                .get_mut(&(ch, key.as_int()))
                                .and_then(VecDeque::pop_front)
                            {
                                let duration = tick.saturating_sub(start_tick).max(1);
                                notes.push(MidiNote {
                                    id: temp_note_id,
                                    pitch: key.as_int(),
                                    velocity: velocity.clamp(1, 127),
                                    start_tick,
                                    duration_ticks: duration,
                                });
                                note_channels.push(ch);
                                temp_note_id += 1;
                            }
                        }
                        MidiMessage::Controller { controller, value } => {
                            let cc = controller.as_int();
                            // Retain expressive CCs; drop channel-mode messages (120+).
                            if cc <= 119 {
                                if let Some(slot) = channel_has_events.get_mut(usize::from(ch)) {
                                    *slot = true;
                                }
                                control_events.push(MidiControlPoint {
                                    id: temp_note_id,
                                    tick,
                                    kind: MidiControlKind::ControlChange(cc),
                                    value: i16::from(value.as_int()),
                                });
                                control_channels.push(ch);
                                temp_note_id += 1;
                            }
                        }
                        MidiMessage::PitchBend { bend } => {
                            let bend = bend.as_int().clamp(-8192, 8191);
                            if let Some(slot) = channel_has_events.get_mut(usize::from(ch)) {
                                *slot = true;
                            }
                            control_events.push(MidiControlPoint {
                                id: temp_note_id,
                                tick,
                                kind: MidiControlKind::PitchBend,
                                value: bend,
                            });
                            control_channels.push(ch);
                            temp_note_id += 1;
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }

        // Close any notes left open at end of track.
        let track_end_tick = rescale_tick(abs_src_tick, source_ppq);
        for ((ch, pitch), mut queue) in open_notes {
            while let Some((start_tick, velocity)) = queue.pop_front() {
                let duration = track_end_tick.saturating_sub(start_tick).max(1);
                notes.push(MidiNote {
                    id: temp_note_id,
                    pitch,
                    velocity: velocity.clamp(1, 127),
                    start_tick,
                    duration_ticks: duration,
                });
                note_channels.push(ch);
                temp_note_id += 1;
            }
        }

        // Format 0 packs every channel into one track: split per channel
        // (when more than one carries events) so each keeps independent
        // notes and bend/sustain controllers.
        let split_channels = smf.header.format == Format::SingleTrack
            && channel_has_events.iter().filter(|&&b| b).count() > 1;
        if split_channels {
            let mut note_pairs: Vec<(u8, MidiNote)> =
                note_channels.into_iter().zip(notes).collect();
            note_pairs.sort_by_key(|(_, n)| (n.start_tick, n.pitch));
            let mut control_pairs: Vec<(u8, MidiControlPoint)> =
                control_channels.into_iter().zip(control_events).collect();
            control_pairs.sort_by_key(|(_, p)| (p.tick, p.kind.order_key()));
            let base_name = track_name.unwrap_or_else(|| format!("MIDI Track {}", track_idx + 1));
            for ch in 0_u8..16 {
                if !channel_has_events[usize::from(ch)] {
                    continue;
                }
                let ch_notes: Vec<MidiNote> = note_pairs
                    .iter()
                    .filter(|(c, _)| *c == ch)
                    .map(|(_, n)| *n)
                    .collect();
                let ch_controls: Vec<MidiControlPoint> = control_pairs
                    .iter()
                    .filter(|(c, _)| *c == ch)
                    .map(|(_, p)| *p)
                    .collect();
                if ch_notes.is_empty() && ch_controls.is_empty() {
                    continue;
                }
                let max_note_end = ch_notes.iter().map(|n| n.end_tick()).max().unwrap_or(0);
                let max_control_end = ch_controls
                    .iter()
                    .map(|p| p.tick.saturating_add(1))
                    .max()
                    .unwrap_or(0);
                tracks.push(ImportedMidiTrack {
                    name: format!("{base_name} Ch{}", ch + 1),
                    notes: ch_notes,
                    control_events: ch_controls,
                    length_ticks: track_end_tick.max(max_note_end).max(max_control_end).max(1),
                });
            }
        } else if !notes.is_empty() || !control_events.is_empty() {
            notes.sort_by_key(|n| (n.start_tick, n.pitch));
            control_events.sort_by_key(|p| (p.tick, p.kind.order_key()));
            let max_note_end = notes.iter().map(|n| n.end_tick()).max().unwrap_or(0);
            let max_control_end = control_events
                .iter()
                .map(|p| p.tick.saturating_add(1))
                .max()
                .unwrap_or(0);
            let length_ticks = track_end_tick.max(max_note_end).max(max_control_end).max(1);
            tracks.push(ImportedMidiTrack {
                name: track_name.unwrap_or_else(|| format!("MIDI Track {}", track_idx + 1)),
                notes,
                control_events,
                length_ticks,
            });
        }
    }

    normalize_tempo_points(&mut tempo_points);
    if bpm.is_none() && !tempo_points.is_empty() {
        bpm = Some(DEFAULT_BPM);
    }
    Ok(ImportedMidi {
        bpm,
        tempo_points,
        time_signature,
        tracks,
    })
}

/// Reads and parses a `.mid` file from disk.
pub fn import_midi_file(path: &Path) -> Result<ImportedMidi, MidiFileError> {
    let bytes = std::fs::read(path)?;
    import_midi_bytes(&bytes)
}

/// Serializes `project` into an SMF Format 1 byte vector at `PPQ = 960`.
pub fn export_project_to_midi_bytes(project: &Project) -> Result<Vec<u8>, MidiFileError> {
    let header = Header::new(Format::Parallel, Timing::Metrical(u15::new(PPQ as u16)));
    let mut smf = Smf::new(header);

    // Track 0: Conductor track carrying Tempo and Time Signature.
    let bpm = clamp_bpm(project.transport.bpm);
    let us_per_beat = (60_000_000.0 / bpm).round().clamp(1.0, 16_777_215.0) as u32;
    let sig = project.transport.time_signature;
    let denom_pow = (sig.denominator.max(1).trailing_zeros() as u8).min(7);

    let mut conductor_track = vec![
        TrackEvent {
            delta: u28::new(0),
            kind: TrackEventKind::Meta(MetaMessage::Tempo(u24::new(us_per_beat))),
        },
        TrackEvent {
            delta: u28::new(0),
            kind: TrackEventKind::Meta(MetaMessage::TimeSignature(
                sig.numerator.max(1),
                denom_pow,
                24,
                8,
            )),
        },
    ];
    let mut last_tick = 0;
    let mut points = project.tempo_points.clone();
    normalize_tempo_points(&mut points);
    for point in points {
        let delta = point.tick.saturating_sub(last_tick);
        let us_per_beat = (60_000_000.0 / point.bpm).round() as u32;
        conductor_track.push(TrackEvent {
            delta: u28::new(delta.min(0x0fff_ffff) as u32),
            kind: TrackEventKind::Meta(MetaMessage::Tempo(u24::new(us_per_beat))),
        });
        last_tick = point.tick;
    }
    conductor_track.push(TrackEvent {
        delta: u28::new(0),
        kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
    });
    smf.tracks.push(conductor_track);

    // Track 1..N: one MIDI track per MIDI-bearing OverDAW track. Group
    // and return buses carry no notes of their own, so they get no SMF
    // track and consume no channel. Channel assignment: drum tracks
    // export on GM drum channel 10 (index 9); an explicit non-default
    // `midi_output_channel` wins; other melodic tracks auto-assign
    // round-robin skipping channel 10, so no melodic track lands on the
    // drum channel by position alone.
    fn track_is_drum(track: &Track) -> bool {
        let is_drum_plugin = |cfg: &ClapPluginConfig| {
            cfg.plugin_id == "org.overdaw.drum-rack"
                || cfg.plugin_id == "org.overdaw.drums"
                || (cfg.plugin_id == "org.overdaw.gm-player" && gm_blob_is_drum(&cfg.state_blob))
        };
        track.clap_instrument.as_ref().is_some_and(is_drum_plugin)
    }
    fn gm_blob_is_drum(blob: &[u8]) -> bool {
        if blob.len() < 8 || &blob[..4] != b"ODP1" {
            return false;
        }
        let count = u32::from_le_bytes(blob[4..8].try_into().unwrap_or_default()) as usize;
        let mut pos = 8;
        for _ in 0..count {
            let Some(id) = blob
                .get(pos..pos + 4)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap_or_default()))
            else {
                break;
            };
            let value = blob
                .get(pos + 4..pos + 12)
                .map(|b| f64::from_le_bytes(b.try_into().unwrap_or_default()))
                .unwrap_or(0.0);
            if id == 1 {
                return value >= 0.5;
            }
            pos += 12;
        }
        false
    }
    let melodic_channels: Vec<u8> = (0..16_u8).filter(|channel| *channel != 9).collect();
    let mut next_melodic = 0_usize;
    for track in project.tracks.iter() {
        if track.is_group() || track.is_return() {
            continue;
        }
        let channel_index = if track_is_drum(track) {
            if track.midi_output_channel != 0 {
                track.midi_output_channel
            } else {
                9
            }
        } else if track.midi_output_channel != 0 {
            track.midi_output_channel
        } else {
            let assigned = melodic_channels[next_melodic % melodic_channels.len()];
            next_melodic += 1;
            assigned
        };
        let midi_channel = u4::new(channel_index.min(15));
        #[derive(Clone, Copy)]
        enum ExportEvent {
            NoteOn { pitch: u8, vel: u8 },
            NoteOff { pitch: u8 },
            Control { kind: MidiControlKind, value: i16 },
        }
        // (tick, order, event): controllers first at a tick (sustain down /
        // bend before the note it shapes), then NoteOff, then NoteOn.
        let mut events: Vec<(u64, u8, ExportEvent)> = Vec::new();

        for clip in &track.clips {
            if clip.length_ticks == 0 || clip.muted {
                continue;
            }
            for (point, local) in clip.effective_control_occurrences() {
                if point.kind.is_persistable() {
                    events.push((
                        clip.start_tick.saturating_add(local),
                        0,
                        ExportEvent::Control {
                            kind: point.kind,
                            value: point.kind.clamp_value(point.value),
                        },
                    ));
                }
            }
            for (note, occ_start, occ_end) in clip.effective_note_occurrences() {
                let start = clip.start_tick.saturating_add(occ_start);
                let end = clip.start_tick.saturating_add(occ_end);
                if end <= start {
                    continue;
                }
                let pitch = note.pitch.min(127);
                let vel = note.velocity.clamp(1, 127);
                events.push((start, 2, ExportEvent::NoteOn { pitch, vel }));
                events.push((end, 1, ExportEvent::NoteOff { pitch }));
            }
        }

        events.sort_by_key(|&(tick, order, _)| (tick, order));

        let mut midi_track = Vec::with_capacity(events.len() + 2);
        midi_track.push(TrackEvent {
            delta: u28::new(0),
            kind: TrackEventKind::Meta(MetaMessage::TrackName(track.name.as_bytes())),
        });

        let mut prev_tick = 0_u64;
        for (tick, _order, event) in events {
            let delta_ticks = tick
                .saturating_sub(prev_tick)
                .min(u64::from(u28::max_value().as_int()));
            prev_tick = tick;
            let message = match event {
                ExportEvent::NoteOn { pitch, vel } => MidiMessage::NoteOn {
                    key: u7::new(pitch),
                    vel: u7::new(vel),
                },
                ExportEvent::NoteOff { pitch } => MidiMessage::NoteOff {
                    key: u7::new(pitch),
                    vel: u7::new(0),
                },
                ExportEvent::Control {
                    kind: MidiControlKind::ControlChange(cc),
                    value,
                } => MidiMessage::Controller {
                    controller: u7::new(cc.min(127)),
                    value: u7::new(value.clamp(0, 127) as u8),
                },
                ExportEvent::Control {
                    kind: MidiControlKind::PitchBend,
                    value,
                } => MidiMessage::PitchBend {
                    bend: midly::PitchBend::from_int(value.clamp(-8192, 8191)),
                },
            };
            midi_track.push(TrackEvent {
                delta: u28::new(delta_ticks as u32),
                kind: TrackEventKind::Midi {
                    channel: midi_channel,
                    message,
                },
            });
        }

        midi_track.push(TrackEvent {
            delta: u28::new(0),
            kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
        });

        smf.tracks.push(midi_track);
    }

    let mut out = Vec::new();
    smf.write_std(&mut out)?;
    Ok(out)
}

/// Exports `project` to a Standard MIDI File on disk.
pub fn export_project_to_midi_file(project: &Project, path: &Path) -> Result<(), MidiFileError> {
    let bytes = export_project_to_midi_bytes(project)?;
    crate::file_io::write_atomically(path, &bytes, true)?;
    Ok(())
}

fn rescale_tick(src_tick: u64, src_ppq: u64) -> u64 {
    if src_ppq == u64::from(PPQ) {
        return src_tick;
    }
    ((src_tick as f64) * f64::from(PPQ) / (src_ppq as f64)).round() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn midi_export_and_import_round_trip_preserves_bpm_tracks_and_notes() {
        let mut project = Project::demo_4bar();
        project.transport.bpm = 136.0;
        project.tempo_points = vec![
            TempoPoint {
                tick: 3_840,
                bpm: 125.0,
            },
            TempoPoint {
                tick: 7_680,
                bpm: 150.0,
            },
        ];
        let t2 = project.add_track("Counter Melody").unwrap();
        let c2 = project.add_clip(t2, "Melody", 960, 3_840).unwrap();
        project.add_note(t2, c2, 72, 112, 0, 480).unwrap();
        project.add_note(t2, c2, 76, 98, 480, 960).unwrap();

        let bytes = export_project_to_midi_bytes(&project).expect("export MIDI");
        let imported = import_midi_bytes(&bytes).expect("import MIDI");

        let imported_bpm = imported.bpm.expect("tempo extracted");
        assert!((imported_bpm - 136.0).abs() < 0.05, "bpm={imported_bpm}");
        assert_eq!(imported.tempo_points, project.tempo_points);
        assert_eq!(imported.tracks.len(), 2);
        assert_eq!(imported.tracks[0].name, "Lead Synth");
        assert_eq!(imported.tracks[1].name, "Counter Melody");
        assert_eq!(
            imported.tracks[0].notes.len(),
            project.tracks[0].clips[0].notes.len()
        );
        assert_eq!(imported.tracks[1].notes.len(), 2);
        assert_eq!(imported.tracks[1].notes[0].pitch, 72);
        assert_eq!(imported.tracks[1].notes[0].velocity, 112);
        assert_eq!(imported.tracks[1].notes[0].start_tick, 960);
        assert_eq!(imported.tracks[1].notes[0].duration_ticks, 480);
    }

    #[test]
    fn midi_export_skips_muted_clips() {
        let mut project = Project::demo_4bar();
        for track in &mut project.tracks {
            for clip in &mut track.clips {
                clip.muted = true;
            }
        }
        let bytes = export_project_to_midi_bytes(&project).expect("export MIDI");
        let imported = import_midi_bytes(&bytes).expect("import MIDI");
        let total_notes: usize = imported.tracks.iter().map(|t| t.notes.len()).sum();
        assert_eq!(total_notes, 0, "muted clips export no note events");
    }

    #[test]
    fn midi_export_tiles_looped_clips() {
        let mut project = Project::demo_4bar();
        for track in &mut project.tracks {
            track.clips.clear();
        }
        let track_id = project.tracks[0].id;
        let clip_id = project.add_clip(track_id, "Loop", 0, 3_840).unwrap();
        project
            .add_note(track_id, clip_id, 60, 100, 0, 480)
            .unwrap();
        {
            let clip = project.clip_mut(track_id, clip_id).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(960);
        }
        let bytes = export_project_to_midi_bytes(&project).expect("export MIDI");
        let imported = import_midi_bytes(&bytes).expect("import MIDI");
        let starts: Vec<u64> = imported.tracks[0]
            .notes
            .iter()
            .map(|note| note.start_tick)
            .collect();
        assert_eq!(
            starts,
            vec![0, 960, 1920, 2880],
            "four repetitions exported"
        );
    }

    #[test]
    fn midi_import_rescales_480_ppq_to_960_ppq_accurately() {
        let header = Header::new(Format::SingleTrack, Timing::Metrical(u15::new(480)));
        let mut smf = Smf::new(header);
        smf.tracks.push(vec![
            TrackEvent {
                delta: u28::new(0),
                kind: TrackEventKind::Meta(MetaMessage::TrackName(b"480 PPQ Track")),
            },
            TrackEvent {
                delta: u28::new(240), // half-beat at 480 PPQ -> 480 ticks at 960 PPQ
                kind: TrackEventKind::Midi {
                    channel: u4::new(0),
                    message: MidiMessage::NoteOn {
                        key: u7::new(64),
                        vel: u7::new(90),
                    },
                },
            },
            TrackEvent {
                delta: u28::new(480), // 1 beat duration at 480 PPQ -> 960 ticks at 960 PPQ
                kind: TrackEventKind::Midi {
                    channel: u4::new(0),
                    message: MidiMessage::NoteOn {
                        key: u7::new(64),
                        vel: u7::new(0), // running-status NoteOff convention
                    },
                },
            },
            TrackEvent {
                delta: u28::new(0),
                kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
            },
        ]);

        let mut bytes = Vec::new();
        smf.write_std(&mut bytes).unwrap();
        let imported = import_midi_bytes(&bytes).unwrap();
        assert_eq!(imported.tracks.len(), 1);
        assert_eq!(imported.tracks[0].name, "480 PPQ Track");
        let n = &imported.tracks[0].notes[0];
        assert_eq!(n.pitch, 64);
        assert_eq!(n.velocity, 90);
        assert_eq!(n.start_tick, 480);
        assert_eq!(n.duration_ticks, 960);
    }

    #[test]
    fn format0_two_channels_split_and_time_signature_parsed() {
        let header = Header::new(Format::SingleTrack, Timing::Metrical(u15::new(480)));
        let mut smf = Smf::new(header);
        let ev = |delta: u32, channel: u8, message: MidiMessage| TrackEvent {
            delta: u28::new(delta),
            kind: TrackEventKind::Midi {
                channel: u4::new(channel),
                message,
            },
        };
        smf.tracks.push(vec![
            TrackEvent {
                delta: u28::new(0),
                kind: TrackEventKind::Meta(MetaMessage::TimeSignature(3, 2, 24, 8)), // 2^2=4
            },
            ev(
                0,
                0,
                MidiMessage::NoteOn {
                    key: u7::new(60),
                    vel: u7::new(100),
                },
            ),
            ev(
                0,
                0,
                MidiMessage::Controller {
                    controller: u7::new(64),
                    value: u7::new(127),
                },
            ),
            ev(
                0,
                1,
                MidiMessage::NoteOn {
                    key: u7::new(72),
                    vel: u7::new(90),
                },
            ),
            ev(
                0,
                1,
                MidiMessage::PitchBend {
                    bend: midly::PitchBend::from_int(4096),
                },
            ),
            ev(
                480,
                0,
                MidiMessage::NoteOff {
                    key: u7::new(60),
                    vel: u7::new(0),
                },
            ),
            ev(
                0,
                1,
                MidiMessage::NoteOff {
                    key: u7::new(72),
                    vel: u7::new(0),
                },
            ),
            TrackEvent {
                delta: u28::new(0),
                kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
            },
        ]);
        let mut bytes = Vec::new();
        smf.write_std(&mut bytes).unwrap();
        let imported = import_midi_bytes(&bytes).unwrap();
        assert_eq!(
            imported.time_signature,
            Some(TimeSignature {
                numerator: 3,
                denominator: 4,
            })
        );
        assert_eq!(imported.tracks.len(), 2, "channels split into tracks");
        let ch1 = &imported.tracks[0];
        assert_eq!(ch1.notes.len(), 1);
        assert_eq!(ch1.notes[0].pitch, 60);
        assert!(
            ch1.control_events
                .iter()
                .any(|p| p.kind == MidiControlKind::ControlChange(64) && p.value == 127),
            "channel 1 keeps its sustain pedal"
        );
        assert!(
            ch1.control_events
                .iter()
                .all(|p| p.kind != MidiControlKind::PitchBend),
            "no bend leaks into channel 1"
        );
        let ch2 = &imported.tracks[1];
        assert_eq!(ch2.notes[0].pitch, 72);
        assert!(
            ch2.control_events
                .iter()
                .any(|p| p.kind == MidiControlKind::PitchBend && p.value == 4096),
            "channel 2 keeps its own bend"
        );

        // Applying to an empty project adopts the 3/4 meter.
        let mut project = Project::default();
        for track in &mut project.tracks {
            track.clips.clear();
            track.audio_clips.clear();
            track.frozen = None;
        }
        project.tempo_points.clear();
        project.import_midi(imported);
        assert_eq!(project.transport.time_signature.numerator, 3);
        assert_eq!(project.transport.time_signature.denominator, 4);
    }

    #[test]
    fn midi_round_trip_preserves_sustain_mod_and_pitch_bend() {
        let mut project = Project::demo_4bar();
        let t2 = project.add_track("Expressive").unwrap();
        let c2 = project.add_clip(t2, "Wiggle", 0, 3_840).unwrap();
        project.add_note(t2, c2, 60, 100, 0, 960).unwrap();
        for (kind, tick, value) in [
            (MidiControlKind::ControlChange(64), 0_u64, 127),
            (MidiControlKind::PitchBend, 120, 4096),
            (MidiControlKind::ControlChange(1), 240, 90),
            (MidiControlKind::ControlChange(64), 480, 0),
            (MidiControlKind::PitchBend, 960, -8192),
            (MidiControlKind::ControlChange(11), 1_440, 77),
        ] {
            project
                .add_control_point(t2, c2, kind, tick, value)
                .unwrap();
        }

        let bytes = export_project_to_midi_bytes(&project).expect("export MIDI");
        let imported = import_midi_bytes(&bytes).expect("import MIDI");
        let track = imported
            .tracks
            .iter()
            .find(|t| t.name == "Expressive")
            .expect("expressive track imported");
        let got: Vec<_> = track
            .control_events
            .iter()
            .map(|p| (p.tick, p.kind, p.value))
            .collect();
        assert_eq!(
            got,
            vec![
                (0, MidiControlKind::ControlChange(64), 127),
                (120, MidiControlKind::PitchBend, 4096),
                (240, MidiControlKind::ControlChange(1), 90),
                (480, MidiControlKind::ControlChange(64), 0),
                (960, MidiControlKind::PitchBend, -8192),
                (1_440, MidiControlKind::ControlChange(11), 77),
            ]
        );
        assert_eq!(track.notes.len(), 1);
    }

    #[test]
    fn midi_import_drops_channel_mode_controllers() {
        let header = Header::new(Format::SingleTrack, Timing::Metrical(u15::new(480)));
        let mut smf = Smf::new(header);
        smf.tracks.push(vec![
            TrackEvent {
                delta: u28::new(0),
                kind: TrackEventKind::Midi {
                    channel: u4::new(0),
                    message: MidiMessage::Controller {
                        controller: u7::new(64),
                        value: u7::new(127),
                    },
                },
            },
            TrackEvent {
                delta: u28::new(0),
                kind: TrackEventKind::Midi {
                    channel: u4::new(0),
                    message: MidiMessage::Controller {
                        controller: u7::new(123),
                        value: u7::new(0),
                    },
                },
            },
            TrackEvent {
                delta: u28::new(480),
                kind: TrackEventKind::Midi {
                    channel: u4::new(0),
                    message: MidiMessage::NoteOn {
                        key: u7::new(60),
                        vel: u7::new(90),
                    },
                },
            },
            TrackEvent {
                delta: u28::new(0),
                kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
            },
        ]);
        let mut bytes = Vec::new();
        smf.write_std(&mut bytes).unwrap();
        let imported = import_midi_bytes(&bytes).unwrap();
        assert_eq!(imported.tracks.len(), 1);
        let got: Vec<_> = imported.tracks[0]
            .control_events
            .iter()
            .map(|p| (p.kind, p.value))
            .collect();
        assert_eq!(got, vec![(MidiControlKind::ControlChange(64), 127)]);
    }
}
````

### FILE `crates/daw-core/src/file_io.rs` (396 lines, 15.1 KB)

````rust
//! File operations shared by project saves and offline renders.

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// A file staged in the same directory as its destination. Dropping it cancels the write.
pub struct AtomicFile {
    staging: tempfile::NamedTempFile,
    destination: PathBuf,
}

impl AtomicFile {
    pub fn create(destination: &Path) -> io::Result<Self> {
        let parent = destination
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        Ok(Self {
            staging: tempfile::NamedTempFile::new_in(parent)?,
            destination: destination.to_path_buf(),
        })
    }

    pub fn file_mut(&mut self) -> &mut File {
        self.staging.as_file_mut()
    }

    /// Stages a file for an external tool (e.g. `ffmpeg`) that writes to a
    /// path itself, syncs the result, and publishes it atomically.
    ///
    /// The `NamedTempFile` handle is closed before `write` runs, so the
    /// external tool never races a live handle on the staging path (which
    /// matters on Windows file sharing). RAII still removes the staging
    /// file if `write` fails.
    pub fn commit_external<E>(
        destination: &Path,
        overwrite: bool,
        write: impl FnOnce(&Path) -> Result<(), E>,
    ) -> Result<(), E>
    where
        E: From<io::Error>,
    {
        let parent = destination
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let temp_path = tempfile::NamedTempFile::new_in(parent)?.into_temp_path();
        write(&temp_path)?;
        {
            // Read+write: sync_all on a read-only handle is denied on Windows.
            let staged = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&temp_path)?;
            staged.sync_all()?;
        }
        if overwrite {
            temp_path
                .persist(destination)
                .map_err(|err| E::from(err.error))?;
        } else {
            temp_path
                .persist_noclobber(destination)
                .map_err(|err| E::from(err.error))?;
        }
        sync_parent_dir(destination);
        Ok(())
    }

    pub fn commit(self, overwrite: bool) -> io::Result<()> {
        self.staging.as_file().sync_all()?;
        let destination = self.destination;
        if overwrite {
            self.staging.persist(&destination)?;
        } else {
            self.staging.persist_noclobber(&destination)?;
        }
        sync_parent_dir(&destination);
        Ok(())
    }
}

/// Makes a just-renamed directory entry durable: on POSIX filesystems a
/// rename is only crash-safe once the parent directory itself is synced
/// (otherwise a power loss right after "Saved" can lose the new entry).
/// Best effort — some filesystems refuse directory fsync, and Windows
/// (NTFS journals metadata; directories cannot be opened for sync with
/// std) needs nothing here.
pub fn sync_parent_dir(path: &Path) {
    #[cfg(unix)]
    {
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// First path in `dir` named `file_name`, or `stem (2).ext`, `stem (3).ext`
/// … that does not exist yet. Callers publish with no-clobber semantics
/// (see [`copy_file_unique`]) so a racing writer still cannot be
/// overwritten.
#[must_use]
pub fn unique_destination(dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(file_name);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext = path.extension().and_then(|e| e.to_str());
    (2_u32..)
        .map(|n| match ext {
            Some(ext) => dir.join(format!("{stem} ({n}).{ext}")),
            None => dir.join(format!("{stem} ({n})")),
        })
        .find(|candidate| !candidate.exists())
        .expect("an unused numbered name exists")
}

/// A successful publication, including the outcome of removing the source.
#[derive(Debug)]
pub struct PublishedMove {
    pub path: PathBuf,
    /// If present, the destination was published and the original might
    /// still exist. The caller can retry cleanup without republishing.
    pub source_cleanup_error: Option<io::Error>,
}

/// Moves `source` into `dir` under `file_name` (numbered on collision)
/// without ever replacing an existing file, even against a concurrent
/// writer: the new name is created with a hard link, which fails atomically
/// with `AlreadyExists` when the name is taken (unlike `rename`, which
/// silently replaces on POSIX). On filesystems without hard links it falls
/// back to [`copy_file_unique`]. `source` is removed only after the
/// destination is published and its directory sync attempted. A cleanup
/// failure is returned with the published path so callers use that copy.
pub fn move_file_unique(source: &Path, dir: &Path, file_name: &str) -> io::Result<PublishedMove> {
    move_file_unique_with(
        source,
        dir,
        file_name,
        |from, to| std::fs::hard_link(from, to),
        |path| std::fs::remove_file(path),
    )
}

fn move_file_unique_with(
    source: &Path,
    dir: &Path,
    file_name: &str,
    link: impl Fn(&Path, &Path) -> io::Result<()>,
    remove: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<PublishedMove> {
    std::fs::create_dir_all(dir)?;
    for _ in 0..64 {
        let destination = unique_destination(dir, file_name);
        let published = match link(source, &destination) {
            Ok(()) => {
                sync_parent_dir(&destination);
                destination
            }
            // Someone took the name between the check and the link.
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Err(err),
            Err(_) => copy_file_unique(source, dir, file_name)?,
        };
        let source_cleanup_error = remove(source)
            .err()
            .filter(|err| err.kind() != io::ErrorKind::NotFound);
        if source_cleanup_error.is_none() {
            sync_parent_dir(source);
        }
        return Ok(PublishedMove {
            path: published,
            source_cleanup_error,
        });
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("no free file name for {file_name} in {}", dir.display()),
    ))
}

/// Copies `source` into `dir` under `file_name` (numbered on collision),
/// staged and synced beside the destination and published without ever
/// replacing an existing file. Returns the published path. A failure
/// leaves no partial file behind.
pub fn copy_file_unique(source: &Path, dir: &Path, file_name: &str) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    for _ in 0..16 {
        let destination = unique_destination(dir, file_name);
        let mut staged = AtomicFile::create(&destination)?;
        let mut input = File::open(source)?;
        io::copy(&mut input, staged.file_mut())?;
        match staged.commit(false) {
            Ok(()) => return Ok(destination),
            // Lost a race for that name: pick the next one.
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("no free file name for {file_name} in {}", dir.display()),
    ))
}

pub fn write_atomically(path: &Path, bytes: &[u8], overwrite: bool) -> io::Result<()> {
    let mut output = AtomicFile::create(path)?;
    output.file_mut().write_all(bytes)?;
    output.commit(overwrite)
}

/// Compares existing paths by file identity, including hard links and symlinks.
/// Unrelated files that cannot be stat'ed (missing destination, offline or
/// unreadable referenced media) report "not the same file" instead of
/// failing the caller's save/export.
pub fn paths_refer_to_same_file(a: &Path, b: &Path) -> io::Result<bool> {
    if std::path::absolute(a)? == std::path::absolute(b)? {
        return Ok(true);
    }
    if !a.exists() {
        return Ok(false);
    }
    match same_file::is_same_file(a, b) {
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::PermissionDenied
                    | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staged_write_preserves_destination_until_commit_and_respects_no_clobber() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("project.json");
        std::fs::write(&path, b"existing").unwrap();
        let mut cancelled = AtomicFile::create(&path).unwrap();
        cancelled.file_mut().write_all(b"incomplete").unwrap();
        drop(cancelled);

        let err = write_atomically(&path, b"replacement", false).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), b"existing");
        write_atomically(&path, b"replacement", true).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"replacement");
    }
    #[test]
    fn commit_external_publishes_tool_output_and_respects_no_clobber() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("song.mp3");
        AtomicFile::commit_external(&path, false, |staging| -> io::Result<()> {
            std::fs::write(staging, b"encoded")
        })
        .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"encoded");

        let err = AtomicFile::commit_external(&path, false, |staging| -> io::Result<()> {
            std::fs::write(staging, b"replacement")
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), b"encoded");

        // A failing external write leaves no staging litter behind.
        let err = AtomicFile::commit_external(&path, true, |_staging| -> io::Result<()> {
            Err(io::Error::other("tool failed"))
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Other);
        let leftovers: Vec<_> = std::fs::read_dir(temp.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.path() != path)
            .collect();
        assert!(leftovers.is_empty(), "staging files leaked: {leftovers:?}");
    }
    #[test]
    fn same_file_check_tolerates_missing_other_path() {
        let temp = tempfile::tempdir().unwrap();
        let existing = temp.path().join("song.json");
        std::fs::write(&existing, b"{}").unwrap();
        let missing = temp.path().join("no-such-dir").join("media.wav");
        assert!(
            !paths_refer_to_same_file(&existing, &missing).unwrap(),
            "unrelated missing path must not fail the save/export check"
        );
        assert!(
            !paths_refer_to_same_file(&missing, &existing).unwrap(),
            "not-yet-existing destination is not the same file"
        );
        assert!(paths_refer_to_same_file(&existing, &existing).unwrap());
    }

    #[test]
    fn move_file_unique_never_overwrites_and_removes_the_source_last() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("out");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Take.wav"), b"earlier").unwrap();
        let source = temp.path().join("Take.wav");
        std::fs::write(&source, b"new").unwrap();
        let moved = move_file_unique(&source, &dir, "Take.wav").unwrap();
        assert!(moved.source_cleanup_error.is_none());
        let moved = moved.path;
        assert_eq!(moved, dir.join("Take (2).wav"));
        assert_eq!(std::fs::read(&moved).unwrap(), b"new");
        assert_eq!(std::fs::read(dir.join("Take.wav")).unwrap(), b"earlier");
        assert!(!source.exists());
        // A vanished source is an error, never an empty publication.
        assert!(move_file_unique(&source, &dir, "Take.wav").is_err());
        // Many movers racing for one name: every file lands, none lost.
        let sources: Vec<PathBuf> = (0..16)
            .map(|i| {
                let path = temp.path().join(format!("src{i}.wav"));
                std::fs::write(&path, format!("{i}")).unwrap();
                path
            })
            .collect();
        let handles: Vec<_> = sources
            .into_iter()
            .map(|src| {
                let dir = dir.clone();
                std::thread::spawn(move || move_file_unique(&src, &dir, "Race.wav").unwrap())
            })
            .collect();
        let mut contents: Vec<String> = handles
            .into_iter()
            .map(|h| std::fs::read_to_string(h.join().unwrap().path).unwrap())
            .collect();
        contents.sort_by_key(|c| c.parse::<u32>().unwrap());
        assert_eq!(contents, (0..16).map(|i| i.to_string()).collect::<Vec<_>>());
    }

    #[test]
    fn move_reports_publication_even_when_source_removal_fails() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source.wav");
        std::fs::write(&source, b"recording").unwrap();
        let result = move_file_unique_with(
            &source,
            &temp.path().join("other"),
            "Take.wav",
            |_, _| Err(io::ErrorKind::CrossesDevices.into()),
            |_| Err(io::ErrorKind::PermissionDenied.into()),
        )
        .unwrap();
        assert_eq!(
            result.source_cleanup_error.unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(std::fs::read(&result.path).unwrap(), b"recording");
        assert_eq!(std::fs::read(&source).unwrap(), b"recording");
    }

    #[test]
    fn copy_file_unique_numbers_collisions_and_never_overwrites() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("src.wav");
        std::fs::write(&source, b"new").unwrap();
        let dir = temp.path().join("Media");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Drums.wav"), b"old").unwrap();
        let first = copy_file_unique(&source, &dir, "Drums.wav").unwrap();
        assert_eq!(first, dir.join("Drums (2).wav"));
        let second = copy_file_unique(&source, &dir, "Drums.wav").unwrap();
        assert_eq!(second, dir.join("Drums (3).wav"));
        assert_eq!(std::fs::read(dir.join("Drums.wav")).unwrap(), b"old");
        assert_eq!(std::fs::read(&first).unwrap(), b"new");
        // Missing source: error, and nothing staged is left behind.
        assert!(copy_file_unique(&temp.path().join("gone.wav"), &dir, "x.wav").is_err());
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 3, "{names:?}");
    }
}
````

### FILE `crates/daw-core/src/takes.rs` (300 lines, 11.4 KB)

````rust
//! Single source of truth for the active take (Architecture plan, Phase 3.5).
//!
//! A clip's active take is what plays, and it lives in the clip's own fields
//! (`notes`/`control_events` for MIDI, `file_path`/`offset_secs` for
//! audio); `takes[active_take]` is a stored copy used by take lanes and
//! comping. Editors only ever edit the clip, so the copy used to drift
//! until the next take switch. [`Project::sync_active_takes`] re-mirrors
//! the clip into its active take; the edit funnel and project load call it
//! (via [`Project::normalize_derived_state`]), so the copy can never be
//! observed stale.

use crate::model::{AudioClip, Clip, Project, Track};

fn midi_needs_sync(clip: &Clip) -> bool {
    clip.takes
        .get(clip.active_take)
        .is_some_and(|take| take.notes != clip.notes || take.control_events != clip.control_events)
}

fn audio_needs_sync(clip: &AudioClip) -> bool {
    clip.takes.get(clip.active_take).is_some_and(|take| {
        take.file_path != clip.file_path || take.offset_secs.to_bits() != clip.offset_secs.to_bits()
    })
}

fn clamp_active(len: usize, active: usize) -> usize {
    if len == 0 { 0 } else { active.min(len - 1) }
}

fn track_needs_sync(track: &Track) -> bool {
    track
        .clips
        .iter()
        .any(|c| midi_needs_sync(c) || c.active_take != clamp_active(c.takes.len(), c.active_take))
        || track.audio_clips.iter().any(|c| {
            audio_needs_sync(c) || c.active_take != clamp_active(c.takes.len(), c.active_take)
        })
}

impl Project {
    /// Mirrors every clip's playing content into its active take (and
    /// clamps out-of-range active indices). Only tracks that need it are
    /// copied, so shared undo snapshots stay shared.
    pub fn sync_active_takes(&mut self) {
        for shared in &mut self.tracks {
            if !track_needs_sync(shared) {
                continue;
            }
            let track = &mut **shared;
            for clip in &mut track.clips {
                clip.active_take = clamp_active(clip.takes.len(), clip.active_take);
                if let Some(take) = clip.takes.get_mut(clip.active_take) {
                    take.notes.clone_from(&clip.notes);
                    take.control_events.clone_from(&clip.control_events);
                }
            }
            for clip in &mut track.audio_clips {
                clip.active_take = clamp_active(clip.takes.len(), clip.active_take);
                if let Some(take) = clip.takes.get_mut(clip.active_take) {
                    take.file_path.clone_from(&clip.file_path);
                    take.offset_secs = clip.offset_secs;
                }
            }
        }
    }

    /// Re-derives every cached/duplicated field from its source of truth:
    /// plug-in reference slots from uids, active-take copies from clips.
    /// Idempotent; called after every edit and on load.
    pub fn normalize_derived_state(&mut self) {
        self.normalize_plugin_refs();
        self.sync_active_takes();
    }
}

#[cfg(test)]
mod tests {
    use crate::model::{AudioTake, MidiTake, Project};

    #[test]
    fn active_take_copies_follow_clip_edits() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip_id = project.tracks[0].clips[0].id;
        {
            let clip = project.clip_mut(track, clip_id).unwrap();
            clip.takes = vec![
                MidiTake {
                    name: "A".into(),
                    notes: clip.notes.clone(),
                    control_events: Vec::new(),
                },
                MidiTake {
                    name: "B".into(),
                    notes: Vec::new(),
                    control_events: Vec::new(),
                },
            ];
            clip.active_take = 0;
            // An editor changes the playing notes only.
            clip.notes.truncate(3);
        }
        let synced_before = project.clone();
        project.sync_active_takes();
        let clip = project.clip(track, clip_id).unwrap();
        assert_eq!(clip.takes[0].notes, clip.notes);
        assert!(clip.takes[1].notes.is_empty(), "other takes untouched");
        // Switching away and back keeps the edit.
        assert!(project.set_midi_clip_take(track, clip_id, 1));
        assert!(project.set_midi_clip_take(track, clip_id, 0));
        assert_eq!(project.clip(track, clip_id).unwrap().notes.len(), 3);
        assert_ne!(synced_before, project.clone());

        // Idempotent and copy-free once synced.
        let before = project.clone();
        project.sync_active_takes();
        assert!(crate::Shared::ptr_eq(&project.tracks[0], &before.tracks[0]));
    }

    #[test]
    fn audio_active_take_mirrors_slip_and_relink() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Vox", "take1.wav", 0, 960)
            .unwrap();
        {
            let clip = project.audio_clip_mut(track, id).unwrap();
            clip.takes = vec![
                AudioTake {
                    name: "1".into(),
                    file_path: "take1.wav".into(),
                    offset_secs: 0.0,
                },
                AudioTake {
                    name: "2".into(),
                    file_path: "take2.wav".into(),
                    offset_secs: 0.0,
                },
            ];
            clip.offset_secs = 0.25;
            clip.file_path = "moved/take1.wav".into();
            clip.active_take = 7;
        }
        project.sync_active_takes();
        let clip = project.audio_clip(track, id).unwrap();
        assert_eq!(clip.active_take, 1, "clamped into range");
        assert_eq!(clip.takes[1].file_path, "moved/take1.wav");
        assert_eq!(clip.takes[1].offset_secs, 0.25);
        assert_eq!(clip.takes[0].file_path, "take1.wav");
    }

    #[test]
    fn left_trim_keeps_alternate_takes() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip_id = project.tracks[0].clips[0].id;
        let clip = project.clip_mut(track, clip_id).unwrap();
        let alt = clip.notes.clone();
        clip.takes = vec![
            MidiTake {
                name: "A".into(),
                notes: clip.notes.clone(),
                control_events: Vec::new(),
            },
            MidiTake {
                name: "B".into(),
                notes: alt.clone(),
                control_events: Vec::new(),
            },
        ];
        clip.trim_left(1_920);
        assert_eq!(clip.takes.len(), 2, "takes survive a left trim");
        // Take B shifted by the trim: nothing before the new start.
        let first = alt
            .iter()
            .filter(|n| n.start_tick >= 1_920)
            .map(|n| n.start_tick - 1_920)
            .min();
        assert_eq!(
            clip.takes[1].notes.iter().map(|n| n.start_tick).min(),
            first
        );
        assert!(
            clip.takes[1]
                .notes
                .iter()
                .all(|n| n.end_tick() <= clip.length_ticks)
        );
        assert_eq!(
            clip.takes[0].notes, clip.notes,
            "active take mirrors the clip"
        );
    }

    /// Builds a clip with `take_count` takes whose active take mirrors the
    /// clip (shared IDs, the normal state after recording), with a
    /// controller point so both collections are exercised.
    fn project_with_takes(take_count: usize, active: usize) -> (Project, u64, u64) {
        use crate::model::MidiControlKind;
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip_id = project.tracks[0].clips[0].id;
        project
            .add_control_point(track, clip_id, MidiControlKind::ControlChange(1), 0, 64)
            .unwrap();
        let mut next = project.next_id;
        let clip = project.clip_mut(track, clip_id).unwrap();
        let mut takes = Vec::new();
        for index in 0..take_count {
            let (notes, control_events) = if index == active {
                (clip.notes.clone(), clip.control_events.clone())
            } else {
                // Inactive takes own distinct IDs.
                let mut notes = clip.notes.clone();
                for note in &mut notes {
                    note.id = next;
                    next += 1;
                }
                let mut controls = clip.control_events.clone();
                for point in &mut controls {
                    point.id = next;
                    next += 1;
                }
                (notes, controls)
            };
            takes.push(MidiTake {
                name: format!("Take {}", index + 1),
                notes,
                control_events,
            });
        }
        clip.takes = takes;
        clip.active_take = active;
        project.next_id = next;
        (project, track, clip_id)
    }

    #[test]
    fn valid_midi_takes_load_without_repair_notes() {
        for (count, active) in [(1, 0), (2, 0), (2, 1), (4, 2)] {
            let (project, track, clip_id) = project_with_takes(count, active);
            let original_clip = project.clip(track, clip_id).unwrap().clone();
            let (clean, notes) = project.sanitized_with_report();
            assert!(
                notes.is_empty(),
                "{count} takes / active {active}: spurious repair notes {notes:?}"
            );
            let clip = clean.clip(track, clip_id).unwrap();
            assert_eq!(clip.notes, original_clip.notes, "note IDs preserved");
            assert_eq!(clip.control_events, original_clip.control_events);
            assert_eq!(clip.takes, original_clip.takes, "takes untouched");
            assert_eq!(
                clip.takes[active].notes, clip.notes,
                "shared-ID mirror kept"
            );
        }
    }

    #[test]
    fn json_round_trip_of_take_clip_reports_nothing() {
        let (project, _, _) = project_with_takes(3, 1);
        let json = project.to_json_pretty().unwrap();
        let loaded: Project = serde_json::from_str(&json).unwrap();
        let (_, notes) = loaded.sanitized_with_report();
        assert!(notes.is_empty(), "{notes:?}");
    }

    #[test]
    fn out_of_range_active_take_is_clamped_before_repair() {
        // Active index past the end: the last take is the mirror and must
        // be treated as active (no repair), not as a duplicate.
        let (mut project, track, clip_id) = project_with_takes(3, 2);
        project.clip_mut(track, clip_id).unwrap().active_take = 99;
        let (clean, notes) = project.sanitized_with_report();
        assert!(notes.is_empty(), "{notes:?}");
        let clip = clean.clip(track, clip_id).unwrap();
        assert_eq!(clip.active_take, 2);
        assert_eq!(clip.takes[2].notes, clip.notes);
    }

    #[test]
    fn genuinely_duplicated_inactive_take_ids_are_still_repaired() {
        let (mut project, track, clip_id) = project_with_takes(2, 0);
        {
            let clip = project.clip_mut(track, clip_id).unwrap();
            // Corrupt: inactive take reuses the clip's IDs.
            clip.takes[1].notes = clip.notes.clone();
        }
        let (clean, notes) = project.sanitized_with_report();
        assert!(
            notes.iter().any(|n| n.contains("zero/duplicate")),
            "{notes:?}"
        );
        let clip = clean.clip(track, clip_id).unwrap();
        for note in &clip.takes[1].notes {
            assert!(clip.notes.iter().all(|n| n.id != note.id));
        }
    }
}
````

### FILE `crates/daw-core/src/plugin_refs.rs` (326 lines, 11.6 KB)

````rust
//! Stable plug-in identity (Architecture plan, Phase 3.1).
//!
//! Automation lanes, modulator targets and MIDI-learn mappings used to name
//! a plug-in only by its chain position (`slot`: 0 = instrument, n = insert
//! n - 1), so every insert/remove/reorder had to remap four collections by
//! hand. Each mounted plug-in now carries a stable [`ClapPluginConfig::uid`]
//! and every reference a `plugin_uid`; `slot` is a cache re-derived here.
//! Chain edits just mutate the chain and call
//! [`Project::normalize_plugin_refs`]: references follow their plug-in, and
//! references to a removed (or replaced) plug-in are dropped.

use crate::model::{ClapPluginConfig, MASTER_BUS_ID, MidiLearnTarget, ParamLane, Project, Track};

/// The `uid` at each chain slot (`[0]` = instrument, `[n]` = insert n - 1).
fn track_chain_uids(track: &Track) -> Vec<Option<u64>> {
    std::iter::once(track.clap_instrument.as_ref().map(|cfg| cfg.uid))
        .chain(track.clap_effects.iter().map(|cfg| Some(cfg.uid)))
        .collect()
}

/// The master bus has no instrument: slot `n` = master insert n - 1.
fn master_chain_uids(effects: &[ClapPluginConfig]) -> Vec<Option<u64>> {
    std::iter::once(None)
        .chain(effects.iter().map(|cfg| Some(cfg.uid)))
        .collect()
}

/// Resolves one reference against `chain`: binds an unbound reference to
/// the plug-in currently at its slot, then re-derives the slot from the
/// uid. Returns `false` when the referenced plug-in is gone (drop it).
/// A reference to an empty slot that was never bound is kept untouched
/// (e.g. a lane saved for a plug-in that failed to load).
fn resolve(chain: &[Option<u64>], slot: &mut u8, uid: &mut u64) -> bool {
    if *uid == 0 {
        match chain.get(usize::from(*slot)).copied().flatten() {
            Some(current) if current != 0 => *uid = current,
            _ => return true,
        }
    }
    match chain.iter().position(|u| *u == Some(*uid)) {
        Some(index) => {
            *slot = u8::try_from(index).unwrap_or(u8::MAX);
            true
        }
        None => false,
    }
}

/// Whether resolving would change `(slot, uid)` or drop the reference.
fn resolve_changes(chain: &[Option<u64>], slot: u8, uid: u64) -> bool {
    let (mut s, mut u) = (slot, uid);
    !resolve(chain, &mut s, &mut u) || s != slot || u != uid
}

fn lanes_need(chain: &[Option<u64>], lanes: &[ParamLane]) -> bool {
    lanes
        .iter()
        .any(|lane| resolve_changes(chain, lane.slot, lane.plugin_uid))
}

fn resolve_lanes(chain: &[Option<u64>], lanes: &mut Vec<ParamLane>) {
    lanes.retain_mut(|lane| resolve(chain, &mut lane.slot, &mut lane.plugin_uid));
}

/// Gives every config in a chain a non-zero uid unique within the chain.
/// Returns whether anything changed.
fn assign_uids<'a>(
    configs: impl Iterator<Item = &'a mut ClapPluginConfig>,
    allocate: &mut impl FnMut() -> u64,
) -> bool {
    let mut seen = Vec::new();
    let mut changed = false;
    for cfg in configs {
        if cfg.uid == 0 || seen.contains(&cfg.uid) {
            cfg.uid = allocate();
            changed = true;
        }
        seen.push(cfg.uid);
    }
    changed
}

fn chain_uids_ok<'a>(configs: impl Iterator<Item = &'a ClapPluginConfig>) -> bool {
    let mut seen = Vec::new();
    for cfg in configs {
        if cfg.uid == 0 || seen.contains(&cfg.uid) {
            return false;
        }
        seen.push(cfg.uid);
    }
    true
}

fn track_needs_normalize(track: &Track) -> bool {
    if !chain_uids_ok(track.clap_instrument.iter().chain(&track.clap_effects)) {
        return true;
    }
    let chain = track_chain_uids(track);
    lanes_need(&chain, &track.param_automation)
        || track
            .modulators
            .iter()
            .flat_map(|m| &m.targets)
            .any(|t| resolve_changes(&chain, t.slot, t.plugin_uid))
}

impl Project {
    /// Assigns missing plug-in uids, binds unbound references to the plug-in
    /// at their slot, re-derives every reference's `slot` from its uid, and
    /// drops references whose plug-in no longer exists. Idempotent and
    /// cheap when nothing changed: tracks shared with undo snapshots are
    /// only copied when they actually need an update.
    pub fn normalize_plugin_refs(&mut self) {
        let mut next_id = self.next_id.max(1);
        let mut allocate = || {
            let id = next_id;
            next_id = next_id.saturating_add(1);
            id
        };
        for shared in &mut self.tracks {
            if !track_needs_normalize(shared) {
                continue;
            }
            let track = &mut **shared;
            assign_uids(
                track
                    .clap_instrument
                    .iter_mut()
                    .chain(track.clap_effects.iter_mut()),
                &mut allocate,
            );
            let chain = track_chain_uids(track);
            resolve_lanes(&chain, &mut track.param_automation);
            for modulator in &mut track.modulators {
                modulator
                    .targets
                    .retain_mut(|t| resolve(&chain, &mut t.slot, &mut t.plugin_uid));
            }
        }
        if !chain_uids_ok(self.master_effects.iter()) {
            assign_uids(self.master_effects.iter_mut(), &mut allocate);
        }
        let master_chain = master_chain_uids(&self.master_effects);
        if lanes_need(&master_chain, &self.master_param_automation) {
            resolve_lanes(&master_chain, &mut self.master_param_automation);
        }
        let chains: Vec<(u64, Vec<Option<u64>>)> = self
            .tracks
            .iter()
            .map(|t| (t.id, track_chain_uids(t)))
            .collect();
        self.midi_mappings
            .retain_mut(|mapping| match &mut mapping.target {
                MidiLearnTarget::ClapParam {
                    track_id,
                    slot,
                    plugin_uid,
                    ..
                } => {
                    let chain = if *track_id == MASTER_BUS_ID {
                        Some(&master_chain)
                    } else {
                        chains.iter().find(|(id, _)| id == track_id).map(|(_, c)| c)
                    };
                    // Mappings to a deleted track are cleaned up elsewhere.
                    chain.is_none_or(|chain| resolve(chain, slot, plugin_uid))
                }
                _ => true,
            });
        self.next_id = next_id;
    }
}

#[cfg(test)]
mod tests {
    use crate::model::{
        AutomationLane, ClapPluginConfig, MidiControlSource, MidiLearnSourceKind, MidiLearnTarget,
        MidiMapping, ModSource, ModTarget, ParamLane, Project, TrackModulator,
    };

    fn fx(name: &str) -> ClapPluginConfig {
        ClapPluginConfig {
            plugin_id: name.to_owned(),
            ..Default::default()
        }
    }

    fn lane(slot: u8, param_id: u32) -> ParamLane {
        ParamLane {
            slot,
            param_id,
            lane: AutomationLane::default(),
            ..Default::default()
        }
    }

    fn setup() -> (Project, u64) {
        let mut project = Project::demo_4bar();
        let track_id = project.tracks[0].id;
        let track = project.track_mut(track_id).unwrap();
        track.clap_instrument = Some(fx("synth"));
        track.clap_effects = vec![fx("eq"), fx("comp"), fx("verb")];
        track.param_automation = vec![lane(0, 1), lane(1, 2), lane(2, 3), lane(3, 4)];
        track.modulators.push(TrackModulator {
            source: ModSource::Macro { value: 0.5 },
            targets: vec![ModTarget {
                slot: 3,
                param_id: 9,
                depth: 0.5,
                plugin_uid: 0,
            }],
        });
        project.midi_mappings.push(MidiMapping {
            source: MidiControlSource {
                channel: 0,
                kind: MidiLearnSourceKind::Cc(1),
            },
            target: MidiLearnTarget::ClapParam {
                track_id,
                slot: 2,
                param_id: 3,
                plugin_uid: 0,
            },
            min: 0.0,
            max: 1.0,
            invert: false,
        });
        project.normalize_plugin_refs();
        (project, track_id)
    }

    fn lane_slots(project: &Project, track_id: u64) -> Vec<(u8, u32)> {
        project
            .track(track_id)
            .unwrap()
            .param_automation
            .iter()
            .map(|l| (l.slot, l.param_id))
            .collect()
    }

    #[test]
    fn references_follow_their_plugin_through_chain_edits() {
        let (mut project, track_id) = setup();
        let track = project.track(track_id).unwrap();
        assert!(track.clap_effects.iter().all(|c| c.uid != 0));
        assert!(track.param_automation.iter().all(|l| l.plugin_uid != 0));

        // Remove the EQ (slot 1): its lane goes, later lanes shift down.
        project.track_mut(track_id).unwrap().clap_effects.remove(0);
        project.normalize_plugin_refs();
        assert_eq!(lane_slots(&project, track_id), vec![(0, 1), (1, 3), (2, 4)]);
        let mapping_slot = match project.midi_mappings[0].target {
            MidiLearnTarget::ClapParam { slot, .. } => slot,
            _ => unreachable!(),
        };
        assert_eq!(mapping_slot, 1, "mapping follows the compressor");
        assert_eq!(
            project.track(track_id).unwrap().modulators[0].targets[0].slot,
            2,
            "modulator follows the reverb"
        );

        // Reorder: move the reverb to the front of the inserts.
        let track = project.track_mut(track_id).unwrap();
        let verb = track.clap_effects.remove(1);
        track.clap_effects.insert(0, verb);
        project.normalize_plugin_refs();
        assert_eq!(lane_slots(&project, track_id), vec![(0, 1), (2, 3), (1, 4)]);
        assert_eq!(
            project.track(track_id).unwrap().modulators[0].targets[0].slot,
            1
        );

        // Replace the instrument with a new plug-in: its lane is dropped.
        project.track_mut(track_id).unwrap().clap_instrument = Some(fx("other"));
        project.normalize_plugin_refs();
        assert_eq!(lane_slots(&project, track_id), vec![(2, 3), (1, 4)]);
    }

    #[test]
    fn normalizing_twice_changes_nothing_and_copies_nothing() {
        let (mut project, _) = setup();
        let before = project.clone();
        project.normalize_plugin_refs();
        assert_eq!(project, before);
        assert!(
            crate::Shared::ptr_eq(&project.tracks[0], &before.tracks[0]),
            "an already-normalized track stays shared"
        );
    }

    #[test]
    fn duplicated_configs_in_one_chain_get_distinct_uids() {
        let (mut project, track_id) = setup();
        let track = project.track_mut(track_id).unwrap();
        let copy = track.clap_effects[0].clone();
        track.clap_effects.push(copy);
        project.normalize_plugin_refs();
        let track = project.track(track_id).unwrap();
        let uids: Vec<u64> = track.clap_effects.iter().map(|c| c.uid).collect();
        let mut unique = uids.clone();
        unique.dedup();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), uids.len(), "{uids:?}");
        assert_eq!(
            lane_slots(&project, track_id),
            vec![(0, 1), (1, 2), (2, 3), (3, 4)],
            "lanes stay on the original, not the copy"
        );
    }

    #[test]
    fn unbound_lane_on_an_empty_slot_is_kept() {
        let mut project = Project::demo_4bar();
        let track_id = project.tracks[0].id;
        project
            .track_mut(track_id)
            .unwrap()
            .param_automation
            .push(lane(4, 1));
        project.normalize_plugin_refs();
        assert_eq!(lane_slots(&project, track_id), vec![(4, 1)]);
    }
}
````

### FILE `crates/daw-core/src/master_fx_migration.rs` (294 lines, 11.6 KB)

````rust
//! Format 3: the master bus's built-in Delay / Reverb switches became
//! ordinary OverDAW Delay / Reverb plug-ins at the front of the master rack
//! (Architecture plan 6.3: one DSP implementation).
//!
//! The rack kernels are different algorithms, so a migrated project sounds
//! slightly different. Parameters map to the closest equivalent, and Mix is
//! chosen to keep the old **wet-to-dry ratio** (the perceived amount of
//! effect): the old delay mixed `dry·(1 − mix/2) + wet·mix` and the old
//! reverb `dry + 3·wet·mix`, while the rack kernels crossfade
//! `dry·(1 − m) + wet·m` (reverb wet scaled by 3).

use crate::model::{
    ClapPluginConfig, MAX_TRACK_EFFECTS, MasterDelayParams, MasterReverbParams, Project,
};

/// Bundle path of OverDAW's built-in CLAP plug-ins.
pub const BUILTIN_CLAP_BUNDLE: &str = "builtin:overdaw";
/// Built-in delay / reverb plug-in ids.
pub const BUILTIN_DELAY_ID: &str = "org.overdaw.delay";
pub const BUILTIN_REVERB_ID: &str = "org.overdaw.reverb";

/// A parameter-only state blob for an OverDAW built-in plug-in: `ODP1`,
/// little-endian `u32` count, then `(u32 id, f64 value)` pairs. With no
/// trailing extra section, loading it only sets these parameters (see
/// `daw_plugins::framework`; pinned by a test there).
#[must_use]
pub fn builtin_param_state(params: &[(u32, f64)]) -> Vec<u8> {
    let mut blob = Vec::with_capacity(8 + params.len() * 12);
    blob.extend_from_slice(b"ODP1");
    blob.extend_from_slice(&(params.len() as u32).to_le_bytes());
    for (id, value) in params {
        blob.extend_from_slice(&id.to_le_bytes());
        blob.extend_from_slice(&value.to_le_bytes());
    }
    blob
}

fn builtin(plugin_id: &str, name: &str, params: &[(u32, f64)]) -> ClapPluginConfig {
    ClapPluginConfig {
        bundle_path: BUILTIN_CLAP_BUNDLE.to_owned(),
        plugin_id: plugin_id.to_owned(),
        plugin_name: name.to_owned(),
        state_blob: builtin_param_state(params).into(),
        ..Default::default()
    }
}

/// The rack Delay equivalent of the old master delay settings.
fn delay_config(delay: MasterDelayParams) -> ClapPluginConfig {
    let mix = f64::from(delay.mix.clamp(0.0, 1.0));
    let ratio = mix / (1.0 - mix / 2.0);
    builtin(
        BUILTIN_DELAY_ID,
        "OverDAW Delay",
        &[
            (0, f64::from(delay.time_ms).clamp(10.0, 2_000.0)),
            (1, f64::from(delay.feedback).clamp(0.0, 0.95)),
            // No ping-pong and an open tone filter: closest to the old echo.
            (2, 0.0),
            (3, 20_000.0),
            (4, ratio / (1.0 + ratio)),
        ],
    )
}

/// The rack Reverb equivalent of the old master reverb settings.
fn reverb_config(reverb: MasterReverbParams) -> ClapPluginConfig {
    let mix = f64::from(reverb.mix.clamp(0.0, 1.0));
    builtin(
        BUILTIN_REVERB_ID,
        "OverDAW Reverb",
        &[
            (0, f64::from(reverb.size.clamp(0.0, 1.0))),
            (1, f64::from(reverb.damping.clamp(0.0, 1.0))),
            // The old reverb had no pre-delay and full stereo width.
            (2, 0.0),
            (3, 1.0),
            (4, mix / (1.0 + mix)),
        ],
    )
}

impl Project {
    /// Moves enabled legacy master Delay / Reverb switches onto the front of
    /// the master rack (delay, then reverb: their old processing order,
    /// both before every master insert) and clears the switches. Returns a
    /// load note when anything moved. Idempotent. Run after plug-in
    /// references are bound to uids, then normalize again so the new
    /// entries get uids and every slot is re-derived.
    pub(crate) fn migrate_master_builtin_fx(&mut self) -> Option<String> {
        let delay = std::mem::take(&mut self.master_delay);
        let reverb = std::mem::take(&mut self.master_reverb);
        let mut moved: Vec<ClapPluginConfig> = Vec::new();
        if delay.enabled {
            moved.push(delay_config(delay));
        }
        if reverb.enabled {
            moved.push(reverb_config(reverb));
        }
        if moved.is_empty() {
            return None;
        }
        let names: Vec<String> = moved
            .iter()
            .map(|cfg| cfg.plugin_name.trim_start_matches("OverDAW ").to_owned())
            .collect();
        let room = MAX_TRACK_EFFECTS.saturating_sub(self.master_effects.len());
        let dropped = moved.len().saturating_sub(room);
        moved.truncate(room);
        let kept = moved.len();
        self.master_effects.splice(0..0, moved);
        let mut note = format!(
            "moved the master {} switch{} onto the master rack as OverDAW plug-in{} \
             (the new versions sound slightly different)",
            names.join(" and "),
            if names.len() > 1 { "es" } else { "" },
            if names.len() > 1 { "s" } else { "" },
        );
        if dropped > 0 {
            note.push_str(&format!(
                "; {dropped} could not be added because the master rack is full ({kept} added)"
            ));
        }
        Some(note)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        MidiControlSource, MidiLearnSourceKind, MidiLearnTarget, MidiMapping, ParamLane,
    };

    fn params_of(cfg: &ClapPluginConfig) -> Vec<(u32, f64)> {
        let blob = &cfg.state_blob;
        assert_eq!(&blob[..4], b"ODP1");
        let count = u32::from_le_bytes(blob[4..8].try_into().unwrap()) as usize;
        (0..count)
            .map(|i| {
                let at = 8 + i * 12;
                (
                    u32::from_le_bytes(blob[at..at + 4].try_into().unwrap()),
                    f64::from_le_bytes(blob[at + 4..at + 12].try_into().unwrap()),
                )
            })
            .collect()
    }

    fn legacy_json(delay: bool, reverb: bool) -> String {
        let project = Project::demo_4bar();
        let mut value = serde_json::to_value(&project).unwrap();
        value["format_version"] = 2.into();
        value["master_delay"] = serde_json::json!({
            "enabled": delay, "time_ms": 500.0, "feedback": 0.5, "mix": 0.4
        });
        value["master_reverb"] = serde_json::json!({
            "enabled": reverb, "size": 0.8, "damping": 0.3, "mix": 0.25
        });
        value.to_string()
    }

    #[test]
    fn enabled_switches_become_front_rack_plugins_with_mapped_params() {
        let (project, notes) = Project::from_json_with_report(&legacy_json(true, true)).unwrap();
        assert_eq!(project.master_effects.len(), 2);
        let (delay, reverb) = (&project.master_effects[0], &project.master_effects[1]);
        assert_eq!(delay.plugin_id, BUILTIN_DELAY_ID);
        assert_eq!(reverb.plugin_id, BUILTIN_REVERB_ID);
        assert!(delay.is_valid() && reverb.is_valid());
        assert!(delay.uid != 0 && reverb.uid != 0 && delay.uid != reverb.uid);

        let delay_params = params_of(delay);
        assert_eq!(
            &delay_params[..4],
            &[(0, 500.0), (1, 0.5), (2, 0.0), (3, 20_000.0)]
        );
        // Old wet/dry ratio 0.4 / (1 - 0.2) = 0.5 -> m / (1 - m) = 0.5.
        let m = delay_params[4].1;
        assert!((m / (1.0 - m) - 0.5).abs() < 1e-6, "delay mix {m}");
        let reverb_params = params_of(reverb);
        assert!((reverb_params[0].1 - 0.8).abs() < 1e-6);
        // Old ratio 3·0.25 = 0.75 -> 3m / (1 - m) = 0.75.
        let m = reverb_params[4].1;
        assert!((3.0 * m / (1.0 - m) - 0.75).abs() < 1e-6, "reverb mix {m}");

        assert!(!project.master_delay.enabled && !project.master_reverb.enabled);
        assert!(
            notes.iter().any(|note| note.contains("Delay and Reverb")),
            "the user is told: {notes:?}"
        );
        assert_eq!(project.format_version, crate::model::CURRENT_FORMAT_VERSION);
        // Saving no longer writes the legacy switches, and reloading is a no-op.
        let json = project.to_json_pretty().unwrap();
        assert!(!json.contains("master_delay") && !json.contains("master_reverb"));
        let (again, notes) = Project::from_json_with_report(&json).unwrap();
        assert_eq!(again.master_effects, project.master_effects);
        assert!(notes.is_empty(), "{notes:?}");
    }

    #[test]
    fn disabled_switches_add_nothing() {
        let (project, notes) = Project::from_json_with_report(&legacy_json(false, false)).unwrap();
        assert!(project.master_effects.is_empty());
        assert!(notes.is_empty(), "{notes:?}");
        let (project, _) = Project::from_json_with_report(&legacy_json(false, true)).unwrap();
        assert_eq!(project.master_effects.len(), 1);
        assert_eq!(project.master_effects[0].plugin_id, BUILTIN_REVERB_ID);
    }

    #[test]
    fn existing_master_inserts_keep_their_automation_and_mappings() {
        let mut value: serde_json::Value = serde_json::from_str(&legacy_json(true, false)).unwrap();
        // A legacy (uid-less) master insert at slot 1 with automation and a
        // MIDI mapping that address it by slot only.
        let comp = ClapPluginConfig {
            bundle_path: BUILTIN_CLAP_BUNDLE.to_owned(),
            plugin_id: "org.overdaw.compressor".to_owned(),
            plugin_name: "OverDAW Compressor".to_owned(),
            ..Default::default()
        };
        value["master_effects"] = serde_json::to_value(vec![comp]).unwrap();
        let lane = ParamLane {
            slot: 1,
            param_id: 5,
            ..Default::default()
        };
        value["master_param_automation"] = serde_json::to_value(vec![lane]).unwrap();
        let mapping = MidiMapping {
            source: MidiControlSource {
                channel: 0,
                kind: MidiLearnSourceKind::Cc(20),
            },
            target: MidiLearnTarget::ClapParam {
                track_id: crate::model::MASTER_BUS_ID,
                slot: 1,
                param_id: 5,
                plugin_uid: 0,
            },
            min: 0.0,
            max: 1.0,
            invert: false,
        };
        value["midi_mappings"] = serde_json::to_value(vec![mapping]).unwrap();

        let project = Project::from_json(&value.to_string()).unwrap();
        let ids: Vec<&str> = project
            .master_effects
            .iter()
            .map(|cfg| cfg.plugin_id.as_str())
            .collect();
        assert_eq!(ids, vec![BUILTIN_DELAY_ID, "org.overdaw.compressor"]);
        let comp_uid = project.master_effects[1].uid;
        let lane = &project.master_param_automation[0];
        assert_eq!(
            (lane.slot, lane.plugin_uid),
            (2, comp_uid),
            "lane follows the compressor"
        );
        let MidiLearnTarget::ClapParam {
            slot, plugin_uid, ..
        } = project.midi_mappings[0].target
        else {
            panic!("mapping kept");
        };
        assert_eq!(
            (slot, plugin_uid),
            (2, comp_uid),
            "mapping follows the compressor"
        );
    }

    #[test]
    fn a_full_master_rack_reports_what_did_not_fit() {
        let mut value: serde_json::Value = serde_json::from_str(&legacy_json(true, true)).unwrap();
        let fill: Vec<ClapPluginConfig> = (0..MAX_TRACK_EFFECTS - 1)
            .map(|i| ClapPluginConfig {
                bundle_path: BUILTIN_CLAP_BUNDLE.to_owned(),
                plugin_id: format!("org.overdaw.eq{i}"),
                ..Default::default()
            })
            .collect();
        value["master_effects"] = serde_json::to_value(fill).unwrap();
        let (project, notes) = Project::from_json_with_report(&value.to_string()).unwrap();
        assert_eq!(project.master_effects.len(), MAX_TRACK_EFFECTS);
        assert_eq!(project.master_effects[0].plugin_id, BUILTIN_DELAY_ID);
        assert!(
            notes
                .iter()
                .any(|note| note.contains("1 could not be added")),
            "{notes:?}"
        );
    }
}
````

### FILE `crates/daw-core/src/track_template.rs` (378 lines, 15.0 KB)

````rust
//! Track templates: a track's sound (instrument, insert chain with plug-in
//! state, built-in synth patch, note FX, modulators and mix settings) saved
//! without its timeline content, so it can be added to any project.
//!
//! Templates drop everything that is arrangement-specific or names another
//! track of the source project: clips, takes, freeze renders, automation,
//! sends, bus assignment and sidechain sources. Plug-in `uid`s are kept:
//! they only need to be unique within the track's own chain, which a
//! template preserves (see `plugin_refs`).

use serde::{Deserialize, Serialize};

use crate::model::{AutomationLane, MAX_GROUPS, MAX_RETURNS, MAX_TRACKS, Project, Track};

/// Current track-template file format. Newer files are rejected so they
/// cannot be misread by an older OverDAW.
pub const TRACK_TEMPLATE_FORMAT: u32 = 1;

/// A saved track template (`*.overdaw-track.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackTemplate {
    pub format: u32,
    pub track: Track,
}

/// Why a template could not be added to a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackTemplateError {
    /// The project is at [`MAX_TRACKS`] (or the return/group limit).
    LimitReached(&'static str),
    /// The template file is from a newer OverDAW.
    NewerFormat(u32),
    /// The template does not survive the project's load validation.
    Invalid(String),
}

impl std::fmt::Display for TrackTemplateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LimitReached(what) => {
                write!(f, "the project already has the maximum number of {what}")
            }
            Self::NewerFormat(format) => write!(
                f,
                "the template needs a newer version of OverDAW (format {format}, current {TRACK_TEMPLATE_FORMAT})"
            ),
            Self::Invalid(reason) => write!(f, "the template is invalid: {reason}"),
        }
    }
}

impl std::error::Error for TrackTemplateError {}

impl TrackTemplate {
    /// Serializes the template as pretty-printed JSON.
    pub fn to_json_pretty(&self) -> serde_json::Result<String> {
        serde_json::to_string_pretty(self)
    }

    /// Parses a template file. Content is validated when it is added to a
    /// project ([`Project::add_track_from_template`]).
    pub fn from_json(json: &str) -> Result<Self, String> {
        let template: Self = serde_json::from_str(json).map_err(|err| err.to_string())?;
        if template.format > TRACK_TEMPLATE_FORMAT {
            return Err(TrackTemplateError::NewerFormat(template.format).to_string());
        }
        Ok(template)
    }
}

/// Removes everything a template does not carry (see the module docs).
fn strip_for_template(track: &mut Track) {
    track.id = 0;
    track.armed = false;
    track.solo = false;
    track.muted = false;
    track.clips.clear();
    track.audio_clips.clear();
    track.frozen = None;
    track.output_bus = None;
    track.sends.clear();
    track.send_automation.clear();
    track.volume_automation = AutomationLane::default();
    track.pan_automation = AutomationLane::default();
    track.param_automation.clear();
    for plugin in track
        .clap_instrument
        .iter_mut()
        .chain(track.clap_effects.iter_mut())
    {
        plugin.sidechain_track_id = None;
    }
    // An EnvFollower source names a track in the *source* project; in a
    // template it would point at an arbitrary track. Detach it to the
    // explicit self-follow (`None`) the user can then repoint deliberately.
    for modulator in &mut track.modulators {
        if let crate::ModSource::EnvFollower {
            source_track_id, ..
        } = &mut modulator.source
        {
            *source_track_id = None;
        }
    }
}

impl Project {
    /// Captures `track_id` as a template (see the module docs for what is
    /// kept). Callers should fold live plug-in state into the project first
    /// so `state_blob`s are current.
    #[must_use]
    pub fn track_template(&self, track_id: u64) -> Option<TrackTemplate> {
        let mut track = Track::clone(self.track(track_id)?);
        strip_for_template(&mut track);
        Some(TrackTemplate {
            format: TRACK_TEMPLATE_FORMAT,
            track,
        })
    }

    /// Adds `template` as a new track after `after` (or at the end) and
    /// returns its id. The result goes through the same sanitization and
    /// loop-budget validation as a loaded project file, so a hand-edited or
    /// corrupt template can never put the project in an invalid state; on
    /// any error the project is left unchanged.
    pub fn add_track_from_template(
        &mut self,
        template: &TrackTemplate,
        after: Option<u64>,
    ) -> Result<u64, TrackTemplateError> {
        if template.format > TRACK_TEMPLATE_FORMAT {
            return Err(TrackTemplateError::NewerFormat(template.format));
        }
        if self.tracks.len() >= MAX_TRACKS {
            return Err(TrackTemplateError::LimitReached("tracks"));
        }
        if template.track.is_return() && self.return_count() >= MAX_RETURNS {
            return Err(TrackTemplateError::LimitReached("return tracks"));
        }
        if template.track.is_group() && self.group_count() >= MAX_GROUPS {
            return Err(TrackTemplateError::LimitReached("group tracks"));
        }
        // Re-apply the template rules: a hand-edited file may carry content
        // or cross-track references that mean nothing in this project.
        let mut track = template.track.clone();
        strip_for_template(&mut track);
        let original_tracks = self.tracks.clone();
        let mut candidate = self.clone();
        track.id = candidate.allocate_id();
        let id = track.id;
        let index = after
            .and_then(|after| candidate.tracks.iter().position(|t| t.id == after))
            .map_or(candidate.tracks.len(), |pos| pos + 1);
        candidate.tracks.insert(index, track.into());
        let was_playing = candidate.transport.playing;
        let (mut candidate, _notes) = candidate.sanitized_with_report();
        // Sanitization stops transport for a freshly loaded file; inserting
        // a template into a playing project must not stop playback.
        candidate.transport.playing = was_playing;
        // Sanitizing a whole project would deep-clone every track. Untouched
        // tracks still equal their original value, so put the shared Arc
        // back: undo snapshots and the caller's project keep sharing them.
        for original in &original_tracks {
            if let Some(pos) = candidate.tracks.iter().position(|t| t.id == original.id)
                && *candidate.tracks[pos] == **original
            {
                candidate.tracks[pos] = original.clone();
            }
        }
        // Only this edit's growth may fail: an already over-budget project
        // (e.g. an over-budget recovery snapshot) must still accept a track.
        candidate
            .edit_budget_error(self)
            .map_err(TrackTemplateError::Invalid)?;
        if candidate.track(id).is_none() {
            return Err(TrackTemplateError::Invalid(
                "the track was rejected during validation".to_owned(),
            ));
        }
        candidate.normalize_plugin_refs();
        *self = candidate;
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        ClapPluginConfig, LfoShape, ModSource, ModTarget, TrackModulator, TrackSend,
    };

    fn project_with_rich_track() -> (Project, u64, u64) {
        let mut project = Project::demo_4bar();
        let source = project.tracks[0].id;
        let other = project.add_track("Kick").unwrap();
        let ret = project.add_return_track("Verb").unwrap();
        let track = project.track_mut(source).unwrap();
        track.name = "Lead".to_owned();
        track.volume = 0.7;
        track.pan = -0.25;
        track.color = Some(3);
        track.stereo_width = 1.4;
        track.clap_effects = vec![ClapPluginConfig {
            bundle_path: "C:/CLAP/Comp.clap".to_owned(),
            plugin_id: "com.example.comp".to_owned(),
            plugin_name: "Comp".to_owned(),
            state_blob: std::sync::Arc::from(vec![1_u8, 2, 3]),
            sidechain_track_id: Some(other),
            ..Default::default()
        }];
        track.sends = vec![TrackSend {
            return_id: ret,
            level: 0.5,
            pre_fader: false,
        }];
        track.armed = true;
        track.volume_automation.enabled = true;
        project.normalize_plugin_refs();
        let uid = project.track(source).unwrap().clap_effects[0].uid;
        project.track_mut(source).unwrap().modulators = vec![TrackModulator {
            source: ModSource::Lfo {
                shape: LfoShape::Sine,
                rate_hz: 2.0,
                sync_beats: None,
                phase: 0.0,
            },
            targets: vec![ModTarget {
                slot: 1,
                param_id: 4,
                depth: 0.5,
                plugin_uid: uid,
            }],
        }];
        (project, source, other)
    }

    #[test]
    fn template_keeps_the_sound_and_drops_arrangement_and_routing() {
        let (project, source, _) = project_with_rich_track();
        assert!(
            !project.track(source).unwrap().clips.is_empty(),
            "demo has clips"
        );
        let template = project.track_template(source).unwrap();
        let track = &template.track;
        assert_eq!(track.name, "Lead");
        assert_eq!(track.volume, 0.7);
        assert_eq!(track.color, Some(3));
        assert_eq!(&*track.clap_effects[0].state_blob, &[1, 2, 3]);
        assert!(track.clips.is_empty() && track.audio_clips.is_empty());
        assert!(track.sends.is_empty() && track.output_bus.is_none());
        assert_eq!(track.clap_effects[0].sidechain_track_id, None);
        assert!(!track.armed && !track.volume_automation.enabled);
        assert_eq!(track.modulators[0].targets.len(), 1, "modulator kept");
    }

    #[test]
    fn template_round_trips_through_json_into_another_project() {
        let (project, source, _) = project_with_rich_track();
        let json = project
            .track_template(source)
            .unwrap()
            .to_json_pretty()
            .unwrap();
        let template = TrackTemplate::from_json(&json).unwrap();

        let mut target = Project::demo_4bar();
        let first = target.tracks[0].id;
        let before = target.tracks.len();
        let id = target
            .add_track_from_template(&template, Some(first))
            .unwrap();
        assert_eq!(target.tracks.len(), before + 1);
        assert_eq!(target.tracks[1].id, id, "inserted after the anchor track");
        let added = target.track(id).unwrap();
        assert_eq!(added.name, "Lead");
        assert_eq!(&*added.clap_effects[0].state_blob, &[1, 2, 3]);
        let uid = added.clap_effects[0].uid;
        assert_ne!(uid, 0);
        assert_eq!(
            added.modulators[0].targets[0].plugin_uid, uid,
            "modulator still targets the template's insert"
        );
        // Adding it twice yields distinct tracks.
        let second = target.add_track_from_template(&template, None).unwrap();
        assert_ne!(second, id);
        assert_eq!(target.tracks.last().unwrap().id, second);
    }

    #[test]
    fn hand_edited_template_content_is_stripped_and_sanitized() {
        let (project, source, _) = project_with_rich_track();
        let mut template = project.track_template(source).unwrap();
        // Smuggle in clips, routing to a foreign id and a non-finite value.
        template.track.clips = project.track(source).unwrap().clips.clone();
        template.track.output_bus = Some(987_654);
        template.track.volume = f32::NAN;
        let mut target = Project::demo_4bar();
        let id = target.add_track_from_template(&template, None).unwrap();
        let added = target.track(id).unwrap();
        assert!(added.clips.is_empty());
        assert_eq!(added.output_bus, None);
        assert!(added.volume.is_finite());
    }

    #[test]
    fn adding_a_template_keeps_untouched_tracks_shared() {
        // Audit #29a: sanitizing the whole candidate deep-cloned every track,
        // breaking undo-snapshot sharing for unrelated edits.
        let (project, source, _) = project_with_rich_track();
        let template = project.track_template(source).unwrap();
        let mut target = Project::demo_4bar();
        let before: Vec<crate::Shared<Track>> = target.tracks.clone();
        target
            .add_track_from_template(&template, Some(target.tracks[0].id))
            .unwrap();
        for original in &before {
            let now = target
                .tracks
                .iter()
                .find(|t| t.id == original.id)
                .expect("original track survives");
            assert!(
                crate::Shared::ptr_eq(original, now),
                "track {} was deep-cloned",
                original.id
            );
        }
    }

    #[test]
    fn template_insertion_into_an_over_budget_project_succeeds() {
        // Audit #29a: the insertion checked the whole project budget instead
        // of only the edit's growth, so an over-budget recovery project
        // could never accept a template.
        let (project, source, _) = project_with_rich_track();
        let template = project.track_template(source).unwrap();
        let mut target = Project::demo_4bar();
        let track = target.tracks[0].id;
        let extreme = target.add_clip(track, "Extreme", 0, u64::MAX).unwrap();
        target.add_note(track, extreme, 60, 100, 0, 1).unwrap();
        {
            let clip = target.clip_mut(track, extreme).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(1);
        }
        assert!(target.validate_loop_budgets().is_err());
        let id = target
            .add_track_from_template(&template, Some(track))
            .expect("template edits only grow from an already over-budget base");
        assert!(target.track(id).is_some());
    }

    #[test]
    fn template_limits_and_newer_formats_leave_the_project_unchanged() {
        let (project, source, _) = project_with_rich_track();
        let mut template = project.track_template(source).unwrap();
        template.format = TRACK_TEMPLATE_FORMAT + 1;
        let mut target = Project::demo_4bar();
        let snapshot = target.clone();
        assert_eq!(
            target.add_track_from_template(&template, None),
            Err(TrackTemplateError::NewerFormat(TRACK_TEMPLATE_FORMAT + 1))
        );
        assert!(TrackTemplate::from_json(&template.to_json_pretty().unwrap()).is_err());
        template.format = TRACK_TEMPLATE_FORMAT;
        while target.tracks.len() < MAX_TRACKS {
            target.add_track("Filler").unwrap();
        }
        let full = target.clone();
        assert_eq!(
            target.add_track_from_template(&template, None),
            Err(TrackTemplateError::LimitReached("tracks"))
        );
        assert_eq!(target, full);
        assert_ne!(snapshot, full);
    }
}
````

### FILE `crates/daw-core/src/voice.rs` (85 lines, 3.3 KB)

````rust
//! Single source of note-instance identity.
//!
//! Project notes carry stable 64-bit IDs. Playback derives further IDs from
//! them — one per loop repetition, chord interval or arpeggiator step — and
//! every layer must agree on how, or derived voices collide (the old
//! loop-iteration bit-packing and the chord XOR overlapped in bits 60–62).
//! Derivation here mixes the base ID with a salt through a 64-bit finalizer,
//! so derived IDs are deterministic, distinct per salt, and never collide
//! with each other in practice. Plug-in-facing IDs (31-bit CLAP note IDs) are
//! allocated separately per voice by the host, never truncated from these.

/// What a derived note instance is relative to its source note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteSalt {
    /// The `n`-th repetition (`n >= 1`) of a looped clip's note.
    LoopIteration(u64),
    /// The chord tone at interval position `n` (Chord Note FX).
    ChordInterval(u8),
}

impl NoteSalt {
    const fn tag_and_value(self) -> (u64, u64) {
        match self {
            Self::LoopIteration(n) => (1, n),
            Self::ChordInterval(n) => (2, n as u64),
        }
    }
}

/// SplitMix64 finalizer: a bijective avalanche mix of 64 bits.
const fn mix64(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Deterministic ID of a note instance derived from `base` by `salt`.
#[must_use]
pub const fn derive_note_id(base: u64, salt: NoteSalt) -> u64 {
    let (tag, value) = salt.tag_and_value();
    // Mixing the salt first keeps (base, salt) pairs with equal sums apart.
    mix64(base ^ mix64(tag.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ value.rotate_left(17)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn derived_ids_are_deterministic_and_distinct_from_the_base() {
        let a = derive_note_id(42, NoteSalt::LoopIteration(1));
        assert_eq!(a, derive_note_id(42, NoteSalt::LoopIteration(1)));
        assert_ne!(a, 42);
        assert_ne!(a, derive_note_id(42, NoteSalt::ChordInterval(1)));
        assert_ne!(a, derive_note_id(43, NoteSalt::LoopIteration(1)));
    }

    #[test]
    fn realistic_id_space_has_no_collisions() {
        // Project-allocated note IDs are small sequential integers; derive
        // every loop repetition and chord voice of each, plus chord voices
        // of the repetitions (Chord FX on a looped clip).
        let mut seen = HashSet::new();
        for base in 1..2_000_u64 {
            assert!(seen.insert(base));
            for iter in 1..64 {
                let looped = derive_note_id(base, NoteSalt::LoopIteration(iter));
                assert!(seen.insert(looped), "loop collision {base}/{iter}");
                for interval in 0..4 {
                    let chord = derive_note_id(looped, NoteSalt::ChordInterval(interval));
                    assert!(
                        seen.insert(chord),
                        "chord collision {base}/{iter}/{interval}"
                    );
                }
            }
            for interval in 0..4 {
                let chord = derive_note_id(base, NoteSalt::ChordInterval(interval));
                assert!(seen.insert(chord), "chord collision {base}/{interval}");
            }
        }
        assert!(seen.len() > 600_000);
    }
}
````

### FILE `crates/daw-core/src/shared.rs` (116 lines, 3.0 KB)

````rust
//! Copy-on-write sharing for large project data.

use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A value shared between project copies until one of them changes it.
///
/// Cloning is a reference-count bump, so undo snapshots of a project share every
/// track they did not touch. Reading goes through [`Deref`]; any mutable access
/// through [`DerefMut`] first gives this copy its own value (`Arc::make_mut`).
/// It serializes exactly like the inner value.
#[derive(Default)]
pub struct Shared<T>(Arc<T>);

impl<T> Shared<T> {
    /// Wraps `value` for sharing.
    #[must_use]
    pub fn new(value: T) -> Self {
        Self(Arc::new(value))
    }

    /// Whether both handles point at the same stored value.
    #[must_use]
    pub fn ptr_eq(this: &Self, other: &Self) -> bool {
        Arc::ptr_eq(&this.0, &other.0)
    }
}

impl<T: Clone> Shared<T> {
    /// Returns the inner value, cloning it only if another copy still shares it.
    #[must_use]
    pub fn into_inner(this: Self) -> T {
        Arc::unwrap_or_clone(this.0)
    }
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> Deref for Shared<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Clone> DerefMut for Shared<T> {
    fn deref_mut(&mut self) -> &mut T {
        Arc::make_mut(&mut self.0)
    }
}

impl<T> From<T> for Shared<T> {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl<T: PartialEq> PartialEq for Shared<T> {
    fn eq(&self, other: &Self) -> bool {
        Self::ptr_eq(self, other) || *self.0 == *other.0
    }
}

impl<T: Eq> Eq for Shared<T> {}

impl<T: fmt::Debug> fmt::Debug for Shared<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<T: Serialize> Serialize for Shared<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Shared<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        T::deserialize(deserializer).map(Self::new)
    }
}

#[cfg(test)]
mod tests {
    use super::Shared;

    #[test]
    fn clones_share_until_one_is_changed() {
        let original = Shared::new(vec![1, 2, 3]);
        let mut copy = original.clone();
        assert!(Shared::ptr_eq(&original, &copy));
        assert_eq!(copy.len(), 3);
        copy.push(4);
        assert!(!Shared::ptr_eq(&original, &copy));
        assert_eq!(*original, vec![1, 2, 3]);
        assert_eq!(*copy, vec![1, 2, 3, 4]);
    }

    #[test]
    fn serializes_like_the_inner_value() {
        let value = Shared::new(vec![7u8, 8]);
        let json = serde_json::to_string(&value).unwrap();
        assert_eq!(json, "[7,8]");
        let back: Shared<Vec<u8>> = serde_json::from_str(&json).unwrap();
        assert_eq!(back, value);
    }
}
````

### FILE `crates/daw-core/src/intervals.rs` (87 lines, 2.3 KB)

````rust
//! Immutable interval queries for render snapshots.

#[derive(Debug, Clone)]
pub(crate) struct Intervals<T>(Vec<Interval<T>>);

#[derive(Debug, Clone)]
struct Interval<T> {
    start: u64,
    end: u64,
    max_end: u64,
    value: T,
}

impl<T> Default for Intervals<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T> Intervals<T> {
    pub fn new(values: impl IntoIterator<Item = (u64, u64, T)>) -> Self {
        let mut nodes: Vec<_> = values
            .into_iter()
            .map(|(start, end, value)| Interval {
                start,
                end,
                max_end: end,
                value,
            })
            .collect();
        nodes.sort_by_key(|node| node.start);
        Self::set_max_end(&mut nodes);
        Self(nodes)
    }

    pub fn visit(&self, start: u64, end: u64, mut visitor: impl FnMut(&T)) {
        fn visit_nodes<T>(
            nodes: &[Interval<T>],
            start: u64,
            end: u64,
            visitor: &mut impl FnMut(&T),
        ) {
            let (left, right) = nodes.split_at(nodes.len() / 2);
            let Some((middle, right)) = right.split_first() else {
                return;
            };
            if middle.max_end <= start {
                return;
            }
            visit_nodes(left, start, end, visitor);
            if middle.start < end {
                if middle.end > start {
                    visitor(&middle.value);
                }
                visit_nodes(right, start, end, visitor);
            }
        }
        if start < end {
            visit_nodes(&self.0, start, end, &mut visitor);
        }
    }

    fn set_max_end(nodes: &mut [Interval<T>]) -> u64 {
        let (left, right) = nodes.split_at_mut(nodes.len() / 2);
        let Some((middle, right)) = right.split_first_mut() else {
            return 0;
        };
        middle.max_end = middle
            .end
            .max(Self::set_max_end(left))
            .max(Self::set_max_end(right));
        middle.max_end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_keeps_long_overlapping_regions_and_excludes_touching_edges() {
        let index = Intervals::new([(12, 13, 3), (0, 90, 1), (2, 12, 2), (13, 100, 4)]);
        let mut found = Vec::new();
        index.visit(12, 13, |value| found.push(*value));
        assert_eq!(found, [1, 3]);
    }
}
````

### FILE `crates/daw-core/src/base64.rs` (98 lines, 3.1 KB)

````rust
//! Minimal RFC 4648 standard-alphabet base64 (padded encode, padded or
//! unpadded decode). Kept dependency-free: `state_blob` JSON previously
//! serialized raw bytes as integer arrays, inflating sampler saves ~3x.

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

#[must_use]
pub fn encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn value_of(byte: u8) -> Option<u32> {
    match byte {
        b'A'..=b'Z' => Some(u32::from(byte - b'A')),
        b'a'..=b'z' => Some(u32::from(byte - b'a') + 26),
        b'0'..=b'9' => Some(u32::from(byte - b'0') + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Decodes standard base64, accepting correct padding or none.
/// Returns `Err(())` on invalid characters or impossible lengths.
pub fn decode(text: &str) -> Result<Vec<u8>, ()> {
    let bytes = text.as_bytes();
    let mut padding = 0usize;
    while padding < bytes.len() && bytes[bytes.len() - 1 - padding] == b'=' {
        padding += 1;
    }
    if padding > 2 {
        return Err(());
    }
    let core = &bytes[..bytes.len() - padding];
    if core.len() % 4 == 1 {
        return Err(());
    }
    if padding > 0 && !(core.len() + padding).is_multiple_of(4) {
        return Err(());
    }
    let mut out = Vec::with_capacity(core.len() * 3 / 4 + 3);
    let mut acc: u32 = 0;
    let mut acc_bits = 0u32;
    for &byte in core {
        let value = value_of(byte).ok_or(())?;
        acc = (acc << 6) | value;
        acc_bits += 6;
        if acc_bits >= 8 {
            acc_bits -= 8;
            out.push((acc >> acc_bits) as u8);
            acc &= (1 << acc_bits) - 1;
        }
    }
    // Any leftover bits must be zero for a canonical encoding.
    if acc_bits > 0 && acc != 0 {
        return Err(());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_all_lengths_mod_3() {
        for len in [0_usize, 1, 2, 3, 4, 5, 1024] {
            let data: Vec<u8> = (0..len).map(|i| (i * 37 % 256) as u8).collect();
            assert_eq!(decode(&encode(&data)).unwrap(), data, "len {len}");
        }
        assert_eq!(encode(b"ODSL\x00\xff*"), "T0RTTAD/Kg==");
        assert_eq!(decode("T0RTTAD/Kg==").unwrap(), b"ODSL\x00\xff*");
        assert_eq!(decode("").unwrap(), Vec::<u8>::new());
        assert!(decode("!not base64!").is_err());
        assert!(decode("A").is_err());
    }
}
````

