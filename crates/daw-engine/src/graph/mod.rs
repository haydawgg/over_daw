//! Multi-track audio routing, direct stereo hardware outputs, per-track synths &
//! filters, smooth volume/pan/mute/solo mixing, master stereo delay, safety
//! limiter, and lock-free IPC.

use core::f32::consts::FRAC_PI_2;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use daw_core::{
    AudioClipSchedule, Command, DecodedAudio, FilterParams, FixedTrackModulator, Garbage,
    LiveMidiEvent, LoopRegion, MAX_MIDI_IN_PORTS, MAX_MOD_TARGETS, MAX_MODULATORS,
    MAX_OUTPUT_PAIRS, MAX_RETURNS, MAX_TRACKS, MidiControlFeedback, MidiControlMap, MidiOutPacket,
    ModSource, ModTarget, NoteFxConfig, PreparedAudioClips, Project, SCOPE_SAMPLES, SequenceData,
    SharedTelemetry, SignatureMap, SynthPatch, TaggedMidiEvent, TrackPeakSnapshot, monotonic_ns,
};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::audio_input::MonitorFeed;
use crate::clap_host::{
    ClapPluginGarbage, ClapPluginRack, ClapPluginRole, ClapTrackCommand, MAX_PLUGIN_LATENCY,
    transport_event,
};
use crate::fx::{CompensationDelay, StereoSvfFilter};
use crate::metronome::Metronome;
use crate::note_fx::{FxNote, FxOut, TrackNoteFxChain};
use crate::sequencer::{AudioRenderContext, NoteSink, Sequencer};
use crate::synth::{NoteSource, Synth};

mod automation;
mod bands;
mod channel;
mod chunk;
mod clip_render;
mod commands;
mod cues;
mod engine;
mod engine_render;
mod latency;
mod live_midi;
mod mixer;
mod modulation;
mod output_test;
mod plan_cache;
mod render;
pub use clip_render::*;
#[cfg(test)]
mod midi_control_tests;
#[cfg(test)]
mod tests;

/// Below this distance (-120 dB) a one-pole smoother is snapped onto its
/// target. The recurrence otherwise stalls on a subnormal value, which costs
/// a microcode assist per multiply on x86 for as long as the track renders.
const SMOOTHER_SNAP: f32 = 1e-6;

#[inline]
fn snap_smoother(current: &mut f32, target: f32) {
    if (target - *current).abs() < SMOOTHER_SNAP {
        *current = target;
    }
}

/// Linear gain for a sanitized trim in dB (`-24..=24`; non-finite → unity).
fn triangle_lfo(phase: f32) -> f32 {
    let p = phase.rem_euclid(1.0);
    if p < 0.5 {
        4.0 * p - 1.0
    } else {
        3.0 - 4.0 * p
    }
}

fn db_to_gain_sanitized(trim_db: f32) -> f32 {
    if trim_db.is_finite() {
        10f32.powf(trim_db.clamp(-24.0, 24.0) / 20.0)
    } else {
        1.0
    }
}

/// Maximum frames processed per internal DSP sub-block (pre-allocated scratch size).
pub const MAX_BLOCK_FRAMES: usize = 8192;
/// Render chunk while automation is active (about 5 ms at 48 kHz).
/// Fixed control rate: automation, modulators and Note FX advance once per
/// `CONTROL_BLOCK_FRAMES` on a grid anchored to the engine's sample clock,
/// independent of the host buffer size and of whether any lane exists, so
/// live playback at any buffer size and offline renders tick identically.
pub(crate) const CONTROL_BLOCK_FRAMES: usize = 128;

/// Plug-in node swaps (mount/replace/detach) applied per live audio callback.
const MAX_CLAP_SWAPS_PER_CALLBACK: usize = 4;

const RING_CAPACITY: usize = 2048;
const GARBAGE_OVERFLOW_SLOTS: usize = 16;

/// UI-side endpoints returned when constructing [`AudioEngine`].
pub struct EngineChannels {
    pub cmd_tx: Producer<Command>,
    /// Per-port tagged MIDI input for up to [`MAX_MIDI_IN_PORTS`] devices.
    pub midi_in_txs: [Producer<TaggedMidiEvent>; MAX_MIDI_IN_PORTS],
    /// Outgoing hardware MIDI messages for the UI's output host.
    pub midi_out_rx: Consumer<MidiOutPacket>,
    pub armed_track_id: Arc<AtomicU64>,
    pub telemetry: Arc<SharedTelemetry>,
    pub garbage_rx: Consumer<Garbage>,
    pub clap_cmd_tx: Producer<ClapTrackCommand>,
    pub clap_garbage_rx: Consumer<ClapPluginGarbage>,
    /// Monitor feeds the engine replaced, to drop on this (non-audio) thread.
    pub monitor_garbage_rx: Consumer<Box<MonitorFeed>>,
    /// Growable delay lines asking for more capacity (live engine only):
    /// answer each with [`Command::GrowDelayLine`] (see [`grow_delay_line`]).
    pub delay_grow_rx: Consumer<DelayGrowRequest>,
    /// What MIDI Learn did on the audio thread: learned sources and mapped
    /// controls the engine moved (or left to the UI). Drain it every frame.
    pub midi_control_rx: Consumer<MidiControlFeedback>,
}

/// A growable compensation delay line of channel `slot` (`line` index into
/// its five lines) needs at least `frames` of capacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DelayGrowRequest {
    pub slot: u16,
    pub line: u8,
    pub frames: u32,
}

/// Builds the command answering a [`DelayGrowRequest`] (allocates; call it
/// off the audio thread).
#[must_use]
pub fn grow_delay_line(request: DelayGrowRequest) -> Command {
    Command::GrowDelayLine {
        slot: request.slot,
        line: request.line,
        buffer: Box::new(vec![[0.0; 2]; request.frames as usize]),
    }
}

/// Longest plug-in chain (instrument plus inserts, or a return's inserts) the mixer
/// compensates for. Each plug-in may report up to [`MAX_PLUGIN_LATENCY`]; longer chains are
/// clamped so the delay lines can never overrun.
///
/// Memory budget: capped at 32_768 frames (~680 ms at 48 kHz). Live engines
/// start every compensation line empty and grow only what an active path
/// needs; offline engines reserve the dry/output lines for active channels
/// at load time, so idle slots in a 128-track project cost no delay memory.
pub(crate) const MAX_CHAIN_LATENCY: usize = 32_768;

/// Fixed-size compiled modulator (no heap on the audio thread).
#[derive(Clone, Copy)]
struct CompiledModulator {
    source: ModSource,
    targets: [ModTarget; MAX_MOD_TARGETS],
    target_count: usize,
}

impl Default for CompiledModulator {
    fn default() -> Self {
        Self {
            source: ModSource::Macro { value: 0.0 },
            targets: [ModTarget {
                plugin_uid: 0,
                slot: 0,
                param_id: 0,
                depth: 0.0,
            }; MAX_MOD_TARGETS],
            target_count: 0,
        }
    }
}

/// Per-modulator runtime state.
#[derive(Clone, Copy, Default)]
struct ModRuntime {
    phase: f32,
    env: f32,
}

/// What one source sent to a track's hardware output, by actual channel
/// and post-NoteFX pitch. A seek retires only the sequencer's state; an
/// output change retires both sources without cutting internal voices.
#[derive(Clone, Copy, Default)]
struct HardwareMidiState {
    notes: [u128; 16],
    damper: u16,
    bent: u16,
}

impl HardwareMidiState {
    /// A held live key or pedal may have started on a previous route.
    /// Its eventual release must not cut a note on the new instrument.
    fn unmatched_release(&self, [status, data1, data2]: [u8; 3]) -> bool {
        let channel = usize::from(status & 0x0F);
        match status & 0xF0 {
            0x80 => self.notes[channel] & (1_u128 << data1) == 0,
            0xB0 if data1 == 64 && data2 < 64 => self.damper & (1 << channel) == 0,
            _ => false,
        }
    }

    fn record(&mut self, [status, data1, data2]: [u8; 3]) {
        let channel = usize::from(status & 0x0F);
        let bit = 1_u16 << channel;
        let key = 1_u128 << (data1 & 0x7F);
        match status & 0xF0 {
            0x90 if data2 > 0 => self.notes[channel] |= key,
            0x80 | 0x90 => self.notes[channel] &= !key,
            0xB0 if data1 == 64 && data2 >= 64 => self.damper |= bit,
            0xB0 if data1 == 64 => self.damper &= !bit,
            0xB0 if data1 == 123 => self.notes[channel] = 0,
            // Centre is 0x2000: LSB 0, MSB 0x40.
            0xE0 if data1 == 0 && data2 == 0x40 => self.bent &= !bit,
            0xE0 => self.bent |= bit,
            _ => {}
        }
    }
}

#[derive(Default)]
struct HardwareSequenced {
    sent: HardwareMidiState,
    /// Subset of notes with a direct (pre-NoteFX) sequence identity.
    direct: [u128; 16],
}

impl HardwareSequenced {
    fn record(&mut self, bytes: [u8; 3]) {
        self.sent.record(bytes);
        let channel = usize::from(bytes[0] & 0x0F);
        match bytes[0] & 0xF0 {
            0x80 | 0x90 => self.direct[channel] &= !(1_u128 << bytes[1]),
            0xB0 if bytes[1] == 123 => self.direct[channel] = 0,
            _ => {}
        }
    }
}

struct TrackChannel {
    in_use: bool,
    track_id: u64,
    sample_rate: u32,
    synth: Synth,
    filter: StereoSvfFilter,
    dry_compensation: CompensationDelay,
    /// Output-edge compensation (path model, Plan 5.1): delays this node's
    /// output so it reaches its bus (or the master) exactly when that
    /// target's latest input does (see [`PathLatencies`]).
    track_compensation: CompensationDelay,
    /// Stem renders only: re-times a bus-bound node's tapped copy onto the
    /// master timeline (`master arrival - own output time`).
    return_alignment: CompensationDelay,
    /// One compensation line per send slot: each send edge is delayed so
    /// it reaches its return when that return's latest input does. Sends
    /// tap at the node's output time, *before* the output-edge delay.
    send_delays: [CompensationDelay; MAX_RETURNS],
    /// One re-timing line per insert sidechain: delays the source tap
    /// from `out_time[source]` to this insert's input time (see
    /// [`PathLatencies::sc_delay`]). Growable like send lines.
    sc_delays: [CompensationDelay; daw_core::MAX_TRACK_EFFECTS],
    /// Source track each `sc_delays` line is aligned for; a routing
    /// change resets the line so stale samples cannot bleed through.
    sc_sources: [u64; daw_core::MAX_TRACK_EFFECTS],
    /// Main-path lines applying the cumulative extra delay inserts with
    /// early sidechains require (see [`PathLatencies::sc_main_delay`]).
    /// One line per insert slot: each line is advanced once per block by
    /// that insert's increment, so two sidechained inserts on this track
    /// never share (and double-advance) a single ring.
    sc_main_delays: [CompensationDelay; daw_core::MAX_TRACK_EFFECTS],
    /// Offline engines grow a too-short line in place before using it
    /// (allocation is fine off the audio callback); live engines request
    /// growth from the host instead.
    inline_growth: bool,
    volume: f32,
    pan: f32,
    /// Pre-fader utility targets: trim gain (linear), phase factor (±1),
    /// stereo width. The `*_current` twins are smoothed per sample.
    util_trim_target: f32,
    util_trim_current: f32,
    util_phase_target: f32,
    util_phase_current: f32,
    util_width_target: f32,
    util_width_current: f32,
    /// Compiled host modulators + runtime state (fixed-size, RT-safe).
    modulators: [Option<CompiledModulator>; MAX_MODULATORS],
    mod_runtime: [ModRuntime; MAX_MODULATORS],
    /// Pre-instrument note FX chain.
    note_fx: TrackNoteFxChain,
    /// Automation overrides for `volume` / `pan` (set per render chunk).
    auto_volume: Option<f32>,
    /// This slot is a VCA fader: it outputs no audio.
    is_vca: bool,
    /// The VCA scaling this slot (`0` = none).
    vca: u64,
    /// The VCA's gain this control block (`1.0` without a VCA).
    vca_gain: f32,
    /// A VCA mute gates the member (including pre-fader sends); zero gain does not.
    vca_muted: bool,
    auto_pan: Option<f32>,
    /// Send-level automation overrides, indexed like `sends`.
    auto_sends: [Option<f32>; MAX_RETURNS],
    muted: bool,
    solo: bool,
    frozen: bool,
    current_gain_l: f32,
    current_gain_r: f32,
    /// Smoothed mute/solo gate for pre-fader send taps. Independent of the
    /// fader gain: volume 0 still feeds pre-fader sends (gate 1), while
    /// mute/solo-gating ramps smoothly instead of clicking.
    current_gate: f32,
    block_peak_l: f32,
    block_peak_r: f32,
    /// This chunk's peak, reset at the start of every `render_chunk` and
    /// latched into `last_chunk_peak` at its end. Kept separate from the
    /// per-callback block peaks so a callback spanning several sub-chunks
    /// still reports per-chunk envelope peaks correctly.
    chunk_peak_l: f32,
    chunk_peak_r: f32,
    /// Previous chunk's peak, read by modulation at chunk start (block
    /// peaks are reset before rendering, so they always read 0 there).
    /// Deliberately NOT cleared by `reset_block_peaks`.
    last_chunk_peak: f32,
    /// Offline stem renders only: render normally (sends, groups, meter)
    /// but never sum the dry output into the master bus.
    dry_muted: bool,
    /// Return buses take their input from sends instead of the synth, clips and instrument.
    is_return: bool,
    /// Group buses sum member tracks' outputs instead of the synth/clips.
    is_group: bool,
    /// Group bus this track sums into (0 = Master).
    output_bus: u64,
    /// Direct stereo hardware output pair (bypasses output bus and Master).
    hardware_output: Option<u8>,
    /// Live MIDI routing: enabled port mask, optional channel filter, and
    /// whether this track receives live input.
    midi_in_port_mask: u8,
    midi_in_channel: Option<u8>,
    midi_armed: bool,
    monitor_map: Option<crate::audio_input::InputChannelMap>,
    /// Hardware MIDI output port and channel (`None` = no output).
    midi_out_port: Option<u8>,
    /// Sequenced hardware has no audio fader after the MIDI cable.
    hardware_sequence_suppressed: bool,
    midi_out_channel: u8,
    hardware_live: HardwareMidiState,
    hardware_sequenced: HardwareSequenced,
    /// Original sequence ID for each direct hardware key. Allocated once
    /// off the audio thread; only keys set in `direct` have a valid entry.
    hardware_note_ids: Box<[[u64; 128]]>,
    /// Post-fader (or pre-fader) sends `(return_id, target level, pre_fader)`; id 0 is unused.
    sends: [(u64, f32, bool); MAX_RETURNS],
    send_current: [f32; MAX_RETURNS],
    /// This block's rendered post-fader output (aligned/metered path).
    out_l: Vec<f32>,
    out_r: Vec<f32>,
    /// Sidechain tap: this block's post-fader output captured *before*
    /// track compensation, so an unrelated latent track delaying every
    /// track's compensation cannot shift this track's sidechain trigger
    /// relative to a zero-latency consumer's inserts.
    sc_history: [Vec<f32>; 2],
    sc_tap_l: Vec<f32>,
    sc_tap_r: Vec<f32>,
    /// Frames of `sc_tap_*` written by the latest snapshot. A consumer in
    /// a longer sub-slice than the source's last rendered slice must
    /// zero-fill past this instead of copying stale tail samples left
    /// from older slices.
    sc_tap_frames: usize,
    /// Master-bus sidechain tap accumulated across the sub-slices of one
    /// outer chunk. `sc_tap_*` holds only the latest sub-slice (the
    /// sequencer splits chunks at note/control/loop events and later
    /// sub-slices overwrite earlier ones at index 0), but master inserts
    /// run after the whole chunk, so they read this accumulation instead.
    /// Zeroed at each chunk start (`TrackMixer::begin_master_sidechain_chunk`).
    master_sc_l: Vec<f32>,
    master_sc_r: Vec<f32>,
}

/// Summed send input for one return bus during a block.
struct ReturnInput {
    track_id: u64,
    left: Vec<f32>,
    right: Vec<f32>,
}

#[derive(Clone, Copy)]
struct TrackParams {
    track_id: u64,
    frozen: bool,
    patch: SynthPatch,
    volume: f32,
    pan: f32,
    muted: bool,
    solo: bool,
    filter: FilterParams,
}

/// Longest end-to-end path latency the mixer compensates (nested buses add
/// up along a path). Longer paths are clamped and reported as capped.
pub(crate) const MAX_PATH_LATENCY: usize = 2 * MAX_CHAIN_LATENCY;

/// Maximum capacity of each channel delay line: dry, output edge, stem
/// alignment, one per send slot, then one per insert sidechain plus one
/// sidechain main-path line per insert. Hardware-direct nodes include the
/// Master insert latency on their output edge so every hardware pair stays
/// aligned with the main mix.
pub(crate) const MAX_OUTPUT_DELAY: usize = MAX_PATH_LATENCY + MAX_CHAIN_LATENCY;
const DELAY_LINE_MAX: [usize;
    3 + MAX_RETURNS + daw_core::MAX_TRACK_EFFECTS + daw_core::MAX_TRACK_EFFECTS] = {
    let mut lines = [MAX_PATH_LATENCY;
        3 + MAX_RETURNS + daw_core::MAX_TRACK_EFFECTS + daw_core::MAX_TRACK_EFFECTS];
    lines[0] = MAX_PLUGIN_LATENCY;
    lines[1] = MAX_OUTPUT_DELAY;
    lines
};

/// Per-node signal-path timing for one block (Plan 5.1), indexed by mixer
/// slot. Computed from routing (output buses, sends) and current plug-in
/// latencies, never from project track order. Every path reaches the
/// master at `master`; every node's input is aligned at `arrival`.
#[derive(Clone, Copy)]
struct PathLatencies {
    /// When the node's input is complete (latest feeder/sender output).
    arrival: [u32; MAX_TRACKS],
    /// When the node's processed output exists: `arrival + own latency`.
    /// Fader, sends and sidechain taps all sit here.
    out_time: [u32; MAX_TRACKS],
    /// Delay applied on the node's output edge (to its bus or master).
    out_delay: [u32; MAX_TRACKS],
    /// Delay applied to each send edge (indexed like `TrackChannel::sends`).
    send_delay: [[u32; MAX_RETURNS]; MAX_TRACKS],
    /// Per-insert sidechain re-timing: delay to apply to the source tap
    /// so it lands at this insert's input time. Zero when the tap would
    /// need negative delay (see `sc_main_delay`).
    sc_delay: [[i32; daw_core::MAX_TRACK_EFFECTS]; MAX_TRACKS],
    /// Cumulative main-path delay that must be in effect *before* insert
    /// `fx` for its sidechain to align (the consumer's own latency in
    /// `out_time` includes the final total).
    sc_main_delay: [[u32; daw_core::MAX_TRACK_EFFECTS]; MAX_TRACKS],
    /// Arrival of every path at the master bus (= reported mix latency).
    master: u32,
    /// Some chain or path was longer than the compensation buffers.
    capped: bool,
}

type PendingMod = (u64, f32, [ModTarget; MAX_MOD_TARGETS], usize);

/// Pre-allocated multi-track synth + filter + mixer rack receiving events from [`Sequencer`].
struct TrackMixer {
    channels: Vec<TrackChannel>,
    returns: Vec<ReturnInput>,
    /// Summed member input for one group bus during a block.
    groups: Vec<ReturnInput>,
    /// Sidechain scratch (source channel's rendered output, copied per effect).
    sc_scratch_l: Vec<f32>,
    sc_scratch_r: Vec<f32>,
    /// One send edge's scaled, delayed signal (reused per send).
    send_scratch_l: Vec<f32>,
    send_scratch_r: Vec<f32>,
    /// Frames accumulated into the channels' `master_sc_*` buffers for the
    /// current outer chunk (see `begin_master_sidechain_chunk`).
    master_sc_frames: usize,
    /// Frame count of the previous `render_chunk` sub-slice. A pass-0
    /// consumer sidechaining from a group/return hears that sub-slice's
    /// tap, stale by exactly this many frames (see `path_latencies`).
    offline_sidechains: bool,
    last_render_frames: usize,
    /// Routing plan (path latencies, render order) cached for one callback.
    plan: plan_cache::PlanCache,
    /// One re-timing line per master insert. A master sidechain tap is
    /// captured at the source's output time; these lines delay it to the
    /// insert's input (master arrival plus every earlier master insert's
    /// latency), so a ducking trigger hears the same audio it affects.
    master_sc_delays: [CompensationDelay; daw_core::MAX_TRACK_EFFECTS],
    /// Source track selected for each master delay line. A routing change
    /// resets the line so samples from the previous source cannot bleed in.
    master_sc_sources: [u64; daw_core::MAX_TRACK_EFFECTS],
    clap_rack: ClapPluginRack,
    audio_clips: AudioClips,
    scratch_l: Vec<f32>,
    scratch_r: Vec<f32>,
    /// Per-pair accumulators for tracks/buses routed directly to hardware
    /// outputs. Cleared once per outer render chunk; sub-slices append.
    direct_l: [Vec<f32>; MAX_OUTPUT_PAIRS],
    direct_r: [Vec<f32>; MAX_OUTPUT_PAIRS],
    /// Offline stem renders: selected node ids whose post-fader,
    /// post-compensation output is summed instead of the master mix.
    stem_taps: [u64; MAX_TRACKS],
    stem_tap_count: usize,
    tap_l: Vec<f32>,
    tap_r: Vec<f32>,
    gain_smooth_coeff: f32,
    signature: SignatureMap,
    metronome: Metronome,
    reference: ReferenceMonitor,
    /// Last value sent for each plug-in parameter lane, `(track, slot, param, value)`,
    /// so automation only sends events when the value moves.
    param_sent: Vec<(u64, u8, u32, f64)>,
    /// One raw stream, routed to individual channel strips.
    monitor: Option<Box<MonitorFeed>>,
    /// Fixed-size pending queues filled during `advance_modulation` and
    /// replayed after channel borrows end (no RT allocation).
    // Heap-allocated at construction: 128 × 128-note buffers inline would
    // overflow the stack of every `TrackMixer` temporary.
    pending_fx: Box<[(u64, FxOut)]>,
    pending_fx_count: usize,
    pending_mods: Box<[PendingMod]>,
    pending_mods_count: usize,
    /// Hardware MIDI output queue (UI-owned consumer).
    hardware_gate_dirty: bool,
    midi_out_tx: Producer<MidiOutPacket>,
    /// Frames left in the current control block (`0` = the next chunk
    /// starts a new one). See [`CONTROL_BLOCK_FRAMES`].
    control_frames_left: usize,
    telemetry: Arc<SharedTelemetry>,
    field_bands: bands::BandMeters,
    scope_scratch: [f32; SCOPE_SAMPLES],
    /// Samples accumulated into `scope_scratch` for the current outer chunk
    /// (sequencer sub-slices append at this offset; see `publish_scope_chunk`).
    scope_offset: usize,
}

enum AudioClips {
    Legacy(Box<AudioClipSchedule>),
    Prepared(Box<PreparedAudioClips>),
}

impl AudioClips {
    fn into_garbage(self) -> Garbage {
        match self {
            Self::Legacy(schedule) => Garbage::AudioClips(schedule),
            Self::Prepared(schedule) => Garbage::PreparedAudioClips(schedule),
        }
    }
}

const MIDI_CHANNELS: usize = 16;
const MIDI_SOURCES: usize = MAX_MIDI_IN_PORTS * MIDI_CHANNELS;

/// Allocation-free bit set over mixer slots, sized for [`MAX_TRACKS`].
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
struct SlotMask([u64; MAX_TRACKS.div_ceil(u64::BITS as usize)]);

impl SlotMask {
    const EMPTY: Self = Self([0; MAX_TRACKS.div_ceil(u64::BITS as usize)]);

    fn insert(&mut self, index: usize) {
        if index < MAX_TRACKS {
            self.0[index / 64] |= 1_u64 << (index % 64);
        }
    }

    fn remove(&mut self, index: usize) -> bool {
        if index >= MAX_TRACKS {
            return false;
        }
        let word = &mut self.0[index / 64];
        let bit = 1_u64 << (index % 64);
        let had = *word & bit != 0;
        *word &= !bit;
        had
    }

    fn contains(self, index: usize) -> bool {
        index < MAX_TRACKS && (self.0[index / 64] >> (index % 64)) & 1 != 0
    }

    fn is_empty(self) -> bool {
        self.0.iter().all(|word| *word == 0)
    }

    fn union(self, other: Self) -> Self {
        let mut out = Self::EMPTY;
        for (slot, (a, b)) in out.0.iter_mut().zip(self.0.into_iter().zip(other.0)) {
            *slot = a | b;
        }
        out
    }

    /// Bits in `self` that are not in `other`.
    fn and_not(self, other: Self) -> Self {
        let mut out = Self::EMPTY;
        for (slot, (a, b)) in out.0.iter_mut().zip(self.0.into_iter().zip(other.0)) {
            *slot = a & !b;
        }
        out
    }

    fn take_first(&mut self) -> Option<usize> {
        for (word_index, word) in self.0.iter_mut().enumerate() {
            if *word != 0 {
                let bit = word.trailing_zeros() as usize;
                *word &= *word - 1;
                return Some(word_index * 64 + bit);
            }
        }
        None
    }
}

/// Each entry holds the mixer slots reached by one input port/channel.
/// Live synth and CLAP keys are pitch-based on a track, so overlapping
/// sources share a voice until the last owner releases it.
type MidiOwners = [SlotMask; MIDI_SOURCES];

/// Returns the slots to release and trigger for this source. A repeated
/// press by the sole owner still retriggers the key.
fn change_midi_owners(
    owners: &mut MidiOwners,
    source: usize,
    targets: SlotMask,
) -> (SlotMask, SlotMask) {
    let previous = std::mem::replace(&mut owners[source], SlotMask::EMPTY);
    let others = owners
        .iter()
        .fold(SlotMask::EMPTY, |all, mask| all.union(*mask));
    owners[source] = targets;
    (
        previous.and_not(targets).and_not(others),
        targets.and_not(others),
    )
}

fn midi_slots(mut mask: SlotMask) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || mask.take_first())
}

/// Real-time audio engine driving the sequencer, multi-track mixer, effects, and lock-free IPC.
pub struct AudioEngine {
    cues: cues::CueState,
    sequencer: Sequencer,
    mixer: TrackMixer,
    sample_rate: u32,
    sample_position: u64,
    current_master_gain: f32,
    target_master_gain: f32,
    /// Master fader automation override for the current chunk, if any.
    auto_master_volume: Option<f32>,
    /// Master mono compatibility check (target + smoothed amount `0.0..=1.0`).
    master_mono: bool,
    master_mono_current: f32,
    output_soft_clip: bool,
    /// Device monitor signals are not part of a printed master mix.
    include_hardware_monitor: bool,
    /// Hardware output pair test tone (Audio settings), if sounding.
    output_test: Option<output_test::OutputTestTone>,
    /// Plug-in node swaps applied per callback (see `drain_clap_commands`).
    clap_swaps_per_callback: usize,
    /// Total CLAP commands, core commands and MIDI events processed per call.
    clap_commands_per_callback: usize,
    command_budget: usize,
    midi_event_budget: usize,
    gain_smooth_coeff: f32,
    scratch_left: Vec<f32>,
    scratch_right: Vec<f32>,
    cmd_rx: Consumer<Command>,
    midi_in_rxs: [Consumer<TaggedMidiEvent>; MAX_MIDI_IN_PORTS],
    /// MIDI Learn mappings, applied to hardware input on this thread.
    midi_control: Box<MidiControlMap>,
    midi_control_tx: Producer<MidiControlFeedback>,
    /// Current-song actions refused because the UI could not receive their result.
    midi_control_rejected: u64,
    armed_track_id: Arc<AtomicU64>,
    /// Legacy single-track routing applies until the first per-track command.
    explicit_midi_arming: bool,
    /// Indexed by pitch, then input port/channel. Allocated off the audio thread.
    midi_held: Box<[MidiOwners]>,
    live_damper: MidiOwners,
    telemetry: Arc<SharedTelemetry>,
    garbage_tx: Producer<Garbage>,
    garbage_overflow: [Option<Garbage>; GARBAGE_OVERFLOW_SLOTS],
    clap_cmd_rx: Consumer<ClapTrackCommand>,
    clap_garbage_tx: Producer<ClapPluginGarbage>,
    clap_garbage_overflow: [Option<ClapPluginGarbage>; GARBAGE_OVERFLOW_SLOTS],
    monitor_garbage_tx: Producer<Box<MonitorFeed>>,
    last_block_frames: u32,
    loudness: Box<crate::loudness::LoudnessMeter>,
    loudness_was_playing: bool,
    /// Audition preview gain (linear), default 0.5 (-6 dB) so previews
    /// never blast at full scale (UX Batch 2).
    preview_gain: f32,
    preview: Option<Arc<DecodedAudio>>,
    preview_pos: f64,
    preview_active: bool,
    /// Requests for larger compensation delay buffers (growable engines).
    delay_grow_tx: Producer<DelayGrowRequest>,
}

fn sanitize_volume(volume: f32) -> f32 {
    if volume.is_finite() {
        volume.clamp(0.0, 1.5)
    } else {
        0.8
    }
}

fn sanitize_pan(pan: f32) -> f32 {
    if pan.is_finite() {
        pan.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

#[inline]
fn soft_clip(sample: f32) -> f32 {
    if !sample.is_finite() {
        return 0.0;
    }
    let abs = sample.abs();
    if abs <= 0.85 {
        sample
    } else {
        let excess = abs - 0.85;
        let compressed = 0.85 + 0.15 * (excess / 0.15).tanh();
        sample.signum() * compressed.min(1.0)
    }
}

/// Follows the same sample-accurate slices as clips, including split loop
/// passes. Keep B primed on A so switching never restarts its latency line.
struct ReferenceMonitor {
    audio: Option<Arc<DecodedAudio>>,
    listen: bool,
    gain: f32,
    blend: f32,
    offset: usize,
    left: [f32; CONTROL_BLOCK_FRAMES],
    right: [f32; CONTROL_BLOCK_FRAMES],
    delay: CompensationDelay,
}

impl ReferenceMonitor {
    fn new() -> Self {
        Self {
            audio: None,
            listen: false,
            gain: 1.0,
            blend: 0.0,
            offset: 0,
            left: [0.0; CONTROL_BLOCK_FRAMES],
            right: [0.0; CONTROL_BLOCK_FRAMES],
            delay: CompensationDelay::new(MAX_PATH_LATENCY + MAX_CHAIN_LATENCY),
        }
    }

    fn render_slice(&mut self, frames: usize, ctx: Option<AudioRenderContext<'_>>) {
        let start = self.offset;
        self.offset += frames;
        let left = &mut self.left[start..self.offset];
        let right = &mut self.right[start..self.offset];
        left.fill(0.0);
        right.fill(0.0);
        let (Some(audio), Some(ctx)) = (&self.audio, ctx.filter(|ctx| ctx.playing)) else {
            return;
        };
        let step = f64::from(audio.sample_rate.max(1)) / f64::from(ctx.sample_rate.max(1));
        let total = audio.frame_count();
        for i in 0..frames {
            let pos = ctx.start_sample.saturating_add(i as u64) as f64 * step;
            let index = pos as usize;
            if index >= total {
                break;
            }
            let frac = pos.fract() as f32;
            left[i] = hermite_at(audio.left_slice(), index, frac);
            right[i] = hermite_at(audio.right_slice(), index, frac);
        }
    }

    fn monitor(&mut self, left: &mut [f32], right: &mut [f32], latency: usize, rate: u32) {
        if self.audio.is_none() {
            return;
        }
        self.delay.process(
            latency,
            &mut self.left[..self.offset],
            &mut self.right[..self.offset],
        );
        let step = 1.0 / (rate as f32 * 0.005).max(1.0);
        for i in 0..left.len() {
            self.blend = if self.listen {
                (self.blend + step).min(1.0)
            } else {
                (self.blend - step).max(0.0)
            };
            if self.blend > 0.0 {
                left[i] = left[i] * (1.0 - self.blend) + self.left[i] * self.gain * self.blend;
                right[i] = right[i] * (1.0 - self.blend) + self.right[i] * self.gain * self.blend;
            }
        }
    }
}

fn compute_gain_smooth_coeff(sample_rate: u32) -> f32 {
    let tau_samples = (0.01_f32 * sample_rate as f32).max(1.0);
    1.0 - (-1.0 / tau_samples).exp()
}
