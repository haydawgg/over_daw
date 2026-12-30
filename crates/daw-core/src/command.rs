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
use crate::time::DEFAULT_BPM;

mod chase;
pub use chase::{CHASE_CHECKPOINT_EVENTS, ControlChaseIndex, LegacyControlChase};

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
    /// Explicit MIDI channel, or `None` to use the track's channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<u8>,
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
    /// Explicit MIDI channel, or `None` to use the track's channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<u8>,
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
    /// Coarser copies of `peaks`, each [`PEAK_LEVEL_FACTOR`] times smaller, so a
    /// zoomed-out waveform scans a few bins per pixel instead of thousands.
    peak_levels: Vec<Vec<(f32, f32)>>,
    mapped: Option<std::sync::Arc<dyn MappedChannels>>,
}

/// Each coarser waveform level merges this many bins of the level below.
const PEAK_LEVEL_FACTOR: usize = 8;
/// No coarser level is built below this many bins.
const MIN_PEAK_LEVEL_BINS: usize = 256;

fn build_peak_levels(peaks: &[(f32, f32)]) -> Vec<Vec<(f32, f32)>> {
    let merge = |below: &[(f32, f32)]| -> Vec<(f32, f32)> {
        below
            .chunks(PEAK_LEVEL_FACTOR)
            .map(|chunk| {
                chunk
                    .iter()
                    .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), &(a, b)| {
                        (lo.min(a), hi.max(b))
                    })
            })
            .collect()
    };
    let mut levels: Vec<Vec<(f32, f32)>> = Vec::new();
    loop {
        let below = levels.last().map_or(peaks, Vec::as_slice);
        if below.len() / PEAK_LEVEL_FACTOR < MIN_PEAK_LEVEL_BINS {
            return levels;
        }
        let next = merge(below);
        levels.push(next);
    }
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
            peak_levels: build_peak_levels(&peaks),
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
            peak_levels: build_peak_levels(&peaks),
            peaks,
            mapped: Some(channels),
        }
    }

    /// The coarsest waveform peak level that still has at least `min_bins` bins
    /// across the whole buffer (`peaks` itself when none is coarse enough).
    #[must_use]
    pub fn peaks_with_at_least(&self, min_bins: usize) -> &[(f32, f32)] {
        self.peak_levels
            .iter()
            .rev()
            .find(|level| level.len() >= min_bins)
            .map_or(self.peaks.as_slice(), Vec::as_slice)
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
        let levels: usize = self.peak_levels.iter().map(Vec::capacity).sum();
        pcm + (self.peaks.capacity() + levels) * std::mem::size_of::<(f32, f32)>()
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
    /// Distances from this scheduled slice to the arrangement clip's fade
    /// anchors. Zero for a slice-local automatic crossfade or an unsliced clip.
    pub fade_in_offset_ticks: u64,
    pub fade_out_offset_ticks: u64,
    /// Total fade durations, not just the portion inside this loop iteration.
    pub fade_in_ticks: u64,
    pub fade_out_ticks: u64,
    pub fade_in_curve: crate::model::FadeCurve,
    pub fade_out_curve: crate::model::FadeCurve,
    /// Source playback rate multiplier (1.0 = natural). Repitch mode uses
    /// this to shift pitch and speed together without an offline render.
    pub playback_rate: f64,
    pub buffer: Arc<DecodedAudio>,
    /// The previous cycle of the same looped clip ends exactly where this
    /// one starts, so the seam is not a clip edge: no de-click fade-in.
    pub joins_previous: bool,
    /// The next cycle of the same looped clip starts exactly where this one
    /// ends: no de-click fade-out.
    pub joins_next: bool,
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
    NoteOn {
        pitch: u8,
        velocity: u8,
    },
    NoteOff {
        pitch: u8,
    },
    ControlChange {
        cc: u8,
        value: u8,
    },
    PitchBend(i16),
    /// Channel pressure / mono aftertouch (`0..=127`).
    ChannelPressure {
        value: u8,
    },
    /// Polyphonic key pressure (`0..=127`).
    PolyPressure {
        pitch: u8,
        value: u8,
    },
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
    /// One-shot section launch, quantized against the audio thread's current bar.
    QueueSection {
        token: u64,
        start: u64,
        end: u64,
    },
    CancelSection,
    /// A temporary performance loop; never mutates the saved project loop.
    HoldSection(Option<(u64, u64)>),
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
    /// Replaces the precomputed meter map without moving the playhead.
    SwapSignatureMap(crate::SignatureMap),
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
    /// bus or direct hardware pair, and its sends (`(return_id, level, pre_fader)`,
    /// zero ids unused). Fixed-size so the audio thread never allocates.
    SetTrackRouting {
        track_id: u64,
        kind: crate::model::TrackKind,
        output_bus: Option<u64>,
        /// Direct stereo hardware output pair (`None` = use `output_bus`/Master).
        hardware_output: Option<u8>,
        /// Boxed send table; retired through [`Garbage::Sends`].
        sends: Box<TrackSendTable>,
    },
    /// Assigns a track to a VCA fader (`None` = no VCA). The engine
    /// multiplies the track's fader gain by the VCA's gain.
    SetTrackVca {
        track_id: u64,
        vca: Option<u64>,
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
    /// Install the compiled MIDI Learn mapping table: the engine applies
    /// mapped CCs and notes itself and keeps mapped CCs out of instruments.
    /// Boxed (about 14 KB); retired through [`Garbage::MidiControlTable`]
    /// after the audio thread copies it.
    SetMidiControlTable(Box<crate::MidiControlTable>),
    /// Arm (or disarm) MIDI Learn capture: the next CC or note-on is
    /// reported as [`crate::MidiControlFeedback::Learned`].
    SetMidiLearnArmed(bool),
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
    /// Start a test tone on one hardware output pair (`Some(0)` = Out 1/2),
    /// or fade it out (`None`). Starting playback also stops it.
    SetOutputTestTone(Option<u8>),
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
    /// Like [`Self::PreviewAudio`], but while the song plays the audition
    /// waits for the next bar, so a loop lines up with it.
    PreviewOnBar(Arc<DecodedAudio>),
    /// Switch aligned audition buffers at the current sample, or start if idle.
    SwitchPreview(Arc<DecodedAudio>),
    /// Audition (sample-preview) gain, linear `0.0..=1.5` (UX Batch 2).
    SetPreviewGain(f32),
    /// Session-only monitor state. Source frame zero maps to song time zero.
    SetReference {
        audio: Option<Arc<DecodedAudio>>,
        listen: bool,
        gain: f32,
    },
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
    /// Last section request retired (cancelled/rejected or performed); zero means none.
    pub cue_retired: u64,
    /// Last section request actually launched by the engine.
    pub cue_launched: u64,
    /// The temporary section loop actually being heard, never the saved DAW loop.
    pub held_section: Option<crate::LoopRegion>,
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
    /// [`monotonic_ns`] at entry to the callback that published this snapshot.
    /// The playhead is at block end, so subtract `block_frames` at this time.
    pub published_at_ns: u64,
    /// Frames in the most recently rendered audio callback (approximate output delay).
    pub block_frames: u32,
    /// Plug-in delay compensation applied to the whole mix: what is heard lags the
    /// playhead by this many frames.
    pub output_latency_frames: u32,
    /// Cumulative completed playback loops on this engine, never inferred from cursor jumps.
    pub loop_wraps: u64,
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

/// Capacity of the selected-track analyzer ring: the newest samples feed
/// the UI spectrum analyzer and the tuner. The tuner needs 85 ms to hear a
/// low bass note, which at 192 kHz takes all of it.
pub const ANALYZER_SAMPLES: usize = 16_384;

/// Sound Field's bands and where they meet, in Hz: sub, bass, low mids, mids
/// and highs.
pub const FIELD_BANDS: usize = 5;
pub const FIELD_BAND_EDGES: [f32; FIELD_BANDS + 1] = [30.0, 90.0, 200.0, 500.0, 2_000.0, 8_000.0];

/// One track's loudest mean power per band since the UI last looked,
/// 0 when nothing was measured.
#[derive(Debug)]
struct AtomicFieldBands {
    track_id: AtomicU64,
    power_bits: [AtomicU32; FIELD_BANDS],
}

/// One writer (the audio callback). The UI may see the newest slot
/// replaced while copying a full history. Timing is advisory and never
/// used to drive transport or DSP.
const TIMING_WINDOW: usize = 512;

#[derive(Debug)]
struct CallbackHistory {
    micros: Box<[AtomicU32]>,
    count: AtomicU64,
    growing: AtomicBool,
}

impl Default for CallbackHistory {
    fn default() -> Self {
        Self {
            micros: (0..TIMING_WINDOW).map(|_| AtomicU32::new(0)).collect(),
            count: AtomicU64::new(0),
            growing: AtomicBool::new(false),
        }
    }
}

/// Lock-free atomic telemetry bridge between the audio thread and UI thread.
///
/// The audio thread publishes the latest playhead/transport state and accumulates
/// master + per-track stereo peak transients via lock-free max-CAS. The UI thread
/// reads the latest snapshot and atomically resets peaks with `swap(0)`.
#[derive(Debug)]
pub struct SharedTelemetry {
    cue_retired: AtomicU64,
    cue_launched: AtomicU64,
    held_start: AtomicU64,
    held_end: AtomicU64,
    callbacks: CallbackHistory,
    monitor_peak: AtomicU32,
    /// Callback entry time of the most recent audition start.
    pub preview_started_ns: AtomicU64,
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
    /// Sound Field is on screen and wants [`Self::take_field_bands`] fed.
    field_bands_wanted: AtomicBool,
    field_bands: [AtomicFieldBands; MAX_TRACKS],
    count_in_beats_left: AtomicU32,
    published_at_ns: AtomicU64,
    block_frames: AtomicU32,
    loop_wraps: AtomicU64,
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
    /// Establish a recording baseline without consuming peak meters.
    pub fn loop_wraps(&self) -> u64 {
        self.loop_wraps.load(Ordering::Relaxed)
    }

    /// Initializes shared telemetry with startup audio parameters.
    #[must_use]
    pub fn new(sample_rate: u32, bpm: f64, loop_enabled: bool) -> Self {
        Self {
            cue_retired: AtomicU64::new(0),
            cue_launched: AtomicU64::new(0),
            held_start: AtomicU64::new(0),
            held_end: AtomicU64::new(0),
            callbacks: CallbackHistory::default(),
            monitor_peak: AtomicU32::new(0),
            preview_started_ns: AtomicU64::new(0),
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
            field_bands_wanted: AtomicBool::new(false),
            field_bands: std::array::from_fn(|_| AtomicFieldBands {
                track_id: AtomicU64::new(0),
                power_bits: std::array::from_fn(|_| AtomicU32::new(0)),
            }),
            count_in_beats_left: AtomicU32::new(0),
            published_at_ns: AtomicU64::new(0),
            block_frames: AtomicU32::new(0),
            loop_wraps: AtomicU64::new(0),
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

    /// Peak of the last completed hardware buffer, including monitor-only
    /// sources. The master and loudness meters intentionally exclude these.
    pub fn publish_monitor_peak(&self, peak: f32) {
        self.monitor_peak.store(peak.to_bits(), Ordering::Relaxed);
    }

    pub fn monitor_peak(&self) -> f32 {
        f32::from_bits(self.monitor_peak.load(Ordering::Relaxed))
    }

    /// Single audio writer. No allocation, retries or clock reads.
    pub fn record_callback(&self, elapsed_ns: u64, growing: bool) {
        let h = &self.callbacks;
        let count = h.count.load(Ordering::Relaxed);
        let us = (elapsed_ns / 1000).min(u64::from(u32::MAX)) as u32;
        h.micros[count as usize % TIMING_WINDOW].store(us, Ordering::Relaxed);
        h.growing.store(growing, Ordering::Relaxed);
        h.count.store(count.wrapping_add(1), Ordering::Release);
    }

    /// UI only. Total completed buffers, outstanding delay-line growth,
    /// and recent render durations in chronological order (microseconds).
    /// Does not consume any of the meter peaks.
    pub fn callback_history(&self) -> (u64, bool, Vec<u32>) {
        let h = &self.callbacks;
        let count = h.count.load(Ordering::Acquire);
        let times = (count.saturating_sub(TIMING_WINDOW as u64)..count)
            .map(|i| h.micros[i as usize % TIMING_WINDOW].load(Ordering::Relaxed))
            .collect();
        (count, h.growing.load(Ordering::Relaxed), times)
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
        self.cue_retired
            .store(extras.cue_retired, Ordering::Relaxed);
        self.cue_launched
            .store(extras.cue_launched, Ordering::Relaxed);
        self.held_start.store(
            extras.held_section.map_or(0, |r| r.start_tick),
            Ordering::Relaxed,
        );
        self.held_end.store(
            extras.held_section.map_or(0, |r| r.end_tick),
            Ordering::Relaxed,
        );
        self.loop_wraps.store(extras.loop_wraps, Ordering::Relaxed);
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

    /// Turns the per-track band meters on while Sound Field is showing.
    pub fn set_field_bands_wanted(&self, wanted: bool) {
        self.field_bands_wanted.store(wanted, Ordering::Relaxed);
    }

    #[must_use]
    pub fn field_bands_wanted(&self) -> bool {
        self.field_bands_wanted.load(Ordering::Relaxed)
    }

    /// Audio thread: raises `slot`'s band levels to at least `power`.
    pub fn publish_field_bands(&self, slot: usize, track_id: u64, power: &[f32; FIELD_BANDS]) {
        let Some(bands) = self.field_bands.get(slot) else {
            return;
        };
        let same = bands.track_id.swap(track_id, Ordering::Relaxed) == track_id;
        for (bits, power) in bands.power_bits.iter().zip(power) {
            // Above zero even in silence, so the UI can tell it from no news.
            // Positive floats sort like their bits.
            let new = power.clamp(f32::MIN_POSITIVE, 1.0e6).to_bits();
            if same {
                bits.fetch_max(new, Ordering::Relaxed);
            } else {
                bits.store(new, Ordering::Relaxed);
            }
        }
    }

    /// The loudest mean power in each band of `track_id` since the last call,
    /// or `None` when nothing has been measured since.
    #[must_use]
    pub fn take_field_bands(&self, track_id: u64) -> Option<[f32; FIELD_BANDS]> {
        let bands = (self.field_bands.iter())
            .find(|b| track_id != 0 && b.track_id.load(Ordering::Relaxed) == track_id)?;
        let taken: [u32; FIELD_BANDS] =
            std::array::from_fn(|i| bands.power_bits[i].swap(0, Ordering::Relaxed));
        (taken.iter().any(|&bits| bits != 0)).then(|| taken.map(f32::from_bits))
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
            let held_start = self.held_start.load(Ordering::Relaxed);
            let held_end = self.held_end.load(Ordering::Relaxed);
            let snapshot = TelemetrySnapshot {
                cue_retired: self.cue_retired.load(Ordering::Relaxed),
                cue_launched: self.cue_launched.load(Ordering::Relaxed),
                held_section: (held_end > held_start).then_some(crate::LoopRegion {
                    enabled: true,
                    start_tick: held_start,
                    end_tick: held_end,
                }),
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
                loop_wraps: self.loop_wraps.load(Ordering::Relaxed),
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
    /// Last section request retired (cancelled/rejected or performed); zero means none.
    pub cue_retired: u64,
    /// Last section request actually launched by the engine.
    pub cue_launched: u64,
    /// The temporary section loop actually being heard, never the saved DAW loop.
    pub held_section: Option<crate::LoopRegion>,
    /// See [`TelemetrySnapshot::output_latency_frames`].
    pub output_latency_frames: u32,
    /// Cumulative completed playback loops on this engine, never inferred from cursor jumps.
    pub loop_wraps: u64,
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
    SignatureMap(crate::SignatureMap),
    Sequence(Box<SequenceData>),
    PreparedSequence(Box<PreparedSequence>),
    /// A consumed [`Command::SetTrackModulators`] payload.
    Modulators(Box<TrackModulatorSet>),
    /// A consumed [`Command::SetMidiControlTable`] payload.
    MidiControlTable(Box<crate::MidiControlTable>),
    /// A consumed [`Command::SetTrackRouting`] send table.
    Sends(Box<TrackSendTable>),
    /// The buffer a [`Command::GrowDelayLine`] replaced.
    DelayBuffer(Box<Vec<[f32; 2]>>),
    AudioClips(Box<AudioClipSchedule>),
    PreparedAudioClips(Box<PreparedAudioClips>),
    /// A preview (audition) buffer replaced or finished on the audio thread.
    PreviewAudio(Arc<DecodedAudio>),
    /// Retired by a switch, not a completion notification for the UI.
    ReplacedPreview(Arc<DecodedAudio>),
    /// Replaced monitor source, released off the audio thread.
    ReferenceAudio(Arc<DecodedAudio>),
}

#[cfg(test)]
mod tests {
    #[test]
    fn coarse_peak_levels_cover_the_same_range() {
        let peaks: Vec<(f32, f32)> = (0..4096)
            .map(|i| {
                let v = (i as f32 / 4096.0) - 0.5;
                (v - 0.1, v + 0.1)
            })
            .collect();
        let audio = DecodedAudio::from_channels(48_000, vec![0.0; 8], vec![0.0; 8], peaks.clone());
        assert_eq!(audio.peaks_with_at_least(4096).len(), 4096);
        assert_eq!(
            audio.peaks_with_at_least(5000).len(),
            4096,
            "finest level as fallback"
        );
        let coarse = audio.peaks_with_at_least(300);
        assert_eq!(coarse.len(), 512);
        assert_eq!(coarse[0], (peaks[0].0, peaks[7].1));
        let lo = coarse.iter().map(|p| p.0).fold(f32::INFINITY, f32::min);
        let hi = coarse.iter().map(|p| p.1).fold(f32::NEG_INFINITY, f32::max);
        assert_eq!((lo, hi), (peaks[0].0, peaks[4095].1));
        let short =
            DecodedAudio::from_channels(48_000, Vec::new(), Vec::new(), vec![(0.0, 0.0); 64]);
        assert_eq!(short.peaks_with_at_least(1).len(), 64);
    }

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
                    channel: None,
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
    fn indexed_bank_chase_crosses_checkpoints_and_filters_tracks() {
        let event = |tick, track_id, kind, value, channel| ControlEvent {
            tick,
            track_id,
            kind,
            value,
            channel,
        };
        let bank = MidiControlKind::ControlChange(0);
        let lsb = MidiControlKind::ControlChange(32);
        let program = MidiControlKind::ProgramChange;
        let mut events = vec![
            event(0, 1, bank, 3, Some(2)),
            event(0, 1, lsb, 5, Some(2)),
            event(1, 1, program, 40, Some(2)),
        ];
        events.extend(
            (2..10_000).map(|tick| event(tick, 2, MidiControlKind::ControlChange(1), 12, None)),
        );
        events.push(event(10_000, 1, bank, 7, Some(2)));
        events.push(event(10_001, 1, lsb, 9, Some(2)));
        events.push(event(10_002, 1, program, 48, Some(2)));
        let mut index = ControlChaseIndex::new(&events).clone();
        let mut got = Vec::with_capacity(8);
        index.visit_latest_before(&events, events.len() - 1, Some(1), |ev| got.push(ev));
        assert_eq!(
            got,
            [&events[..3], &events[events.len() - 3..events.len() - 1]].concat()
        );
        got.clear();
        index.visit_latest_before(&events, events.len(), Some(1), |ev| got.push(ev));
        assert_eq!(
            got,
            &events[events.len() - 3..],
            "the later program owns both newer selectors"
        );
    }

    #[test]
    fn chase_index_cost_is_bounded_by_one_checkpoint_span() {
        let events: Vec<ControlEvent> = (0..250_000_u64)
            .map(|i| ControlEvent {
                channel: None,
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
    fn callback_history_wraps_without_consuming_peaks() {
        let tel = SharedTelemetry::default();
        assert_eq!(tel.callback_history(), (0, false, vec![]));
        tel.record_dsp_load(1.5);
        for i in 1..=520 {
            tel.record_callback(i * 1000, i == 520);
        }
        assert_eq!(tel.callback_history(), (520, true, (9..=520).collect()));
        assert_eq!(tel.read_and_reset_peaks().dsp_load, 1.5);
        assert_eq!(tel.callback_history().0, 520);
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
                cue_retired: 4,
                cue_launched: 3,
                held_section: Some(crate::LoopRegion {
                    enabled: true,
                    start_tick: 960,
                    end_tick: 4800,
                }),
                loop_wraps: 17,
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
            snap.held_section.map(|r| (r.start_tick, r.end_tick)),
            Some((960, 4800))
        );
        assert_eq!(snap.loop_wraps, 17);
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
