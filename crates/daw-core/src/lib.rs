//! Pure musical data models, sample-accurate timing math, undo/redo history,
//! Standard MIDI File import/export, and lock-free engine communication types.
//!
//! `daw-core` intentionally has zero audio-driver or UI dependencies so its
//! timing conversions, serialization, MIDI codec, and history stack can be
//! unit-tested quickly in isolation.

mod audio_crossfades;
pub mod command;
pub mod edit;
pub mod file_io;
mod intervals;
pub mod master_fx_migration;
pub mod midi;
pub mod midi_control;
pub mod model;
mod plugin_refs;
mod shared;
pub mod signature;
pub mod steps;
mod takes;
pub mod tempo;
pub mod time;
pub mod track_template;
pub mod voice;

pub use audio_crossfades::audio_crossfade_pairs;
pub use command::{
    ANALYZER_SAMPLES, AudioClipSchedule, CHASE_CHECKPOINT_EVENTS, Command, ControlChaseIndex,
    ControlEvent, DecodedAudio, FIELD_BAND_EDGES, FIELD_BANDS, Garbage, LiveMidiEvent,
    MappedChannels, MidiOutPacket, NoteEvent, NoteEventKind, ParamAutomation, PreparedAudioClips,
    PreparedSequence, SCOPE_SAMPLES, ScheduledAudioClip, SendAutomation, SequenceData,
    SequenceNoteIndex, SharedTelemetry, TaggedMidiEvent, TelemetryBlockExtras, TelemetrySnapshot,
    TrackAutomation, TrackModulatorSet, TrackPeakSnapshot, TrackSendTable, monotonic_ns,
};
/// The undo stack moved under [`edit`]; this path stays for existing users.
pub use edit::history;
pub use edit::{
    BatchEnd, CommitKind, CommitOutcome, EditLog, EditSync, FrameOutcome, GestureKey, UndoHistory,
    UndoStep, describe_change, undoable_change, unsaved_change,
};
pub(crate) mod base64;

pub use master_fx_migration::{
    BUILTIN_CLAP_BUNDLE, BUILTIN_DELAY_ID, BUILTIN_REVERB_ID, builtin_param_state,
};
pub use midi::{
    ImportedMidi, ImportedMidiTrack, MidiFileError, export_project_to_midi_bytes,
    export_project_to_midi_file, import_midi_bytes, import_midi_file,
};
pub use midi_control::{
    MidiControlAction, MidiControlEntry, MidiControlFeedback, MidiControlInput, MidiControlMap,
    MidiControlResult, MidiControlScope, MidiControlStep, MidiControlTable, MidiControlTarget,
    ParamBounds,
};
pub use model::{
    AdsrParams, ArpMode, AudioClip, AudioTake, AutoLaneKey, AutomationLane, AutomationMode,
    AutomationPoint, AutomationTransfer, CURRENT_FORMAT_VERSION, ClapPluginConfig, Clip, FadeCurve,
    FilterParams, FixedTrackModulator, LfoShape, MASTER_BUS_ID, MAX_COMPILED_CONTROL_EVENTS,
    MAX_COMPILED_NOTE_EVENTS, MAX_FOLDER_CHARS, MAX_GROUPS, MAX_LANE_HEIGHT,
    MAX_LOOP_ITERATIONS_PER_CLIP, MAX_MIDI_IN_PORTS, MAX_MIDI_MAPPINGS, MAX_MIDI_OUT_PORTS,
    MAX_MOD_TARGETS, MAX_MODULATORS, MAX_NOTE_FX, MAX_OUTPUT_CHANNELS, MAX_OUTPUT_PAIRS,
    MAX_PARAM_LANES, MAX_RETURNS, MAX_SCHEDULED_AUDIO_CLIPS, MAX_TRACK_EFFECTS, MAX_TRACKS,
    MAX_VCAS, MIN_LANE_HEIGHT, Marker, MasterDelayParams, MasterReverbParams, MidiControlKind,
    MidiControlPoint, MidiControlSource, MidiLearnSourceKind, MidiLearnTarget, MidiMapping,
    MidiNote, MidiTake, ModSource, ModTarget, NoteFxConfig, OverdubbedComp, ParamLane, PhraseLink,
    PhraseNews, Project, RangePiece, ReplacedClips, SendLane, SongSection, StretchMode,
    SubmixError, SubmixOutput, SynthPatch, TRACK_COLOR_COUNT, Track, TrackInputSource, TrackKind,
    TrackModulator, TrackRouting, TrackSend, TransportState, Unlinked, WarpMarker, Waveform,
    automation_curve, automation_value, midi_target_track_id, shifted_warp_markers,
    thin_automation_points,
};
pub use model::{
    MissingPart, MissingReason, SwitchedVersion, TakeVersion, TakeVersionError, TakeVersions,
};
pub use model::{
    OtherParts, Performance, TempoPlan, beat_in_thirds, felt_beat_ticks, felt_beats_per_bar,
};
pub use shared::Shared;
pub use signature::{SignatureMap, SignaturePoint, normalize_signature_points};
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
