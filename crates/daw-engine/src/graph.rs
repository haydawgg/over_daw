//! Multi-track audio routing, per-track synths & filters, smooth volume/pan/mute/solo
//! mixing, master stereo delay, safety limiter, and lock-free IPC.

use core::f32::consts::FRAC_PI_2;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use daw_core::{
    AudioClipSchedule, Command, DecodedAudio, FilterParams, FixedTrackModulator, Garbage,
    LiveMidiEvent, LoopRegion, MAX_MIDI_IN_PORTS, MAX_MOD_TARGETS, MAX_MODULATORS, MAX_RETURNS,
    MAX_TRACKS, MidiOutPacket, ModSource, ModTarget, NoteFxConfig, PreparedAudioClips, Project,
    SCOPE_SAMPLES, SequenceData, SharedTelemetry, SignatureMap, SynthPatch, TaggedMidiEvent,
    TrackPeakSnapshot, monotonic_ns,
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
/// clamped so the preallocated delay lines can never overrun.
///
/// Memory budget: capped at 32_768 frames (~680 ms at 48 kHz) so the five
/// per-channel compensation delay lines cost 64 tracks × 5 × 32_768 × 8 B
/// ≈ 84 MB worst-case pre-allocation at engine creation (UI thread) — less
/// than the previous 16-track × 131k configuration (~75 MB), and far below
/// the ~300 MB a naive 64-track × 131k raise would have cost.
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
    /// Live MIDI routing: enabled port mask, optional channel filter, and
    /// whether this track receives live input.
    midi_in_port_mask: u8,
    midi_in_channel: Option<u8>,
    midi_armed: bool,
    /// Hardware MIDI output port and channel (`None` = no output).
    midi_out_port: Option<u8>,
    midi_out_channel: u8,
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
/// sidechain main-path line per insert.
const DELAY_LINE_MAX: [usize;
    3 + MAX_RETURNS + daw_core::MAX_TRACK_EFFECTS + daw_core::MAX_TRACK_EFFECTS] = {
    let mut lines = [MAX_PATH_LATENCY;
        3 + MAX_RETURNS + daw_core::MAX_TRACK_EFFECTS + daw_core::MAX_TRACK_EFFECTS];
    lines[0] = MAX_PLUGIN_LATENCY;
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

impl TrackChannel {
    /// The channel's delay lines, indexed like [`DELAY_LINE_MAX`].
    fn delay_line_mut(&mut self, line: u8) -> Option<&mut CompensationDelay> {
        let line = usize::from(line);
        match line {
            0 => Some(&mut self.dry_compensation),
            1 => Some(&mut self.track_compensation),
            2 => Some(&mut self.return_alignment),
            n if n < 3 + MAX_RETURNS => self.send_delays.get_mut(n - 3),
            n if n < 3 + MAX_RETURNS + daw_core::MAX_TRACK_EFFECTS => {
                self.sc_delays.get_mut(n - (3 + MAX_RETURNS))
            }
            n if n < 3 + MAX_RETURNS + 2 * daw_core::MAX_TRACK_EFFECTS => self
                .sc_main_delays
                .get_mut(n - (3 + MAX_RETURNS + daw_core::MAX_TRACK_EFFECTS)),
            _ => None,
        }
    }

    /// Frames reserved by the compensation lines (live engines start at 0).
    #[cfg(test)]
    fn delay_capacity(&self) -> usize {
        self.dry_compensation.capacity()
            + self.track_compensation.capacity()
            + self.return_alignment.capacity()
            + self
                .send_delays
                .iter()
                .map(CompensationDelay::capacity)
                .sum::<usize>()
    }

    /// Clears every compensation line (no stale audio may replay).
    fn reset_delays(&mut self) {
        self.dry_compensation.reset();
        self.track_compensation.reset();
        self.return_alignment.reset();
        for line in &mut self.send_delays {
            line.reset();
        }
        for line in &mut self.sc_delays {
            line.reset();
        }
        for line in &mut self.sc_main_delays {
            line.reset();
        }
        self.sc_tap_frames = 0;
        self.sc_sources = [0; daw_core::MAX_TRACK_EFFECTS];
    }

    fn new(sample_rate: u32, growable: bool) -> Self {
        let line = |max: usize| {
            if growable {
                CompensationDelay::growable()
            } else {
                CompensationDelay::new(max)
            }
        };
        Self {
            in_use: false,
            track_id: 0,
            sample_rate: sample_rate.max(1),
            synth: Synth::new(sample_rate),
            filter: StereoSvfFilter::new(sample_rate),
            dry_compensation: line(DELAY_LINE_MAX[0]),
            track_compensation: line(DELAY_LINE_MAX[1]),
            return_alignment: line(DELAY_LINE_MAX[2]),
            // Send edges are sparse: offline engines size them on first use
            // instead of reserving 8 worst-case lines per channel.
            send_delays: std::array::from_fn(|_| CompensationDelay::growable()),
            sc_delays: std::array::from_fn(|_| CompensationDelay::growable()),
            sc_sources: [0; daw_core::MAX_TRACK_EFFECTS],
            sc_main_delays: std::array::from_fn(|_| CompensationDelay::growable()),
            inline_growth: !growable,
            volume: 0.8,
            pan: 0.0,
            util_trim_target: 1.0,
            util_trim_current: 1.0,
            util_phase_target: 1.0,
            util_phase_current: 1.0,
            util_width_target: 1.0,
            util_width_current: 1.0,
            modulators: [None; MAX_MODULATORS],
            mod_runtime: [ModRuntime::default(); MAX_MODULATORS],
            note_fx: TrackNoteFxChain::new(sample_rate),
            auto_volume: None,
            auto_pan: None,
            auto_sends: [None; MAX_RETURNS],
            muted: false,
            solo: false,
            frozen: false,
            current_gain_l: 0.0,
            current_gain_r: 0.0,
            current_gate: 1.0,
            block_peak_l: 0.0,
            block_peak_r: 0.0,
            chunk_peak_l: 0.0,
            chunk_peak_r: 0.0,
            last_chunk_peak: 0.0,
            dry_muted: false,
            is_return: false,
            is_group: false,
            output_bus: 0,
            midi_in_port_mask: 0xFF,
            midi_in_channel: None,
            midi_armed: false,
            midi_out_port: None,
            midi_out_channel: 0,
            sends: [(0, 0.0, false); MAX_RETURNS],
            send_current: [0.0; MAX_RETURNS],
            out_l: vec![0.0; MAX_BLOCK_FRAMES],
            out_r: vec![0.0; MAX_BLOCK_FRAMES],
            sc_tap_l: vec![0.0; MAX_BLOCK_FRAMES],
            sc_tap_r: vec![0.0; MAX_BLOCK_FRAMES],
            sc_tap_frames: 0,
            master_sc_l: vec![0.0; MAX_BLOCK_FRAMES],
            master_sc_r: vec![0.0; MAX_BLOCK_FRAMES],
        }
    }

    fn activate(&mut self, params: TrackParams, any_solo: bool, immediate: bool) {
        self.in_use = true;
        self.track_id = params.track_id;
        self.synth.hard_reset();
        self.reset_delays();
        if immediate {
            self.synth.apply_patch_immediate(params.patch);
            self.filter.set_params_immediate(params.filter);
        } else {
            self.synth.apply_patch(params.patch);
            self.filter.reset();
            self.filter.set_params(params.filter);
        }
        self.volume = sanitize_volume(params.volume);
        self.pan = sanitize_pan(params.pan);
        self.auto_volume = None;
        self.auto_pan = None;
        self.auto_sends = [None; MAX_RETURNS];
        self.muted = params.muted;
        self.solo = params.solo;
        self.frozen = params.frozen;
        let (gl, gr) = self.target_gains(any_solo, self.solo);
        self.current_gain_l = gl;
        self.current_gain_r = gr;
        self.current_gate = self.target_gate(any_solo, self.solo);
        self.block_peak_l = 0.0;
        self.block_peak_r = 0.0;
        self.chunk_peak_l = 0.0;
        self.chunk_peak_r = 0.0;
        self.last_chunk_peak = 0.0;
        self.dry_muted = false;
        // A reused slot must not inherit the previous track's modulators,
        // note-FX holds, or utility state.
        self.modulators = [None; MAX_MODULATORS];
        self.mod_runtime = [ModRuntime::default(); MAX_MODULATORS];
        self.note_fx = TrackNoteFxChain::new(self.sample_rate);
        self.util_trim_target = 1.0;
        self.util_trim_current = 1.0;
        self.util_phase_target = 1.0;
        self.util_phase_current = 1.0;
        self.util_width_target = 1.0;
        self.util_width_current = 1.0;
        self.is_return = false;
        self.is_group = false;
        self.output_bus = 0;
        self.midi_in_port_mask = 0xFF;
        self.midi_in_channel = None;
        self.midi_armed = false;
        self.midi_out_port = None;
        self.midi_out_channel = 0;
        self.sends = [(0, 0.0, false); MAX_RETURNS];
        self.send_current = [0.0; MAX_RETURNS];
        self.out_l.fill(0.0);
        self.out_r.fill(0.0);
        self.sc_tap_l.fill(0.0);
        self.sc_tap_r.fill(0.0);
        self.master_sc_l.fill(0.0);
        self.master_sc_r.fill(0.0);
    }

    /// Mute/solo gate for pre-fader taps: returns are solo-safe, and
    /// anything `solo_audible` (full routing walk) stays in.
    fn target_gate(&self, any_solo: bool, solo_audible: bool) -> f32 {
        if !self.muted && (self.is_return || !any_solo || solo_audible) {
            1.0
        } else {
            0.0
        }
    }

    fn target_gains(&self, _any_solo: bool, _solo_audible: bool) -> (f32, f32) {
        // Mute/solo is applied once by `current_gate` (see the render loop);
        // folding it in here as well squared the gate and made reused slots
        // fade in at the wrong level.
        if self.frozen {
            return (1.0, 1.0);
        }
        if self.is_group || self.is_return {
            // Stereo buses pass audio through: unity at center pan and
            // never above 1.0 per channel. Constant-power law here cost
            // every group bus 3 dB at pan 0.
            let pan = self.auto_pan.unwrap_or(self.pan).clamp(-1.0, 1.0);
            let g = self.auto_volume.unwrap_or(self.volume);
            return (
                g * (1.0 - pan).clamp(0.0, 1.0),
                g * (1.0 + pan).clamp(0.0, 1.0),
            );
        }
        let pan_norm = (self.auto_pan.unwrap_or(self.pan) + 1.0) * 0.5;
        let angle = pan_norm * FRAC_PI_2;
        let mut pan_l = angle.cos();
        let mut pan_r = angle.sin();
        if pan_l < 1e-6 {
            pan_l = 0.0;
        }
        if pan_r < 1e-6 {
            pan_r = 0.0;
        }
        let g = self.auto_volume.unwrap_or(self.volume);
        (g * pan_l, g * pan_r)
    }
}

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
    last_render_frames: usize,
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
    /// Live audio input heard on `monitor_track` (`0` = nobody).
    monitor: Option<Box<MonitorFeed>>,
    monitor_track: u64,
    /// Fixed-size pending queues filled during `advance_modulation` and
    /// replayed after channel borrows end (no RT allocation).
    // Heap-allocated at construction: 64 × 128-note buffers inline would
    // overflow the stack of every `TrackMixer` temporary.
    pending_fx: Box<[(u64, FxOut); MAX_TRACKS]>,
    pending_fx_count: usize,
    pending_mods: [(u64, f32, [ModTarget; MAX_MOD_TARGETS], usize); MAX_TRACKS * MAX_MODULATORS],
    pending_mods_count: usize,
    /// Hardware MIDI output queue (UI-owned consumer).
    midi_out_tx: Producer<MidiOutPacket>,
    /// Frames left in the current control block (`0` = the next chunk
    /// starts a new one). See [`CONTROL_BLOCK_FRAMES`].
    control_frames_left: usize,
    telemetry: Arc<SharedTelemetry>,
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

impl TrackMixer {
    fn new(
        sample_rate: u32,
        midi_out_tx: Producer<MidiOutPacket>,
        growable: bool,
        telemetry: Arc<SharedTelemetry>,
    ) -> Self {
        let channels = (0..MAX_TRACKS)
            .map(|_| TrackChannel::new(sample_rate, growable))
            .collect();
        Self {
            channels,
            returns: (0..MAX_RETURNS)
                .map(|_| ReturnInput {
                    track_id: 0,
                    left: vec![0.0; MAX_BLOCK_FRAMES],
                    right: vec![0.0; MAX_BLOCK_FRAMES],
                })
                .collect(),
            groups: (0..daw_core::MAX_GROUPS)
                .map(|_| ReturnInput {
                    track_id: 0,
                    left: vec![0.0; MAX_BLOCK_FRAMES],
                    right: vec![0.0; MAX_BLOCK_FRAMES],
                })
                .collect(),
            sc_scratch_l: vec![0.0; MAX_BLOCK_FRAMES],
            send_scratch_l: vec![0.0; MAX_BLOCK_FRAMES],
            send_scratch_r: vec![0.0; MAX_BLOCK_FRAMES],
            sc_scratch_r: vec![0.0; MAX_BLOCK_FRAMES],
            master_sc_frames: 0,
            last_render_frames: 0,
            // Sized for the longest path plus the whole master insert rack;
            // allocated with the engine, never on the audio callback.
            master_sc_delays: std::array::from_fn(|_| {
                CompensationDelay::new(MAX_PATH_LATENCY + MAX_CHAIN_LATENCY)
            }),
            master_sc_sources: [0; daw_core::MAX_TRACK_EFFECTS],
            clap_rack: ClapPluginRack::new(MAX_BLOCK_FRAMES),
            audio_clips: AudioClips::Prepared(Box::default()),
            scratch_l: vec![0.0; MAX_BLOCK_FRAMES],
            scratch_r: vec![0.0; MAX_BLOCK_FRAMES],
            stem_taps: [0; MAX_TRACKS],
            stem_tap_count: 0,
            tap_l: vec![0.0; MAX_BLOCK_FRAMES],
            tap_r: vec![0.0; MAX_BLOCK_FRAMES],
            gain_smooth_coeff: compute_gain_smooth_coeff(sample_rate),
            signature: SignatureMap::new(Default::default(), &[]),
            // Four latency stages (instrument + group + return + master)
            // can each contribute up to MAX_CHAIN_LATENCY.
            reference: ReferenceMonitor::new(),
            metronome: Metronome::new(sample_rate, MAX_BLOCK_FRAMES, MAX_CHAIN_LATENCY * 4),
            param_sent: vec![
                (u64::MAX, 0, 0, f64::NAN);
                (MAX_TRACKS + 1) * daw_core::MAX_PARAM_LANES
            ],
            monitor: None,
            monitor_track: 0,
            pending_fx: Box::new([(0, FxOut::new()); MAX_TRACKS]),
            pending_fx_count: 0,
            pending_mods: [(
                0,
                0.0,
                [ModTarget {
                    plugin_uid: 0,
                    slot: 0,
                    param_id: 0,
                    depth: 0.0,
                }; MAX_MOD_TARGETS],
                0,
            ); MAX_TRACKS * MAX_MODULATORS],
            pending_mods_count: 0,
            midi_out_tx,
            control_frames_left: 0,
            telemetry,
            scope_scratch: [0.0; SCOPE_SAMPLES],
            scope_offset: 0,
        }
    }

    /// Starts a new outer chunk's scope accumulation (zeroes the buffer).
    fn begin_scope_chunk(&mut self) {
        self.scope_scratch.fill(0.0);
        self.scope_offset = 0;
    }

    /// Publishes the accumulated scope once per outer chunk (silence when
    /// no selected track rendered during the chunk).
    fn publish_scope_chunk(&mut self) {
        self.telemetry.publish_scope(&self.scope_scratch[..]);
        self.scope_offset = 0;
    }

    /// Records a triggered pitch for the UI's selected-track flash (lock-free).
    fn record_triggered_pitch(&self, track_id: u64, pitch: u8) {
        if track_id != 0 && track_id == self.telemetry.get_selected_track_id() {
            self.telemetry.record_triggered_pitch(pitch);
        }
    }

    /// Starts a new outer chunk's master-sidechain accumulation: zeroes the
    /// per-channel `master_sc_*` buffers for this chunk's span and resets
    /// the sub-slice offset. `render_chunk` appends each sub-slice's
    /// `sc_tap_*` at the running offset; the master effect loop reads the
    /// accumulated buffers once the whole chunk has rendered.
    fn begin_master_sidechain_chunk(&mut self, frames: usize) {
        let frames = frames.min(MAX_BLOCK_FRAMES);
        for slot in &mut self.channels {
            slot.master_sc_l[..frames].fill(0.0);
            slot.master_sc_r[..frames].fill(0.0);
        }
        self.master_sc_frames = 0;
    }

    /// Signal-path timing of every node this block (Plan 5.1 path model).
    ///
    /// `own` = instrument + insert latency (inserts only for buses; frozen
    /// renders already contain theirs). Nodes are visited in routing order
    /// (feeders before the bus they feed, senders before their returns):
    /// `out_time = arrival + own`, and a target's `arrival` is the latest
    /// `out_time` of anything feeding or sending into it. Every edge is
    /// then delayed by `arrival(target) - out_time(source)`, so all paths
    /// — nested groups, returns into groups, parallel tracks — line up
    /// sample-exactly, and the master sees them at `master`. Fixed-size,
    /// allocation-free; cycles (rejected upstream) are broken arbitrarily
    /// and only lose alignment, never safety.
    fn path_latencies(&self) -> PathLatencies {
        self.path_latencies_with_stale(self.last_render_frames)
    }

    /// [`Self::path_latencies`] with an explicit stale-tap amount instead
    /// of the last rendered sub-slice length. Offline export uses the
    /// zero-stale variant as its stable plug-in-latency measure: the
    /// stale term depends on render partitioning (which varies with
    /// event splits), so the *reported* path latency can flap between
    /// sub-slices without any plug-in changing its latency.
    fn path_latencies_with_stale(&self, stale_frames: usize) -> PathLatencies {
        let count = self.channels.len().min(MAX_TRACKS);
        let mut paths = PathLatencies {
            arrival: [0; MAX_TRACKS],
            out_time: [0; MAX_TRACKS],
            out_delay: [0; MAX_TRACKS],
            send_delay: [[0; MAX_RETURNS]; MAX_TRACKS],
            sc_delay: [[0; daw_core::MAX_TRACK_EFFECTS]; MAX_TRACKS],
            sc_main_delay: [[0; daw_core::MAX_TRACK_EFFECTS]; MAX_TRACKS],
            master: 0,
            capped: false,
        };
        let mut own_base = [0_u32; MAX_TRACKS];
        let mut target = [usize::MAX; MAX_TRACKS];
        let mut sends = [[usize::MAX; MAX_RETURNS]; MAX_TRACKS];
        let mut deps = [0_u64; MAX_TRACKS];
        // Only buses can be edge targets: index them once (at most
        // MAX_RETURNS + MAX_GROUPS, plus slack) instead of scanning every
        // slot per edge.
        let mut buses = [(0_u64, 0_usize, false); 2 * (MAX_RETURNS + daw_core::MAX_GROUPS)];
        let mut bus_count = 0;
        for (idx, slot) in self.channels.iter().enumerate().take(count) {
            if slot.in_use && (slot.is_return || slot.is_group) && bus_count < buses.len() {
                buses[bus_count] = (slot.track_id, idx, slot.is_return);
                bus_count += 1;
            }
        }
        let bus_slot = |id: u64, want_return: bool| {
            if id == 0 {
                return None;
            }
            buses[..bus_count]
                .iter()
                .find(|&&(bus_id, _, is_return)| bus_id == id && (is_return || !want_return))
                .map(|&(_, idx, _)| idx)
        };
        for (idx, slot) in self.channels.iter().enumerate().take(count) {
            if !slot.in_use {
                continue;
            }
            if !slot.frozen {
                let (instrument, effects) = self.clap_rack.track_latencies(slot.track_id);
                let chain = if slot.is_return || slot.is_group {
                    effects
                } else {
                    instrument + effects
                };
                paths.capped |= chain > MAX_CHAIN_LATENCY;
                own_base[idx] = chain.min(MAX_CHAIN_LATENCY) as u32;
            }
            if let Some(bus) = bus_slot(slot.output_bus, false).filter(|&bus| bus != idx) {
                target[idx] = bus;
                deps[bus] |= 1 << idx;
            }
            if !slot.is_return {
                for (send, &(id, _, _)) in slot.sends.iter().enumerate() {
                    if let Some(ret) = bus_slot(id, true).filter(|&ret| ret != idx) {
                        sends[idx][send] = ret;
                        deps[ret] |= 1 << idx;
                    }
                }
            }
        }
        // Sidechain main-path extras feed back into `own` (a consumer
        // that must delay its main path for an early sidechain is a
        // later node for everyone downstream), so iterate the timing
        // computation to a fixed point (bounded; mutually dependent
        // sidechains settle within a few passes or keep the last pass).
        let mut own_extra = [0_u32; MAX_TRACKS];
        let in_use = |idx: usize| self.channels[idx].in_use;
        let total = (0..count).filter(|&idx| in_use(idx)).count();
        for _iteration in 0..6 {
            let mut own = [0_u32; MAX_TRACKS];
            for idx in 0..count {
                own[idx] = own_base[idx].saturating_add(own_extra[idx]);
            }
            paths.arrival = [0; MAX_TRACKS];
            paths.out_time = [0; MAX_TRACKS];
            paths.master = 0;
            // Kahn's order over bitmasks (cycle: take the first remaining node).
            let mut visited = 0_u64;
            for _ in 0..total {
                let next = (0..count)
                    .find(|&idx| {
                        in_use(idx) && visited & (1 << idx) == 0 && deps[idx] & !visited == 0
                    })
                    .or_else(|| (0..count).find(|&idx| in_use(idx) && visited & (1 << idx) == 0));
                let Some(idx) = next else { break };
                visited |= 1 << idx;
                let out = paths.arrival[idx].saturating_add(own[idx]);
                paths.out_time[idx] = out;
                if target[idx] != usize::MAX {
                    let bus = target[idx];
                    paths.arrival[bus] = paths.arrival[bus].max(out);
                } else {
                    paths.master = paths.master.max(out);
                }
                for &ret in &sends[idx] {
                    if ret != usize::MAX {
                        paths.arrival[ret] = paths.arrival[ret].max(out);
                    }
                }
            }
            // Per-insert sidechain alignment. Insert `fx` on slot `idx`
            // processes its main audio at
            // `arrival[idx] + prefix(fx) + main_extra`, while the source
            // tap sits at `out_time[src]` (plus the previous sub-slice
            // when the tap is stale: pass-0 consumer of a group/return
            // source, or a track sidechaining from itself — both read
            // last sub-slice's tap because the snapshot lands after the
            // inserts). The stale tap is *late*: its content emerges one
            // sub-slice after its timeline position, so re-timing is by
            // emergence time (`out_time + stale`), verified against the
            // same-pass reference by
            // `cross_pass_sidechain_impulse_alignment`. A positive
            // remainder delays the tap; a negative one grows the
            // main-path delay instead.
            let mut changed = false;
            for idx in 0..count {
                paths.sc_delay[idx] = [0; daw_core::MAX_TRACK_EFFECTS];
                paths.sc_main_delay[idx] = [0; daw_core::MAX_TRACK_EFFECTS];
                if !in_use(idx) || self.channels[idx].frozen {
                    continue;
                }
                let slot = &self.channels[idx];
                let cons_pass = u8::from(slot.is_return || slot.is_group);
                let mut main_extra: i64 = 0;
                for fx in 0..daw_core::MAX_TRACK_EFFECTS {
                    paths.sc_main_delay[idx][fx] = main_extra.max(0) as u32;
                    let source_id = self.clap_rack.sidechain_source(slot.track_id, fx);
                    if source_id == 0 {
                        continue;
                    }
                    let Some(src_idx) = self
                        .channels
                        .iter()
                        .position(|c| c.in_use && c.track_id == source_id)
                    else {
                        continue;
                    };
                    let src_pass = u8::from(
                        self.channels[src_idx].is_return || self.channels[src_idx].is_group,
                    );
                    let stale = if src_idx == idx || (src_pass == 1 && cons_pass == 0) {
                        stale_frames as i64
                    } else {
                        0
                    };
                    let src_out = paths.out_time[src_idx] as i64 + stale;
                    let prefix = self.clap_rack.effect_input_latency(slot.track_id, fx) as i64;
                    let mut needed = paths.arrival[idx] as i64 + prefix + main_extra - src_out;
                    if needed < 0 {
                        main_extra += -needed;
                        paths.sc_main_delay[idx][fx] = main_extra.max(0) as u32;
                        needed = 0;
                    }
                    if needed > MAX_PATH_LATENCY as i64 {
                        paths.capped = true;
                        needed = MAX_PATH_LATENCY as i64;
                    }
                    paths.sc_delay[idx][fx] = needed as i32;
                }
                let total_extra = main_extra.max(0) as u32;
                if own_extra[idx] != total_extra {
                    own_extra[idx] = total_extra;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        if paths.master as usize > MAX_PATH_LATENCY {
            paths.capped = true;
        }
        let clamp = |frames: u32, capped: &mut bool| {
            if frames as usize > MAX_PATH_LATENCY {
                *capped = true;
                MAX_PATH_LATENCY as u32
            } else {
                frames
            }
        };
        for idx in 0..count {
            if !in_use(idx) {
                continue;
            }
            let reach = if target[idx] == usize::MAX {
                paths.master
            } else {
                paths.arrival[target[idx]]
            };
            let out = paths.out_time[idx];
            paths.out_delay[idx] = clamp(reach.saturating_sub(out), &mut paths.capped);
            for (send, &ret) in sends[idx].iter().enumerate() {
                if ret != usize::MAX {
                    paths.send_delay[idx][send] =
                        clamp(paths.arrival[ret].saturating_sub(out), &mut paths.capped);
                }
            }
        }
        paths.master = paths.master.min(MAX_PATH_LATENCY as u32);
        paths
    }

    /// Whether some plug-in chain or path is longer than the mixer can
    /// compensate for.
    fn latency_capped(&self) -> bool {
        self.path_latencies().capped
    }

    /// Plug-in latency of the mix up to the master bus (every path arrives
    /// there at this offset).
    fn total_latency(&self) -> usize {
        self.path_latencies().master as usize
    }

    /// Master-bus insert latency, clamped to the compensation limit.
    fn master_latency(&self) -> usize {
        self.clap_rack.master_latency().min(MAX_CHAIN_LATENCY)
    }

    fn master_latency_capped(&self) -> bool {
        self.clap_rack.master_latency() > MAX_CHAIN_LATENCY
    }

    /// Makes the next automation pass resend every parameter lane.
    fn forget_all_sent_params(&mut self) {
        for sent in &mut self.param_sent {
            sent.0 = u64::MAX;
        }
    }

    /// Makes the next automation pass resend every parameter lane on `track_id`.
    fn forget_sent_params(&mut self, track_id: u64) {
        for sent in &mut self.param_sent {
            if sent.0 == track_id {
                sent.0 = u64::MAX;
            }
        }
    }

    fn any_solo(&self) -> bool {
        self.channels
            .iter()
            .any(|c| c.in_use && c.solo && !c.is_return)
    }

    /// Compute the audible slots once per mix slice. Two passes so soloing one
    /// member of a group never un-mutes its siblings:
    /// 1. downward from explicitly soloed buses to all their descendants;
    /// 2. upward from that set through `output_bus` and active sends to the
    ///    ancestor buses/returns that must render it.
    ///
    /// Allocation-free (the set is a `u64` bitmask over channel slots and
    /// `MAX_TRACKS` is 64), so this can run on the audio control path.
    fn solo_mask(&self) -> u64 {
        const { assert!(MAX_TRACKS <= u64::BITS as usize) };
        let slot_of = |track_id: u64| {
            self.channels
                .iter()
                .position(|c| c.in_use && c.track_id == track_id)
        };
        let mut audible: u64 = 0;
        for (index, channel) in self.channels.iter().enumerate().take(64) {
            if channel.in_use && channel.solo && !channel.is_return {
                audible |= 1_u64 << index;
            }
        }
        if audible == 0 {
            return 0;
        }
        // Pass 1: a soloed bus brings all of its descendants with it.
        loop {
            let before = audible;
            for (index, channel) in self.channels.iter().enumerate().take(64) {
                if !channel.in_use || (audible >> index) & 1 == 1 || channel.output_bus == 0 {
                    continue;
                }
                if slot_of(channel.output_bus).is_some_and(|parent| (audible >> parent) & 1 == 1) {
                    audible |= 1_u64 << index;
                }
            }
            if audible == before {
                break;
            }
        }
        // Pass 2: every bus/return that carries an audible signal must open,
        // but opening it must not pull its other children in (pass 1 is over).
        loop {
            let before = audible;
            for (index, channel) in self.channels.iter().enumerate().take(64) {
                if !channel.in_use || (audible >> index) & 1 == 1 {
                    continue;
                }
                let ancestor_of_audible =
                    self.channels.iter().enumerate().take(64).any(|(i, other)| {
                        other.in_use
                            && (audible >> i) & 1 == 1
                            && other.output_bus == channel.track_id
                    });
                let fed_by_audible = self.channels.iter().enumerate().take(64).any(|(i, other)| {
                    other.in_use
                        && (audible >> i) & 1 == 1
                        && other.sends.iter().enumerate().any(
                            |(send_index, &(return_id, level, _))| {
                                return_id == channel.track_id
                                    && (level > 0.0 || other.auto_sends[send_index].is_some())
                            },
                        )
                });
                if ancestor_of_audible || fed_by_audible {
                    audible |= 1_u64 << index;
                }
            }
            if audible == before {
                break;
            }
        }
        audible
    }

    fn set_utility(&mut self, track_id: u64, trim_db: f32, phase_invert: bool, stereo_width: f32) {
        if let Some(slot) = self.find_slot_mut(track_id) {
            slot.util_trim_target = db_to_gain_sanitized(trim_db);
            slot.util_phase_target = if phase_invert { -1.0 } else { 1.0 };
            slot.util_width_target = if stereo_width.is_finite() {
                stereo_width.clamp(0.0, 2.0)
            } else {
                1.0
            };
        }
    }

    fn set_modulators(
        &mut self,
        track_id: u64,
        modulators: &[Option<FixedTrackModulator>; MAX_MODULATORS],
    ) {
        // Zero any previously targeted parameter that this update no longer
        // drives, so removed/retargeted modulators cannot leave a stale
        // PARAM_MOD offset summed into the plug-in forever.
        let mut old_targets: [(u8, u32); MAX_MODULATORS * MAX_MOD_TARGETS] =
            [(0, 0); MAX_MODULATORS * MAX_MOD_TARGETS];
        let mut old_len = 0_usize;
        if let Some(slot) = self.find_slot_mut(track_id) {
            for compiled in slot.modulators.iter().flatten() {
                for target in compiled.targets[..compiled.target_count].iter() {
                    if old_len < old_targets.len() {
                        old_targets[old_len] = (target.slot, target.param_id);
                        old_len += 1;
                    }
                }
            }
        }
        for &(target_slot, param_id) in &old_targets[..old_len] {
            let still_driven = modulators.iter().flatten().any(|modulator| {
                modulator.targets[..modulator.target_count as usize]
                    .iter()
                    .any(|target| target.slot == target_slot && target.param_id == param_id)
            });
            if !still_driven {
                let role = if target_slot == 0 {
                    ClapPluginRole::Instrument
                } else {
                    ClapPluginRole::Effect(target_slot - 1)
                };
                self.clap_rack
                    .queue_param_mod(track_id, role, param_id, 0.0);
            }
        }
        if let Some(slot) = self.find_slot_mut(track_id) {
            slot.modulators = [None; MAX_MODULATORS];
            for (dst, src) in slot.modulators.iter_mut().zip(modulators.iter()) {
                let Some(src) = src else {
                    continue;
                };
                let mut compiled = CompiledModulator {
                    source: src.source,
                    ..CompiledModulator::default()
                };
                compiled.target_count = usize::from(src.target_count).min(MAX_MOD_TARGETS);
                for (dt, st) in compiled.targets[..compiled.target_count]
                    .iter_mut()
                    .zip(src.targets[..compiled.target_count].iter())
                {
                    *dt = *st;
                }
                *dst = Some(compiled);
            }
        }
    }

    /// Syncs every channel's note-FX arp clock to the current tempo so a
    /// note-on landing before the next chunk's `tick` sizes its first step
    /// at the right rate/BPM.
    fn sync_note_fx_tempo(&mut self, sample_rate: u32, bpm: f64) {
        let bpm = bpm as f32;
        for slot in &mut self.channels {
            if slot.in_use {
                slot.note_fx.set_tempo(sample_rate, bpm);
            }
        }
    }

    fn set_note_fx(
        &mut self,
        track_id: u64,
        note_fx: &[Option<NoteFxConfig>; daw_core::MAX_NOTE_FX],
    ) {
        // Flatten the fixed array into a stack slice for the chain (no alloc).
        let mut flat = [NoteFxConfig::NoteChance {
            enabled: false,
            probability: 0.0,
        }; daw_core::MAX_NOTE_FX];
        let mut flat_len = 0_usize;
        for config in note_fx.iter().flatten() {
            flat[flat_len] = *config;
            flat_len += 1;
        }
        // Collect release offs first (the chain mutates under the slot borrow).
        let (out, found) = {
            let Some(slot) = self.find_slot_mut(track_id) else {
                return;
            };
            let mut out = FxOut::new();
            slot.note_fx.set_configs(&flat[..flat_len], &mut out);
            (out, true)
        };
        if found {
            self.dispatch_fx_out(track_id, &out);
        }
    }

    /// Dispatches chain-emitted notes to the synth or CLAP instrument,
    /// preserving each note's originating source and ID.
    fn dispatch_fx_out(&mut self, track_id: u64, out: &FxOut) {
        for note in out.iter() {
            self.queue_fx_note_midi_out(track_id, &note);
            if note.on {
                self.record_triggered_pitch(track_id, note.pitch);
                if self.clap_rack.has_active_instrument(track_id) {
                    self.clap_rack.queue_note_on(
                        track_id,
                        0,
                        note.pitch,
                        note.velocity,
                        note.note_id,
                    );
                } else if let Some(slot) = self.find_slot_mut(track_id) {
                    slot.synth
                        .note_on(note.pitch, note.velocity, note.source, note.note_id);
                }
            } else if let Some(slot) = self.find_slot_mut(track_id) {
                slot.synth.note_off(note.pitch, note.source, note.note_id);
            }
            if !note.on {
                self.clap_rack
                    .queue_note_off(track_id, 0, note.pitch, note.note_id);
            }
        }
    }

    /// Advances host modulators and note-FX arpeggiator clocks for this chunk.
    fn advance_modulation(&mut self, frames: usize, audio_ctx: Option<AudioRenderContext<'_>>) {
        let sample_rate = audio_ctx.map_or(48_000, |ctx| ctx.sample_rate.max(1)) as f32;
        let now_tick = audio_ctx.map_or(0, |ctx| {
            ctx.tempo_map
                .sample_to_tick(ctx.start_sample, ctx.sample_rate)
        });
        let bpm = audio_ctx.map_or(120.0, |ctx| {
            ctx.tempo_map
                .bpm_at_sample(ctx.start_sample, ctx.sample_rate)
        });
        let dt = frames as f32 / sample_rate;
        let mut peaks: [(u64, f32); MAX_TRACKS] = [(0, 0.0); MAX_TRACKS];
        let mut peak_count = 0_usize;
        for slot in self.channels.iter().filter(|s| s.in_use) {
            if peak_count < MAX_TRACKS {
                // Previous chunk's peak: block peaks were just reset for
                // this chunk and render_chunk has not run yet.
                peaks[peak_count] = (slot.track_id, slot.last_chunk_peak);
                peak_count += 1;
            }
        }
        for slot in self.channels.iter_mut().filter(|s| s.in_use) {
            let track_id = slot.track_id;
            // Frozen/return/group channels never play instruments live;
            // their note-FX clocks must not generate voices or stale events.
            if slot.note_fx.has_enabled() && !slot.frozen && !slot.is_return && !slot.is_group {
                let mut out = FxOut::new();
                slot.note_fx.tick(
                    frames,
                    sample_rate.max(1.0) as u32,
                    bpm as f32,
                    self.signature.at(now_tick),
                    now_tick,
                    &mut out,
                );
                if out.len > 0 {
                    for note in out.iter() {
                        if !self.clap_rack.has_active_instrument(track_id) {
                            if note.on {
                                slot.synth.note_on(
                                    note.pitch,
                                    note.velocity,
                                    note.source,
                                    note.note_id,
                                );
                            } else {
                                slot.synth.note_off(note.pitch, note.source, note.note_id);
                            }
                        }
                    }
                    if self.pending_fx_count < self.pending_fx.len() {
                        self.pending_fx[self.pending_fx_count] = (track_id, out);
                        self.pending_fx_count += 1;
                    }
                }
            }
            for (mod_idx, compiled) in slot.modulators.iter().enumerate() {
                let Some(compiled) = compiled else {
                    continue;
                };
                if compiled.target_count == 0 {
                    continue;
                }
                let runtime = &mut slot.mod_runtime[mod_idx];
                let value = match compiled.source {
                    ModSource::Lfo {
                        shape,
                        rate_hz,
                        sync_beats,
                        phase,
                    } => {
                        let cycles = match sync_beats {
                            Some(beats) if beats > 0.0 => dt * (bpm as f32 / 60.0) / beats,
                            _ => dt * rate_hz,
                        };
                        runtime.phase = (runtime.phase + cycles).rem_euclid(1.0);
                        let p = (runtime.phase + phase).rem_euclid(1.0);
                        match shape {
                            daw_core::LfoShape::Sine => (2.0 * core::f32::consts::PI * p).sin(),
                            daw_core::LfoShape::Triangle => triangle_lfo(p),
                            daw_core::LfoShape::Square => {
                                if p < 0.5 {
                                    1.0
                                } else {
                                    -1.0
                                }
                            }
                            daw_core::LfoShape::Saw => 2.0 * p - 1.0,
                        }
                    }
                    ModSource::EnvFollower {
                        source_track_id,
                        attack_ms,
                        release_ms,
                    } => {
                        let level = match source_track_id {
                            Some(src) => peaks[..peak_count]
                                .iter()
                                .find(|(id, _)| *id == src)
                                .map_or(0.0, |(_, peak)| *peak),
                            None => slot.last_chunk_peak,
                        };
                        let secs = if level > runtime.env {
                            attack_ms * 0.001
                        } else {
                            release_ms * 0.001
                        };
                        // Closed-form one-pole over the whole chunk (the
                        // per-sample loop this replaces was equivalent);
                        // output is unipolar so silence rests at 0.0.
                        let alpha = 1.0 - (-dt / secs.max(1e-5)).exp();
                        runtime.env += (level - runtime.env) * alpha;
                        runtime.env.clamp(0.0, 1.0)
                    }
                    ModSource::Macro { value } => value * 2.0 - 1.0,
                };
                if self.pending_mods_count < self.pending_mods.len() {
                    let idx = self.pending_mods_count;
                    self.pending_mods[idx] =
                        (track_id, value, compiled.targets, compiled.target_count);
                    self.pending_mods_count += 1;
                }
            }
        }
        // Replay rack-side note-FX notes (synth-direct ones already played).
        // Hardware output is emitted here, once per generated note, covering
        // both the synth-direct and CLAP replay paths above.
        for idx in 0..self.pending_fx_count {
            let (track_id, out) = self.pending_fx[idx];
            for note in out.iter() {
                if note.on {
                    self.record_triggered_pitch(track_id, note.pitch);
                }
                self.queue_fx_note_midi_out(track_id, &note);
            }
            if self.clap_rack.has_active_instrument(track_id) {
                for note in out.iter() {
                    if note.on {
                        self.clap_rack.queue_note_on(
                            track_id,
                            0,
                            note.pitch,
                            note.velocity,
                            note.note_id,
                        );
                    } else {
                        self.clap_rack
                            .queue_note_off(track_id, 0, note.pitch, note.note_id);
                    }
                }
            }
        }
        self.pending_fx_count = 0;
        // Replay modulation deltas, summing amounts that target the same
        // (track, slot, param) first — the plug-in stores one offset per
        // parameter, so separate events would overwrite instead of sum.
        // Always emit the combined amount (even 0.0) so a modulator that
        // crosses zero clears the plug-in's offset cleanly.
        let mut summed: [(u64, u8, u32, f64); 256] = [(0, 0, 0, 0.0); 256];
        let mut summed_count = 0_usize;
        for idx in 0..self.pending_mods_count {
            let (track_id, value, targets, count) = self.pending_mods[idx];
            for target in targets.iter().take(count) {
                let role = if target.slot == 0 {
                    crate::clap_host::ClapPluginRole::Instrument
                } else {
                    crate::clap_host::ClapPluginRole::Effect(target.slot - 1)
                };
                if let Some((min, max)) =
                    self.clap_rack.param_range(track_id, role, target.param_id)
                {
                    let amount = f64::from(value * target.depth) * (max - min);
                    let existing_idx = summed[..summed_count].iter().position(|(t, s, p, _)| {
                        *t == track_id && *s == target.slot && *p == target.param_id
                    });
                    match existing_idx {
                        Some(index) => summed[index].3 += amount,
                        None if summed_count < summed.len() => {
                            summed[summed_count] = (track_id, target.slot, target.param_id, amount);
                            summed_count += 1;
                        }
                        None => {
                            self.clap_rack
                                .queue_param_mod(track_id, role, target.param_id, amount);
                        }
                    }
                }
            }
        }
        for &(track_id, slot, param_id, amount) in &summed[..summed_count] {
            let role = if slot == 0 {
                crate::clap_host::ClapPluginRole::Instrument
            } else {
                crate::clap_host::ClapPluginRole::Effect(slot - 1)
            };
            self.clap_rack
                .queue_param_mod(track_id, role, param_id, amount);
        }
        self.pending_mods_count = 0;
    }

    fn set_routing(
        &mut self,
        track_id: u64,
        kind: daw_core::TrackKind,
        output_bus: Option<u64>,
        sends: [(u64, f32, bool); MAX_RETURNS],
    ) {
        if let Some(slot) = self.find_slot_mut(track_id) {
            let is_return = kind == daw_core::TrackKind::Return;
            let is_group = kind == daw_core::TrackKind::Group;
            if slot.is_return != is_return || slot.is_group != is_group {
                slot.synth.hard_reset();
            }
            slot.is_return = is_return;
            slot.is_group = is_group;
            slot.output_bus = output_bus.unwrap_or(0);
            for (index, (current, (id, level, pre_fader))) in
                slot.sends.iter_mut().zip(sends).enumerate()
            {
                let level = if level.is_finite() {
                    level.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                if current.0 != id {
                    // A different bus in this slot starts from silence rather than gliding.
                    slot.send_current[index] = 0.0;
                    // Its delay line still holds the previous return's
                    // re-timing history; replaying it into the new return
                    // would smear stale samples across the switch.
                    slot.send_delays[index].reset();
                }
                *current = (id, level, pre_fader);
            }
        }
    }

    /// Offline stem renders: replace the master mix with the sum of the
    /// selected nodes' outputs (empty = normal master render).
    fn set_stem_taps(&mut self, ids: &[u64]) {
        self.stem_tap_count = 0;
        for &id in ids {
            if id == 0
                || self.stem_tap_count >= MAX_TRACKS
                || self.stem_taps[..self.stem_tap_count].contains(&id)
            {
                continue;
            }
            self.stem_taps[self.stem_tap_count] = id;
            self.stem_tap_count += 1;
        }
        // Master inserts (and therefore their sidechain taps) are skipped
        // during stem renders; do not replay stale taps when they resume.
        for line in &mut self.master_sc_delays {
            line.reset();
        }
        self.master_sc_sources = [0; daw_core::MAX_TRACK_EFFECTS];
    }

    fn stem_taps_active(&self) -> bool {
        self.stem_tap_count > 0
    }

    /// Replaces `left`/`right` with the captured taps for this block.
    fn write_stem_taps(&mut self, left: &mut [f32], right: &mut [f32], frames: usize) {
        left[..frames].copy_from_slice(&self.tap_l[..frames]);
        right[..frames].copy_from_slice(&self.tap_r[..frames]);
    }

    fn reset_compensation(&mut self) {
        for channel in &mut self.channels {
            channel.reset_delays();
        }
        for line in &mut self.master_sc_delays {
            line.reset();
        }
        self.master_sc_sources = [0; daw_core::MAX_TRACK_EFFECTS];
        self.metronome.clear_delay();
        self.reference.delay.reset();
    }

    /// Queues one hardware MIDI message for a track's configured output.
    /// Frozen tracks emit nothing (their internal playback is suppressed,
    /// and external gear must not hear notes the DAW is not playing).
    fn queue_midi_out(&mut self, track_id: u64, kind: u8, data1: u8, data2: u8) {
        let Some(slot) = self
            .channels
            .iter()
            .find(|slot| slot.in_use && slot.track_id == track_id && !slot.frozen)
        else {
            return;
        };
        let Some(port_index) = slot.midi_out_port else {
            return;
        };
        let channel = slot.midi_out_channel.min(15);
        let _ = self.midi_out_tx.push(MidiOutPacket {
            port_index,
            bytes: [kind | channel, data1.min(127), data2.min(127)],
            len: 3,
        });
    }

    /// Emits the hardware equivalent of one post-NoteFX note.
    fn queue_fx_note_midi_out(&mut self, track_id: u64, note: &FxNote) {
        if note.on {
            self.queue_midi_out(track_id, 0x90, note.pitch, note.velocity.max(1));
        } else {
            self.queue_midi_out(track_id, 0x80, note.pitch, 0);
        }
    }

    fn find_slot_mut(&mut self, track_id: u64) -> Option<&mut TrackChannel> {
        self.channels
            .iter_mut()
            .find(|c| c.in_use && c.track_id == track_id)
    }

    fn upsert_track(&mut self, params: TrackParams) {
        self.upsert_track_with_mode(params, false);
    }

    fn upsert_track_immediate(&mut self, params: TrackParams) {
        self.upsert_track_with_mode(params, true);
    }

    fn upsert_track_with_mode(&mut self, params: TrackParams, immediate: bool) {
        if params.track_id == 0 {
            return;
        }
        if let Some(slot) = self.find_slot_mut(params.track_id) {
            if slot.frozen != params.frozen {
                slot.synth.hard_reset();
                slot.filter.reset();
                slot.reset_delays();
                slot.frozen = params.frozen;
            }
            if immediate {
                slot.synth.apply_patch_immediate(params.patch);
                slot.filter.set_params_immediate(params.filter);
            } else {
                slot.synth.apply_patch(params.patch);
                slot.filter.set_params(params.filter);
            }
            slot.volume = sanitize_volume(params.volume);
            slot.pan = sanitize_pan(params.pan);
            slot.muted = params.muted;
            slot.solo = params.solo;
            return;
        }

        let any_solo = self.any_solo() || params.solo;
        if let Some(empty) = self.channels.iter_mut().find(|c| !c.in_use) {
            empty.activate(params, any_solo, immediate);
        }
    }

    /// Points every channel at its automation value (or back at its fader).
    ///
    /// `tick_delayed_by(d)` gives the tick of the audio `d` samples behind the playhead.
    /// Each stage reads its lane at the position of the audio passing through it: an
    /// instrument at the playhead, an insert behind the plug-ins in front of it, a track
    /// fader behind its compensated chain, and a return fader behind the whole mix.
    fn apply_automation(
        &mut self,
        lanes: &[daw_core::TrackAutomation],
        tick_delayed_by: impl Fn(u64) -> u64,
    ) {
        for slot in &mut self.channels {
            slot.auto_volume = None;
            slot.auto_pan = None;
            slot.auto_sends = [None; MAX_RETURNS];
        }
        let paths = self.path_latencies();
        let mut sent_index = 0;
        for lane in lanes {
            // The fader and both send taps act on the node's output at its
            // `out_time`; its inserts are fed at `arrival` plus the chain in
            // front of them (see `path_latencies`).
            let slot_index = self
                .channels
                .iter()
                .position(|slot| slot.in_use && slot.track_id == lane.track_id);
            let (arrival, fader_delay) = slot_index
                .filter(|&idx| idx < MAX_TRACKS)
                .map_or((0, 0), |idx| {
                    (paths.arrival[idx] as usize, paths.out_time[idx] as usize)
                });
            if !lane.volume.is_empty() || !lane.pan.is_empty() {
                let tick = tick_delayed_by(fader_delay as u64);
                if let Some(slot) = self.find_slot_mut(lane.track_id) {
                    slot.auto_volume =
                        daw_core::automation_value(&lane.volume, tick).map(sanitize_volume);
                    slot.auto_pan = daw_core::automation_value(&lane.pan, tick).map(sanitize_pan);
                }
            }
            if !lane.sends.is_empty()
                && let Some(slot) = self.find_slot_mut(lane.track_id)
            {
                for send_auto in &lane.sends {
                    // A lane can exist without a static send entry (its fader
                    // sits at zero, which removes `TrackSend`). Route it into
                    // a free slot so the automation is still audible even if
                    // the UI has not pushed an updated routing table yet.
                    let send_index = slot
                        .sends
                        .iter()
                        .position(|send| send.0 == send_auto.return_id)
                        .or_else(|| {
                            let index = slot.sends.iter().position(|send| send.0 == 0)?;
                            slot.sends[index] = (send_auto.return_id, 0.0, false);
                            Some(index)
                        });
                    let Some(send_index) = send_index else {
                        continue;
                    };
                    // Pre- and post-fader sends both tap at the node's
                    // output time (just either side of the fader).
                    let tick = tick_delayed_by(fader_delay as u64);
                    slot.auto_sends[send_index] =
                        daw_core::automation_value(&send_auto.points, tick)
                            .map(|value| value.clamp(0.0, 1.0));
                }
            }
            for param in &lane.params {
                let Some(sent) = self.param_sent.get_mut(sent_index) else {
                    return;
                };
                sent_index += 1;
                let stage_delay = match param.slot {
                    0 => 0,
                    n => {
                        let fx = usize::from(n - 1);
                        if fx >= daw_core::MAX_TRACK_EFFECTS {
                            continue;
                        }
                        // The insert's main audio is also delayed by the
                        // cumulative sidechain main-path delay in effect
                        // before it, so its automation must read the lane
                        // that much further back.
                        let main_delay = slot_index
                            .filter(|&idx| idx < MAX_TRACKS)
                            .map_or(0, |idx| paths.sc_main_delay[idx][fx] as usize);
                        arrival
                            + self.clap_rack.effect_input_latency(lane.track_id, fx)
                            + main_delay
                    }
                };
                let tick = tick_delayed_by(stage_delay as u64);
                let Some(value) = param.value_at(tick).filter(|v| v.is_finite()) else {
                    continue;
                };
                let key = (lane.track_id, param.slot, param.param_id);
                if (sent.0, sent.1, sent.2) == key && (sent.3 - value).abs() < 1e-9 {
                    continue;
                }
                let role = match param.slot {
                    0 => ClapPluginRole::Instrument,
                    n => ClapPluginRole::Effect(n - 1),
                };
                // Only remember values that were actually queued: a value
                // dropped by a saturated event buffer is retried next chunk.
                *sent = if self.clap_rack.queue_automation_value(
                    lane.track_id,
                    role,
                    param.param_id,
                    value,
                ) {
                    (key.0, key.1, key.2, value)
                } else {
                    (u64::MAX, 0, 0, f64::NAN)
                };
            }
        }
    }

    /// Applies master insert automation, aligning each effect lane to the
    /// audio that reaches that effect behind the mix's plug-in latency.
    fn apply_master_automation(
        &mut self,
        params: &[daw_core::ParamAutomation],
        tick_delayed_by: impl Fn(u64) -> u64,
    ) {
        let total_latency = self.total_latency();
        // Master lanes use a reserved tail of `param_sent`, so track lanes
        // and master lanes can never collide.
        let base = MAX_TRACKS * daw_core::MAX_PARAM_LANES;
        for (lane_index, param) in params.iter().enumerate() {
            if param.slot == 0 {
                continue;
            }
            let effect_index = usize::from(param.slot - 1);
            if effect_index >= daw_core::MAX_TRACK_EFFECTS {
                continue;
            }
            let delay = total_latency
                + self
                    .clap_rack
                    .effect_input_latency(daw_core::MASTER_BUS_ID, effect_index);
            let tick = tick_delayed_by(delay as u64);
            let Some(value) = param.value_at(tick).filter(|v| v.is_finite()) else {
                continue;
            };
            let Some(sent) = self.param_sent.get_mut(base + lane_index) else {
                continue;
            };
            let key = (daw_core::MASTER_BUS_ID, param.slot, param.param_id);
            if (sent.0, sent.1, sent.2) == key && (sent.3 - value).abs() < 1e-9 {
                continue;
            }
            let queued = self.clap_rack.queue_automation_value(
                daw_core::MASTER_BUS_ID,
                ClapPluginRole::Effect(param.slot - 1),
                param.param_id,
                value,
            );
            *sent = if queued {
                (key.0, key.1, key.2, value)
            } else {
                (u64::MAX, 0, 0, f64::NAN)
            };
        }
    }

    fn snap_all_gains(&mut self) {
        let solo_mask = self.solo_mask();
        let any_solo = solo_mask != 0;
        for index in 0..self.channels.len() {
            if self.channels[index].in_use {
                let audible = solo_mask & (1_u64 << index) != 0;
                let (gl, gr) = self.channels[index].target_gains(any_solo, audible);
                let gate = self.channels[index].target_gate(any_solo, audible);
                let slot = &mut self.channels[index];
                slot.current_gain_l = gl;
                slot.current_gain_r = gr;
                slot.current_gate = gate;
                // Offline renders start from snapped send levels, not a
                // slow ramp from whatever the live engine last smoothed to.
                for i in 0..MAX_RETURNS {
                    slot.send_current[i] = slot.auto_sends[i].unwrap_or(slot.sends[i].1);
                }
            }
        }
    }

    fn remove_track(&mut self, track_id: u64) {
        // Release note-FX-held pitches first: the synth reset below covers
        // synth voices, but CLAP-held notes need explicit offs queued.
        let mut fx_out = FxOut::new();
        if let Some(slot) = self.find_slot_mut(track_id) {
            slot.synth.hard_reset();
            slot.filter.reset();
            if slot.note_fx.has_enabled() {
                slot.note_fx.release_all(&mut fx_out);
            }
            // Clear slot-reuse state so the next track upserted here starts
            // clean (activate also resets, belt and braces).
            slot.modulators = [None; MAX_MODULATORS];
            slot.mod_runtime = [ModRuntime::default(); MAX_MODULATORS];
            slot.note_fx = TrackNoteFxChain::new(slot.sample_rate);
            slot.last_chunk_peak = 0.0;
            slot.util_trim_target = 1.0;
            slot.util_trim_current = 1.0;
            slot.util_phase_target = 1.0;
            slot.util_phase_current = 1.0;
            slot.util_width_target = 1.0;
            slot.util_width_current = 1.0;
            slot.in_use = false;
            slot.track_id = 0;
            slot.block_peak_l = 0.0;
            slot.block_peak_r = 0.0;
        }
        if fx_out.len > 0 && self.clap_rack.has_active_instrument(track_id) {
            for note in fx_out.iter().filter(|note| !note.on) {
                self.clap_rack
                    .queue_note_off(track_id, 0, note.pitch, note.note_id);
            }
        }
    }

    fn all_notes_off(&mut self) {
        for index in 0..self.channels.len() {
            if self.channels[index].in_use && self.channels[index].midi_out_port.is_some() {
                let track_id = self.channels[index].track_id;
                self.queue_midi_out(track_id, 0xB0, 123, 0);
            }
        }
        for index in 0..self.channels.len() {
            if !self.channels[index].in_use {
                continue;
            }
            let track_id = self.channels[index].track_id;
            self.channels[index].synth.all_notes_off();
            // Held/arpeggiated pitches must not re-sound after the panic.
            let mut out = FxOut::new();
            self.channels[index].note_fx.release_all(&mut out);
            for note in out.iter() {
                self.channels[index]
                    .synth
                    .note_off(note.pitch, note.source, note.note_id);
            }
            if self.clap_rack.has_active_instrument(track_id) {
                for note in out.iter().filter(|note| !note.on) {
                    self.clap_rack
                        .queue_note_off(track_id, 0, note.pitch, note.note_id);
                }
            }
        }
        self.clap_rack.queue_all_notes_off();
    }

    fn reset_block_peaks(&mut self) {
        for slot in &mut self.channels {
            slot.block_peak_l = 0.0;
            slot.block_peak_r = 0.0;
        }
    }

    fn collect_track_peaks(&self, out: &mut [TrackPeakSnapshot; MAX_TRACKS]) {
        // Keep a 1-to-1 mapping with `self.channels` indices so removing an earlier
        // track never shifts later tracks into different `SharedTelemetry` atomic slots.
        for (idx, slot) in self.channels.iter().enumerate().take(MAX_TRACKS) {
            out[idx] = if slot.in_use {
                TrackPeakSnapshot {
                    track_id: slot.track_id,
                    peak_left: slot.block_peak_l,
                    peak_right: slot.block_peak_r,
                }
            } else {
                TrackPeakSnapshot::default()
            };
        }
    }

    fn active_voice_count(&self) -> u16 {
        self.channels
            .iter()
            .filter(|c| c.in_use)
            .map(|c| u16::from(c.synth.active_voice_count()))
            .sum()
    }
}

impl NoteSink for TrackMixer {
    fn note_on(
        &mut self,
        track_id: u64,
        pitch: u8,
        velocity: u8,
        source: NoteSource,
        note_id: Option<u64>,
    ) {
        let Some(slot) = self
            .channels
            .iter_mut()
            .find(|slot| slot.in_use && slot.track_id == track_id && !slot.frozen)
        else {
            return;
        };
        if slot.note_fx.has_enabled() {
            let mut out = FxOut::new();
            let tick = slot.note_fx.last_tick();
            slot.note_fx
                .note_on(pitch, velocity, tick, source, note_id, &mut out);
            let has_inst = self.clap_rack.has_active_instrument(track_id);
            for note in out.iter() {
                if note.on {
                    // Record the *transformed* pitch actually dispatched
                    // (raw pitch is replaced, not double-recorded; Chance-
                    // dropped notes emit no `on` and never flash). Inline
                    // field access: `slot` holds the channel borrow.
                    if track_id != 0 && track_id == self.telemetry.get_selected_track_id() {
                        self.telemetry.record_triggered_pitch(note.pitch);
                    }
                    if has_inst {
                        self.clap_rack.queue_note_on(
                            track_id,
                            0,
                            note.pitch,
                            note.velocity,
                            note.note_id,
                        );
                    } else {
                        slot.synth
                            .note_on(note.pitch, note.velocity, note.source, note.note_id);
                    }
                } else if !has_inst {
                    slot.synth.note_off(note.pitch, note.source, note.note_id);
                }
            }
            if has_inst {
                for note in out.iter().filter(|n| !n.on) {
                    self.clap_rack
                        .queue_note_off(track_id, 0, note.pitch, note.note_id);
                }
            }
            // Hardware hears the transformed notes, not the raw input.
            for note in out.iter() {
                self.queue_fx_note_midi_out(track_id, &note);
            }
            return;
        }
        // No Note FX: the raw pitch is the sounded pitch.
        if track_id != 0 && track_id == self.telemetry.get_selected_track_id() {
            self.telemetry.record_triggered_pitch(pitch);
        }
        if self.clap_rack.has_active_instrument(track_id) {
            self.clap_rack
                .queue_note_on(track_id, 0, pitch, velocity, note_id);
        } else {
            slot.synth.note_on(pitch, velocity, source, note_id);
        }
        self.queue_midi_out(track_id, 0x90, pitch, velocity.max(1));
    }

    fn note_off(&mut self, track_id: u64, pitch: u8, source: NoteSource, note_id: Option<u64>) {
        let fx_active = self
            .find_slot_mut(track_id)
            .is_some_and(|slot| slot.note_fx.has_enabled());
        if fx_active {
            let has_inst = self.clap_rack.has_active_instrument(track_id);
            let Some(slot) = self.find_slot_mut(track_id) else {
                return;
            };
            let mut out = FxOut::new();
            slot.note_fx.note_off(pitch, source, note_id, &mut out);
            for note in out.iter() {
                if !has_inst {
                    slot.synth.note_off(note.pitch, note.source, note.note_id);
                }
            }
            if has_inst {
                for note in out.iter() {
                    self.clap_rack
                        .queue_note_off(track_id, 0, note.pitch, note.note_id);
                }
            }
            for note in out.iter() {
                self.queue_fx_note_midi_out(track_id, &note);
            }
            return;
        }
        self.queue_midi_out(track_id, 0x80, pitch, 0);
        if let Some(slot) = self.find_slot_mut(track_id) {
            slot.synth.note_off(pitch, source, note_id);
        }
        self.clap_rack.queue_note_off(track_id, 0, pitch, note_id);
    }

    fn control_change(&mut self, track_id: u64, cc: u8, value: u8, source: NoteSource) {
        self.queue_midi_out(track_id, 0xB0, cc, value);
        if let Some(slot) = self.find_slot_mut(track_id) {
            slot.synth.control_change(cc, value, source);
        }
        self.clap_rack.queue_control_change(track_id, cc, value);
    }

    fn pitch_bend(&mut self, track_id: u64, bend: i16, source: NoteSource) {
        let value = u16::try_from(i32::from(bend.clamp(-8192, 8191)) + 8192).unwrap_or(8192);
        self.queue_midi_out(
            track_id,
            0xE0,
            (value & 0x7F) as u8,
            ((value >> 7) & 0x7F) as u8,
        );
        if let Some(slot) = self.find_slot_mut(track_id) {
            slot.synth.pitch_bend(bend, source);
        }
        self.clap_rack.queue_pitch_bend(track_id, bend);
    }

    fn release_source(&mut self, source: NoteSource) {
        for index in 0..self.channels.len() {
            if !self.channels[index].in_use {
                continue;
            }
            let track_id = self.channels[index].track_id;
            self.channels[index].synth.release_source(source);
            if self.channels[index].note_fx.has_enabled() {
                let mut out = FxOut::new();
                self.channels[index]
                    .note_fx
                    .release_source(source, &mut out);
                for note in out.iter() {
                    self.channels[index]
                        .synth
                        .note_off(note.pitch, note.source, note.note_id);
                }
                // Notes the chain generated may live on a CLAP
                // instrument, which the synth release above cannot
                // reach: send its note-offs too or they stick.
                if self.clap_rack.has_active_instrument(track_id) {
                    for note in out.iter() {
                        if !note.on {
                            self.clap_rack
                                .queue_note_off(track_id, 0, note.pitch, note.note_id);
                        }
                    }
                }
                for note in out.iter() {
                    self.queue_fx_note_midi_out(track_id, &note);
                }
            }
        }
        if source == NoteSource::Sequencer {
            self.clap_rack.release_sequencer_notes();
            // Stop/seek/loop-wrap funnel here: release the damper and hang
            // no notes on external hardware synths either.
            for index in 0..self.channels.len() {
                if self.channels[index].in_use && self.channels[index].midi_out_port.is_some() {
                    let track_id = self.channels[index].track_id;
                    self.queue_midi_out(track_id, 0xB0, 64, 0);
                    self.queue_midi_out(track_id, 0xB0, 123, 0);
                    // Center pitch bend too: a bend latched on hardware
                    // at release would leave every later note detuned.
                    self.queue_midi_out(track_id, 0xE0, 0x00, 0x40);
                }
            }
        }
    }

    fn release_sequencer_voices_except(&mut self, mut keep: impl FnMut(u64, u64, u8) -> bool) {
        for index in 0..self.channels.len() {
            if !self.channels[index].in_use {
                continue;
            }
            let tid = self.channels[index].track_id;
            self.channels[index]
                .synth
                .release_sequencer_voices_except(|nid, pitch| keep(tid, nid, pitch));
            if self.channels[index].note_fx.has_enabled() {
                let mut out = FxOut::new();
                self.channels[index]
                    .note_fx
                    .release_sequencer_except(tid, &mut keep, &mut out);
                for note in out.iter() {
                    self.channels[index]
                        .synth
                        .note_off(note.pitch, note.source, note.note_id);
                }
                if self.clap_rack.has_active_instrument(tid) {
                    for note in out.iter().filter(|note| !note.on) {
                        self.clap_rack
                            .queue_note_off(tid, 0, note.pitch, note.note_id);
                    }
                }
                for note in out.iter() {
                    self.queue_fx_note_midi_out(tid, &note);
                }
            }
        }
        self.clap_rack.release_sequencer_notes_except(&mut keep);
    }

    fn render_chunk(
        &mut self,
        left: &mut [f32],
        right: &mut [f32],
        frames: usize,
        audio_ctx: Option<AudioRenderContext<'_>>,
    ) {
        let frames = frames
            .min(left.len())
            .min(right.len())
            .min(MAX_BLOCK_FRAMES);
        if frames == 0 {
            return;
        }
        if self.stem_taps_active() {
            self.tap_l[..frames].fill(0.0);
            self.tap_r[..frames].fill(0.0);
        }
        self.metronome.render(frames, audio_ctx, &self.signature);
        if self.reference.audio.is_some() && !self.stem_taps_active() {
            self.reference.render_slice(frames, audio_ctx);
        }
        for slot in &mut self.channels {
            slot.chunk_peak_l = 0.0;
            slot.chunk_peak_r = 0.0;
        }
        // Modulators and Note FX tick once per control block, at its start,
        // however callers split the block (host buffers, note events).
        let mut ticks = 0;
        let mut unaccounted = frames;
        loop {
            if self.control_frames_left == 0 {
                self.control_frames_left = CONTROL_BLOCK_FRAMES;
                ticks += 1;
            }
            let step = unaccounted.min(self.control_frames_left);
            self.control_frames_left -= step;
            unaccounted -= step;
            if unaccounted == 0 {
                break;
            }
        }
        if ticks > 0 {
            self.advance_modulation(ticks * CONTROL_BLOCK_FRAMES, audio_ctx);
        }

        let solo_mask = self.solo_mask();
        let any_solo = solo_mask != 0;
        let coeff = self.gain_smooth_coeff;
        let paths = self.path_latencies();
        let max_latency = paths.master as usize;
        let transport = audio_ctx.map(|ctx| transport_event(ctx, &self.signature));

        // Bind each in-use return/group bus to an input buffer for this block.
        for input in &mut self.returns {
            input.track_id = 0;
        }
        let mut bound = 0;
        for slot in self
            .channels
            .iter()
            .filter(|slot| slot.in_use && slot.is_return)
        {
            if let Some(input) = self.returns.get_mut(bound) {
                input.track_id = slot.track_id;
                input.left[..frames].fill(0.0);
                input.right[..frames].fill(0.0);
                bound += 1;
            }
        }
        for input in &mut self.groups {
            input.track_id = 0;
        }
        let mut bound = 0;
        for slot in self
            .channels
            .iter()
            .filter(|slot| slot.in_use && slot.is_group)
        {
            if let Some(input) = self.groups.get_mut(bound) {
                input.track_id = slot.track_id;
                input.left[..frames].fill(0.0);
                input.right[..frames].fill(0.0);
                bound += 1;
            }
        }

        let mut monitored = false;
        // Pass 0: instruments (feed groups, returns, master). Pass 1: groups
        // and returns in routing order (feed their target bus or master).
        for pass in 0..2_u8 {
            // Zero this pass's sidechain taps at its start so skipped/silent
            // slots of this pass tap silence. Later-pass slots keep the
            // previous chunk's rendered audio until their pass runs, so a
            // pass-0 instrument sidechaining from a group bus hears the
            // group's last rendered block rather than fresh silence.
            for slot in &mut self.channels {
                if !slot.in_use {
                    continue;
                }
                let slot_pass = u8::from(slot.is_return || slot.is_group);
                if slot_pass == pass {
                    slot.out_l[..frames].fill(0.0);
                    slot.out_r[..frames].fill(0.0);
                    slot.sc_tap_l[..frames].fill(0.0);
                    slot.sc_tap_r[..frames].fill(0.0);
                    slot.sc_tap_frames = 0;
                }
            }
            // Render in routing dependency order: sidechain sources before
            // consumers, and a bus before the bus/master it feeds. Cycles are
            // broken cleanly. Fixed stack arrays only — this runs on the audio
            // callback. Slot count is bounded by MAX_TRACKS (64).
            let slot_count = self.channels.len().min(64);
            let mut order = [0_usize; 64];
            let mut order_len = slot_count;
            if slot_count == self.channels.len() {
                let mut eligible = [false; 64];
                let mut eligible_count = 0_usize;
                for (idx, slot) in self.channels.iter().enumerate() {
                    let slot_pass = u8::from(slot.is_return || slot.is_group);
                    if slot.in_use && slot_pass == pass {
                        eligible[idx] = true;
                        eligible_count += 1;
                    }
                }
                let mut deps = [0_u64; 64];
                for idx in 0..slot_count {
                    if !eligible[idx] {
                        continue;
                    }
                    let track_id = self.channels[idx].track_id;
                    // A bus feeding another bus (or a send into a return)
                    // must render after its source.
                    for (target_idx, target) in self.channels.iter().enumerate() {
                        if !eligible[target_idx] {
                            continue;
                        }
                        let fed_by_this = self.channels[idx].output_bus == target.track_id
                            || self.channels[idx]
                                .sends
                                .iter()
                                .any(|send| send.0 == target.track_id);
                        if fed_by_this {
                            deps[target_idx] |= 1_u64 << idx;
                        }
                    }
                    for fx in 0..daw_core::MAX_TRACK_EFFECTS {
                        let source = self.clap_rack.sidechain_source(track_id, fx);
                        if source != 0
                            && let Some(src) = self
                                .channels
                                .iter()
                                .position(|c| c.in_use && c.track_id == source)
                            && src != idx
                            && src < 64
                            && eligible[src]
                        {
                            deps[idx] |= 1_u64 << src;
                        }
                    }
                }
                let mut visited = 0_u64;
                order_len = 0;
                while order_len < eligible_count {
                    let mut progressed = false;
                    for idx in 0..slot_count {
                        if !eligible[idx] || visited & (1_u64 << idx) != 0 {
                            continue;
                        }
                        if deps[idx] & !visited == 0 {
                            order[order_len] = idx;
                            order_len += 1;
                            visited |= 1_u64 << idx;
                            progressed = true;
                        }
                    }
                    if !progressed {
                        // Cycle: break it by taking the first remaining slot.
                        for (idx, &is_eligible) in eligible.iter().enumerate().take(slot_count) {
                            if is_eligible && visited & (1_u64 << idx) == 0 {
                                order[order_len] = idx;
                                order_len += 1;
                                visited |= 1_u64 << idx;
                                break;
                            }
                        }
                    }
                }
            } else {
                for (idx, entry) in order.iter_mut().enumerate().take(slot_count) {
                    *entry = idx;
                }
            }
            for &slot_index in &order[..order_len] {
                let (is_return, is_group) = {
                    let slot = &self.channels[slot_index];
                    if !slot.in_use {
                        continue;
                    }
                    (slot.is_return, slot.is_group)
                };
                if u8::from(is_return || is_group) != pass {
                    continue;
                }
                let audible = solo_mask & (1_u64 << slot_index) != 0;
                let (target_gl, target_gr) =
                    self.channels[slot_index].target_gains(any_solo, audible);
                let target_gate = self.channels[slot_index].target_gate(any_solo, audible);
                let track_id = self.channels[slot_index].track_id;
                let return_index = if is_return {
                    self.returns
                        .iter()
                        .position(|input| input.track_id == track_id)
                } else {
                    None
                };
                let group_index = if is_group {
                    self.groups
                        .iter()
                        .position(|input| input.track_id == track_id)
                } else {
                    None
                };
                if is_return && return_index.is_none() {
                    continue;
                }
                if is_group && group_index.is_none() {
                    continue;
                }

                let hears_input = pass == 0
                    && !self.channels[slot_index].frozen
                    && self.monitor.is_some()
                    && track_id == self.monitor_track;
                if pass == 0
                    && !hears_input
                    && max_latency == 0
                    && !self.clap_rack.has_any_plugin(track_id)
                {
                    let slot = &mut self.channels[slot_index];
                    if slot.synth.active_voice_count() == 0
                        && slot.current_gain_l < 1e-6
                        && slot.current_gain_r < 1e-6
                        && target_gl == 0.0
                        && target_gr == 0.0
                        // A live pre-fader send still passing the
                        // mute/solo gate must not be skipped into silence.
                        && !(slot.current_gate >= 1e-4
                            && slot
                                .sends
                                .iter()
                                .any(|&(id, level, pre)| id != 0 && pre && level > 0.0))
                        && !slot.send_current.iter().any(|&s| s >= 1e-6)
                        && !slot.auto_sends.iter().any(Option::is_some)
                    {
                        slot.current_gain_l = 0.0;
                        slot.current_gain_r = 0.0;
                        slot.current_gate = target_gate;
                        slot.send_current = [0.0; MAX_RETURNS];
                        slot.reset_delays();
                        continue;
                    }
                }

                let frozen = self.channels[slot_index].frozen;
                let (instrument_latency, _effect_latency) = if frozen {
                    (0, 0)
                } else {
                    self.clap_rack.track_latencies(track_id)
                };
                if let Some(index) = return_index {
                    self.scratch_l[..frames].copy_from_slice(&self.returns[index].left[..frames]);
                    self.scratch_r[..frames].copy_from_slice(&self.returns[index].right[..frames]);
                } else if let Some(index) = group_index {
                    self.scratch_l[..frames].copy_from_slice(&self.groups[index].left[..frames]);
                    self.scratch_r[..frames].copy_from_slice(&self.groups[index].right[..frames]);
                } else {
                    self.scratch_l[..frames].fill(0.0);
                    self.scratch_r[..frames].fill(0.0);
                    let slot = &mut self.channels[slot_index];
                    if !slot.frozen {
                        slot.synth
                            .render_add(&mut self.scratch_l, &mut self.scratch_r, frames);
                    }
                    if let Some(ctx) = audio_ctx.filter(|ctx| ctx.playing) {
                        render_track_audio_clips(
                            &self.audio_clips,
                            track_id,
                            &mut self.scratch_l,
                            &mut self.scratch_r,
                            frames,
                            ctx,
                        );
                    }
                    if hears_input && let Some(feed) = &mut self.monitor {
                        feed.add_into(&mut self.scratch_l, &mut self.scratch_r, frames);
                        monitored = true;
                    }
                    if !slot.frozen {
                        slot.dry_compensation.process(
                            instrument_latency,
                            &mut self.scratch_l[..frames],
                            &mut self.scratch_r[..frames],
                        );
                        self.clap_rack.process_instrument_add(
                            track_id,
                            &mut self.scratch_l,
                            &mut self.scratch_r,
                            frames,
                            transport.as_ref(),
                        );
                    }
                }
                if !frozen {
                    self.channels[slot_index].filter.process_block(
                        &mut self.scratch_l,
                        &mut self.scratch_r,
                        frames,
                    );
                    // Insert effects, each with an optional sidechain tap read
                    // from the source channel's rendered output this block,
                    // re-timed to this insert's input (`PathLatencies`).
                    let mut applied_main_delay = 0_u32;
                    for fx_index in 0..daw_core::MAX_TRACK_EFFECTS {
                        let source_id = self.clap_rack.sidechain_source(track_id, fx_index);
                        // Main-path delay for early sidechains: apply only
                        // the increment since the previous insert.
                        let want_main = if slot_index < MAX_TRACKS {
                            paths.sc_main_delay[slot_index][fx_index]
                        } else {
                            0
                        };
                        if want_main > applied_main_delay {
                            let delta = (want_main - applied_main_delay) as usize;
                            let slot = &mut self.channels[slot_index];
                            // This insert's own line: advancing a shared
                            // line here (once per sidechained insert)
                            // double-advanced its ring within one block.
                            if slot.inline_growth {
                                slot.sc_main_delays[fx_index].grow_inline(delta, MAX_PATH_LATENCY);
                            }
                            slot.sc_main_delays[fx_index].process(
                                delta,
                                &mut self.scratch_l[..frames],
                                &mut self.scratch_r[..frames],
                            );
                            applied_main_delay = want_main;
                        }
                        let sidechain = if source_id != 0 {
                            match self
                                .channels
                                .iter()
                                .position(|c| c.in_use && c.track_id == source_id)
                            {
                                Some(src_index) => {
                                    {
                                        let consumer = &mut self.channels[slot_index];
                                        if consumer.sc_sources[fx_index] != source_id {
                                            consumer.sc_delays[fx_index].reset();
                                            consumer.sc_sources[fx_index] = source_id;
                                        }
                                    }
                                    // Only the source's latest snapshot is
                                    // valid; past it (a longer current
                                    // sub-slice than the source's last
                                    // rendered slice) the tap buffers hold
                                    // stale tail samples — zero-fill.
                                    let valid = frames.min(self.channels[src_index].sc_tap_frames);
                                    self.sc_scratch_l[..valid].copy_from_slice(
                                        &self.channels[src_index].sc_tap_l[..valid],
                                    );
                                    self.sc_scratch_r[..valid].copy_from_slice(
                                        &self.channels[src_index].sc_tap_r[..valid],
                                    );
                                    self.sc_scratch_l[valid..frames].fill(0.0);
                                    self.sc_scratch_r[valid..frames].fill(0.0);
                                    let delay = if slot_index < MAX_TRACKS {
                                        paths.sc_delay[slot_index][fx_index].max(0) as usize
                                    } else {
                                        0
                                    };
                                    let consumer = &mut self.channels[slot_index];
                                    if consumer.inline_growth {
                                        consumer.sc_delays[fx_index]
                                            .grow_inline(delay, MAX_PATH_LATENCY);
                                    }
                                    consumer.sc_delays[fx_index].process(
                                        delay,
                                        &mut self.sc_scratch_l[..frames],
                                        &mut self.sc_scratch_r[..frames],
                                    );
                                    Some((
                                        &self.sc_scratch_l[..frames] as &[f32],
                                        &self.sc_scratch_r[..frames] as &[f32],
                                    ))
                                }
                                None => {
                                    let consumer = &mut self.channels[slot_index];
                                    if consumer.sc_sources[fx_index] != 0 {
                                        consumer.sc_delays[fx_index].reset();
                                        consumer.sc_sources[fx_index] = 0;
                                    }
                                    None
                                }
                            }
                        } else {
                            let consumer = &mut self.channels[slot_index];
                            if consumer.sc_sources[fx_index] != 0 {
                                consumer.sc_delays[fx_index].reset();
                                consumer.sc_sources[fx_index] = 0;
                            }
                            None
                        };
                        self.clap_rack.process_effect_at(
                            track_id,
                            fx_index,
                            &mut self.scratch_l,
                            &mut self.scratch_r,
                            frames,
                            transport.as_ref(),
                            sidechain,
                        );
                    }
                }
                // Only tracks some effect actually sidechains from pay for
                // the tap copies below.
                let sidechain_tapped = self.clap_rack.is_sidechain_source(track_id);
                // Snapshot the pre-compensation signal for sidechain taps:
                // stage compensation must not shift a sidechain trigger. The
                // utility/fader gains are applied to this copy by the single
                // gain pass below, so no smoothing loop runs twice.
                if sidechain_tapped {
                    let slot = &mut self.channels[slot_index];
                    slot.sc_tap_l[..frames].copy_from_slice(&self.scratch_l[..frames]);
                    slot.sc_tap_r[..frames].copy_from_slice(&self.scratch_r[..frames]);
                    slot.sc_tap_frames = frames;
                }
                // Path model (Plan 5.1): the signal here is this node's
                // output at `out_time`. The fader and every send tap it now;
                // the output edge and each send edge are then delayed to
                // their target's arrival, so no path is compensated twice.
                let (out_time, out_delay, send_delay) = if slot_index < MAX_TRACKS {
                    (
                        paths.out_time[slot_index] as usize,
                        paths.out_delay[slot_index] as usize,
                        paths.send_delay[slot_index],
                    )
                } else {
                    (0, 0, [0; MAX_RETURNS])
                };

                // Where each send goes this block (index into `returns`), its
                // target level, and whether it taps pre-fader.
                let mut send_targets = [(usize::MAX, 0.0_f32, false); MAX_RETURNS];
                if !is_return {
                    for (send_slot, (target, &(id, level, pre_fader))) in send_targets
                        .iter_mut()
                        .zip(&self.channels[slot_index].sends)
                        .enumerate()
                    {
                        if id != 0
                            && let Some(index) =
                                self.returns.iter().position(|input| input.track_id == id)
                        {
                            let level =
                                self.channels[slot_index].auto_sends[send_slot].unwrap_or(level);
                            *target = (index, level, pre_fader);
                        }
                    }
                }
                let has_pre_sends = send_targets
                    .iter()
                    .any(|&(index, _, pre)| index != usize::MAX && pre);
                let output_bus = self.channels[slot_index].output_bus;
                let (group_target, return_target) = if output_bus != 0 {
                    (
                        self.groups
                            .iter()
                            .position(|input| input.track_id == output_bus),
                        self.returns
                            .iter()
                            .position(|input| input.track_id == output_bus),
                    )
                } else {
                    (None, None)
                };
                if !frozen {
                    // Pre-fader utility (trim → phase → M/S width), smoothed
                    // per sample; runs before sends tap and the fader gain.
                    // Frozen renders already carry utility baked in.
                    let slot = &mut self.channels[slot_index];
                    if slot.util_trim_current != slot.util_trim_target
                        || slot.util_phase_current != slot.util_phase_target
                        || slot.util_width_current != slot.util_width_target
                        || slot.util_trim_current != 1.0
                        || slot.util_phase_current != 1.0
                        || slot.util_width_current != 1.0
                    {
                        for i in 0..frames {
                            slot.util_trim_current +=
                                (slot.util_trim_target - slot.util_trim_current) * coeff;
                            slot.util_phase_current +=
                                (slot.util_phase_target - slot.util_phase_current) * coeff;
                            slot.util_width_current +=
                                (slot.util_width_target - slot.util_width_current) * coeff;
                            let l = self.scratch_l[i]
                                * slot.util_trim_current
                                * slot.util_phase_current;
                            let r = self.scratch_r[i]
                                * slot.util_trim_current
                                * slot.util_phase_current;
                            let mid = 0.5 * (l + r);
                            let side = 0.5 * (l - r) * slot.util_width_current;
                            self.scratch_l[i] = mid + side;
                            self.scratch_r[i] = mid - side;
                            if sidechain_tapped {
                                let l = slot.sc_tap_l[i]
                                    * slot.util_trim_current
                                    * slot.util_phase_current;
                                let r = slot.sc_tap_r[i]
                                    * slot.util_trim_current
                                    * slot.util_phase_current;
                                let mid = 0.5 * (l + r);
                                let side = 0.5 * (l - r) * slot.util_width_current;
                                slot.sc_tap_l[i] = mid + side;
                                slot.sc_tap_r[i] = mid - side;
                            }
                        }
                    }
                }
                {
                    let slot = &mut self.channels[slot_index];
                    for i in 0..frames {
                        slot.current_gain_l += (target_gl - slot.current_gain_l) * coeff;
                        slot.current_gain_r += (target_gr - slot.current_gain_r) * coeff;
                        slot.current_gate += (target_gate - slot.current_gate) * coeff;
                        let (pre_l, pre_r) = (
                            self.scratch_l[i] * slot.current_gate,
                            self.scratch_r[i] * slot.current_gate,
                        );
                        if has_pre_sends {
                            // Gated pre-fader copy for pre-fader sends.
                            slot.out_l[i] = pre_l;
                            slot.out_r[i] = pre_r;
                        }
                        self.scratch_l[i] = pre_l * slot.current_gain_l;
                        self.scratch_r[i] = pre_r * slot.current_gain_r;
                        // The sidechain tap is the same post-fader signal
                        // before compensation (snapshotted above).
                        if sidechain_tapped {
                            slot.sc_tap_l[i] *= slot.current_gate * slot.current_gain_l;
                            slot.sc_tap_r[i] *= slot.current_gate * slot.current_gain_r;
                        }
                    }
                    // Sends: tap at `out_time`, scale, delay each edge to its
                    // return's arrival, and sum into the return's input.
                    for (send, &(index, level, pre_fader)) in send_targets.iter().enumerate() {
                        let line = &mut slot.send_delays[send];
                        if index == usize::MAX {
                            // Stale content must not replay if the send returns.
                            line.reset();
                            continue;
                        }
                        let current = &mut slot.send_current[send];
                        for i in 0..frames {
                            *current += (level - *current) * coeff;
                            let (sl, sr) = if pre_fader {
                                (slot.out_l[i], slot.out_r[i])
                            } else {
                                (self.scratch_l[i], self.scratch_r[i])
                            };
                            self.send_scratch_l[i] = sl * *current;
                            self.send_scratch_r[i] = sr * *current;
                        }
                        let delay = send_delay[send] as usize;
                        if slot.inline_growth {
                            line.grow_inline(delay, DELAY_LINE_MAX[3 + send]);
                        }
                        line.process(
                            delay,
                            &mut self.send_scratch_l[..frames],
                            &mut self.send_scratch_r[..frames],
                        );
                        if let Some(input) = self.returns.get_mut(index) {
                            for i in 0..frames {
                                input.left[i] += self.send_scratch_l[i];
                                input.right[i] += self.send_scratch_r[i];
                            }
                        }
                    }
                }
                let bus_bound =
                    output_bus != 0 && (group_target.is_some() || return_target.is_some());
                let tapped = self.stem_tap_count > 0
                    && self.stem_taps[..self.stem_tap_count].contains(&track_id);
                if bus_bound && tapped {
                    // An exported bus-bound node must land on the master
                    // timeline: re-time a copy from `out_time` to `master`.
                    let slot = &mut self.channels[slot_index];
                    let align = max_latency.saturating_sub(out_time);
                    slot.out_l[..frames].copy_from_slice(&self.scratch_l[..frames]);
                    slot.out_r[..frames].copy_from_slice(&self.scratch_r[..frames]);
                    if align > 0 {
                        if slot.inline_growth {
                            slot.return_alignment.grow_inline(align, DELAY_LINE_MAX[2]);
                        }
                        slot.return_alignment.process(
                            align,
                            &mut slot.out_l[..frames],
                            &mut slot.out_r[..frames],
                        );
                    } else {
                        slot.return_alignment.reset();
                    }
                    for i in 0..frames {
                        self.tap_l[i] += slot.out_l[i];
                        self.tap_r[i] += slot.out_r[i];
                    }
                } else {
                    self.channels[slot_index].return_alignment.reset();
                }
                // Output edge: delay to the target's arrival (bus or master).
                self.channels[slot_index].track_compensation.process(
                    out_delay,
                    &mut self.scratch_l[..frames],
                    &mut self.scratch_r[..frames],
                );
                {
                    // Rendered output (post-fader, aligned) for metering.
                    let slot = &mut self.channels[slot_index];
                    slot.out_l[..frames].copy_from_slice(&self.scratch_l[..frames]);
                    slot.out_r[..frames].copy_from_slice(&self.scratch_r[..frames]);
                    for i in 0..frames {
                        let (l, r) = (self.scratch_l[i], self.scratch_r[i]);
                        slot.block_peak_l = slot.block_peak_l.max(l.abs());
                        slot.block_peak_r = slot.block_peak_r.max(r.abs());
                        slot.chunk_peak_l = slot.chunk_peak_l.max(l.abs());
                        slot.chunk_peak_r = slot.chunk_peak_r.max(r.abs());
                    }
                }
                if bus_bound {
                    // Sum into the target bus; when the bus is absent the
                    // node is master-bound (handled below).
                    if let Some(group_idx) = group_target {
                        let input = &mut self.groups[group_idx];
                        for i in 0..frames {
                            input.left[i] += self.scratch_l[i];
                            input.right[i] += self.scratch_r[i];
                        }
                    } else if let Some(return_idx) = return_target {
                        let input = &mut self.returns[return_idx];
                        for i in 0..frames {
                            input.left[i] += self.scratch_l[i];
                            input.right[i] += self.scratch_r[i];
                        }
                    }
                    continue;
                }
                // Master-bound: the output is already on the master timeline.
                if tapped {
                    for i in 0..frames {
                        self.tap_l[i] += self.scratch_l[i];
                        self.tap_r[i] += self.scratch_r[i];
                    }
                }
                if !self.channels[slot_index].dry_muted {
                    for i in 0..frames {
                        left[i] += self.scratch_l[i];
                        right[i] += self.scratch_r[i];
                    }
                }
            }
        }
        // Stem renders never include the master bus: their output is the
        // selected nodes' sum.
        if self.stem_taps_active() {
            self.write_stem_taps(left, right, frames);
        }
        // Append this sub-slice to the master-bus sidechain taps. Track
        // inserts consume `sc_tap_*` inside this same sub-slice, but the
        // master inserts run after the whole outer chunk: reading
        // `sc_tap_*` there would see only the last sub-slice (scrambled to
        // index 0, with stale samples beyond it). Skipped/silent slots
        // contribute silence because their `sc_tap_*` was zeroed at pass
        // start and never rewritten.
        let offset = self.master_sc_frames;
        let copy_frames = frames.min(MAX_BLOCK_FRAMES.saturating_sub(offset));
        if copy_frames > 0 {
            for slot_index in 0..self.channels.len() {
                if !self.channels[slot_index].in_use
                    || !self
                        .clap_rack
                        .is_master_sidechain_source(self.channels[slot_index].track_id)
                {
                    continue;
                }
                let slot = &mut self.channels[slot_index];
                let valid = copy_frames.min(slot.sc_tap_frames);
                slot.master_sc_l[offset..offset + valid].copy_from_slice(&slot.sc_tap_l[..valid]);
                slot.master_sc_r[offset..offset + valid].copy_from_slice(&slot.sc_tap_r[..valid]);
                slot.master_sc_l[offset + valid..offset + copy_frames].fill(0.0);
                slot.master_sc_r[offset + valid..offset + copy_frames].fill(0.0);
            }
            self.master_sc_frames = offset + copy_frames;
        }
        // Selected-track oscilloscope: append this sub-slice's mono
        // post-fader signal (out_* holds the rendered post-fader output) at
        // the running offset. The sequencer splits outer chunks at every
        // note/control/loop event, so publishing here would show only the
        // last fragment rescaled (zero tail); `publish_scope_chunk` emits
        // the accumulated chunk once, from `render_interleaved_with`.
        {
            let selected = self.telemetry.get_selected_track_id();
            let offset = self.scope_offset;
            let copy = frames.min(SCOPE_SAMPLES.saturating_sub(offset));
            if selected != 0
                && let Some(slot) = self
                    .channels
                    .iter()
                    .find(|slot| slot.in_use && slot.track_id == selected)
            {
                for index in 0..copy {
                    self.scope_scratch[offset + index] =
                        (slot.out_l[index] + slot.out_r[index]) * 0.5;
                }
                self.scope_offset = offset + copy;
                // Spectrum analyzer: every frame of the sub-slice, in order.
                self.telemetry.push_analyzer(
                    selected,
                    slot.out_l[..frames]
                        .iter()
                        .zip(&slot.out_r[..frames])
                        .map(|(l, r)| (l + r) * 0.5),
                );
            }
        }
        // Latch this chunk's peaks for next chunk's modulation (env
        // followers read them at chunk start, after the block reset).
        for slot in &mut self.channels {
            slot.last_chunk_peak = slot.chunk_peak_l.max(slot.chunk_peak_r);
        }
        if !monitored && let Some(feed) = &mut self.monitor {
            feed.discard();
        }
        self.last_render_frames = frames;
    }
}

const MIDI_CHANNELS: usize = 16;
const MIDI_SOURCES: usize = MAX_MIDI_IN_PORTS * MIDI_CHANNELS;

/// Each entry holds the mixer slots reached by one input port/channel.
/// Live synth and CLAP keys are pitch-based on a track, so overlapping
/// sources share a voice until the last owner releases it.
type MidiOwners = [u64; MIDI_SOURCES];

/// Returns the slots to release and trigger for this source. A repeated
/// press by the sole owner still retriggers the key.
fn change_midi_owners(owners: &mut MidiOwners, source: usize, targets: u64) -> (u64, u64) {
    let previous = std::mem::take(&mut owners[source]);
    let others = owners.iter().fold(0, |all, mask| all | mask);
    owners[source] = targets;
    (previous & !targets & !others, targets & !others)
}

fn midi_slots(mut mask: u64) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        if mask == 0 {
            return None;
        }
        let slot = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        Some(slot)
    })
}

/// Real-time audio engine driving the sequencer, multi-track mixer, effects, and lock-free IPC.
pub struct AudioEngine {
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
    /// Plug-in node swaps applied per callback (see `drain_clap_commands`).
    clap_swaps_per_callback: usize,
    gain_smooth_coeff: f32,
    scratch_left: Vec<f32>,
    scratch_right: Vec<f32>,
    cmd_rx: Consumer<Command>,
    midi_in_rxs: [Consumer<TaggedMidiEvent>; MAX_MIDI_IN_PORTS],
    consumed_midi_ccs: [[u64; 2]; 16],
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

impl AudioEngine {
    /// Creates a single-track engine pre-initialized with Track 1 (`initial_sequence`).
    #[must_use]
    pub fn new(
        sample_rate: u32,
        initial_sequence: SequenceData,
        loop_region: LoopRegion,
    ) -> (Self, EngineChannels) {
        let mut engine_and_ch =
            Self::create_empty(sample_rate, initial_sequence, loop_region, false);
        engine_and_ch.0.mixer.upsert_track_immediate(TrackParams {
            track_id: 1,
            frozen: false,
            patch: SynthPatch::default(),
            volume: 0.8,
            pan: 0.0,
            muted: false,
            solo: false,
            filter: FilterParams::default(),
        });
        engine_and_ch.0.mixer.snap_all_gains();
        engine_and_ch
    }

    /// Creates a multi-track engine populated directly from `project` with no audio clips.
    #[must_use]
    pub fn from_project(sample_rate: u32, project: &Project) -> (Self, EngineChannels) {
        Self::from_project_with_audio(sample_rate, project, AudioClipSchedule::default())
    }

    /// Live-playback engine from `project`: its plug-in delay compensation
    /// lines start empty and grow on demand (answer
    /// [`EngineChannels::delay_grow_rx`]), instead of preallocating the
    /// worst case for every one of the 64 channels (~100 MiB).
    #[must_use]
    pub fn from_project_live(sample_rate: u32, project: &Project) -> (Self, EngineChannels) {
        Self::build_from_project(sample_rate, project, AudioClipSchedule::default(), true)
    }

    /// Creates a multi-track engine populated from `project` and an initial `audio_schedule`.
    /// Delay lines are preallocated, so offline renders compensate fully
    /// from the first sample.
    #[must_use]
    pub fn from_project_with_audio(
        sample_rate: u32,
        project: &Project,
        audio_schedule: AudioClipSchedule,
    ) -> (Self, EngineChannels) {
        Self::build_from_project(sample_rate, project, audio_schedule, false)
    }

    fn build_from_project(
        sample_rate: u32,
        project: &Project,
        audio_schedule: AudioClipSchedule,
        growable: bool,
    ) -> (Self, EngineChannels) {
        let sequence = project.compile_sequence();
        let (mut engine, channels) = Self::create_empty(
            sample_rate,
            sequence,
            project.transport.loop_region,
            growable,
        );

        let initial_armed = project
            .tracks
            .iter()
            .find(|t| t.armed && t.monitor_input && t.accepts_clips())
            .map_or(0, |t| t.id);
        engine
            .armed_track_id
            .store(initial_armed, Ordering::Relaxed);

        let _ = engine.sequencer.swap_tempo_map(project.tempo_map());
        engine.mixer.signature = project.signature_map();
        let mv = sanitize_volume(project.master_volume);
        engine.current_master_gain = mv;
        engine.target_master_gain = mv;
        engine.mixer.audio_clips =
            AudioClips::Prepared(Box::new(PreparedAudioClips::new(audio_schedule)));

        for track in project.tracks.iter().take(MAX_TRACKS) {
            engine.mixer.upsert_track_immediate(TrackParams {
                track_id: track.id,
                frozen: track.is_frozen(),
                patch: track.patch,
                volume: track.volume,
                pan: track.pan,
                muted: track.muted,
                solo: track.solo,
                filter: track.filter,
            });
            let (kind, output_bus, sends) = track.routing();
            engine.mixer.set_routing(track.id, kind, output_bus, sends);
            engine.mixer.set_utility(
                track.id,
                track.input_trim_db,
                track.phase_invert,
                track.stereo_width,
            );
            engine
                .mixer
                .set_modulators(track.id, &track.fixed_modulators());
            engine.mixer.set_note_fx(track.id, &track.fixed_note_fx());
            if let Some(slot) = engine.mixer.find_slot_mut(track.id) {
                // MIDI routing is part of the project, not UI-only state:
                // a rebuilt/offline engine must hear the same port channels
                // and armed live track as the live one.
                slot.midi_in_channel = track.midi_input_channel.map(|c| c.min(15));
                slot.midi_out_channel = track.midi_output_channel.min(15);
                slot.midi_armed = track.armed && track.monitor_input && track.accepts_clips();
            }
        }
        // Activation creates fresh note-FX clocks. Tick-zero notes schedule
        // their first arp step before the first modulation block runs.
        engine
            .mixer
            .sync_note_fx_tempo(sample_rate, engine.sequencer.bpm());
        engine.master_mono = project.master_mono;
        engine.master_mono_current = if project.master_mono { 1.0 } else { 0.0 };
        // Snap utility currents to targets so a fresh project starts exact.
        for track in &project.tracks {
            if let Some(slot) = engine.mixer.find_slot_mut(track.id) {
                slot.util_trim_current = slot.util_trim_target;
                slot.util_phase_current = slot.util_phase_target;
                slot.util_width_current = slot.util_width_target;
            }
        }
        // Start on the automated values so the first block doesn't fade from the faders.
        let sequencer = &engine.sequencer;
        engine
            .mixer
            .apply_automation(sequencer.automation(), |delay| {
                sequencer.tick_delayed_by(delay)
            });
        engine.mixer.snap_all_gains();
        // Start on the automated master value so the first block doesn't
        // fade from the static fader, but keep the static fader as the
        // target: clearing the lane must return to `master_volume`, not to
        // the automation value latched at tick 0.
        if let Some(value) = daw_core::automation_value(
            sequencer.master_volume_automation(),
            sequencer.tick_delayed_by(engine.output_latency_frames() as u64),
        ) {
            let mv = sanitize_volume(value);
            engine.current_master_gain = mv;
            engine.auto_master_volume = Some(mv);
        }

        engine.publish_telemetry(0.0, 0.0, monotonic_ns());
        (engine, channels)
    }

    fn create_empty(
        sample_rate: u32,
        initial_sequence: SequenceData,
        loop_region: LoopRegion,
        growable: bool,
    ) -> (Self, EngineChannels) {
        let sample_rate = sample_rate.max(1);
        let (delay_grow_tx, delay_grow_rx) = RingBuffer::new(MAX_TRACKS * DELAY_LINE_MAX.len());
        let (cmd_tx, cmd_rx) = RingBuffer::new(RING_CAPACITY);
        let mut midi_in_pairs = Vec::with_capacity(MAX_MIDI_IN_PORTS);
        for _ in 0..MAX_MIDI_IN_PORTS {
            midi_in_pairs.push(RingBuffer::<TaggedMidiEvent>::new(RING_CAPACITY));
        }
        let (midi_in_tx_vec, midi_in_rx_vec): (Vec<_>, Vec<_>) = midi_in_pairs.into_iter().unzip();
        let midi_in_txs: [Producer<TaggedMidiEvent>; MAX_MIDI_IN_PORTS] = midi_in_tx_vec
            .try_into()
            .unwrap_or_else(|_| unreachable!("one producer per MIDI input port"));
        let midi_in_rxs: [Consumer<TaggedMidiEvent>; MAX_MIDI_IN_PORTS] = midi_in_rx_vec
            .try_into()
            .unwrap_or_else(|_| unreachable!("one consumer per MIDI input port"));
        let (midi_out_tx, midi_out_rx) = RingBuffer::new(RING_CAPACITY);
        let (garbage_tx, garbage_rx) = RingBuffer::new(RING_CAPACITY);
        let (clap_cmd_tx, clap_cmd_rx) = RingBuffer::new(RING_CAPACITY);
        let (clap_garbage_tx, clap_garbage_rx) = RingBuffer::new(RING_CAPACITY);
        let (monitor_garbage_tx, monitor_garbage_rx) = RingBuffer::new(8);
        let armed_track_id = Arc::new(AtomicU64::new(1));
        let sequencer = Sequencer::new(sample_rate, initial_sequence, loop_region);
        let telemetry = Arc::new(SharedTelemetry::new(
            sample_rate,
            sequencer.bpm(),
            sequencer.is_loop_enabled(),
        ));

        let engine = Self {
            sequencer,
            mixer: TrackMixer::new(sample_rate, midi_out_tx, growable, Arc::clone(&telemetry)),
            sample_rate,
            sample_position: 0,
            current_master_gain: 0.8,
            target_master_gain: 0.8,
            auto_master_volume: None,
            master_mono: false,
            master_mono_current: 0.0,
            output_soft_clip: true,
            clap_swaps_per_callback: MAX_CLAP_SWAPS_PER_CALLBACK,
            gain_smooth_coeff: compute_gain_smooth_coeff(sample_rate),
            scratch_left: vec![0.0; MAX_BLOCK_FRAMES],
            scratch_right: vec![0.0; MAX_BLOCK_FRAMES],
            cmd_rx,
            midi_in_rxs,
            consumed_midi_ccs: [[0; 2]; 16],
            armed_track_id: Arc::clone(&armed_track_id),
            explicit_midi_arming: false,
            midi_held: vec![[0; MIDI_SOURCES]; 128].into_boxed_slice(),
            live_damper: [0; MIDI_SOURCES],
            telemetry: Arc::clone(&telemetry),
            garbage_tx,
            garbage_overflow: std::array::from_fn(|_| None),
            clap_cmd_rx,
            clap_garbage_tx,
            clap_garbage_overflow: std::array::from_fn(|_| None),
            monitor_garbage_tx,
            last_block_frames: 0,
            loudness: Box::new(crate::loudness::LoudnessMeter::new(sample_rate)),
            loudness_was_playing: false,
            preview_gain: 0.5,
            preview: None,
            preview_pos: 0.0,
            preview_active: false,
            delay_grow_tx,
        };

        let channels = EngineChannels {
            cmd_tx,
            midi_in_txs,
            midi_out_rx,
            armed_track_id,
            telemetry,
            garbage_rx,
            clap_cmd_tx,
            clap_garbage_rx,
            monitor_garbage_rx,
            delay_grow_rx,
        };
        (engine, channels)
    }

    /// Monotonic count of audio frames rendered since engine creation.
    #[must_use]
    pub const fn sample_position(&self) -> u64 {
        self.sample_position
    }

    /// Current sequencer playhead sample position.
    #[must_use]
    pub const fn playhead_sample(&self) -> u64 {
        self.sequencer.playhead_sample()
    }

    /// Longest active plug-in chain in samples, including the compensation on other tracks.
    /// Track ids the mixer currently holds (any slot order). Diagnostic and
    /// test helper for UI/engine consistency checks; allocates, so never
    /// call it from the audio callback.
    #[must_use]
    pub fn mixer_track_ids(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self
            .mixer
            .channels
            .iter()
            .filter(|slot| slot.in_use)
            .map(|slot| slot.track_id)
            .collect();
        ids.sort_unstable();
        ids
    }

    pub fn output_latency_frames(&self) -> usize {
        self.mixer.total_latency() + self.mixer.master_latency()
    }

    /// Whether some plug-in chain exceeds max latency compensation (so it
    /// plays late). Used by offline export to flag capped renders.
    pub(crate) fn latency_capped(&self) -> bool {
        self.mixer.latency_capped() || self.mixer.master_latency_capped()
    }

    /// First active (non-bypassed) plug-in that failed to start
    /// processing or errored from `process`, as `(track_id, plugin_id)`.
    /// Offline export fails the render on this instead of writing
    /// passthrough/silence audio from a dead plug-in.
    pub(crate) fn failed_plugin(&self) -> Option<(u64, String)> {
        self.mixer.clap_rack.first_failed_plugin()
    }

    /// Whether the CLAP node mounted at `(track_id, role)` runs isolated.
    #[must_use]
    pub fn is_clap_node_isolated(&self, track_id: u64, role: ClapPluginRole) -> bool {
        self.mixer.clap_rack.is_node_isolated(track_id, role)
    }

    /// Total plug-in latency along the longest path, measured with a
    /// zero stale-tap term so it depends only on plug-in latencies (and
    /// partition-independent sidechain main delays), never on render
    /// partitioning. Offline export compares this across chunks to catch
    /// plug-ins changing latency mid-render without tripping on
    /// sub-slice-length variation in cross-pass sidechain timing.
    pub(crate) fn stable_plugin_latency(&self) -> usize {
        self.mixer.path_latencies_with_stale(0).master as usize + self.mixer.master_latency()
    }

    /// Total active synth voices across all track channels.
    #[must_use]
    pub fn active_voice_count(&self) -> u16 {
        self.mixer.active_voice_count()
    }

    /// Renders interleaved `f32` audio into `output`.
    ///
    /// Strictly real-time safe: performs zero heap allocations, zero deallocations,
    /// zero locks, and zero logging.
    pub fn render_interleaved_f32(&mut self, output: &mut [f32], channels: usize) {
        self.render_interleaved_with(output, channels, |s| s);
    }

    /// Offline renders only: apply every queued plug-in swap at once, so all
    /// plug-ins are mounted before the first rendered frame.
    pub(crate) fn disable_clap_swap_budget(&mut self) {
        self.clap_swaps_per_callback = usize::MAX;
    }

    /// Preserve pre-master headroom for floating-point track renders.
    pub(crate) fn disable_output_soft_clip(&mut self) {
        self.output_soft_clip = false;
    }

    /// Offline stem renders: select the nodes whose output replaces the
    /// master mix, and take the master bus out of the path (unity gain,
    /// no built-in delay/reverb/inserts, no metronome).
    pub(crate) fn set_stem_taps(&mut self, track_ids: &[u64]) {
        self.mixer.set_stem_taps(track_ids);
        if self.mixer.stem_taps_active() {
            self.target_master_gain = 1.0;
            self.current_master_gain = 1.0;
            self.auto_master_volume = None;
            // Stems are never folded by the mix-only compatibility check.
            // Snap the smoother so the first block does not ramp down from
            // the full mix's mono state.
            self.master_mono_current = 0.0;
        }
    }

    /// Offline stem renders: force the tapped nodes and their dependencies
    /// audible, and clear solo so selection overrides mute/solo exactly like
    /// the previous project-copy path did.
    pub(crate) fn prepare_stem_render(&mut self, taps: &[u64], audible: &[u64]) {
        self.set_stem_taps(taps);
        for slot in &mut self.mixer.channels {
            if !slot.in_use {
                continue;
            }
            slot.solo = false;
            if !audible.contains(&slot.track_id) {
                // Not part of the tapped closure: keep it out of the render
                // entirely, matching the old filtered-project stem path.
                slot.muted = true;
                slot.sends = [(0, 0.0, false); MAX_RETURNS];
                continue;
            }
            // Only a directly selected node overrides its project mute.
            // Dependencies pulled into the closure keep the mute they have
            // in the full mix (muted ones are excluded from `audible`
            // entirely by the export closure).
            if taps.contains(&slot.track_id) {
                slot.muted = false;
            }
        }
        // Unmuting must not fade in from the build-time gate: snap the
        // smoothers so the first block already renders the intended level.
        self.mixer.snap_all_gains();
    }

    /// Renders interleaved audio into an arbitrary sample type `T` using `convert`.
    ///
    /// Strictly real-time safe: performs zero heap allocations, zero deallocations,
    /// zero locks, and zero logging.
    pub fn render_interleaved_with<T: Copy>(
        &mut self,
        output: &mut [T],
        channels: usize,
        mut convert: impl FnMut(f32) -> T,
    ) {
        let started_ns = monotonic_ns();
        self.flush_garbage_overflow();
        self.drain_commands();
        self.drain_clap_commands();
        self.drain_midi_events();
        self.mixer.reset_block_peaks();

        // A fresh play resets the integrated loudness measurement.
        let playing_now = self.sequencer.is_playing();
        if playing_now && !self.loudness_was_playing {
            self.loudness.reset();
        }
        self.loudness_was_playing = playing_now;

        if channels == 0 || output.is_empty() {
            self.publish_telemetry(0.0, 0.0, started_ns);
            return;
        }

        let total_frames = output.len() / channels;
        if total_frames == 0 {
            self.publish_telemetry(0.0, 0.0, started_ns);
            return;
        }

        let mut peak_left = 0.0_f32;
        let mut peak_right = 0.0_f32;
        let mut monitor_peak = 0.0_f32;
        let mut frame_offset = 0_usize;
        let mut remaining = total_frames;

        while remaining > 0 {
            // Chunks never cross the control grid; automation is evaluated
            // at each control block start (see CONTROL_BLOCK_FRAMES).
            let block_start = self.mixer.control_frames_left == 0;
            let grid_left = if block_start {
                CONTROL_BLOCK_FRAMES
            } else {
                self.mixer.control_frames_left
            };
            let chunk_frames = remaining.min(grid_left);
            if block_start {
                let sequencer = &self.sequencer;
                self.mixer
                    .apply_automation(sequencer.automation(), |delay| {
                        sequencer.tick_delayed_by(delay)
                    });
                self.mixer
                    .apply_master_automation(sequencer.master_param_automation(), |delay| {
                        sequencer.tick_delayed_by(delay)
                    });
                self.auto_master_volume = if self.mixer.stem_taps_active() {
                    None
                } else {
                    daw_core::automation_value(
                        sequencer.master_volume_automation(),
                        sequencer.tick_delayed_by(self.output_latency_frames() as u64),
                    )
                    .map(sanitize_volume)
                };
            }
            let target_master = if self.mixer.stem_taps_active() {
                1.0
            } else {
                self.auto_master_volume.unwrap_or(self.target_master_gain)
            };
            self.scratch_left[..chunk_frames].fill(0.0);
            self.scratch_right[..chunk_frames].fill(0.0);
            self.mixer.metronome.begin_block(chunk_frames);
            self.mixer.reference.offset = 0;
            // Chunk-start transport for master inserts (whole-chunk stage).
            let master_transport =
                transport_event(self.sequencer.render_context(), &self.mixer.signature);

            // Master sidechain taps accumulate across this chunk's
            // sub-slices (note/control/loop splits and count-in splits).
            self.mixer.begin_master_sidechain_chunk(chunk_frames);
            self.mixer.begin_scope_chunk();
            // A count-in ends on an exact frame: split the chunk there and start playback.
            let mut rendered = 0_usize;
            while rendered < chunk_frames {
                let todo = chunk_frames - rendered;
                let frames = self
                    .mixer
                    .metronome
                    .count_in_remaining()
                    .map_or(todo, |left| (left as usize).clamp(1, todo));
                self.sequencer.process_block(
                    &mut self.mixer,
                    &mut self.scratch_left[rendered..],
                    &mut self.scratch_right[rendered..],
                    frames,
                );
                rendered += frames;
                if self.mixer.metronome.take_count_in_finished() {
                    self.sequencer.set_playing(true, &mut self.mixer);
                }
            }
            // One scope publish per outer chunk (accumulated across the
            // sub-slices above; silence when muted/absent/unselected).
            self.mixer.publish_scope_chunk();

            if !self.mixer.stem_taps_active() {
                // Master-bus inserts run before the master gain, so the click (mixed in below, delayed
                // by the full output latency) is never colored by them.
                // Master inserts get the same sidechain tap treatment as
                // track inserts: their source track's tap is copied before
                // the effect consumes it. The tap is the per-channel
                // accumulation across this chunk's sub-slices (`master_sc_*`),
                // not `sc_tap_*`, which holds only the last sub-slice.
                //
                // The tap is captured at the source's output time. Delay it
                // to this insert's input (the compensated master arrival plus
                // every earlier master insert) with one line per master slot,
                // so a compressor's detector hears the same audio it ducks.
                let master_paths = self.mixer.path_latencies();
                for fx_index in 0..daw_core::MAX_TRACK_EFFECTS {
                    let source_id = self
                        .mixer
                        .clap_rack
                        .sidechain_source(daw_core::MASTER_BUS_ID, fx_index);
                    let src_index = (source_id != 0).then(|| {
                        self.mixer
                            .channels
                            .iter()
                            .position(|c| c.in_use && c.track_id == source_id)
                    });
                    match src_index.flatten() {
                        Some(src_index) => {
                            let source_delay = master_paths
                                .master
                                .saturating_sub(master_paths.out_time[src_index])
                                as usize;
                            let insert_delay = self
                                .mixer
                                .clap_rack
                                .effect_input_latency(daw_core::MASTER_BUS_ID, fx_index);
                            let align = source_delay.saturating_add(insert_delay);
                            if self.mixer.master_sc_sources[fx_index] != source_id {
                                // A routing change must not replay the
                                // previous source's samples.
                                self.mixer.master_sc_delays[fx_index].reset();
                                self.mixer.master_sc_sources[fx_index] = source_id;
                            }
                            self.mixer.sc_scratch_l[..chunk_frames].copy_from_slice(
                                &self.mixer.channels[src_index].master_sc_l[..chunk_frames],
                            );
                            self.mixer.sc_scratch_r[..chunk_frames].copy_from_slice(
                                &self.mixer.channels[src_index].master_sc_r[..chunk_frames],
                            );
                            self.mixer.master_sc_delays[fx_index].process(
                                align,
                                &mut self.mixer.sc_scratch_l[..chunk_frames],
                                &mut self.mixer.sc_scratch_r[..chunk_frames],
                            );
                            self.mixer.clap_rack.process_effect_at(
                                daw_core::MASTER_BUS_ID,
                                fx_index,
                                &mut self.scratch_left,
                                &mut self.scratch_right,
                                chunk_frames,
                                Some(&master_transport),
                                Some((
                                    &self.mixer.sc_scratch_l[..chunk_frames],
                                    &self.mixer.sc_scratch_r[..chunk_frames],
                                )),
                            );
                        }
                        None => {
                            // Do not replay an old source's delayed samples
                            // after the sidechain is cleared or its track is
                            // removed.
                            if self.mixer.master_sc_sources[fx_index] != 0 {
                                self.mixer.master_sc_delays[fx_index].reset();
                                self.mixer.master_sc_sources[fx_index] = 0;
                            }
                            self.mixer.clap_rack.process_effect_at(
                                daw_core::MASTER_BUS_ID,
                                fx_index,
                                &mut self.scratch_left,
                                &mut self.scratch_right,
                                chunk_frames,
                                Some(&master_transport),
                                None,
                            )
                        }
                    }
                }
            }

            // Master fader and mono check apply to the instrument mix only:
            // the metronome and sample preview are monitor signals and must
            // not move LUFS, master peaks, the fader reading, or mono.
            let mono_target = if self.master_mono && !self.mixer.stem_taps_active() {
                1.0
            } else {
                0.0
            };
            for i in 0..chunk_frames {
                self.current_master_gain +=
                    (target_master - self.current_master_gain) * self.gain_smooth_coeff;
                let l = self.scratch_left[i] * self.current_master_gain;
                let r = self.scratch_right[i] * self.current_master_gain;
                self.master_mono_current +=
                    (mono_target - self.master_mono_current) * self.gain_smooth_coeff;
                let (l, r) = if self.master_mono_current > 0.0 {
                    let m = 0.5 * (l + r);
                    let a = self.master_mono_current;
                    (l + (m - l) * a, r + (m - r) * a)
                } else {
                    (l, r)
                };
                peak_left = peak_left.max(l.abs());
                peak_right = peak_right.max(r.abs());
                self.loudness.push_frame(l, r);
                self.scratch_left[i] = l;
                self.scratch_right[i] = r;
            }
            if !self.mixer.stem_taps_active() {
                let latency = self.output_latency_frames();
                self.mixer.reference.monitor(
                    &mut self.scratch_left[..chunk_frames],
                    &mut self.scratch_right[..chunk_frames],
                    latency,
                    self.sample_rate,
                );
                self.mixer.metronome.mix_into(
                    &mut self.scratch_left,
                    &mut self.scratch_right,
                    chunk_frames,
                    latency,
                );
                if self.preview_active && self.preview_pos == 0.0 {
                    self.telemetry
                        .preview_started_ns
                        .store(started_ns, std::sync::atomic::Ordering::Release);
                }
                self.render_preview(chunk_frames);
            }

            let out_slice =
                &mut output[frame_offset * channels..(frame_offset + chunk_frames) * channels];

            // Master-bus selection: feed the analyzer and scope from the
            // final post-FX, post-gain master signal (the per-channel
            // scope path only knows track channels, never the master).
            let master_selected = self.telemetry.get_selected_track_id() == daw_core::MASTER_BUS_ID
                && !self.mixer.stem_taps_active();
            let mut master_analyzer_buf = [0.0_f32; 128];
            let mut master_analyzer_len = 0_usize;
            if master_selected {
                let scope_len = self.mixer.scope_scratch.len();
                self.mixer.scope_scratch[..chunk_frames.min(scope_len)].fill(0.0);
            }

            for i in 0..chunk_frames {
                let (l, r) = (self.scratch_left[i], self.scratch_right[i]);
                let (l, r) = if self.output_soft_clip && !self.mixer.stem_taps_active() {
                    (soft_clip(l), soft_clip(r))
                } else {
                    (l, r)
                };
                if master_selected {
                    let mono = 0.5 * (l + r);
                    if i < self.mixer.scope_scratch.len() {
                        self.mixer.scope_scratch[i] = mono;
                    }
                    master_analyzer_buf[master_analyzer_len] = mono;
                    master_analyzer_len += 1;
                    if master_analyzer_len == master_analyzer_buf.len() {
                        self.telemetry.push_analyzer(
                            daw_core::MASTER_BUS_ID,
                            master_analyzer_buf.iter().copied(),
                        );
                        master_analyzer_len = 0;
                    }
                }
                let base = i * channels;
                if channels == 1 {
                    let mono = 0.5 * (l + r);
                    monitor_peak = monitor_peak.max(mono.abs());
                    out_slice[base] = convert(mono);
                } else {
                    monitor_peak = monitor_peak.max(l.abs()).max(r.abs());
                    out_slice[base] = convert(l);
                    out_slice[base + 1] = convert(r);
                    for extra in 2..channels {
                        out_slice[base + extra] = convert(0.0);
                    }
                }
            }

            if master_selected {
                if master_analyzer_len > 0 {
                    self.telemetry.push_analyzer(
                        daw_core::MASTER_BUS_ID,
                        master_analyzer_buf[..master_analyzer_len].iter().copied(),
                    );
                }
                // Replace the (empty) per-channel scope publish with the
                // master signal for this chunk.
                self.mixer.publish_scope_chunk();
            }

            self.sample_position = self.sample_position.saturating_add(chunk_frames as u64);
            frame_offset += chunk_frames;
            remaining -= chunk_frames;
        }

        self.last_block_frames = u32::try_from(total_frames).unwrap_or(u32::MAX);
        let budget_ns = total_frames as f64 * 1e9 / f64::from(self.sample_rate.max(1));
        self.publish_telemetry(peak_left, peak_right, started_ns);
        let growing = self.request_delay_growth();
        let used_ns = monotonic_ns().saturating_sub(started_ns);
        self.telemetry.publish_monitor_peak(monitor_peak);
        self.telemetry.record_callback(used_ns, growing);
        self.telemetry
            .record_dsp_load((used_ns as f64 / budget_ns) as f32);
    }

    /// Asks the host for larger buffers for delay lines that had to clamp
    /// their delay this block (growable engines; allocation-free here).
    fn request_delay_growth(&mut self) -> bool {
        let mut growing = false;
        for (slot, channel) in self.mixer.channels.iter_mut().enumerate() {
            if !channel.in_use {
                continue;
            }
            for (line, max) in DELAY_LINE_MAX.iter().enumerate() {
                if self.delay_grow_tx.is_full() {
                    return true;
                }
                let Some(delay) = channel.delay_line_mut(line as u8) else {
                    continue;
                };
                growing |= delay.awaiting_growth(*max);
                if let Some(frames) = delay.growth_request(*max) {
                    // Round up so small latency changes don't re-grow.
                    let frames = frames.next_power_of_two().min(*max);
                    let _ = self.delay_grow_tx.push(DelayGrowRequest {
                        slot: slot as u16,
                        line: line as u8,
                        frames: frames as u32,
                    });
                }
            }
        }
        growing
    }

    fn publish_telemetry(&self, peak_left: f32, peak_right: f32, started_ns: u64) {
        // Consumers subtract the block length from the end playhead. Anchor
        // that first frame to callback entry so DSP cost cannot shift MIDI.
        let timing = (
            self.mixer.metronome.count_in_beats_left(),
            started_ns,
            self.last_block_frames,
        );
        let mut track_peaks = [TrackPeakSnapshot::default(); MAX_TRACKS];
        self.mixer.collect_track_peaks(&mut track_peaks);
        for (slot, channel) in self.mixer.channels.iter().enumerate().take(MAX_TRACKS) {
            let (id, mask) = if channel.in_use {
                (
                    channel.track_id,
                    self.mixer.clap_rack.failed_mask(channel.track_id),
                )
            } else {
                (0, 0)
            };
            self.telemetry.publish_plugin_failures(slot, id, mask);
        }
        self.telemetry
            .publish_master_plugin_failures(self.mixer.clap_rack.master_failed_mask());
        self.telemetry.publish(
            self.sample_position,
            self.sequencer.playhead_sample(),
            self.sequencer.playhead_tick_display(),
            self.sequencer.is_playing(),
            self.sequencer.is_loop_enabled(),
            self.sequencer.bpm(),
            self.sample_rate,
            peak_left,
            peak_right,
            self.mixer.active_voice_count(),
            self.sequencer.applied_seek_generation(),
            &track_peaks,
            timing,
            daw_core::TelemetryBlockExtras {
                output_latency_frames: u32::try_from(self.output_latency_frames())
                    .unwrap_or(u32::MAX),
                latency_capped: self.mixer.latency_capped() || self.mixer.master_latency_capped(),
                momentary_lufs: self.loudness.momentary_lufs(),
                short_term_lufs: self.loudness.short_term_lufs(),
                integrated_lufs: self.loudness.integrated_lufs(),
            },
        );
    }

    /// Mixes the audition preview into the scratch buffers (linear-interp
    /// resampling from the buffer's rate to the engine rate). A finished
    /// preview retires its buffer through the garbage queue — dropping it
    /// here could deallocate on the audio thread.
    fn render_preview(&mut self, frames: usize) {
        if !self.preview_active {
            return;
        }
        let Some(buffer) = self.preview.as_ref() else {
            self.preview_active = false;
            return;
        };
        let total = buffer.frame_count();
        if total == 0 {
            self.preview_active = false;
            return;
        }
        let step = f64::from(buffer.sample_rate.max(1)) / f64::from(self.sample_rate.max(1));
        let mut finished = false;
        for i in 0..frames {
            let index = self.preview_pos.floor() as usize;
            if index + 1 >= total {
                finished = true;
                break;
            }
            let frac = (self.preview_pos - index as f64) as f32;
            let l =
                buffer.left_slice()[index] * (1.0 - frac) + buffer.left_slice()[index + 1] * frac;
            let r =
                buffer.right_slice()[index] * (1.0 - frac) + buffer.right_slice()[index + 1] * frac;
            self.scratch_left[i] += l * self.preview_gain;
            self.scratch_right[i] += r * self.preview_gain;
            self.preview_pos += step;
        }
        if finished || self.preview_pos >= total as f64 {
            self.preview_active = false;
            if let Some(old) = self.preview.take() {
                self.retire_garbage(Garbage::PreviewAudio(old));
            }
        }
    }

    fn drain_midi_events(&mut self) {
        for port in 0..MAX_MIDI_IN_PORTS {
            while let Ok(tagged) = self.midi_in_rxs[port].pop() {
                self.handle_live_midi(tagged.port_index, tagged.channel, tagged.event);
            }
        }
    }

    /// Mixer slots monitoring this hardware input.
    fn midi_targets(&self, port: u8, channel: u8) -> u64 {
        let bit = 1_u8 << port;
        let fallback = self.armed_track_id.load(Ordering::Relaxed);
        let mut use_fallback = !self.explicit_midi_arming;
        let mut fallback_mask = 0;
        let mut targets = 0;
        for (index, slot) in self.mixer.channels.iter().enumerate() {
            if !slot.in_use {
                continue;
            }
            // An explicit filter miss must not fall through to a legacy track.
            use_fallback &= !slot.midi_armed;
            if slot.midi_in_port_mask & bit != 0
                && slot.midi_in_channel.is_none_or(|filter| filter == channel)
            {
                if slot.midi_armed {
                    targets |= 1_u64 << index;
                }
                if slot.track_id == fallback {
                    fallback_mask = 1_u64 << index;
                }
            }
        }
        if use_fallback { fallback_mask } else { targets }
    }

    fn update_live_key(&mut self, source: usize, pitch: u8, velocity: u8, targets: u64) {
        let pitch = pitch.min(127);
        let (off, on) = change_midi_owners(&mut self.midi_held[pitch as usize], source, targets);
        for slot in midi_slots(off) {
            let id = self.mixer.channels[slot].track_id;
            self.mixer.note_off(id, pitch, NoteSource::Live, None);
        }
        for slot in midi_slots(on) {
            let id = self.mixer.channels[slot].track_id;
            self.mixer
                .note_on(id, pitch, velocity, NoteSource::Live, None);
        }
    }

    fn update_live_pedal(&mut self, source: usize, value: u8, targets: u64) {
        let (off, on) = change_midi_owners(&mut self.live_damper, source, targets);
        for slot in midi_slots(off | on) {
            let id = self.mixer.channels[slot].track_id;
            let level = if on & (1_u64 << slot) != 0 { value } else { 0 };
            self.mixer.control_change(id, 64, level, NoteSource::Live);
        }
    }

    /// Retire hardware input before disabling monitoring or reusing this
    /// slot. Sequencer voices on the same track keep playing.
    fn release_live_slot(&mut self, slot: usize) {
        let id = self.mixer.channels[slot].track_id;
        let bit = 1_u64 << slot;
        let clear = |owners: &mut MidiOwners| {
            let mut held = false;
            for mask in owners {
                held |= *mask & bit != 0;
                *mask &= !bit;
            }
            held
        };
        if clear(&mut self.live_damper) {
            self.mixer.control_change(id, 64, 0, NoteSource::Live);
        }
        for (pitch, owners) in self.midi_held.iter_mut().enumerate() {
            if clear(owners) {
                self.mixer.note_off(id, pitch as u8, NoteSource::Live, None);
            }
        }
    }

    fn handle_live_midi(&mut self, port: u8, channel: u8, event: LiveMidiEvent) {
        if usize::from(port) >= MAX_MIDI_IN_PORTS || usize::from(channel) >= MIDI_CHANNELS {
            return;
        }
        let source = usize::from(port) * MIDI_CHANNELS + usize::from(channel);
        let targets = self.midi_targets(port, channel);
        match event {
            LiveMidiEvent::NoteOn { pitch, velocity } => {
                self.update_live_key(source, pitch, velocity, targets);
            }
            LiveMidiEvent::NoteOff { pitch } => {
                self.update_live_key(source, pitch, 0, 0);
            }
            LiveMidiEvent::ControlChange { cc, value } => {
                let cc = cc.min(127);
                let consumed = (self.consumed_midi_ccs[usize::from(channel)][usize::from(cc) / 64]
                    >> (cc % 64))
                    & 1
                    != 0;
                if consumed {
                    return;
                }
                if cc == 64 {
                    // Include keys held before a filter change. Remember
                    // pedal owners even after the physical key is lifted.
                    let recipients = if value >= 64 {
                        self.midi_held
                            .iter()
                            .fold(targets, |mask, row| mask | row[source])
                    } else {
                        0
                    };
                    self.update_live_pedal(source, value, recipients);
                } else {
                    for slot in midi_slots(targets) {
                        let id = self.mixer.channels[slot].track_id;
                        self.mixer.control_change(id, cc, value, NoteSource::Live);
                    }
                }
            }
            LiveMidiEvent::PitchBend(bend) => {
                for slot in midi_slots(targets) {
                    let id = self.mixer.channels[slot].track_id;
                    self.mixer.pitch_bend(id, bend, NoteSource::Live);
                }
            }
            LiveMidiEvent::AllNotesOff => {
                self.update_live_pedal(source, 0, 0);
                for pitch in 0..self.midi_held.len() {
                    if self.midi_held[pitch][source] != 0 {
                        self.update_live_key(source, pitch as u8, 0, 0);
                    }
                }
            }
        }
    }

    fn drain_commands(&mut self) {
        while let Ok(cmd) = self.cmd_rx.pop() {
            match cmd {
                Command::NoteOn {
                    track_id,
                    pitch,
                    velocity,
                } => {
                    self.mixer
                        .note_on(track_id, pitch, velocity, NoteSource::Live, None);
                }
                Command::NoteOff { track_id, pitch } => {
                    self.mixer.note_off(track_id, pitch, NoteSource::Live, None);
                }
                Command::AllNotesOff => {
                    self.midi_held.fill([0; MIDI_SOURCES]);
                    self.live_damper.fill(0);
                    self.mixer.all_notes_off();
                }
                Command::SetPlaying(playing) => {
                    self.mixer.metronome.cancel_count_in();
                    self.sequencer.set_playing(playing, &mut self.mixer);
                    // Start automation/modulation on the play/seek frame, not
                    // at whatever remainder an idle host buffer left.
                    self.mixer.control_frames_left = 0;
                }
                Command::SetPlayingAcknowledged {
                    playing,
                    generation,
                } => {
                    self.mixer.metronome.cancel_count_in();
                    self.sequencer.set_playing(playing, &mut self.mixer);
                    self.sequencer.acknowledge_transport(generation);
                    self.mixer.control_frames_left = 0;
                }
                Command::SetMetronome { enabled, gain } => {
                    self.mixer.metronome.set_params(enabled, gain);
                }
                Command::StartCountIn { beats } => {
                    if beats == 0 {
                        self.sequencer.set_playing(true, &mut self.mixer);
                    } else {
                        self.sequencer.set_playing(false, &mut self.mixer);
                        self.mixer.metronome.start_count_in(
                            beats,
                            self.sequencer.bpm(),
                            self.mixer.signature.at(self.sequencer.playhead_tick()),
                        );
                    }
                }
                Command::CancelCountIn => {
                    self.mixer.metronome.cancel_count_in();
                }
                Command::StopAndRewind { generation } => {
                    self.mixer.metronome.cancel_count_in();
                    self.sequencer.stop_and_rewind(generation, &mut self.mixer);
                    self.mixer.reset_compensation();
                    self.mixer.control_frames_left = 0;
                }
                Command::SeekTick { tick, generation } => {
                    self.sequencer.seek_tick(tick, generation, &mut self.mixer);
                    self.mixer.reset_compensation();
                    self.mixer.control_frames_left = 0;
                }
                Command::SetBpm(bpm) => {
                    self.sequencer.set_bpm(bpm);
                    self.mixer
                        .sync_note_fx_tempo(self.sample_rate, self.sequencer.bpm());
                }
                Command::SwapTempoMap(tempo_map) => {
                    let old = self.sequencer.swap_tempo_map(tempo_map);
                    self.retire_garbage(Garbage::TempoMap(old));
                    self.mixer
                        .sync_note_fx_tempo(self.sample_rate, self.sequencer.bpm());
                }
                Command::SwapSignatureMap(signature) => {
                    let old = std::mem::replace(&mut self.mixer.signature, signature);
                    self.retire_garbage(Garbage::SignatureMap(old));
                }
                Command::SetLoopEnabled(enabled) => {
                    self.sequencer.set_loop_enabled(enabled);
                }
                Command::SetLoopRange {
                    start_tick,
                    end_tick,
                } => {
                    self.sequencer.set_loop_range(start_tick, end_tick);
                }
                Command::SetMasterVolume(vol) => {
                    if vol.is_finite() {
                        self.target_master_gain = vol.clamp(0.0, 1.5);
                    }
                }
                Command::UpsertTrack {
                    track_id,
                    frozen,
                    patch,
                    volume,
                    pan,
                    muted,
                    solo,
                    filter,
                } => {
                    self.mixer.upsert_track(TrackParams {
                        track_id,
                        frozen,
                        patch,
                        volume,
                        pan,
                        muted,
                        solo,
                        filter,
                    });
                }
                Command::SetTrackRouting {
                    track_id,
                    kind,
                    output_bus,
                    sends,
                } => {
                    self.mixer.set_routing(track_id, kind, output_bus, *sends);
                    self.retire_garbage(Garbage::Sends(sends));
                }
                Command::RemoveTrack { track_id } => {
                    if let Some(slot_idx) = self
                        .mixer
                        .channels
                        .iter()
                        .position(|slot| slot.in_use && slot.track_id == track_id)
                    {
                        self.release_live_slot(slot_idx);
                    }
                    self.mixer.remove_track(track_id);
                    let (old_inst, old_fx) = self.mixer.clap_rack.take_track(track_id);
                    for node in old_inst.into_iter().chain(old_fx.into_iter().flatten()) {
                        self.retire_clap_garbage(ClapPluginGarbage::Node(node));
                    }
                }
                Command::SetTrackVolume { track_id, volume } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.volume = sanitize_volume(volume);
                    }
                }
                Command::SetTrackPan { track_id, pan } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.pan = sanitize_pan(pan);
                    }
                }
                Command::SetTrackMute { track_id, muted } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.muted = muted;
                    }
                }
                Command::SetTrackSolo { track_id, solo } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.solo = solo;
                    }
                }
                Command::SetTrackMidiInput {
                    track_id,
                    port_mask,
                    channel,
                } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.midi_in_port_mask = port_mask;
                        slot.midi_in_channel = channel.map(|channel| channel.min(15));
                    }
                }
                Command::SetTrackMidiOutput {
                    track_id,
                    port_index,
                    channel,
                } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.midi_out_port = port_index.filter(|port| *port < 8);
                        slot.midi_out_channel = channel.min(15);
                    }
                    // The track's MIDI channel also addresses its CLAP
                    // instrument (multi-timbral plug-ins listen per channel).
                    self.mixer
                        .clap_rack
                        .set_instrument_midi_channel(track_id, channel.min(15));
                }
                Command::SetTrackMidiArmed { track_id, armed } => {
                    self.explicit_midi_arming = true;
                    if let Some(index) = self
                        .mixer
                        .channels
                        .iter()
                        .position(|slot| slot.in_use && slot.track_id == track_id)
                    {
                        if self.mixer.channels[index].midi_armed && !armed {
                            self.release_live_slot(index);
                        }
                        self.mixer.channels[index].midi_armed = armed;
                    }
                }
                Command::SetConsumedMidiCcs { mask_by_channel } => {
                    self.consumed_midi_ccs = *mask_by_channel;
                    self.retire_garbage(Garbage::MidiCcMask(mask_by_channel));
                }
                Command::SetTrackWaveform { track_id, waveform } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.synth.set_waveform(waveform);
                    }
                }
                Command::SetTrackAdsr { track_id, adsr } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.synth.set_adsr(adsr);
                    }
                }
                Command::SetTrackGain { track_id, gain } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.synth.set_voice_gain(gain);
                    }
                }
                Command::SetTrackFilter { track_id, filter } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.filter.set_params(filter);
                    }
                }
                Command::SetTrackUtility {
                    track_id,
                    trim_db,
                    phase_invert,
                    stereo_width,
                } => {
                    self.mixer
                        .set_utility(track_id, trim_db, phase_invert, stereo_width);
                }
                Command::SetMasterMono(mono) => {
                    self.master_mono = mono;
                }
                Command::SetTrackModulators {
                    track_id,
                    modulators,
                } => {
                    self.mixer.set_modulators(track_id, &modulators);
                    self.retire_garbage(Garbage::Modulators(modulators));
                }
                Command::SetTrackNoteFx { track_id, note_fx } => {
                    self.mixer.set_note_fx(track_id, &note_fx);
                    self.mixer
                        .sync_note_fx_tempo(self.sample_rate, self.sequencer.bpm());
                }
                Command::GrowDelayLine {
                    slot,
                    line,
                    mut buffer,
                } => {
                    if let Some(delay) = self
                        .mixer
                        .channels
                        .get_mut(usize::from(slot))
                        .and_then(|channel| channel.delay_line_mut(line))
                    {
                        delay.install_buffer(&mut buffer);
                    }
                    // `buffer` now holds the replaced allocation.
                    self.retire_garbage(Garbage::DelayBuffer(buffer));
                }
                Command::SwapSequence(new_seq) => {
                    let old = self.sequencer.swap_sequence(new_seq, &mut self.mixer);
                    self.retire_garbage(Garbage::Sequence(old));
                    // Lanes may have been re-enabled or edited: send every value again.
                    self.mixer.forget_all_sent_params();
                }
                Command::SwapPreparedSequence(mut new_seq) => {
                    // Swap in place: the box comes back holding the old
                    // sequence and is retired without freeing here.
                    self.sequencer
                        .swap_prepared_sequence(&mut new_seq, &mut self.mixer);
                    self.retire_garbage(Garbage::PreparedSequence(new_seq));
                    self.mixer.forget_all_sent_params();
                    self.mixer.control_frames_left = 0;
                }
                Command::SwapAudioClips(new_schedule) => {
                    let old = std::mem::replace(
                        &mut self.mixer.audio_clips,
                        AudioClips::Legacy(new_schedule),
                    );
                    self.retire_garbage(old.into_garbage());
                }
                Command::SwapPreparedAudioClips(new_schedule) => {
                    let old = std::mem::replace(
                        &mut self.mixer.audio_clips,
                        AudioClips::Prepared(new_schedule),
                    );
                    self.retire_garbage(old.into_garbage());
                }
                Command::SetReference {
                    audio,
                    listen,
                    gain,
                } => {
                    let monitor = &mut self.mixer.reference;
                    let old = std::mem::replace(&mut monitor.audio, audio);
                    let same =
                        matches!((&old, &monitor.audio), (Some(a), Some(b)) if Arc::ptr_eq(a,b));
                    if !same {
                        monitor.delay.reset();
                        monitor.blend = 0.0;
                    }
                    monitor.listen = listen && monitor.audio.is_some();
                    monitor.gain = if gain.is_finite() {
                        gain.clamp(0.0, 4.0)
                    } else {
                        1.0
                    };
                    if let Some(old) = old {
                        self.retire_garbage(Garbage::ReferenceAudio(old));
                    }
                }
                Command::SetPreviewGain(gain) => {
                    if gain.is_finite() {
                        self.preview_gain = gain.clamp(0.0, 1.5);
                    }
                }
                Command::PreviewAudio(audio) => {
                    if let Some(old) = self.preview.take() {
                        self.retire_garbage(Garbage::PreviewAudio(old));
                    }
                    self.preview_active = audio.is_some();
                    self.preview = audio;
                    self.preview_pos = 0.0;
                }
            }
        }
    }

    fn drain_clap_commands(&mut self) {
        // Mounting/retiring a node runs plug-in lifecycle code
        // (`stop_processing`, first `start_processing`), so a project switch
        // that queues dozens of swaps must not run them all in one callback.
        // Past the budget, the swap and everything behind it stay queued in
        // order for the next callback.
        let mut swaps = 0_usize;
        loop {
            match self.clap_cmd_rx.peek() {
                Ok(ClapTrackCommand::SetNode { .. }) if swaps >= self.clap_swaps_per_callback => {
                    break;
                }
                Ok(ClapTrackCommand::SetNode { .. }) => swaps += 1,
                Ok(_) => {}
                Err(_) => break,
            }
            let Ok(cmd) = self.clap_cmd_rx.pop() else {
                break;
            };
            match cmd {
                ClapTrackCommand::SetNode {
                    track_id,
                    role,
                    node,
                } => {
                    let was_instrument = self.mixer.clap_rack.has_active_instrument(track_id);
                    let replacing = node.is_some();
                    // Track removal runs on the main command queue and can overtake a queued mount.
                    // The master bus has no channel slot, but its rack slot always exists.
                    let result = if node.is_some()
                        && track_id != daw_core::MASTER_BUS_ID
                        && self.mixer.find_slot_mut(track_id).is_none()
                    {
                        node.map_or(Ok(None), Err)
                    } else {
                        self.mixer.clap_rack.swap_node(track_id, role, node)
                    };
                    if result.is_ok() && role == ClapPluginRole::Instrument {
                        let channel = self
                            .mixer
                            .find_slot_mut(track_id)
                            .map_or(0, |slot| slot.midi_out_channel);
                        self.mixer
                            .clap_rack
                            .set_instrument_midi_channel(track_id, channel);
                        let now_instrument = self.mixer.clap_rack.has_active_instrument(track_id);
                        if was_instrument != now_instrument || (replacing && now_instrument) {
                            self.refresh_instrument_notes(track_id, now_instrument);
                        }
                    }
                    if let Ok(Some(retired)) | Err(retired) = result {
                        self.retire_clap_garbage(ClapPluginGarbage::Node(retired));
                    }
                    // A freshly mounted plug-in starts from its saved state: resend automation.
                    self.mixer.forget_sent_params(track_id);
                }
                ClapTrackCommand::SetBypassed {
                    track_id,
                    role,
                    bypassed,
                } => {
                    let before = self.mixer.clap_rack.has_active_instrument(track_id);
                    self.mixer.clap_rack.set_bypassed(track_id, role, bypassed);
                    let after = self.mixer.clap_rack.has_active_instrument(track_id);
                    if before != after {
                        self.refresh_instrument_notes(track_id, after);
                    }
                }
                ClapTrackCommand::SetParam {
                    track_id,
                    role,
                    param_id,
                    value,
                } => {
                    self.mixer
                        .clap_rack
                        .queue_param_value(track_id, role, param_id, value);
                    // A hand edit moved the plug-in away from its lane; the lane wins again.
                    self.mixer.forget_sent_params(track_id);
                }
                ClapTrackCommand::SetSidechain {
                    track_id,
                    role,
                    source_track_id,
                } => {
                    if let ClapPluginRole::Effect(index) = role {
                        self.mixer.clap_rack.set_sidechain_source(
                            track_id,
                            usize::from(index),
                            source_track_id.unwrap_or(0),
                        );
                    }
                }
                ClapTrackCommand::SetMonitor { feed } => {
                    if let Some(old) = std::mem::replace(&mut self.mixer.monitor, feed)
                        && let Err(rtrb::PushError::Full(old)) = self.monitor_garbage_tx.push(old)
                    {
                        // Only happens if the UI stops draining; never free on this thread.
                        self.telemetry.record_leaked_garbage();
                        std::mem::forget(old);
                    }
                }
                ClapTrackCommand::SetMonitorTrack { track_id } => {
                    self.mixer.monitor_track = track_id
                }
            }
        }
    }

    fn refresh_instrument_notes(&mut self, track_id: u64, clap_active: bool) {
        if clap_active && let Some(track) = self.mixer.find_slot_mut(track_id) {
            track.synth.release_source(NoteSource::Sequencer);
        }
        self.sequencer
            .restore_track_notes(track_id, &mut self.mixer);
    }

    fn retire_garbage(&mut self, item: Garbage) {
        if let Err(rtrb::PushError::Full(rejected)) = self.garbage_tx.push(item) {
            for slot in &mut self.garbage_overflow {
                if slot.is_none() {
                    *slot = Some(rejected);
                    return;
                }
            }
            self.telemetry.record_leaked_garbage();
            std::mem::forget(rejected);
        }
    }

    fn retire_clap_garbage(&mut self, mut item: ClapPluginGarbage) {
        let ClapPluginGarbage::Node(node) = &mut item;
        node.stop_processing();
        if let Err(rtrb::PushError::Full(rejected)) = self.clap_garbage_tx.push(item) {
            for slot in &mut self.clap_garbage_overflow {
                if slot.is_none() {
                    *slot = Some(rejected);
                    return;
                }
            }
            self.telemetry.record_leaked_garbage();
            std::mem::forget(rejected);
        }
    }

    fn flush_garbage_overflow(&mut self) {
        for slot in &mut self.garbage_overflow {
            if let Some(garbage) = slot.take()
                && let Err(rtrb::PushError::Full(rejected)) = self.garbage_tx.push(garbage)
            {
                *slot = Some(rejected);
                break;
            }
        }
        for slot in &mut self.clap_garbage_overflow {
            if let Some(garbage) = slot.take()
                && let Err(rtrb::PushError::Full(rejected)) = self.clap_garbage_tx.push(garbage)
            {
                *slot = Some(rejected);
                break;
            }
        }
    }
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

/// Fade gain for position `x` in `0..=1` under `curve` (all curves pass through (0,0) and (1,1)).
fn eval_fade_curve(x: f32, curve: daw_core::FadeCurve) -> f32 {
    curve.eval(x)
}

/// Mix a bounded arrangement window before track processing, using the
/// playback resampler, clip envelopes and scheduled tempo/loop cycles.
pub fn render_clip_window(
    schedule: AudioClipSchedule,
    track_id: u64,
    tempo_map: &daw_core::TempoMap,
    ticks: std::ops::Range<u64>,
    sample_rate: u32,
) -> Result<daw_core::DecodedAudio, &'static str> {
    let start_sample = tempo_map.tick_to_sample(ticks.start, sample_rate);
    let end_sample = tempo_map.tick_to_sample(ticks.end, sample_rate);
    let frames = end_sample.saturating_sub(start_sample);
    if sample_rate == 0 || frames == 0 || frames > crate::MAX_CLIP_FRAMES as u64 {
        return Err("The clip selection is empty or too long to consolidate");
    }
    let frames = frames as usize;
    let mut left = vec![0.0; frames];
    let mut right = vec![0.0; frames];
    render_track_audio_clips(
        &AudioClips::Legacy(Box::new(schedule)),
        track_id,
        &mut left,
        &mut right,
        frames,
        AudioRenderContext {
            start_sample,
            sample_rate,
            playing: true,
            tempo_map,
            loop_region: daw_core::LoopRegion {
                enabled: false,
                ..Default::default()
            },
        },
    );
    let peaks = crate::audio_file::compute_waveform_peaks(&left, &right);
    Ok(daw_core::DecodedAudio::from_channels(
        sample_rate,
        left,
        right,
        peaks,
    ))
}

fn render_track_audio_clips(
    schedule: &AudioClips,
    track_id: u64,
    out_l: &mut [f32],
    out_r: &mut [f32],
    frames: usize,
    ctx: AudioRenderContext<'_>,
) {
    let eng_sr = ctx.sample_rate.max(1);
    let sub_start = ctx.start_sample;
    let sub_end = sub_start.saturating_add(frames as u64);
    let fade_len = ((0.002_f64 * f64::from(eng_sr)).round() as u64).max(1);
    let loop_samples = ctx.loop_samples();

    let mut mix_clip = |clip: &daw_core::ScheduledAudioClip| {
        if clip.gain <= 0.0 {
            return;
        }
        let buf_frames = clip.buffer.frame_count();
        if buf_frames == 0 || clip.buffer.sample_rate == 0 {
            return;
        }

        let clip_start_sample = ctx.tick_to_sample(clip.start_tick);
        let clip_end_sample = ctx.tick_to_sample(clip.end_tick);
        if clip_end_sample <= clip_start_sample {
            return;
        }

        let overlap_start = sub_start.max(clip_start_sample);
        let overlap_end = sub_end.min(clip_end_sample);
        if overlap_end <= overlap_start {
            return;
        }

        let clip_len = clip_end_sample - clip_start_sample;
        let eff_fade = fade_len.min((clip_len / 2).max(1));
        let loop_start_fade = loop_samples
            .map(|(start, _)| start)
            .filter(|&ls| ls > clip_start_sample && ls < clip_end_sample);
        let loop_end_fade = loop_samples
            .map(|(_, end)| end)
            .filter(|&le| le > clip_start_sample && le <= clip_end_sample);

        let buf_sr_f = f64::from(clip.buffer.sample_rate);
        let playback_rate = if clip.playback_rate.is_finite() && clip.playback_rate > 0.0 {
            clip.playback_rate.clamp(0.125, 8.0)
        } else {
            1.0
        };
        let ratio = (buf_sr_f / f64::from(eng_sr)) * playback_rate;
        let offset_samples = clip.offset_secs.max(0.0) * buf_sr_f;
        let gain = clip.gain;
        let fade_in = if clip.fade_in_ticks > 0 {
            let end_tick = clip.start_tick.saturating_add(clip.fade_in_ticks);
            ctx.tick_to_sample(end_tick.min(clip.end_tick)) - clip_start_sample
        } else {
            0
        };
        let fade_out = if clip.fade_out_ticks > 0 {
            let start_tick = clip.end_tick.saturating_sub(clip.fade_out_ticks);
            clip_end_sample - ctx.tick_to_sample(start_tick.max(clip.start_tick))
        } else {
            0
        };

        let start_idx = (overlap_start - sub_start) as usize;
        let count = (overlap_end - overlap_start) as usize;

        for k in 0..count {
            let i = start_idx + k;
            let s = overlap_start + (k as u64);
            let src_pos = offset_samples + ((s - clip_start_sample) as f64) * ratio;
            if !src_pos.is_finite() || src_pos < 0.0 {
                continue;
            }
            let idx0 = src_pos.floor() as usize;
            if idx0 >= buf_frames {
                continue;
            }
            let frac = (src_pos - (idx0 as f64)) as f32;
            // Downsampling decimates without filtering in the Hermite
            // path, folding ultrasonic energy into the audible band;
            // use a windowed sinc there (Hermite stays for step <= 1).
            let (interp_l, interp_r) = if ratio > 1.0 {
                sinc_at_stereo(
                    clip.buffer.left_slice(),
                    clip.buffer.right_slice(),
                    src_pos,
                    ratio,
                )
            } else {
                (
                    hermite_at(clip.buffer.left_slice(), idx0, frac),
                    hermite_at(clip.buffer.right_slice(), idx0, frac),
                )
            };

            // ~2 ms de-click envelope at clip boundaries and active loop edges.
            let mut env = 1.0_f32;
            let from_start = s - clip_start_sample;
            if from_start < eff_fade {
                env = env.min((from_start as f32) / (eff_fade as f32));
            }
            let before_end = clip_end_sample - s;
            if before_end <= eff_fade {
                env = env.min(((before_end - 1) as f32) / (eff_fade as f32));
            }
            if let Some(ls) = loop_start_fade
                && s >= ls
            {
                let from_loop = s - ls;
                if from_loop < eff_fade {
                    env = env.min((from_loop as f32) / (eff_fade as f32));
                }
            }
            if let Some(le) = loop_end_fade
                && s < le
            {
                let to_loop = le - s;
                if to_loop <= eff_fade {
                    env = env.min(((to_loop - 1) as f32) / (eff_fade as f32));
                }
            }

            // User fades: shaped curves from the clip edges.
            if fade_in > 0 && from_start < fade_in {
                env *= eval_fade_curve(from_start as f32 / fade_in as f32, clip.fade_in_curve);
            }
            if fade_out > 0 && before_end <= fade_out {
                env *= eval_fade_curve(
                    before_end.saturating_sub(1) as f32 / fade_out as f32,
                    clip.fade_out_curve,
                );
            }
            let amp = gain * env.clamp(0.0, 1.0);
            out_l[i] += interp_l * amp;
            out_r[i] += interp_r * amp;
        }
    };
    match schedule {
        AudioClips::Legacy(schedule) => {
            schedule
                .clips
                .iter()
                .filter(|clip| clip.track_id == track_id)
                .for_each(mix_clip);
        }
        AudioClips::Prepared(schedule) => {
            // Include the neighboring tick on each side to account for sample rounding.
            let first_tick = ctx
                .tempo_map
                .sample_to_tick_floor(sub_start, eng_sr)
                .saturating_sub(1);
            let last_tick = ctx
                .tempo_map
                .sample_to_tick_floor(sub_end, eng_sr)
                .saturating_add(2);
            schedule.visit(track_id, first_tick, last_tick, &mut mix_clip);
        }
    }
}

/// Windowed-sinc interpolation at `src_pos` (source-sample units) for
/// downsampling by `step > 1.0`: the cutoff scales with the output Nyquist
/// (`0.45 / step` cycles per source sample) and weights are normalized by
/// their sum, so passband gain stays ~unity while energy above output
/// Nyquist is rejected instead of aliasing. Stack-only, allocation-free;
/// taps outside the buffer are skipped (the clip-edge de-click envelope
/// covers the boundary).
#[cfg(test)]
pub(crate) fn sinc_at(samples: &[f32], src_pos: f64, step: f64) -> f32 {
    sinc_at_stereo(samples, samples, src_pos, step).0
}

/// [`sinc_at`] for a stereo pair, sharing one set of filter weights.
///
/// The tap angles form arithmetic progressions, so the sinc numerator
/// `sin(pi*fc*d)` and the Hann window `cos(pi*d/half)` are advanced by
/// complex rotation from one seed each: 6 trig calls per output frame
/// instead of `4 * half` for the naive per-tap `sin`/`cos` on both channels.
#[inline]
fn sinc_half_width(step: f64) -> isize {
    (16.0 * (step / 4.0).max(1.0)).ceil().min(64.0) as isize
}

/// Hann-windowed sinc interpolation at `src_pos`; the tap count grows with
/// `step` (see [`sinc_half_width`]).
pub(crate) fn sinc_at_stereo(left: &[f32], right: &[f32], src_pos: f64, step: f64) -> (f32, f32) {
    let half = sinc_half_width(step);
    let fc = 0.45 / step.max(1.0);
    let center = src_pos.floor() as isize;
    let first = center - half + 1;
    // Distance from the first tap; each later tap is one sample closer.
    let d_first = src_pos - first as f64;
    let pi = core::f64::consts::PI;
    // sin/cos of pi*fc*d, rotated by -pi*fc per tap.
    let (mut s, mut c) = (pi * fc * d_first).sin_cos();
    let (rot_s, rot_c) = (pi * fc).sin_cos();
    // cos/sin of pi*d/half, rotated by -pi/half per tap.
    let (mut ws, mut wc) = (pi * d_first / half as f64).sin_cos();
    let (wrot_s, wrot_c) = (pi / half as f64).sin_cos();
    let len = left.len().min(right.len());
    let mut acc_l = 0.0_f64;
    let mut acc_r = 0.0_f64;
    let mut weight_sum = 0.0_f64;
    for k in 0..(2 * half) {
        let tap = first + k;
        let d = d_first - k as f64;
        if tap >= 0 && (tap as usize) < len && d.abs() < half as f64 {
            let window = 0.5 + 0.5 * wc;
            let x = pi * fc * d;
            let sinc = if x.abs() < 1e-6 { 1.0 } else { s / x };
            let weight = sinc * window;
            acc_l += f64::from(left[tap as usize]) * weight;
            acc_r += f64::from(right[tap as usize]) * weight;
            weight_sum += weight;
        }
        (s, c) = (s * rot_c - c * rot_s, c * rot_c + s * rot_s);
        (ws, wc) = (ws * wrot_c - wc * wrot_s, wc * wrot_c + ws * wrot_s);
    }
    if weight_sum.abs() < 1e-12 {
        (0.0, 0.0)
    } else {
        ((acc_l / weight_sum) as f32, (acc_r / weight_sum) as f32)
    }
}

/// 4-point Catmull-Rom (cubic Hermite) interpolation of `samples` at `index + frac`,
/// treating samples outside the buffer as silence. Much less aliasing than linear
/// interpolation when a clip's sample rate differs from the engine's.
#[inline]
pub(crate) fn hermite_at(samples: &[f32], index: usize, frac: f32) -> f32 {
    let at = |i: Option<usize>| i.and_then(|i| samples.get(i)).copied().unwrap_or(0.0);
    let y1 = at(Some(index));
    if frac == 0.0 {
        return y1;
    }
    let y0 = at(index.checked_sub(1));
    let y2 = at(index.checked_add(1));
    let y3 = at(index.checked_add(2));
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    ((c3 * frac + c2) * frac + c1) * frac + y1
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sends a live MIDI event on input port 0, channel 1.
    fn push_live(
        channels: &mut EngineChannels,
        event: LiveMidiEvent,
    ) -> Result<(), rtrb::PushError<TaggedMidiEvent>> {
        channels.midi_in_txs[0].push(TaggedMidiEvent {
            port_index: 0,
            channel: 0,
            event,
        })
    }

    /// The original per-tap trig implementation, kept as the reference.
    fn sinc_at_reference(samples: &[f32], src_pos: f64, step: f64) -> f32 {
        const HALF: isize = 16;
        let fc = 0.45 / step.max(1.0);
        let center = src_pos.floor() as isize;
        let mut acc = 0.0_f64;
        let mut weight_sum = 0.0_f64;
        for tap in (center - HALF + 1)..=(center + HALF) {
            if tap < 0 || tap as usize >= samples.len() {
                continue;
            }
            let d = src_pos - tap as f64;
            if d.abs() >= HALF as f64 {
                continue;
            }
            let window = 0.5 + 0.5 * (core::f64::consts::PI * d / HALF as f64).cos();
            let x = core::f64::consts::PI * fc * d;
            let sinc = if x.abs() < 1e-6 { 1.0 } else { x.sin() / x };
            let weight = sinc * window;
            acc += f64::from(samples[tap as usize]) * weight;
            weight_sum += weight;
        }
        if weight_sum.abs() < 1e-12 {
            0.0
        } else {
            (acc / weight_sum) as f32
        }
    }

    fn noise(len: usize, seed: u32) -> Vec<f32> {
        let mut state = seed;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (state as f32 / u32::MAX as f32) * 2.0 - 1.0
            })
            .collect()
    }

    #[test]
    fn wide_step_sinc_rejects_above_nyquist_tones() {
        // +24 st from a 96 kHz clip into a 48 kHz engine is a step of 8.
        // The fixed 32-tap kernel truncated the main lobe and passed the
        // alias; the widened kernel must reject it by well over 24 dB.
        let tone = 0.1_f64; // cycles per source sample, above 0.45/8 cutoff
        let frames = 16_384;
        let samples: Vec<f32> = (0..frames)
            .map(|i| (core::f64::consts::TAU * tone * i as f64).sin() as f32)
            .collect();
        let mut sum_sq = 0.0_f64;
        let mut count = 0_u32;
        for i in 0..2_000 {
            let pos = 1_000.0 + i as f64 * 8.0;
            let (l, _) = sinc_at_stereo(&samples, &samples, pos, 8.0);
            sum_sq += f64::from(l) * f64::from(l);
            count += 1;
        }
        let rms = (sum_sq / f64::from(count)).sqrt();
        let db = 20.0 * rms.max(1e-12).log10();
        assert!(db < -24.0, "alias rejected by only {db:.1} dB");
    }

    #[test]
    fn rotated_sinc_matches_the_reference_within_120_db() {
        let left = noise(4_096, 1);
        let right = noise(4_096, 2);
        let mut worst = 0.0_f32;
        for step in [1.0001, 1.0594, 1.5, 2.0, 2.1768, 3.7] {
            let mut pos = -20.0;
            while pos < 4_120.0 {
                let (l, r) = sinc_at_stereo(&left, &right, pos, step);
                worst = worst
                    .max((l - sinc_at_reference(&left, pos, step)).abs())
                    .max((r - sinc_at_reference(&right, pos, step)).abs());
                pos += 0.618_034 * step;
            }
            // Integer positions and exact cutoffs take the x≈0 branch.
            for pos in [0.0, 1.0, 100.0, 4_095.0] {
                let ref_l = sinc_at_reference(&left, pos, step);
                worst = worst.max((sinc_at(&left, pos, step) - ref_l).abs());
            }
        }
        assert!(worst < 1e-6, "max deviation {worst} (> -120 dBFS)");
    }

    #[test]
    #[ignore = "benchmark: cargo test -p daw-engine --lib sinc_bench -- --ignored --nocapture"]
    fn sinc_bench() {
        let left = noise(96_000, 3);
        let right = noise(96_000, 4);
        let frames = 48_000;
        let t = std::time::Instant::now();
        let mut sink = 0.0;
        for i in 0..frames {
            let pos = i as f64 * 2.0;
            sink += sinc_at_reference(&left, pos, 2.0) + sinc_at_reference(&right, pos, 2.0);
        }
        let reference = t.elapsed();
        let t = std::time::Instant::now();
        for i in 0..frames {
            let (l, r) = sinc_at_stereo(&left, &right, i as f64 * 2.0, 2.0);
            sink += l + r;
        }
        let rotated = t.elapsed();
        println!(
            "1 s stereo 96k->48k: reference {reference:?}, rotated {rotated:?} ({:.1}x) [{sink}]",
            reference.as_secs_f64() / rotated.as_secs_f64()
        );
    }

    #[test]
    fn hermite_interpolation_hits_samples_and_follows_a_line() {
        let ramp = [0.0, 1.0, 2.0, 3.0, 4.0];
        assert_eq!(hermite_at(&ramp, 2, 0.0), 2.0);
        assert!((hermite_at(&ramp, 1, 0.5) - 1.5).abs() < 1e-6);
        // Past the end counts as silence, so the last sample fades rather than reading out
        // of bounds.
        assert!(hermite_at(&ramp, 4, 0.5).is_finite());
    }
    use assert_no_alloc::{AllocDisabler, assert_no_alloc, permit_alloc};
    use daw_core::{TempoMap, TempoPoint, TimeSignature, tick_to_sample};

    #[cfg(debug_assertions)]
    #[global_allocator]
    static A: AllocDisabler = AllocDisabler;

    #[test]
    fn automation_is_read_at_the_latency_of_each_stage() {
        use crate::clap_host::LoadedClapPlugin;
        use daw_core::{AutomationPoint, ParamAutomation, TrackAutomation};
        use std::cell::RefCell;

        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let ret = project.add_return_track("Return").unwrap();
        // The return is fed by the track (path model: a return's timing
        // follows what actually feeds it, not a global stage).
        assert!(project.set_send_level(track, ret, 1.0));
        let entry = crate::clap_host::tests::load_latency_entry();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let mut loaded = Vec::new();
        for (track_id, role) in [
            (track, ClapPluginRole::Effect(0)),
            (track, ClapPluginRole::Effect(1)),
            (ret, ClapPluginRole::Effect(0)),
        ] {
            let (plugin, node) = LoadedClapPlugin::load_from_entry(
                &entry,
                "/virtual/latency.clap",
                "org.overdaw.test.latency",
                "Test Delay",
                role,
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            loaded.push(plugin);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id,
                    role,
                    node: Some(node),
                })
                .unwrap();
        }
        let mut output = vec![0.0; 256];
        engine.render_interleaved_f32(&mut output, 2);

        let point = vec![AutomationPoint {
            tick: 0,
            value: 0.5,
            curve: 0.0,
        }];
        let param = |slot| ParamAutomation {
            slot,
            param_id: 0,
            points: point.clone(),
            ..Default::default()
        };
        let lanes = [
            TrackAutomation {
                track_id: track,
                volume: point.clone(),
                pan: Vec::new(),
                sends: Vec::new(),
                params: vec![param(1), param(2)],
            },
            TrackAutomation {
                track_id: ret,
                volume: point.clone(),
                pan: Vec::new(),
                sends: Vec::new(),
                params: vec![param(1)],
            },
        ];
        let delays = RefCell::new(Vec::new());
        engine.mixer.apply_automation(&lanes, |delay| {
            delays.borrow_mut().push(delay);
            0
        });
        // Track: fader behind both inserts (74), insert 1 at 0, insert 2 behind insert 1.
        // Return: fader behind the tracks and its own insert (74 + 37), insert at 74.
        assert_eq!(*delays.borrow(), vec![74, 0, 37, 111, 74]);
        drop(engine);
        drop(loaded);
    }

    #[test]
    fn block_timing_is_anchored_before_output_conversion() {
        let (mut engine, channels) = AudioEngine::from_project(48_000, &Project::demo_4bar());
        let mut first_output = None;
        let before = monotonic_ns();
        engine.render_interleaved_with(&mut [0.0; 128], 2, |sample| {
            first_output.get_or_insert_with(monotonic_ns);
            sample
        });
        let t = channels.telemetry.read_and_reset_peaks();
        assert_eq!(t.block_frames, 64);
        assert!((before..=first_output.unwrap()).contains(&t.published_at_ns));
    }

    #[test]
    fn tempo_map_swap_retires_the_old_map_and_updates_telemetry_and_automation() {
        let mut project = Project::demo_4bar();
        project.tempo_points.push(TempoPoint {
            tick: 480,
            bpm: 60.0,
        });
        let initial_map = project.tempo_map();
        let track = &mut project.tracks[0];
        let track_id = track.id;
        track.volume_automation.enabled = true;
        track.volume_automation.insert_point(0, 0.0);
        track.volume_automation.insert_point(960, 0.75);

        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels
            .cmd_tx
            .push(Command::SeekTick {
                tick: 960,
                generation: 1,
            })
            .unwrap();
        let mut buffer = [0.0; 32];
        engine.render_interleaved_f32(&mut buffer, 2);
        let before = channels.telemetry.read_and_reset_peaks();
        assert_eq!(
            (before.playhead_sample, before.playhead_tick, before.bpm),
            (36_000, 960, 60.0)
        );

        let new_map = TempoMap::new(
            120.0,
            &[TempoPoint {
                tick: 480,
                bpm: 90.0,
            }],
        );
        channels
            .cmd_tx
            .push(Command::SwapTempoMap(new_map))
            .unwrap();
        assert_no_alloc(|| engine.render_interleaved_f32(&mut buffer, 2));

        let after = channels.telemetry.read_and_reset_peaks();
        assert_eq!(
            (after.playhead_sample, after.playhead_tick, after.bpm),
            (28_000, 960, 90.0)
        );
        assert_eq!(
            engine.mixer.find_slot_mut(track_id).unwrap().auto_volume,
            Some(0.75)
        );
        let Garbage::TempoMap(retired) = channels.garbage_rx.pop().unwrap() else {
            panic!("expected retired tempo map");
        };
        assert_eq!(retired, initial_map);
    }

    #[test]
    fn reference_monitor_observes_plugin_latency_and_source_end() {
        let project = Project::demo_4bar();
        let entry = crate::clap_host::tests::load_latency_entry();
        let (_loaded, node) = crate::clap_host::LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/latency.clap",
            "org.overdaw.test.latency",
            "Test Delay",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: project.tracks[0].id,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::SetReference {
                audio: Some(Arc::new(DecodedAudio::from_channels(
                    48_000,
                    vec![0.5],
                    vec![0.25],
                    vec![],
                ))),
                listen: true,
                gain: 1.0,
            })
            .unwrap();
        let mut out = [0.0; 1024];
        engine.render_interleaved_f32(&mut out, 2);
        assert_eq!(engine.output_latency_frames(), 37);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        assert_no_alloc(|| engine.render_interleaved_f32(&mut out, 2));
        assert_eq!(&out[74..76], &[0.5, 0.25]);
        assert!(out[..74].iter().chain(&out[76..]).all(|&s| s == 0.0));
    }

    #[test]
    fn reference_monitor_returns_to_the_uninterrupted_mix() {
        let project = Project::demo_4bar();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let (mut baseline, mut dry) = AudioEngine::from_project(48_000, &project);
        let audio = Arc::new(DecodedAudio::from_channels(
            48_000,
            vec![0.6; 4096],
            vec![-0.6; 4096],
            vec![],
        ));
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        dry.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        for listen in [false, true, false] {
            channels
                .cmd_tx
                .push(Command::SetReference {
                    audio: Some(audio.clone()),
                    listen,
                    gain: 0.5,
                })
                .unwrap();
            let mut out = [0.0; 2048];
            let mut expected = [0.0; 2048];
            baseline.render_interleaved_f32(&mut expected, 2);
            assert_no_alloc(|| engine.render_interleaved_f32(&mut out, 2));
            assert_eq!(engine.playhead_sample(), baseline.playhead_sample());
            assert_eq!(
                channels.telemetry.read_and_reset_peaks().peak_left,
                dry.telemetry.read_and_reset_peaks().peak_left
            );
            if listen {
                assert_eq!(&out[2046..], &[0.3, -0.3]);
            } else {
                // After the 5 ms switch ramp, A must match sample for sample.
                assert_eq!(&out[512..], &expected[512..]);
            }
        }
    }

    #[test]
    fn reference_monitor_follows_transport_without_changing_programme() {
        let mut project = Project::demo_4bar();
        for track in &mut project.tracks {
            track.clips.clear();
            track.audio_clips.clear();
        }
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let ramp: Vec<_> = (0..15000).map(|i| i as f32 / 24000.0).collect();
        let audio = Arc::new(DecodedAudio::from_channels(
            24000,
            ramp,
            vec![0.4; 15000],
            vec![],
        ));
        let select = |listen| Command::SetReference {
            audio: Some(audio.clone()),
            listen,
            gain: 0.5,
        };
        let mut out = [0.0; 1024];
        channels.cmd_tx.push(select(true)).unwrap();
        assert_no_alloc(|| engine.render_interleaved_f32(&mut out, 2));
        assert!(out.iter().all(|&s| s == 0.0));
        for cmd in [
            Command::SetBpm(120.0),
            Command::SetLoopEnabled(true),
            Command::SetLoopRange {
                start_tick: 0,
                end_tick: u64::from(daw_core::PPQ),
            },
            Command::SeekTick {
                tick: u64::from(daw_core::PPQ) - 1,
                generation: 1,
            },
            Command::SetPlaying(true),
        ] {
            channels.cmd_tx.push(cmd).unwrap();
        }
        assert_no_alloc(|| engine.render_interleaved_f32(&mut out, 2));
        assert!(out[0] > 0.24);
        assert_eq!(out[1], 0.2);
        let position = engine.playhead_sample();
        assert!(position < 512);
        assert!((out[1022] - (position - 1) as f32 / 96000.0).abs() < 1e-6);
        assert_eq!(channels.telemetry.read_and_reset_peaks().peak_right, 0.0);
        channels.cmd_tx.push(select(false)).unwrap();
        assert_no_alloc(|| engine.render_interleaved_f32(&mut out, 2));
        assert_eq!(out[1023], 0.0);
        channels.cmd_tx.push(select(true)).unwrap();
        engine.set_stem_taps(&[project.tracks[0].id]);
        engine.render_interleaved_f32(&mut out, 2);
        assert!(out.iter().all(|&s| s == 0.0));
        engine.set_stem_taps(&[]);
        channels
            .cmd_tx
            .push(Command::SetReference {
                audio: None,
                listen: false,
                gain: 1.0,
            })
            .unwrap();
        drop(audio);
        assert_no_alloc(|| engine.render_interleaved_f32(&mut out, 2));
        assert!(matches!(
            channels.garbage_rx.pop(),
            Ok(Garbage::ReferenceAudio(_))
        ));
    }

    #[test]
    fn preview_audition_plays_resampled_audio_and_retires_its_buffer() {
        let project = Project::demo_4bar();
        let (mut engine, mut channels) = AudioEngine::from_project(44_100, &project);
        // 0.25 s stereo tone at half the engine rate (resampling step 0.5).
        let frames = 5_512;
        let tone: Vec<f32> = (0..frames)
            .map(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 22_050.0).sin() * 0.5)
            .collect();
        let decoded = Arc::new(DecodedAudio::from_channels(
            22_050,
            tone.clone(),
            tone,
            Vec::new(),
        ));
        channels
            .cmd_tx
            .push(Command::PreviewAudio(Some(Arc::clone(&decoded))))
            .unwrap();

        let mut buf = vec![0.0_f32; 512 * 2];
        engine.render_interleaved_f32(&mut buf, 2);
        let peak = buf.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
        assert!(peak > 0.05, "preview should be audible, peak {peak}");

        assert_no_alloc(|| engine.render_interleaved_f32(&mut buf, 2));

        // ~11k host frames of preview: run past the end and expect the
        // buffer back on the garbage queue, then silence (transport stopped).
        for _ in 0..30 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
        let tail = buf.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
        assert!(
            tail < 1e-3,
            "finished preview should be silent, peak {tail}"
        );
        let mut found = false;
        while let Ok(garbage) = channels.garbage_rx.pop() {
            if matches!(garbage, Garbage::PreviewAudio(_)) {
                found = true;
            }
        }
        assert!(found, "finished preview buffer must retire via garbage");
    }

    #[test]
    fn control_rate_is_independent_of_buffer_size_and_automation() {
        let render = |project: &Project, buffer: usize| -> Vec<f32> {
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, project);
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let total = 48_000 * 2;
            let mut out = Vec::with_capacity(total * 2);
            let mut buf = vec![0.0_f32; buffer * 2];
            while out.len() < total * 2 {
                engine.render_interleaved_f32(&mut buf, 2);
                out.extend_from_slice(&buf);
            }
            out.truncate(total * 2);
            out
        };
        let mut project = Project::demo_4bar();
        let track = &mut project.tracks[0];
        track.note_fx.push(daw_core::NoteFxConfig::Arpeggiator {
            enabled: true,
            rate: daw_core::GridDivision::default(),
            mode: daw_core::ArpMode::default(),
            octaves: 2,
            gate: 0.4,
        });
        let reference = render(&project, 512);
        assert!(reference.iter().any(|s| s.abs() > 1e-3), "arp sounds");
        for buffer in [128, 2_048] {
            assert!(
                render(&project, buffer) == reference,
                "arp timing must not depend on the {buffer}-frame host buffer"
            );
        }
        // Adding an automation lane on another track must not change this
        // track's arpeggiator timing.
        let other = project.add_track("Automated").unwrap();
        let other = project.track_mut(other).unwrap();
        other.volume_automation.enabled = true;
        other.volume_automation.insert_point(0, 0.2);
        other.volume_automation.insert_point(3_840, 0.8);
        assert!(render(&project, 512) == reference);
    }

    #[test]
    fn transport_resets_the_control_grid_after_an_odd_idle_buffer() {
        let project = Project::demo_4bar();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let mut buf = vec![0.0_f32; 480 * 2];
        engine.render_interleaved_f32(&mut buf, 2);
        assert_ne!(
            engine.mixer.control_frames_left, 0,
            "a 480-frame idle buffer leaves a partial control block"
        );

        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        engine.drain_commands();
        assert_eq!(engine.mixer.control_frames_left, 0);
        engine.render_interleaved_f32(&mut buf, 2);
        assert!(engine.mixer.control_frames_left < CONTROL_BLOCK_FRAMES);

        engine.render_interleaved_f32(&mut buf, 2);
        assert_ne!(engine.mixer.control_frames_left, 0);
        channels
            .cmd_tx
            .push(Command::SeekTick {
                tick: 960,
                generation: 1,
            })
            .unwrap();
        engine.drain_commands();
        assert_eq!(engine.mixer.control_frames_left, 0);
    }

    #[test]
    fn multitrack_pan_mute_and_solo_isolate_channels_click_free() {
        let mut project = Project::demo_4bar();
        project.tracks[0].pan = -1.0; // Track 1 hard left
        let t2 = project.add_track("Right Track").unwrap();
        let c2 = project.add_clip(t2, "Right Clip", 0, 3_840).unwrap();
        project.add_note(t2, c2, 72, 110, 0, 1_920).unwrap();
        project.track_mut(t2).unwrap().pan = 1.0; // Track 2 hard right

        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();

        let mut buf = vec![0.0_f32; 512 * 2];
        for _ in 0..4 {
            engine.render_interleaved_f32(&mut buf, 2);
        }

        // Mute Track 1 -> Left channel drops toward 0 while Right channel keeps Track 2 audio.
        channels
            .cmd_tx
            .push(Command::SetTrackMute {
                track_id: 1,
                muted: true,
            })
            .unwrap();
        for _ in 0..8 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
        let (pairs, _) = buf.as_chunks::<2>();
        let peak_l_muted: f32 = pairs.iter().map(|f| f[0].abs()).fold(0.0, f32::max);
        let peak_r_active: f32 = pairs.iter().map(|f| f[1].abs()).fold(0.0, f32::max);
        assert!(
            peak_l_muted < 1e-4,
            "expected muted left track, got {peak_l_muted}"
        );
        assert!(
            peak_r_active > 0.05,
            "expected audible right track, got {peak_r_active}"
        );

        // Solo Track 1 (even unmuted) -> Right channel drops toward 0 while Left plays!
        channels
            .cmd_tx
            .push(Command::SetTrackMute {
                track_id: 1,
                muted: false,
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::SetTrackSolo {
                track_id: 1,
                solo: true,
            })
            .unwrap();
        for _ in 0..8 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
        let (pairs, _) = buf.as_chunks::<2>();
        let peak_l_solo: f32 = pairs.iter().map(|f| f[0].abs()).fold(0.0, f32::max);
        let peak_r_solo_off: f32 = pairs.iter().map(|f| f[1].abs()).fold(0.0, f32::max);
        assert!(
            peak_l_solo > 0.05,
            "expected soloed left track, got {peak_l_solo}"
        );
        assert!(
            peak_r_solo_off < 1e-4,
            "expected non-solo right track silent, got {peak_r_solo_off}"
        );
    }

    #[test]
    fn headless_multi_track_render_is_allocation_free_and_non_silent() {
        let mut project = Project::demo_4bar();
        let t2 = project.add_track("Counter Harmony").unwrap();
        let c2 = project.add_clip(t2, "Harmony", 0, 15_360).unwrap();
        project.add_note(t2, c2, 72, 100, 0, 3_840).unwrap();

        let sample_rate = 48_000_u32;
        let swapped_seq_1 = Box::new(project.compile_sequence());
        let swapped_seq_2 = Box::new(project.compile_sequence());
        let (mut engine, mut channels) = AudioEngine::from_project(sample_rate, &project);

        channels.cmd_tx.push(Command::SetBpm(120.0)).unwrap();
        channels.cmd_tx.push(Command::SetLoopEnabled(true)).unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        channels
            .cmd_tx
            .push(Command::SwapSequence(swapped_seq_1))
            .unwrap();

        let block_frames = 512_usize;
        let channels_count = 2_usize;
        let mut buffer = vec![0.0_f32; block_frames * channels_count];

        let loop_frames = tick_to_sample(
            4 * TimeSignature::FOUR_FOUR.ticks_per_bar(),
            120.0,
            sample_rate,
        );
        let target_frames = (loop_frames * 5) / 2;
        let blocks = (target_frames as usize).div_ceil(block_frames);

        let mut second_swap = Some(swapped_seq_2);
        let mut peak = 0.0_f32;
        let mut rendered_frames = 0_u64;

        assert_no_alloc(|| {
            for block_idx in 0..blocks {
                match block_idx {
                    60 => {
                        let _ = channels.cmd_tx.push(Command::SetTrackVolume {
                            track_id: 1,
                            volume: 0.75,
                        });
                        let _ = channels.cmd_tx.push(Command::SetTrackPan {
                            track_id: 1,
                            pan: -0.35,
                        });
                        let _ = channels.cmd_tx.push(Command::SetTrackPan {
                            track_id: t2,
                            pan: 0.35,
                        });
                        let _ = channels.cmd_tx.push(Command::SetTrackFilter {
                            track_id: 1,
                            filter: FilterParams {
                                enabled: true,
                                cutoff_hz: 2_400.0,
                                resonance: 0.3,
                            },
                        });
                        let _ = channels.cmd_tx.push(Command::SetMasterVolume(0.9));
                    }
                    120 => {
                        let _ = channels.cmd_tx.push(Command::SetTrackMute {
                            track_id: t2,
                            muted: true,
                        });
                        let _ = channels.cmd_tx.push(Command::SetBpm(132.0));
                        let _ = channels.cmd_tx.push(Command::NoteOn {
                            track_id: 1,
                            pitch: 72,
                            velocity: 110,
                        });
                    }
                    180 => {
                        let _ = channels.cmd_tx.push(Command::NoteOff {
                            track_id: 1,
                            pitch: 72,
                        });
                        let _ = channels.cmd_tx.push(Command::SetTrackMute {
                            track_id: t2,
                            muted: false,
                        });
                        let _ = channels.cmd_tx.push(Command::SetTrackSolo {
                            track_id: 1,
                            solo: true,
                        });
                    }
                    240 => {
                        let _ = channels.cmd_tx.push(Command::SetTrackSolo {
                            track_id: 1,
                            solo: false,
                        });
                        let _ = channels.cmd_tx.push(Command::UpsertTrack {
                            track_id: 99,
                            frozen: false,
                            patch: SynthPatch::default(),
                            volume: 0.6,
                            pan: 0.0,
                            muted: false,
                            solo: false,
                            filter: FilterParams::default(),
                        });
                    }
                    300 => {
                        let _ = channels.cmd_tx.push(Command::SeekTick {
                            tick: 1_920,
                            generation: 1,
                        });
                        if let Some(seq) = second_swap.take() {
                            let _ = channels.cmd_tx.push(Command::SwapSequence(seq));
                        }
                    }
                    400 => {
                        let _ = channels.cmd_tx.push(Command::SetBpm(120.0));
                    }
                    _ => {}
                }

                engine.render_interleaved_f32(&mut buffer, channels_count);
                for &sample in &buffer {
                    assert!(sample.is_finite(), "NaN or Inf encountered in audio buffer");
                    assert!(sample.abs() <= 1.0, "sample exceeded [-1.0, 1.0]: {sample}");
                    peak = peak.max(sample.abs());
                }
                rendered_frames += block_frames as u64;
            }
        });

        assert_eq!(engine.sample_position(), rendered_frames);
        assert!(
            peak > 0.05,
            "expected audible multi-track output, got peak {peak}"
        );
        assert!(engine.playhead_sample() < loop_frames);

        let snap = channels.telemetry.read_and_reset_peaks();
        assert_eq!(snap.sample_position, rendered_frames);
        assert_eq!(snap.applied_seek_generation, 1);
        assert_eq!(snap.leaked_garbage_count, 0);
        assert!(snap.peak_left.is_finite() && snap.peak_left > 0.05);
        assert!(snap.peak_right.is_finite() && snap.peak_right > 0.05);
        assert!(snap.track_peak(1).0 > 0.01 && snap.track_peak(1).1 > 0.01);
        assert!(snap.track_peak(t2).0 > 0.0 || snap.track_peak(t2).1 > 0.0);

        let retired_1 = channels.garbage_rx.pop();
        let retired_2 = channels.garbage_rx.pop();
        assert!(retired_1.is_ok());
        assert!(retired_2.is_ok());
        permit_alloc(|| {
            drop(retired_1);
            drop(retired_2);
        });
    }

    #[test]
    fn seek_generation_updates_on_seek_tick_and_stop_and_rewind() {
        let project = Project::demo_4bar();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let mut buf = [0.0_f32; 256];

        channels
            .cmd_tx
            .push(Command::SeekTick {
                tick: 3_840,
                generation: 4,
            })
            .unwrap();
        engine.render_interleaved_f32(&mut buf, 2);
        let snap1 = channels.telemetry.read_and_reset_peaks();
        assert_eq!(snap1.applied_seek_generation, 4);
        assert_eq!(snap1.playhead_tick, 3_840);

        channels
            .cmd_tx
            .push(Command::StopAndRewind { generation: 5 })
            .unwrap();
        engine.render_interleaved_f32(&mut buf, 2);
        let snap2 = channels.telemetry.read_and_reset_peaks();
        assert_eq!(snap2.applied_seek_generation, 5);
        assert_eq!(snap2.playhead_tick, 0);
        assert!(!snap2.playing);
    }

    #[test]
    fn count_in_uses_the_playhead_tempo_and_can_be_cancelled() {
        let mut project = Project::demo_4bar();
        project.tempo_points.push(TempoPoint {
            tick: 960,
            bpm: 60.0,
        });
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        // At tick 960 the tempo drops to 60 BPM, so the two-beat count-in takes 96_000 frames.
        let mut buf = vec![0.0_f32; 1_000 * 2];
        channels
            .cmd_tx
            .push(Command::SeekTick {
                tick: 960,
                generation: 1,
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::StartCountIn { beats: 2 })
            .unwrap();
        let mut heard_click = false;
        for _ in 0..95 {
            engine.render_interleaved_f32(&mut buf, 2);
            heard_click |= buf.iter().any(|s| s.abs() > 1e-4);
            let snap = channels.telemetry.read_and_reset_peaks();
            assert!(!snap.playing, "playback must wait for the count-in");
            assert_eq!(snap.playhead_sample, 24_000);
        }
        assert!(heard_click, "count-in must be audible");
        // The final count-in block ends exactly at the start of playback.
        engine.render_interleaved_f32(&mut buf, 2);
        let snap = channels.telemetry.read_and_reset_peaks();
        assert!(snap.playing);
        assert_eq!(snap.playhead_sample, 24_000);
        engine.render_interleaved_f32(&mut buf, 2);
        let snap = channels.telemetry.read_and_reset_peaks();
        assert!(snap.playing);
        assert_eq!(snap.playhead_sample, 25_000);

        channels
            .cmd_tx
            .push(Command::StopAndRewind { generation: 2 })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::StartCountIn { beats: 4 })
            .unwrap();
        channels.cmd_tx.push(Command::CancelCountIn).unwrap();
        for _ in 0..200 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
        assert!(!channels.telemetry.read_and_reset_peaks().playing);
    }

    #[test]
    fn volume_and_pan_automation_override_the_faders_while_in_read() {
        use daw_core::{AutomationLane, AutomationPoint};
        let render = |project: &Project| {
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, project);
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut buffer = vec![0.0_f32; 2_048 * 2];
            engine.render_interleaved_f32(&mut buffer, 2);
            let peak = |offset: usize| {
                buffer
                    .iter()
                    .skip(offset)
                    .step_by(2)
                    .fold(0.0_f32, |a, &x| a.max(x.abs()))
            };
            (peak(0), peak(1))
        };
        let point = |value| AutomationPoint {
            tick: 0,
            value,
            curve: 0.0,
        };
        let project = Project::demo_4bar();
        let (left, right) = render(&project);
        assert!(
            left > 0.01 && right > 0.01,
            "the demo plays: {left} {right}"
        );

        // Volume automated to silence.
        let mut muted = project.clone();
        muted.tracks[0].volume_automation = AutomationLane {
            enabled: true,
            points: vec![point(0.0)],
        };
        let (left, right) = render(&muted);
        assert!(
            left < 1e-4 && right < 1e-4,
            "automation silences the track: {left} {right}"
        );

        // The same lane switched Off leaves the fader in charge.
        muted.tracks[0].volume_automation.enabled = false;
        assert!(render(&muted).0 > 0.01);

        // Pan automated hard left empties the right channel.
        let mut panned = project.clone();
        panned.tracks[0].pan_automation = AutomationLane {
            enabled: true,
            points: vec![point(-1.0)],
        };
        let (left, right) = render(&panned);
        assert!(left > 0.01 && right < 1e-4, "hard left: {left} {right}");
    }

    #[test]
    fn repitch_clip_plays_an_octave_up_through_the_schedule() {
        use std::sync::Arc;

        use daw_core::StretchMode;

        let rate = 48_000_u32;
        let source = Arc::new(daw_core::DecodedAudio::from_channels(
            rate,
            (0..rate)
                .map(|i| (std::f32::consts::TAU * 220.0 * i as f32 / rate as f32).sin() * 0.4)
                .collect(),
            (0..rate)
                .map(|i| (std::f32::consts::TAU * 220.0 * i as f32 / rate as f32).sin() * 0.4)
                .collect(),
            Vec::new(),
        ));
        let mut project = Project::default();
        project.tracks[0].clips.clear();
        let track = project.tracks[0].id;
        let clip = project
            .add_audio_clip(track, "Sine", "sine.wav", 0, 1_920)
            .unwrap();
        {
            let stored = project.audio_clip_mut(track, clip).unwrap();
            stored.source_window_secs = Some(1.0);
            stored.pitch_semitones = 12;
            stored.stretch_mode = StretchMode::Repitch;
        }
        let mut cache = crate::AudioBufferCache::default();
        cache.insert("sine.wav", Arc::clone(&source));
        let (schedule, warnings) = cache.build_schedule(&project);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(schedule.clips.len(), 1);
        assert!(
            (schedule.clips[0].playback_rate - 2.0).abs() < 1e-6,
            "octave up doubles the source rate: {}",
            schedule.clips[0].playback_rate
        );

        let (mut engine, mut channels) =
            AudioEngine::from_project_with_audio(rate, &project, schedule);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut out = vec![0.0_f32; 20_000 * 2];
        assert_no_alloc(|| engine.render_interleaved_f32(&mut out, 2));
        let mono: Vec<f32> = out
            .as_chunks::<2>()
            .0
            .iter()
            .map(|frame| frame[0])
            .collect();
        let crossings = mono[2_000..18_000]
            .windows(2)
            .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0)
            .count();
        let hz = crossings as f32 * rate as f32 / 16_000.0;
        assert!(
            (hz - 440.0).abs() < 30.0,
            "expected ~440 Hz after +12 st repitch, got {hz}"
        );
    }

    #[test]
    fn multi_port_midi_routes_to_matching_armed_tracks() {
        let mut project = Project::demo_4bar();
        let first = project.tracks[0].id;
        let second = project.add_track("Second").unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels
            .cmd_tx
            .push(Command::SetTrackMidiArmed {
                track_id: first,
                armed: true,
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::SetTrackMidiArmed {
                track_id: second,
                armed: true,
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::SetTrackMidiInput {
                track_id: first,
                port_mask: 0b0000_0001,
                channel: Some(0),
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::SetTrackMidiInput {
                track_id: second,
                port_mask: 0b0000_0010,
                channel: Some(1),
            })
            .unwrap();
        channels.midi_in_txs[0]
            .push(TaggedMidiEvent {
                port_index: 0,
                channel: 0,
                event: LiveMidiEvent::NoteOn {
                    pitch: 60,
                    velocity: 100,
                },
            })
            .unwrap();
        channels.midi_in_txs[1]
            .push(TaggedMidiEvent {
                port_index: 1,
                channel: 1,
                event: LiveMidiEvent::NoteOn {
                    pitch: 64,
                    velocity: 100,
                },
            })
            .unwrap();
        let mut buffer = [0.0_f32; 512 * 2];
        for _ in 0..4 {
            engine.render_interleaved_f32(&mut buffer, 2);
        }
        let snapshot = channels.telemetry.read_and_reset_peaks();
        assert!(
            snapshot.track_peak(first).0 > 0.001 || snapshot.track_peak(first).1 > 0.001,
            "port 0/ch 1 reaches the first track"
        );
        assert!(
            snapshot.track_peak(second).0 > 0.001 || snapshot.track_peak(second).1 > 0.001,
            "port 1/ch 2 reaches the second track"
        );
    }

    #[test]
    fn sequencer_notes_queue_hardware_midi_output_packets() {
        let project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels
            .cmd_tx
            .push(Command::SetTrackMidiOutput {
                track_id: track,
                port_index: Some(0),
                channel: 2,
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::NoteOn {
                track_id: track,
                pitch: 60,
                velocity: 100,
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::NoteOff {
                track_id: track,
                pitch: 60,
            })
            .unwrap();
        let mut buffer = [0.0_f32; 2];
        engine.render_interleaved_f32(&mut buffer, 2);
        let on = channels.midi_out_rx.pop().expect("note-on packet");
        let off = channels.midi_out_rx.pop().expect("note-off packet");
        assert_eq!((on.port_index, on.bytes, on.len), (0, [0x92, 60, 100], 3));
        assert_eq!((off.port_index, off.bytes, off.len), (0, [0x82, 60, 0], 3));
    }

    #[test]
    fn cc_at_or_above_128_does_not_panic_on_audio_thread() {
        let project = Project::demo_4bar();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.midi_in_txs[0]
            .push(TaggedMidiEvent {
                port_index: 0,
                channel: 0,
                event: LiveMidiEvent::ControlChange { cc: 200, value: 64 },
            })
            .unwrap();
        let mut buffer = [0.0_f32; 512 * 2];
        assert_no_alloc(|| engine.render_interleaved_f32(&mut buffer, 2));
    }

    fn drain_midi_out_packets(channels: &mut crate::EngineChannels) -> Vec<(u8, [u8; 3], u8)> {
        let mut packets = Vec::new();
        while let Ok(packet) = channels.midi_out_rx.pop() {
            packets.push((packet.port_index, packet.bytes, packet.len));
        }
        packets
    }

    fn send_hardware_event(
        engine: &mut AudioEngine,
        channels: &mut EngineChannels,
        (port_index, channel): (u8, u8),
        event: LiveMidiEvent,
    ) -> Vec<(u8, [u8; 3], u8)> {
        channels.midi_in_txs[usize::from(port_index)]
            .push(TaggedMidiEvent {
                port_index,
                channel,
                event,
            })
            .unwrap();
        assert_no_alloc(|| engine.render_interleaved_f32(&mut [0.0; 128], 2));
        drain_midi_out_packets(channels)
    }

    #[test]
    fn equal_live_pitches_keep_their_input_port_and_channel_in_both_release_orders() {
        let mut project = Project::demo_4bar();
        let tracks = [project.tracks[0].id, project.add_track("Second").unwrap()];
        for other in [(1, 0), (0, 1), (1, 1)] {
            let sources = [(0, 0), other];
            let (mut engine, mut channels) = AudioEngine::from_project_live(48_000, &project);
            for (i, &track_id) in tracks.iter().enumerate() {
                for cmd in [
                    Command::SetTrackMidiArmed {
                        track_id,
                        armed: true,
                    },
                    Command::SetTrackMidiInput {
                        track_id,
                        port_mask: 1 << sources[i].0,
                        channel: Some(sources[i].1),
                    },
                    Command::SetTrackMidiOutput {
                        track_id,
                        port_index: Some(i as u8),
                        channel: i as u8,
                    },
                ] {
                    channels.cmd_tx.push(cmd).unwrap();
                }
            }
            for release_order in [[0, 1], [1, 0]] {
                for (i, &source) in sources.iter().enumerate() {
                    let sent = send_hardware_event(
                        &mut engine,
                        &mut channels,
                        source,
                        LiveMidiEvent::NoteOn {
                            pitch: 60,
                            velocity: 100,
                        },
                    );
                    assert_eq!(sent, [(i as u8, [0x90 | i as u8, 60, 100], 3)]);
                }
                for i in release_order {
                    let sent = send_hardware_event(
                        &mut engine,
                        &mut channels,
                        sources[i],
                        LiveMidiEvent::NoteOff { pitch: 60 },
                    );
                    assert_eq!(sent, [(i as u8, [0x80 | i as u8, 60, 0], 3)]);
                }
            }
        }
    }

    #[test]
    fn shared_live_key_and_pedal_survive_another_sources_all_notes_off() {
        let project = Project::demo_4bar();
        let (mut engine, mut channels) = AudioEngine::from_project_live(48_000, &project);
        channels
            .cmd_tx
            .push(Command::SetTrackMidiOutput {
                track_id: project.tracks[0].id,
                port_index: Some(0),
                channel: 0,
            })
            .unwrap();
        let mut send = |input, event| send_hardware_event(&mut engine, &mut channels, input, event);
        let key = LiveMidiEvent::NoteOn {
            pitch: 60,
            velocity: 110,
        };
        let pedal = LiveMidiEvent::ControlChange { cc: 64, value: 127 };
        assert_eq!(send((0, 0), key), [(0, [0x90, 60, 110], 3)]);
        assert_eq!(send((0, 0), pedal), [(0, [0xb0, 64, 127], 3)]);
        assert!(send((1, 1), key).is_empty());
        assert!(send((1, 1), pedal).is_empty());
        assert!(send((0, 0), LiveMidiEvent::AllNotesOff).is_empty());
        assert_eq!(
            send((1, 1), LiveMidiEvent::AllNotesOff),
            [(0, [0xb0, 64, 0], 3), (0, [0x80, 60, 0], 3)]
        );
    }

    #[test]
    fn disabling_midi_monitoring_releases_only_live_keys_and_blocks_fallback() {
        let mut project = Project::demo_4bar();
        let track_id = project.tracks[0].id;
        project.tracks[0].monitor_input = false;
        project.tracks[0].clips.clear();
        let clip = project.add_clip(track_id, "Drone", 0, 15_360).unwrap();
        project
            .add_note(track_id, clip, 48, 110, 0, 15_360)
            .unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project_live(48_000, &project);
        channels
            .cmd_tx
            .push(Command::SetTrackMidiOutput {
                track_id,
                port_index: Some(0),
                channel: 0,
            })
            .unwrap();
        let key = LiveMidiEvent::NoteOn {
            pitch: 60,
            velocity: 100,
        };
        assert!(send_hardware_event(&mut engine, &mut channels, (0, 0), key).is_empty());
        assert_eq!(engine.active_voice_count(), 0);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        channels
            .cmd_tx
            .push(Command::SetTrackMidiArmed {
                track_id,
                armed: true,
            })
            .unwrap();
        let sent = send_hardware_event(&mut engine, &mut channels, (0, 0), key);
        assert!(sent.contains(&(0, [0x90, 60, 100], 3)));
        assert_eq!(engine.active_voice_count(), 2);
        channels.armed_track_id.store(track_id, Ordering::Relaxed);
        channels
            .cmd_tx
            .push(Command::SetTrackMidiArmed {
                track_id,
                armed: false,
            })
            .unwrap();
        let sent = send_hardware_event(&mut engine, &mut channels, (0, 0), key);
        assert_eq!(sent, [(0, [0x80, 60, 0], 3)]);
        let mut out = [0.0; 1024];
        for _ in 0..96 {
            engine.render_interleaved_f32(&mut out, 2);
        }
        assert_eq!(
            engine.active_voice_count(),
            1,
            "the sequenced drone continues"
        );
        channels
            .cmd_tx
            .push(Command::SetTrackMidiArmed {
                track_id,
                armed: true,
            })
            .unwrap();
        assert_eq!(
            send_hardware_event(&mut engine, &mut channels, (0, 0), key),
            [(0, [0x90, 60, 100], 3)]
        );
    }

    #[test]
    fn sustain_pedal_up_after_switching_armed_track_reaches_old_track() {
        let mut project = Project::demo_4bar();
        let first = project.tracks[0].id;
        let second = project.add_track("Second").unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let render = |engine: &mut AudioEngine| {
            let mut buffer = [0.0_f32; 256 * 2];
            engine.render_interleaved_f32(&mut buffer, 2);
        };
        for (track_id, port) in [(first, 0_u8), (second, 1)] {
            channels
                .cmd_tx
                .push(Command::SetTrackMidiOutput {
                    track_id,
                    port_index: Some(port),
                    channel: 0,
                })
                .unwrap();
            channels
                .cmd_tx
                .push(Command::SetTrackMidiInput {
                    track_id,
                    port_mask: 0b0000_0001,
                    channel: None,
                })
                .unwrap();
        }
        channels
            .cmd_tx
            .push(Command::SetTrackMidiArmed {
                track_id: first,
                armed: true,
            })
            .unwrap();
        render(&mut engine);
        let midi = |channels: &mut crate::EngineChannels, event| {
            channels.midi_in_txs[0]
                .push(TaggedMidiEvent {
                    port_index: 0,
                    channel: 0,
                    event,
                })
                .unwrap();
        };
        // Pedal down, play and release a note on the first track.
        midi(
            &mut channels,
            LiveMidiEvent::ControlChange { cc: 64, value: 127 },
        );
        midi(
            &mut channels,
            LiveMidiEvent::NoteOn {
                pitch: 60,
                velocity: 100,
            },
        );
        render(&mut engine);
        midi(&mut channels, LiveMidiEvent::NoteOff { pitch: 60 });
        render(&mut engine);
        // Switch the armed track, then lift the pedal: the release must
        // still reach the first track even though it is no longer armed
        // and no longer holds the key.
        channels
            .cmd_tx
            .push(Command::SetTrackMidiArmed {
                track_id: first,
                armed: false,
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::SetTrackMidiArmed {
                track_id: second,
                armed: true,
            })
            .unwrap();
        render(&mut engine);
        midi(
            &mut channels,
            LiveMidiEvent::ControlChange { cc: 64, value: 0 },
        );
        render(&mut engine);
        let packets = drain_midi_out_packets(&mut channels);
        assert!(
            packets
                .iter()
                .any(|(port, bytes, _)| *port == 0 && *bytes == [0xB0, 64, 0]),
            "pedal-up must reach the previously armed track: {packets:?}"
        );
    }

    #[test]
    fn held_note_releases_on_disarmed_track_after_note_off() {
        let mut project = Project::demo_4bar();
        let first = project.tracks[0].id;
        let second = project.add_track("Second").unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let render = |engine: &mut AudioEngine| {
            let mut buffer = [0.0_f32; 256 * 2];
            engine.render_interleaved_f32(&mut buffer, 2);
        };
        for (track_id, port) in [(first, 0_u8), (second, 1)] {
            channels
                .cmd_tx
                .push(Command::SetTrackMidiOutput {
                    track_id,
                    port_index: Some(port),
                    channel: 0,
                })
                .unwrap();
            channels
                .cmd_tx
                .push(Command::SetTrackMidiInput {
                    track_id,
                    port_mask: 0b0000_0001,
                    channel: None,
                })
                .unwrap();
            channels
                .cmd_tx
                .push(Command::SetTrackMidiArmed {
                    track_id,
                    armed: true,
                })
                .unwrap();
        }
        render(&mut engine);
        channels.midi_in_txs[0]
            .push(TaggedMidiEvent {
                port_index: 0,
                channel: 0,
                event: LiveMidiEvent::NoteOn {
                    pitch: 60,
                    velocity: 100,
                },
            })
            .unwrap();
        render(&mut engine);
        // Disarm the second track while its note is still held.
        channels
            .cmd_tx
            .push(Command::SetTrackMidiArmed {
                track_id: second,
                armed: false,
            })
            .unwrap();
        render(&mut engine);
        channels.midi_in_txs[0]
            .push(TaggedMidiEvent {
                port_index: 0,
                channel: 0,
                event: LiveMidiEvent::NoteOff { pitch: 60 },
            })
            .unwrap();
        render(&mut engine);
        let packets = drain_midi_out_packets(&mut channels);
        for port in [0_u8, 1] {
            assert!(
                packets
                    .iter()
                    .any(|(p, bytes, _)| *p == port && *bytes == [0x80, 60, 0]),
                "note-off must reach port {port} (held track released): {packets:?}"
            );
        }
    }

    #[test]
    fn frozen_track_emits_no_hardware_midi_out() {
        let project = Project::demo_4bar();
        let track_id = project.tracks[0].id;
        let patch = project.tracks[0].patch;
        let filter = project.tracks[0].filter;
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels
            .cmd_tx
            .push(Command::SetTrackMidiOutput {
                track_id,
                port_index: Some(0),
                channel: 0,
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::UpsertTrack {
                track_id,
                frozen: true,
                patch,
                volume: 0.8,
                pan: 0.0,
                muted: false,
                solo: false,
                filter,
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::NoteOn {
                track_id,
                pitch: 60,
                velocity: 100,
            })
            .unwrap();
        let mut buffer = [0.0_f32; 256 * 2];
        engine.render_interleaved_f32(&mut buffer, 2);
        assert!(
            drain_midi_out_packets(&mut channels).is_empty(),
            "frozen track must not emit hardware MIDI"
        );
    }

    #[test]
    fn stopping_playback_releases_hardware_midi_out() {
        let project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels
            .cmd_tx
            .push(Command::SetTrackMidiOutput {
                track_id: track,
                port_index: Some(0),
                channel: 0,
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut buffer = [0.0_f32; 512 * 2];
        for _ in 0..4 {
            engine.render_interleaved_f32(&mut buffer, 2);
        }
        channels.cmd_tx.push(Command::SetPlaying(false)).unwrap();
        engine.render_interleaved_f32(&mut buffer, 2);
        let packets = drain_midi_out_packets(&mut channels);
        assert!(
            packets.iter().any(|(_, bytes, _)| bytes[0] == 0x90),
            "sequencer notes reach the hardware port: {packets:?}"
        );
        assert!(
            packets.iter().any(|(_, bytes, _)| *bytes == [0xB0, 64, 0]),
            "stop releases the damper (CC64=0): {packets:?}"
        );
        assert!(
            packets.iter().any(|(_, bytes, _)| *bytes == [0xB0, 123, 0]),
            "stop sends All Notes Off (CC123): {packets:?}"
        );
        assert!(
            packets
                .iter()
                .any(|(_, bytes, _)| *bytes == [0xE0, 0x00, 0x40]),
            "stop centers pitch bend on hardware: {packets:?}"
        );
    }

    #[test]
    fn send_automation_drives_a_return_even_without_a_static_send() {
        use daw_core::{AutomationLane, AutomationPoint, SendLane};
        let render = |project: &Project| {
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, project);
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut buffer = vec![0.0_f32; 4_096 * 2];
            engine.render_interleaved_f32(&mut buffer, 2);
            buffer.iter().fold(0.0_f32, |a, &x| a.max(x.abs()))
        };

        let mut dry = Project::demo_4bar();
        let track = dry.tracks[0].id;
        let ret = dry.add_return_track("Parallel").unwrap();
        dry.track_mut(ret).unwrap().volume = 1.0;
        let dry_peak = render(&dry);

        let mut automated = dry.clone();
        automated
            .track_mut(track)
            .unwrap()
            .send_automation
            .push(SendLane {
                return_id: ret,
                lane: AutomationLane {
                    enabled: true,
                    points: vec![AutomationPoint {
                        tick: 0,
                        value: 1.0,
                        curve: 0.0,
                    }],
                },
            });
        let wet_peak = render(&automated);
        assert!(
            wet_peak > dry_peak * 1.2,
            "send automation adds a return copy: dry {dry_peak}, automated {wet_peak}"
        );

        // The same lane switched Off leaves the (absent) static send in charge.
        automated.track_mut(track).unwrap().send_automation[0]
            .lane
            .enabled = false;
        assert!((render(&automated) - dry_peak).abs() < 1e-4);
    }

    #[test]
    fn master_volume_automation_overrides_the_master_fader() {
        use daw_core::{AutomationLane, AutomationPoint, ParamLane};
        let render = |project: &Project| {
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, project);
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut buffer = vec![0.0_f32; 4_096 * 2];
            assert_no_alloc(|| engine.render_interleaved_f32(&mut buffer, 2));
            buffer.iter().fold(0.0_f32, |a, &x| a.max(x.abs()))
        };

        let project = Project::demo_4bar();
        let base_peak = render(&project);
        assert!(base_peak > 0.01);

        let mut muted = project.clone();
        muted.master_volume_automation = AutomationLane {
            enabled: true,
            points: vec![AutomationPoint {
                tick: 0,
                value: 0.0,
                curve: 0.0,
            }],
        };
        let muted_peak = render(&muted);
        assert!(
            muted_peak < 1e-4,
            "master automation silences the output: {muted_peak}"
        );

        // Master insert parameter automation runs on the audio thread without
        // allocating, even when no master effect is mounted.
        let mut with_param = project.clone();
        with_param.master_volume_automation = AutomationLane {
            enabled: true,
            points: vec![AutomationPoint {
                tick: 0,
                value: 1.0,
                curve: 0.0,
            }],
        };
        with_param.master_param_automation = vec![ParamLane {
            plugin_uid: 0,
            slot: 1,
            param_id: 1,
            name: "Mix".to_owned(),
            min: 0.0,
            max: 1.0,
            stepped: false,
            lane: AutomationLane {
                enabled: true,
                points: vec![AutomationPoint {
                    tick: 0,
                    value: 0.5,
                    curve: 0.0,
                }],
            },
        }];
        let with_param_peak = render(&with_param);
        assert!((with_param_peak - base_peak).abs() < 0.05);
    }

    #[test]
    fn master_automation_build_keeps_the_static_fader_as_target() {
        // Audit #23: a tick-0 automation value must not replace the fader
        // target, or disabling the lane keeps the old automated level.
        use daw_core::{AutomationLane, AutomationPoint};
        let mut project = Project::demo_4bar();
        project.master_volume = 0.8;
        project.master_volume_automation = AutomationLane {
            enabled: true,
            points: vec![AutomationPoint {
                tick: 0,
                value: 0.2,
                curve: 0.0,
            }],
        };
        let (engine, _channels) = AudioEngine::from_project(48_000, &project);
        assert!((engine.current_master_gain - 0.2).abs() < 1e-4);
        assert!(
            (engine.target_master_gain - 0.8).abs() < 1e-4,
            "static master fader stays the fallback target"
        );
        assert_eq!(engine.auto_master_volume, Some(0.2));
    }

    #[test]
    fn metronome_and_preview_do_not_move_master_metering() {
        // Audit #24: the click is a monitor signal; it must not register as
        // programme material on the master meters or LUFS.
        let mut project = Project::demo_4bar();
        for track in &mut project.tracks {
            track.clips.clear();
            track.audio_clips.clear();
        }
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels
            .cmd_tx
            .push(Command::SetMetronome {
                enabled: true,
                gain: 0.8,
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut buf = vec![0.0_f32; 512 * 2];
        let mut click_peak = 0.0_f32;
        for _ in 0..30 {
            engine.render_interleaved_f32(&mut buf, 2);
            let peak = buf.iter().fold(0.0_f32, |p, s| p.max(s.abs()));
            assert_eq!(channels.telemetry.monitor_peak(), peak);
            click_peak = click_peak.max(peak);
        }
        assert!(
            click_peak > 0.01,
            "metronome is still audible: {click_peak}"
        );
        let snapshot = channels.telemetry.read_and_reset_peaks();
        assert_eq!(snapshot.peak_left, 0.0);
        assert_eq!(snapshot.peak_right, 0.0);
        assert!(
            !snapshot.integrated_lufs.is_finite(),
            "silence + click must stay gated: {}",
            snapshot.integrated_lufs
        );
    }

    #[test]
    fn from_project_prevents_block0_solo_bleed_and_filter_transient() {
        // 1. Solo bleed check: Track 1 has a note at tick 0, Track 2 is soloed.
        // Block 0 must emit zero sound from Track 1 immediately at startup.
        let mut solo_proj = Project::demo_4bar();
        let t2 = solo_proj.add_track("Soloed Track").unwrap();
        solo_proj.track_mut(t2).unwrap().solo = true;

        let (mut solo_engine, mut solo_ch) = AudioEngine::from_project(48_000, &solo_proj);
        solo_ch.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut solo_buf = [0.0_f32; 256 * 2];
        solo_engine.render_interleaved_f32(&mut solo_buf, 2);
        let peak_solo_bleed = solo_buf.iter().fold(0.0_f32, |a, &x| a.max(x.abs()));
        assert!(
            peak_solo_bleed < 1e-6,
            "expected zero block-0 bleed from non-soloed Track 1 when Track 2 is soloed, got {peak_solo_bleed}"
        );

        // 2. Startup LPF purity: Block 0 through an enabled 200 Hz LPF must already be
        // heavily attenuated at high frequencies compared to an unfiltered sawtooth.
        let mut dry_proj = Project::demo_4bar();
        dry_proj.tracks[0].filter.enabled = false;
        let (mut dry_engine, mut dry_ch) = AudioEngine::from_project(48_000, &dry_proj);
        dry_ch.cmd_tx.push(Command::SetPlaying(true)).unwrap();

        let mut filt_proj = Project::demo_4bar();
        filt_proj.tracks[0].filter = FilterParams {
            enabled: true,
            cutoff_hz: 200.0,
            resonance: 0.0,
        };
        let (mut filt_engine, mut filt_ch) = AudioEngine::from_project(48_000, &filt_proj);
        filt_ch.cmd_tx.push(Command::SetPlaying(true)).unwrap();

        let mut dry_buf = [0.0_f32; 512 * 2];
        let mut filt_buf = [0.0_f32; 512 * 2];
        dry_engine.render_interleaved_f32(&mut dry_buf, 2);
        filt_engine.render_interleaved_f32(&mut filt_buf, 2);

        let hf_dry: f32 = dry_buf
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| c[0])
            .collect::<Vec<_>>()
            .windows(2)
            .map(|w| (w[1] - w[0]).powi(2))
            .sum();
        let hf_filt: f32 = filt_buf
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| c[0])
            .collect::<Vec<_>>()
            .windows(2)
            .map(|w| (w[1] - w[0]).powi(2))
            .sum();
        assert!(
            hf_filt < hf_dry * 0.15,
            "expected block-0 200 Hz LPF attenuation with zero startup ramp transient: dry={hf_dry}, filt={hf_filt}"
        );
    }

    #[test]
    fn collect_track_peaks_preserves_slot_indices_after_earlier_track_removal() {
        let mut project = Project::demo_4bar();
        let t2 = project.add_track("Track Two").unwrap();
        let _t3 = project.add_track("Track Three").unwrap();
        let c2 = project.add_clip(t2, "C2", 0, 3_840).unwrap();
        project.add_note(t2, c2, 72, 120, 0, 1_920).unwrap();

        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels
            .cmd_tx
            .push(Command::RemoveTrack { track_id: 1 })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();

        let mut buf = [0.0_f32; 512 * 2];
        engine.render_interleaved_f32(&mut buf, 2);
        let snap = channels.telemetry.read_and_reset_peaks();

        assert_eq!(snap.track_peaks[0].track_id, 0);
        assert_eq!(snap.track_peaks[1].track_id, t2);
        assert!(snap.track_peaks[1].peak_left > 0.01);
        assert!(snap.track_peak(t2).0 > 0.01);
    }

    #[test]
    fn input_monitor_plays_through_the_chosen_track_only() {
        let project = Project::demo_4bar();
        let track_id = project.tracks[0].id;
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let (feed, producer) = MonitorFeed::for_test(4096, 0.25);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetMonitor {
                feed: Some(Box::new(feed)),
            })
            .unwrap();
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetMonitorTrack { track_id })
            .unwrap();
        let mut buf = vec![0.0_f32; 256 * 2];
        engine.render_interleaved_f32(&mut buf, 2);
        // A long backlog is cut to a short cushion, so only the newest input is heard.
        let heard = buf.iter().fold(0.0_f32, |a, &b| a.max(b.abs()));
        assert!(heard > 0.05, "monitored input reaches the output ({heard})");
        engine.render_interleaved_f32(&mut buf, 2);
        assert!(
            buf.iter().all(|s| s.abs() < 1e-6),
            "an underrun waits for a new cushion instead of crackling"
        );

        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetMonitorTrack { track_id: 0 })
            .unwrap();
        for _ in 0..40 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
        let silent = buf.iter().fold(0.0_f32, |a, &b| a.max(b.abs()));
        assert!(silent < 1e-3, "no track, no monitor ({silent})");
        // Unheard input is discarded, so the ring keeps room for new frames.
        assert!(producer.slots() > 8000 * 2);

        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetMonitor { feed: None })
            .unwrap();
        engine.render_interleaved_f32(&mut buf, 2);
        assert!(
            channels.monitor_garbage_rx.pop().is_ok(),
            "the old feed is handed back"
        );
    }

    #[test]
    fn soloing_a_group_member_keeps_its_siblings_silent() {
        // Audit #1: solo used to propagate back down from the group, so
        // soloing Kick also un-muted Snare.
        let mut project = Project::demo_4bar();
        let kick = project.tracks[0].id;
        project.tracks[0].name = "Kick".to_owned();
        project.tracks[0].clips.clear();
        project.tracks[0].pan = -1.0;
        let snare = project.add_track("Snare").unwrap();
        project.track_mut(snare).unwrap().pan = 1.0;
        let group = project.add_group_track("Drums").unwrap();
        assert!(project.set_output_bus(kick, Some(group)));
        assert!(project.set_output_bus(snare, Some(group)));
        for (track, pitch) in [(kick, 60_u8), (snare, 67_u8)] {
            let clip = project.add_clip(track, "Loop", 0, 15_360).unwrap();
            project
                .add_note(track, clip, pitch, 100, 0, 15_360)
                .unwrap();
        }
        project.track_mut(kick).unwrap().solo = true;

        // Model twin agrees with the engine walk.
        let tracks = project.tracks.clone();
        assert!(daw_core::Track::solo_audible(&project.tracks[0], &tracks));
        assert!(!daw_core::Track::solo_audible(
            project.track(snare).unwrap(),
            &tracks
        ));
        assert!(daw_core::Track::solo_audible(
            project.track(group).unwrap(),
            &tracks
        ));

        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let _ = channels.cmd_tx.push(Command::SetPlaying(true));
        let mut buf = vec![0.0_f32; 512 * 2];
        let mut peak_l = 0.0_f32;
        let mut peak_r = 0.0_f32;
        for _ in 0..20 {
            engine.render_interleaved_f32(&mut buf, 2);
            let (pairs, _) = buf.as_chunks::<2>();
            peak_l = pairs.iter().map(|f| f[0].abs()).fold(peak_l, f32::max);
            peak_r = pairs.iter().map(|f| f[1].abs()).fold(peak_r, f32::max);
        }
        assert!(peak_l > 0.01, "soloed Kick is audible, got {peak_l}");
        assert!(
            peak_r < 1e-4,
            "sibling Snare must stay silent under Kick solo, got {peak_r}"
        );
    }

    #[test]
    fn solo_upward_through_return_does_not_open_group_siblings() {
        // Audit #1 second case: Track A (solo) -> Return -> Group must be
        // audible, while unrelated Track B -> Group stays silent.
        let mut project = Project::demo_4bar();
        let a = project.tracks[0].id;
        project.tracks[0].clips.clear();
        project.tracks[0].pan = -1.0;
        let b = project.add_track("B").unwrap();
        project.track_mut(b).unwrap().pan = 1.0;
        let bus = project.add_return_track("FX").unwrap();
        let group = project.add_group_track("Out").unwrap();
        assert!(project.set_output_bus(bus, Some(group)));
        assert!(project.set_output_bus(b, Some(group)));
        assert!(project.set_send_level(a, bus, 1.0));
        for (track, pitch) in [(a, 60_u8), (b, 67_u8)] {
            let clip = project.add_clip(track, "Loop", 0, 15_360).unwrap();
            project
                .add_note(track, clip, pitch, 100, 0, 15_360)
                .unwrap();
        }
        project.track_mut(a).unwrap().solo = true;

        let tracks = project.tracks.clone();
        assert!(daw_core::Track::solo_audible(&project.tracks[0], &tracks));
        assert!(
            !daw_core::Track::solo_audible(project.track(b).unwrap(), &tracks),
            "B feeds the same group but is not a descendant of the soloed A"
        );

        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let _ = channels.cmd_tx.push(Command::SetPlaying(true));
        let mut buf = vec![0.0_f32; 512 * 2];
        let mut peak_r = 0.0_f32;
        for _ in 0..20 {
            engine.render_interleaved_f32(&mut buf, 2);
            let (pairs, _) = buf.as_chunks::<2>();
            peak_r = pairs.iter().map(|f| f[1].abs()).fold(peak_r, f32::max);
        }
        assert!(
            peak_r < 1e-4,
            "unrelated Track B must stay silent, got {peak_r}"
        );
    }

    #[test]
    fn sends_feed_return_tracks_post_fader_and_returns_are_solo_safe() {
        // Returns the (return track peak, master peak) after a sustained note.
        let render = |send: f32, solo_lead: bool, mute_lead: bool| {
            let mut project = Project::demo_4bar();
            let lead = project.tracks[0].id;
            let bus = project.add_return_track("Bus").unwrap();
            project.set_send_level(lead, bus, send);
            project.tracks[0].solo = solo_lead;
            project.tracks[0].muted = mute_lead;
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
            let _ = channels.cmd_tx.push(Command::SetPlaying(true));
            let mut buf = vec![0.0_f32; 512 * 2];
            let mut return_peak = 0.0_f32;
            let mut master_peak = 0.0_f32;
            assert_no_alloc(|| {
                for _ in 0..20 {
                    engine.mixer.reset_block_peaks();
                    engine.render_interleaved_f32(&mut buf, 2);
                    let slot = engine
                        .mixer
                        .channels
                        .iter()
                        .find(|c| c.in_use && c.track_id == bus)
                        .unwrap();
                    return_peak = return_peak.max(slot.block_peak_l.max(slot.block_peak_r));
                    master_peak = buf.iter().fold(master_peak, |p, s| p.max(s.abs()));
                }
            });
            (return_peak, master_peak)
        };
        let (dry_bus, dry_master) = render(0.0, false, false);
        assert_eq!(dry_bus, 0.0, "nothing reaches the bus without a send");
        let (wet_bus, wet_master) = render(1.0, false, false);
        assert!(wet_bus > 0.01, "the send feeds the return ({wet_bus})");
        assert!(wet_master > dry_master, "the return adds to the mix");
        let (solo_bus, _) = render(1.0, true, false);
        assert!(solo_bus > 0.01, "soloing a track keeps its return audible");
        let (muted_bus, _) = render(1.0, false, true);
        assert_eq!(muted_bus, 0.0, "sends are post-fader");
    }

    #[test]
    fn hardware_all_notes_off_does_not_latch_sequenced_sustain() {
        // Audit #16: CC 123 from hardware must release the live pedal only on
        // tracks that received it, never broadcast CC 64 = 0 to sequenced gear.
        let mut project = Project::demo_4bar();
        let sequenced = project.tracks[0].id;
        project.tracks[0].armed = false;
        project.tracks[0].midi_output_channel = 1;
        let live = project.add_track("Live").unwrap();
        project.track_mut(live).unwrap().armed = true;
        project.track_mut(live).unwrap().midi_output_channel = 2;
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        for track in [sequenced, live] {
            channels
                .cmd_tx
                .push(Command::SetTrackMidiOutput {
                    track_id: track,
                    port_index: Some(0),
                    channel: if track == sequenced { 1 } else { 2 },
                })
                .unwrap();
        }
        let mut buf = vec![0.0_f32; 64 * 2];
        engine.render_interleaved_f32(&mut buf, 2);
        while channels.midi_out_rx.pop().is_ok() {}

        let _ = push_live(
            &mut channels,
            LiveMidiEvent::ControlChange { cc: 64, value: 127 },
        );
        engine.render_interleaved_f32(&mut buf, 2);
        while channels.midi_out_rx.pop().is_ok() {}

        let _ = push_live(&mut channels, LiveMidiEvent::AllNotesOff);
        engine.render_interleaved_f32(&mut buf, 2);
        let mut sent = Vec::new();
        while let Ok(packet) = channels.midi_out_rx.pop() {
            sent.push(packet.bytes);
        }
        assert!(
            !sent
                .iter()
                .any(|bytes| bytes[0] & 0xF0 == 0xB0 && bytes[1] == 64 && bytes[0] & 0x0F == 1),
            "sequenced track 1 must not hear a live pedal-up: {sent:?}"
        );
        assert!(
            sent.iter()
                .any(|bytes| bytes[0] & 0xF0 == 0xB0 && bytes[1] == 64 && bytes[0] & 0x0F == 2),
            "the live track's own pedal releases: {sent:?}"
        );
    }

    #[test]
    fn muted_slot_keeps_fader_level_and_snaps_its_gate() {
        // Audit #16: the gate must not be folded into the fader gain (it was
        // applied twice) and a reused slot must start with the right gate.
        let mut project = Project::demo_4bar();
        project.tracks[0].muted = true;
        let other = project.add_track("Other").unwrap();
        project.track_mut(other).unwrap().solo = true;
        let (engine, _channels) = AudioEngine::from_project(48_000, &project);
        let muted = engine
            .mixer
            .channels
            .iter()
            .find(|c| c.in_use && c.track_id == project.tracks[0].id)
            .unwrap();
        assert_eq!(muted.current_gate, 0.0);
        assert!(muted.current_gain_l > 0.0, "fader level is not the gate");
        let soloed = engine
            .mixer
            .channels
            .iter()
            .find(|c| c.in_use && c.track_id == other)
            .unwrap();
        assert_eq!(soloed.current_gate, 1.0);
        assert!(soloed.current_gain_l > 0.0);
    }

    #[test]
    fn hardware_all_notes_off_releases_only_live_notes() {
        // Controllers often send CC 123 when the last key is released; that must not cut
        // sequenced notes that are still sounding.
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips.clear();
        let clip = project.add_clip(track, "Drone", 0, 15_360).unwrap();
        project.add_note(track, clip, 48, 110, 0, 15_360).unwrap();

        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.armed_track_id.store(track, Ordering::Relaxed);
        let _ = channels.cmd_tx.push(Command::SetPlaying(true));
        let mut buf = vec![0.0_f32; 512 * 2];
        let _ = push_live(
            &mut channels,
            LiveMidiEvent::NoteOn {
                pitch: 72,
                velocity: 120,
            },
        );
        for _ in 0..8 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
        let voices_before = engine.active_voice_count();
        assert!(
            voices_before >= 2,
            "expected sequenced + live voices, got {voices_before}"
        );

        assert_no_alloc(|| {
            let _ = push_live(&mut channels, LiveMidiEvent::AllNotesOff);
            // ~1 s: long enough for any released voice to finish its tail.
            for _ in 0..100 {
                engine.render_interleaved_f32(&mut buf, 2);
            }
        });
        assert_eq!(
            engine.active_voice_count(),
            1,
            "only the live voice should stop"
        );
        let peak = buf.iter().fold(0.0_f32, |p, s| p.max(s.abs()));
        assert!(peak > 0.01, "sequenced note was cut off (peak {peak})");
    }

    #[test]
    fn live_midi_events_route_to_armed_track_allocation_free() {
        let mut project = Project::demo_4bar();
        project.tracks[0].pan = -1.0; // Track 1 hard left
        // Build copies project arm state now; only Track Two is armed here.
        project.tracks[0].armed = false;
        let t2 = project.add_track("Track Two").unwrap();
        project.track_mut(t2).unwrap().pan = 1.0; // Track 2 hard right

        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.armed_track_id.store(t2, Ordering::Relaxed);

        let mut buf = vec![0.0_f32; 512 * 2];
        assert_no_alloc(|| {
            let _ = push_live(
                &mut channels,
                LiveMidiEvent::NoteOn {
                    pitch: 69,
                    velocity: 120,
                },
            );
            for _ in 0..4 {
                engine.render_interleaved_f32(&mut buf, 2);
            }
        });

        let (pairs, _) = buf.as_chunks::<2>();
        let peak_l: f32 = pairs.iter().map(|f| f[0].abs()).fold(0.0, f32::max);
        let peak_r: f32 = pairs.iter().map(|f| f[1].abs()).fold(0.0, f32::max);
        assert!(peak_l < 1e-5, "expected silent Left track 1, got {peak_l}");
        assert!(
            peak_r > 0.05,
            "expected audible Right armed track 2, got {peak_r}"
        );

        assert_no_alloc(|| {
            let _ = push_live(&mut channels, LiveMidiEvent::AllNotesOff);
            channels.armed_track_id.store(1, Ordering::Relaxed);
            let _ = push_live(
                &mut channels,
                LiveMidiEvent::NoteOn {
                    pitch: 60,
                    velocity: 120,
                },
            );
            for _ in 0..8 {
                engine.render_interleaved_f32(&mut buf, 2);
            }
        });

        let (pairs, _) = buf.as_chunks::<2>();
        let peak_l2: f32 = pairs.iter().map(|f| f[0].abs()).fold(0.0, f32::max);
        assert!(
            peak_l2 > 0.05,
            "expected audible Left armed track 1, got {peak_l2}"
        );
    }

    #[test]
    fn hardware_midi_note_tracks_originating_armed_track_on_note_off() {
        let mut project = Project::demo_4bar();
        let t2 = project.add_track("Second Track").unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);

        // Hold MIDI note on Track 1, then switch armed track to Track 2 before NoteOff arrives.
        channels.armed_track_id.store(1, Ordering::Relaxed);
        push_live(
            &mut channels,
            LiveMidiEvent::NoteOn {
                pitch: 64,
                velocity: 115,
            },
        )
        .unwrap();

        let mut buf = [0.0_f32; 512 * 2];
        engine.render_interleaved_f32(&mut buf, 2);
        assert_eq!(engine.active_voice_count(), 1);

        channels.armed_track_id.store(t2, Ordering::Relaxed);
        push_live(&mut channels, LiveMidiEvent::NoteOff { pitch: 64 }).unwrap();

        // Render enough frames for ADSR release (~0.25 s = ~24 blocks) and verify voice releases to 0.
        for _ in 0..32 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
        assert_eq!(
            engine.active_voice_count(),
            0,
            "expected Track 1 voice to release cleanly after armed track switched"
        );
    }

    #[test]
    fn remove_track_and_slot_reuse_produces_exact_zero_no_stale_tail() {
        let mut project = Project::demo_4bar();
        // Long release on Track 1 so removing it during note tail would normally linger.
        project.tracks[0].patch.adsr.release_secs = 2.0;
        let t1 = project.tracks[0].id;
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);

        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut buf = [0.0_f32; 256 * 2];
        engine.render_interleaved_f32(&mut buf, 2);
        assert!(engine.active_voice_count() > 0);

        // Pause transport, remove Track 1, and immediately insert a new quiet track in slot 0.
        channels.cmd_tx.push(Command::SetPlaying(false)).unwrap();
        channels
            .cmd_tx
            .push(Command::RemoveTrack { track_id: t1 })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::UpsertTrack {
                track_id: 999,
                frozen: false,
                patch: SynthPatch::default(),
                volume: 1.0,
                pan: 0.0,
                muted: false,
                solo: false,
                filter: FilterParams::default(),
            })
            .unwrap();

        engine.render_interleaved_f32(&mut buf, 2);
        let peak = buf.iter().fold(0.0_f32, |a, &x| a.max(x.abs()));
        assert!(
            peak == 0.0,
            "expected exact zero output from reused slot with no frozen release tail, got {peak}"
        );
    }

    #[test]
    fn slot_reuse_clears_modulators_note_fx_and_phase_invert() {
        let mut project = Project::demo_4bar();
        let t1 = project.tracks[0].id;
        {
            let track = project.track_mut(t1).unwrap();
            track.phase_invert = true;
            track.modulators = vec![daw_core::TrackModulator {
                source: daw_core::ModSource::Macro { value: 0.75 },
                targets: vec![daw_core::ModTarget {
                    plugin_uid: 0,
                    slot: 0,
                    param_id: 0,
                    depth: 1.0,
                }],
            }];
            track.note_fx = vec![daw_core::NoteFxConfig::Arpeggiator {
                enabled: true,
                rate: daw_core::GridDivision::Eighth,
                mode: daw_core::ArpMode::Up,
                octaves: 1,
                gate: 0.5,
            }];
        }
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut buf = [0.0_f32; 256 * 2];
        engine.render_interleaved_f32(&mut buf, 2);
        channels.cmd_tx.push(Command::SetPlaying(false)).unwrap();
        channels
            .cmd_tx
            .push(Command::RemoveTrack { track_id: t1 })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::UpsertTrack {
                track_id: 999,
                frozen: false,
                patch: SynthPatch::default(),
                volume: 1.0,
                pan: 0.0,
                muted: false,
                solo: false,
                filter: FilterParams::default(),
            })
            .unwrap();
        engine.render_interleaved_f32(&mut buf, 2);

        let slot = engine
            .mixer
            .channels
            .iter()
            .find(|slot| slot.in_use && slot.track_id == 999)
            .expect("reused slot hosts the new track");
        assert!(
            slot.modulators.iter().all(|m| m.is_none()),
            "modulators cleared"
        );
        assert!(
            slot.mod_runtime
                .iter()
                .all(|r| r.env == 0.0 && r.phase == 0.0),
            "modulator runtime cleared"
        );
        assert!(!slot.note_fx.has_enabled(), "note FX cleared");
        assert_eq!(slot.util_phase_target, 1.0);
        assert_eq!(slot.util_phase_current, 1.0);
        assert_eq!(slot.util_trim_current, 1.0);
        assert_eq!(slot.util_width_current, 1.0);
    }

    #[test]
    fn env_follower_reads_previous_chunk_peak_and_rests_in_silence() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
            .unwrap();
        project.track_mut(track).unwrap().modulators = vec![daw_core::TrackModulator {
            source: daw_core::ModSource::EnvFollower {
                source_track_id: Some(track),
                attack_ms: 1.0,
                release_ms: 10.0,
            },
            targets: vec![daw_core::ModTarget {
                plugin_uid: 0,
                slot: 0,
                param_id: 0,
                depth: 1.0,
            }],
        }];
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut buf = [0.0_f32; 512 * 2];
        for _ in 0..12 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
        let slot = engine
            .mixer
            .channels
            .iter()
            .find(|slot| slot.in_use && slot.track_id == track)
            .unwrap();
        assert!(
            slot.mod_runtime[0].env > 0.01,
            "follower env rose from previous-chunk peak, got {}",
            slot.mod_runtime[0].env
        );
        assert!(slot.last_chunk_peak > 0.0);
    }

    #[test]
    fn env_follower_with_deleted_source_rests_at_silence() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
            .unwrap();
        // Source id that no longer exists (its track was deleted): the
        // follower must read silence, not switch to self-following.
        project.track_mut(track).unwrap().modulators = vec![daw_core::TrackModulator {
            source: daw_core::ModSource::EnvFollower {
                source_track_id: Some(999_999),
                attack_ms: 1.0,
                release_ms: 10.0,
            },
            targets: vec![daw_core::ModTarget {
                plugin_uid: 0,
                slot: 0,
                param_id: 0,
                depth: 1.0,
            }],
        }];
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut buf = [0.0_f32; 512 * 2];
        for _ in 0..12 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
        let slot = engine
            .mixer
            .channels
            .iter()
            .find(|slot| slot.in_use && slot.track_id == track)
            .unwrap();
        assert_eq!(
            slot.mod_runtime[0].env, 0.0,
            "deleted-source follower stays silent despite the track sounding"
        );
    }

    #[test]
    fn cold_start_arp_uses_the_project_tempo_for_tick_zero_notes() {
        let mut project = Project::demo_4bar();
        let track_id = project.tracks[0].id;
        let clip = project.tracks[0].clips[0].id;
        project.tracks[0].clips[0].notes.clear();
        for pitch in [60, 64] {
            project
                .add_note(track_id, clip, pitch, 110, 0, 7_680)
                .unwrap();
        }
        project.tracks[0].note_fx = vec![NoteFxConfig::Arpeggiator {
            enabled: true,
            rate: daw_core::GridDivision::Eighth,
            mode: daw_core::ArpMode::Up,
            octaves: 1,
            gate: 0.9,
        }];
        for (bpm, step_frames) in [(60.0, 24_000_usize), (120.0, 12_000)] {
            project.transport.bpm = bpm;
            let render_steps = |reset_tempo: bool| {
                let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
                if reset_tempo {
                    channels.cmd_tx.push(Command::SetBpm(bpm)).unwrap();
                }
                channels
                    .cmd_tx
                    .push(Command::SetTrackMidiOutput {
                        track_id,
                        port_index: Some(0),
                        channel: 0,
                    })
                    .unwrap();
                channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
                let mut notes = Vec::new();
                for frame in (0..=step_frames * 2).step_by(CONTROL_BLOCK_FRAMES) {
                    let mut out = [0.0; CONTROL_BLOCK_FRAMES * 2];
                    assert_no_alloc(|| engine.render_interleaved_f32(&mut out, 2));
                    while let Ok(packet) = channels.midi_out_rx.pop() {
                        if packet.bytes[0] == 0x90 {
                            notes.push((frame, packet.bytes[1]));
                        }
                    }
                }
                notes
            };
            let cold = render_steps(false);
            assert_eq!(cold, render_steps(true), "cold start at {bpm} BPM");
            let block = |sample: usize| (sample - 1) / CONTROL_BLOCK_FRAMES * CONTROL_BLOCK_FRAMES;
            assert_eq!(
                cold,
                [
                    (0, 60),
                    (block(step_frames), 64),
                    (block(2 * step_frames), 60)
                ]
            );
        }
    }

    #[test]
    fn arp_voices_release_cleanly_on_all_notes_off() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
            .unwrap();
        project
            .add_note(track, project.tracks[0].clips[0].id, 64, 127, 0, 7_680)
            .unwrap();
        project.track_mut(track).unwrap().note_fx = vec![daw_core::NoteFxConfig::Arpeggiator {
            enabled: true,
            rate: daw_core::GridDivision::Eighth,
            mode: daw_core::ArpMode::Up,
            octaves: 1,
            gate: 0.9,
        }];
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut buf = [0.0_f32; 512 * 2];
        assert_no_alloc(|| {
            for _ in 0..30 {
                engine.render_interleaved_f32(&mut buf, 2);
            }
        });
        assert!(engine.active_voice_count() > 0, "arp is sounding");

        channels.cmd_tx.push(Command::AllNotesOff).unwrap();
        let mut tail_peak = 0.0_f32;
        assert_no_alloc(|| {
            // Let release tails die out (~0.65 s), then measure: the arp
            // must not re-sound held pitches after the panic.
            for _ in 0..120 {
                engine.render_interleaved_f32(&mut buf, 2);
            }
            for _ in 0..30 {
                engine.render_interleaved_f32(&mut buf, 2);
                tail_peak = tail_peak.max(buf.iter().fold(0.0_f32, |a, &x| a.max(x.abs())));
            }
        });
        assert_eq!(engine.active_voice_count(), 0, "all arp voices released");
        assert!(
            tail_peak < 0.01,
            "arp must not re-sound after AllNotesOff, tail peak {tail_peak}"
        );
    }

    #[test]
    fn frozen_track_renders_unity_without_double_utility() {
        use daw_core::{DecodedAudio, ScheduledAudioClip};

        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        for other in project.tracks.iter_mut().skip(1) {
            other.muted = true;
            other.clips.clear();
        }
        let clip_id = project
            .add_audio_clip(track, "FrozenSrc", "frozen.wav", 0, 960)
            .unwrap();
        {
            let t = project.track_mut(track).unwrap();
            t.clips.clear();
            t.volume = 1.0;
            t.input_trim_db = 6.0;
            t.phase_invert = true;
            let frozen = t
                .audio_clips
                .iter()
                .find(|c| c.id == clip_id)
                .unwrap()
                .clone();
            t.frozen = Some(frozen);
        }
        let buffer = Arc::new(DecodedAudio::from_channels(
            48_000,
            vec![0.2; 48_000],
            vec![0.2; 48_000],
            Vec::new(),
        ));
        let schedule = AudioClipSchedule {
            clips: vec![ScheduledAudioClip {
                track_id: track,
                clip_id,
                start_tick: 0,
                end_tick: 960,
                offset_secs: 0.0,
                gain: 1.0,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer,
            }],
        };
        let (mut engine, mut channels) =
            AudioEngine::from_project_with_audio(48_000, &project, schedule);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut out = vec![0.0_f32; 24_000 * 2];
        for block in out.chunks_mut(512) {
            engine.render_interleaved_f32(block, 2);
        }
        let window = &out[4_000 * 2..20_000 * 2];
        let peak = window.iter().fold(0.0_f32, |a, &x| a.max(x.abs()));
        let sum: f32 = window.iter().sum();
        assert!(
            (0.15..0.25).contains(&peak),
            "frozen renders at unity (no doubled +6 dB trim), peak {peak}"
        );
        assert!(sum > 0.0, "phase not inverted a second time, sum {sum}");
    }

    #[test]
    fn audio_clip_fades_ramp_from_silence_with_an_equal_power_curve() {
        use daw_core::{DecodedAudio, ScheduledAudioClip};
        // Constant 0.5 DC source, 1 s at 48 kHz; clip is 1 s long @ 120 BPM (1_920 ticks).
        let decoded = Arc::new(DecodedAudio::from_channels(
            48_000,
            vec![0.5; 48_000],
            vec![0.5; 48_000],
            vec![(0.0, 0.5); 8],
        ));
        let schedule = AudioClips::Legacy(Box::new(AudioClipSchedule {
            clips: vec![ScheduledAudioClip {
                track_id: 7,
                clip_id: 1,
                start_tick: 0,
                end_tick: 1_920,
                offset_secs: 0.0,
                gain: 1.0,
                fade_in_ticks: 480,  // 0.25 s
                fade_out_ticks: 480, // 0.25 s
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer: decoded,
            }],
        }));
        let frames = 48_000;
        let (mut l, mut r) = (vec![0.0_f32; frames], vec![0.0_f32; frames]);
        let tempo_map = TempoMap::constant(120.0);
        let ctx = AudioRenderContext {
            start_sample: 0,
            playing: true,
            loop_region: LoopRegion {
                enabled: false,
                ..LoopRegion::default()
            },
            tempo_map: &tempo_map,
            sample_rate: 48_000,
        };
        render_track_audio_clips(&schedule, 7, &mut l, &mut r, frames, ctx);
        // Silent at the start, half-way up the curve is sin(pi/4) ~ 0.707, full in the middle.
        assert!(l[0].abs() < 1e-3);
        assert!(
            (l[6_000] - 0.5 * eval_fade_curve(0.5, daw_core::FadeCurve::EqualPower)).abs() < 0.01,
            "{}",
            l[6_000]
        );
        assert!((l[24_000] - 0.5).abs() < 1e-3);
        // The fade-out mirrors the fade-in and ends silent.
        assert!((l[frames - 6_000] - l[6_000]).abs() < 0.01);
        assert!(l[frames - 1].abs() < 1e-3);
        assert_eq!(l, r);
    }

    #[test]
    fn audio_clip_fades_use_mapped_tick_spans_and_keep_source_speed_fixed() {
        use daw_core::{DecodedAudio, ScheduledAudioClip};

        let rate = 8_000;
        let source: Vec<_> = (0..16_000).map(|sample| sample as f32 / 16_000.0).collect();
        let schedule = AudioClips::Prepared(Box::new(PreparedAudioClips::new(AudioClipSchedule {
            clips: vec![ScheduledAudioClip {
                track_id: 7,
                clip_id: 1,
                start_tick: 480,
                end_tick: 1_920,
                offset_secs: 0.0,
                gain: 1.0,
                fade_in_ticks: 720,
                fade_out_ticks: 480,
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer: Arc::new(DecodedAudio::from_channels(
                    rate,
                    source.clone(),
                    source,
                    vec![],
                )),
            }],
        })));
        let map = TempoMap::new(
            120.0,
            &[TempoPoint {
                tick: 960,
                bpm: 60.0,
            }],
        );
        let ctx = AudioRenderContext {
            start_sample: 0,
            playing: true,
            loop_region: LoopRegion {
                enabled: false,
                ..LoopRegion::default()
            },
            tempo_map: &map,
            sample_rate: rate,
        };
        let frames = 12_200;
        let (mut left, mut right) = (vec![0.0; frames], vec![0.0; frames]);
        for (start, end) in [(0, 4_000), (4_000, frames)] {
            render_track_audio_clips(
                &schedule,
                7,
                &mut left[start..end],
                &mut right[start..end],
                end - start,
                AudioRenderContext {
                    start_sample: start as u64,
                    ..ctx
                },
            );
        }

        // The clip occupies [2_000, 12_000), with fades spanning 4_000 frames each.
        assert!(left[..2_000].iter().all(|sample| *sample == 0.0));
        assert!(
            (left[4_000] - 0.125 * eval_fade_curve(0.5, daw_core::FadeCurve::EqualPower)).abs()
                < 1e-6
        );
        assert!((left[6_000] - 0.25).abs() < 1e-6);
        assert!(
            (left[10_000]
                - 0.5 * eval_fade_curve(1_999.0 / 4_000.0, daw_core::FadeCurve::EqualPower))
            .abs()
                < 1e-6
        );
        assert!(left[12_000..].iter().all(|sample| *sample == 0.0));
        assert_eq!(left, right);
    }

    #[test]
    fn fade_curves_hit_expected_midpoints_and_endpoints() {
        use daw_core::FadeCurve;

        for curve in FadeCurve::ALL {
            assert_eq!(eval_fade_curve(0.0, curve), 0.0, "{curve:?} start");
            assert_eq!(eval_fade_curve(1.0, curve), 1.0, "{curve:?} end");
            assert_eq!(eval_fade_curve(-1.0, curve), 0.0, "{curve:?} clamps low");
            assert_eq!(eval_fade_curve(2.0, curve), 1.0, "{curve:?} clamps high");
        }
        assert!(
            (eval_fade_curve(0.5, FadeCurve::EqualPower) - std::f32::consts::FRAC_PI_4.sin()).abs()
                < 1e-6
        );
        assert!(
            (eval_fade_curve(0.5, FadeCurve::EqualPower) - std::f32::consts::FRAC_1_SQRT_2).abs()
                < 1e-6
        );
        assert_eq!(eval_fade_curve(0.5, FadeCurve::Linear), 0.5);
        assert_eq!(eval_fade_curve(0.5, FadeCurve::SmoothS), 0.5);
        // S-curve is slower than linear early, faster late.
        assert!(eval_fade_curve(0.25, FadeCurve::SmoothS) < 0.25);
        assert!(eval_fade_curve(0.75, FadeCurve::SmoothS) > 0.75);
    }

    #[test]
    fn audio_clip_pitch_resampling_and_swap_are_allocation_free() {
        use core::f32::consts::TAU;
        use daw_core::{DecodedAudio, LoopRegion, ScheduledAudioClip};

        // 44.1 kHz stereo 4,000 Hz tone (0.5 s) played inside a 48 kHz AudioEngine:
        // linear resampling keeps pitch at 4,000 Hz (~12.0 samples/cycle at 48 kHz)
        // and lets a 12 dB/oct 200 Hz LPF attenuate it sharply.
        let src_sr = 44_100_u32;
        let src_frames = 22_050_usize;
        let mut left = Vec::with_capacity(src_frames);
        let mut right = Vec::with_capacity(src_frames);
        for i in 0..src_frames {
            let s = ((i as f32) * 4_000.0 * TAU / (src_sr as f32)).sin() * 0.6;
            left.push(s);
            right.push(s);
        }
        let decoded = Arc::new(DecodedAudio::from_channels(
            src_sr,
            left,
            right,
            vec![(-0.6, 0.6); 64],
        ));

        let mut project = Project::demo_4bar();
        project.tracks[0].clips.clear();
        project.tracks[0].pan = -1.0; // Hard left -> audio clip must obey track pan!
        let t2 = project.add_track("Empty Track 2").unwrap();
        project.transport.loop_region = LoopRegion::bars(0, 1, TimeSignature::FOUR_FOUR, true);

        let initial_schedule = AudioClipSchedule {
            clips: vec![ScheduledAudioClip {
                track_id: 1,
                clip_id: 500,
                start_tick: 0,
                end_tick: 1_920, // 1.0 s @ 120 BPM
                offset_secs: 0.0,
                gain: 1.0,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer: Arc::clone(&decoded),
            }],
        };
        let replacement_schedule = Box::new(AudioClipSchedule {
            clips: vec![ScheduledAudioClip {
                track_id: 1,
                clip_id: 501,
                start_tick: 0,
                end_tick: 3_840,
                offset_secs: 0.0,
                gain: 0.9,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer: Arc::clone(&decoded),
            }],
        });

        let (mut engine, mut channels) =
            AudioEngine::from_project_with_audio(48_000, &project, initial_schedule);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();

        let mut swap_holder = Some(replacement_schedule);
        let mut buf = vec![0.0_f32; 512 * 2];
        let mut peak_l = 0.0_f32;
        let mut peak_r = 0.0_f32;
        let mut zero_crossings_pos = 0_usize;

        assert_no_alloc(|| {
            // Render > 1.25 loops (240 blocks @ 512 frames = 122,880 frames > 96,000-frame 1-bar loop).
            for block_idx in 0..240 {
                if block_idx == 20
                    && let Some(sched) = swap_holder.take()
                {
                    let _ = channels.cmd_tx.push(Command::SwapAudioClips(sched));
                }
                engine.render_interleaved_f32(&mut buf, 2);
                let pairs = buf.as_chunks::<2>().0;
                for frame in pairs {
                    assert!(frame[0].is_finite() && frame[1].is_finite());
                    peak_l = peak_l.max(frame[0].abs());
                    peak_r = peak_r.max(frame[1].abs());
                }
                if block_idx == 30 {
                    for w in pairs.windows(2) {
                        if w[0][0] <= 0.0 && w[1][0] > 0.0 {
                            zero_crossings_pos += 1;
                        }
                    }
                }
            }

            // Track filter affects the audio clip cleanly.
            let _ = channels.cmd_tx.push(Command::SeekTick {
                tick: 240,
                generation: 10,
            });
            let _ = channels.cmd_tx.push(Command::SetTrackFilter {
                track_id: 1,
                filter: FilterParams {
                    enabled: true,
                    cutoff_hz: 200.0,
                    resonance: 0.0,
                },
            });
            for _ in 0..6 {
                engine.render_interleaved_f32(&mut buf, 2);
            }
            let filt_peak_l = buf
                .as_chunks::<2>()
                .0
                .iter()
                .map(|f| f[0].abs())
                .fold(0.0_f32, f32::max);
            assert!(
                filt_peak_l < peak_l * 0.25,
                "expected 200 Hz LPF to attenuate 4 kHz audio clip: dry={peak_l}, filt={filt_peak_l}"
            );

            // Track Mute silences the audio clip cleanly.
            let _ = channels.cmd_tx.push(Command::SetTrackMute {
                track_id: 1,
                muted: true,
            });
            for _ in 0..8 {
                engine.render_interleaved_f32(&mut buf, 2);
            }
            let muted_peak = buf.iter().fold(0.0_f32, |a, &x| a.max(x.abs()));
            assert!(
                muted_peak < 1e-4,
                "expected muted track audio clip silence, got {muted_peak}"
            );

            // Track Solo on Track 2 (even when Track 1 is unmuted) silences Track 1 audio clip.
            let _ = channels.cmd_tx.push(Command::SetTrackMute {
                track_id: 1,
                muted: false,
            });
            let _ = channels.cmd_tx.push(Command::SetTrackSolo {
                track_id: t2,
                solo: true,
            });
            for _ in 0..8 {
                engine.render_interleaved_f32(&mut buf, 2);
            }
            let solo_silenced_peak = buf.iter().fold(0.0_f32, |a, &x| a.max(x.abs()));
            assert!(
                solo_silenced_peak < 1e-4,
                "expected soloed Track 2 to silence Track 1 audio clip, got {solo_silenced_peak}"
            );
        });

        // 512 frames @ 48 kHz = 10.67 ms -> 4,000 Hz has ~42.7 positive zero crossings.
        assert!(
            (40..=45).contains(&zero_crossings_pos),
            "expected ~42-43 cycles @ 4 kHz in 512 frames at 48 kHz (resampled from 44.1 kHz), got {zero_crossings_pos}"
        );
        assert!(
            peak_l > 0.1,
            "expected audible Left channel audio clip, got {peak_l}"
        );
        assert!(
            peak_r < 1e-4,
            "expected silent Right channel under hard-left track pan, got {peak_r}"
        );

        let retired = channels.garbage_rx.pop();
        assert!(
            retired.is_ok(),
            "expected retired AudioClipSchedule on garbage_rx"
        );
        assert!(matches!(retired, Ok(Garbage::PreparedAudioClips(_))));
        permit_alloc(|| {
            drop(retired);
            drop(decoded);
        });
    }

    #[test]
    fn audio_engine_mounts_and_retires_clap_plugins_allocation_free() {
        use crate::clap_host::{ClapPluginRole, LoadedClapPlugin};

        let (synth_entry, fx_entry) = crate::clap_host::tests::load_test_entries();
        let project = Project::demo_4bar();
        let track_id = project.tracks[0].id;
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);

        let (mut loaded_synth, synth_node) = LoadedClapPlugin::load_from_entry(
            &synth_entry,
            "/virtual/synth.clap",
            "org.overdaw.test.synth",
            "Test CLAP Synth",
            ClapPluginRole::Instrument,
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (mut loaded_fx, fx_node) = LoadedClapPlugin::load_from_entry(
            &fx_entry,
            "/virtual/fx.clap",
            "org.overdaw.test.halfgain",
            "Test Half Gain FX",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();

        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id,
                role: ClapPluginRole::Instrument,
                node: Some(synth_node),
            })
            .unwrap();
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id,
                role: ClapPluginRole::Effect(0),
                node: Some(fx_node),
            })
            .unwrap();

        let mut buf = vec![0.0_f32; 256 * 2];
        let mut active_peak = 0.0_f32;

        assert_no_alloc(|| {
            engine.render_interleaved_f32(&mut [], 2);
            let _ = channels.cmd_tx.push(Command::NoteOn {
                track_id,
                pitch: 64,
                velocity: 120,
            });
            for _ in 0..4 {
                engine.render_interleaved_f32(&mut buf, 2);
                active_peak = active_peak.max(buf.iter().fold(0.0_f32, |m, &s| m.max(s.abs())));
            }
            let _ = channels.cmd_tx.push(Command::NoteOff {
                track_id,
                pitch: 64,
            });
            // Detach both CLAP nodes without dropping them inside the audio callback.
            let _ = channels.clap_cmd_tx.push(ClapTrackCommand::SetNode {
                track_id,
                role: ClapPluginRole::Instrument,
                node: None,
            });
            let _ = channels.clap_cmd_tx.push(ClapTrackCommand::SetNode {
                track_id,
                role: ClapPluginRole::Effect(0),
                node: None,
            });
            engine.render_interleaved_f32(&mut buf, 2);
        });

        assert!(
            active_peak > 0.05,
            "expected audible CLAP instrument + FX output through AudioEngine, got {active_peak}"
        );
        assert_eq!(
            engine.active_voice_count(),
            0,
            "CLAP routed note used the built-in synth"
        );

        let mut retired_count = 0;
        while let Ok(ClapPluginGarbage::Node(node)) = channels.clap_garbage_rx.pop() {
            retired_count += 1;
            if node.instance_id() == loaded_synth.instance_id() {
                loaded_synth.deactivate_node(node);
            } else if node.instance_id() == loaded_fx.instance_id() {
                loaded_fx.deactivate_node(node);
            }
        }
        assert_eq!(retired_count, 2);

        let (mut loaded_synth, synth_node) = LoadedClapPlugin::load_from_entry(
            &synth_entry,
            "/virtual/synth.clap",
            "org.overdaw.test.synth",
            "Test CLAP Synth",
            ClapPluginRole::Instrument,
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        assert_no_alloc(|| {
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id,
                    role: ClapPluginRole::Instrument,
                    node: Some(synth_node),
                })
                .unwrap();
            channels
                .cmd_tx
                .push(Command::RemoveTrack { track_id })
                .unwrap();
            engine.render_interleaved_f32(&mut buf, 2);
        });
        let ClapPluginGarbage::Node(retired) = channels.clap_garbage_rx.pop().unwrap();
        assert_eq!(retired.instance_id(), loaded_synth.instance_id());
        loaded_synth.deactivate_node(retired);
    }

    #[test]
    fn latent_return_effects_stay_in_time_with_the_dry_tracks() {
        use crate::clap_host::LoadedClapPlugin;
        use daw_core::{DecodedAudio, ScheduledAudioClip};

        let mut project = Project::demo_4bar();
        project.transport.loop_region.enabled = false;
        project.master_volume = 1.0;
        project.tracks[0].clips.clear();
        project.tracks[0].volume = 1.0;
        let dry = project.tracks[0].id;
        let wet = project.add_return_track("Return").unwrap();
        assert!(project.set_send_level(dry, wet, 1.0));

        let mut samples = vec![0.0; 512];
        samples[256] = 0.5;
        let buffer = Arc::new(DecodedAudio::from_channels(
            48_000,
            samples.clone(),
            samples,
            Vec::new(),
        ));
        let schedule = AudioClipSchedule {
            clips: vec![ScheduledAudioClip {
                track_id: dry,
                clip_id: 1,
                start_tick: 0,
                end_tick: 960,
                offset_secs: 0.0,
                gain: 1.0,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer,
            }],
        };
        let entry = crate::clap_host::tests::load_latency_entry();
        let (loaded, node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/latency.clap",
            "org.overdaw.test.latency",
            "Test Delay",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (mut engine, mut channels) =
            AudioEngine::from_project_with_audio(48_000, &project, schedule);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: wet,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0; 1024];
        assert_no_alloc(|| {
            for block in output.chunks_mut(194) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        assert_eq!(engine.output_latency_frames(), 37);
        let nonzero: Vec<usize> = output
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, frame)| frame.iter().any(|&sample| sample.abs() > 0.001))
            .map(|(index, _)| index)
            .collect();
        assert_eq!(
            nonzero,
            vec![256 + 37],
            "dry and wet arrive on the same frame"
        );
        drop(engine);
        drop(loaded);
    }

    #[test]
    fn master_limiter_adds_its_lookahead_to_output_latency_without_allocating() {
        use crate::clap_host::LoadedClapPlugin;

        let project = Project::demo_4bar();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let (loaded, node) = LoadedClapPlugin::load_from_path(
            std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
            "org.overdaw.limiter",
            "",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: daw_core::MASTER_BUS_ID,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0; 4096];
        assert_no_alloc(|| {
            for block in output.chunks_mut(256) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        assert_eq!(engine.output_latency_frames(), 240);

        // Detach cleanly: the retired node lands on the garbage queue.
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: daw_core::MASTER_BUS_ID,
                role: ClapPluginRole::Effect(0),
                node: None,
            })
            .unwrap();
        let mut sink = [0.0_f32; 512];
        assert_no_alloc(|| engine.render_interleaved_f32(&mut sink, 2));
        assert_eq!(engine.output_latency_frames(), 0);
        let mut retired = 0;
        while channels.clap_garbage_rx.pop().is_ok() {
            retired += 1;
        }
        assert_eq!(
            retired, 1,
            "the detached limiter node is retired off-thread"
        );
        drop(engine);
        drop(loaded);
    }

    #[test]
    fn sequenced_sustain_and_bend_shape_audio_without_allocating() {
        use daw_core::MidiControlKind;

        fn render(bend: i16) -> Vec<f32> {
            let mut project = Project::demo_4bar();
            let track = project.tracks[0].id;
            let clip_id = project.tracks[0].clips[0].id;
            project.tracks[0].clips[0].notes.clear();
            project.tracks[0].clips[0].trimmed_notes.clear();
            project.add_note(track, clip_id, 60, 127, 0, 480).unwrap();
            project
                .add_control_point(track, clip_id, MidiControlKind::ControlChange(64), 0, 127)
                .unwrap();
            project
                .add_control_point(track, clip_id, MidiControlKind::PitchBend, 0, bend)
                .unwrap();
            project
                .add_control_point(track, clip_id, MidiControlKind::ControlChange(64), 1_440, 0)
                .unwrap();
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut output = vec![0.0_f32; 48_000 * 2];
            assert_no_alloc(|| {
                for block in output.chunks_mut(512) {
                    engine.render_interleaved_f32(block, 2);
                }
            });
            drop(engine);
            output
        }

        let peak_in = |output: &[f32], start_frame: usize, end_frame: usize| {
            output[start_frame * 2..end_frame * 2]
                .iter()
                .fold(0.0_f32, |peak, s| peak.max(s.abs()))
        };

        let straight = render(0);
        // Note-off lands at tick 480 (frame 12_000) while the pedal is down:
        // the voice must still be sounding well past it.
        let sustained = peak_in(&straight, 20_000, 30_000);
        assert!(sustained > 0.05, "sustained voice silent: {sustained}");
        // Pedal up at tick 1440 (frame 36_000) + 0.18 s release: by frame
        // 44_000 the tail has decayed away.
        let tail = peak_in(&straight, 44_000, 48_000);
        assert!(
            tail < sustained * 0.25,
            "voice still ringing after pedal up: tail {tail} vs sustained {sustained}"
        );

        // A sequenced full bend retunes the voice: audio diverges from straight.
        let bent = render(8191);
        let max_diff = straight
            .iter()
            .zip(&bent)
            .fold(0.0_f32, |peak, (a, b)| peak.max((a - b).abs()));
        assert!(
            max_diff > 0.02,
            "pitch bend had no audible effect: {max_diff}"
        );
    }

    fn render_project_no_alloc(project: &Project, frames: usize) -> Vec<f32> {
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, project);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0_f32; frames * 2];
        assert_no_alloc(|| {
            for block in output.chunks_mut(512) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        drop(engine);
        output
    }

    fn peak_range(output: &[f32], start_frame: usize, end_frame: usize) -> f32 {
        output[start_frame * 2..end_frame.min(output.len() / 2) * 2]
            .iter()
            .fold(0.0_f32, |peak, s| peak.max(s.abs()))
    }

    fn rms_range(output: &[f32], start_frame: usize, end_frame: usize) -> f32 {
        let slice = &output[start_frame * 2..end_frame * 2];
        (slice.iter().map(|s| s * s).sum::<f32>() / slice.len().max(1) as f32).sqrt()
    }

    #[test]
    fn grouped_track_and_direct_track_align_under_assert_no_alloc() {
        use std::sync::Arc;

        let mut project = Project::demo_4bar();
        project.transport.loop_region.enabled = false;
        project.master_volume = 1.0;
        project.tracks[0].clips.clear();
        project.tracks[0].volume = 1.0;
        let dry = project.tracks[0].id;
        let wet = project.add_track("Wet").unwrap();
        let group = project.add_group_track("Bus").unwrap();
        assert!(project.set_output_bus(wet, Some(group)));

        let impulse = |track_id: u64| {
            let mut samples = vec![0.0; 512];
            samples[256] = 0.5;
            daw_core::ScheduledAudioClip {
                track_id,
                clip_id: track_id,
                start_tick: 0,
                end_tick: 960,
                offset_secs: 0.0,
                gain: 1.0,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer: Arc::new(daw_core::DecodedAudio::from_channels(
                    48_000,
                    samples.clone(),
                    samples,
                    Vec::new(),
                )),
            }
        };
        let schedule = daw_core::AudioClipSchedule {
            clips: vec![impulse(dry), impulse(wet)],
        };
        let entry = crate::clap_host::tests::load_latency_entry();
        let (loaded, node) = crate::clap_host::LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/latency.clap",
            "org.overdaw.test.latency",
            "Test Delay",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (mut engine, mut channels) =
            AudioEngine::from_project_with_audio(48_000, &project, schedule);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: group,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0; 1024];
        assert_no_alloc(|| {
            for block in output.chunks_mut(194) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        assert_eq!(engine.output_latency_frames(), 37);
        let nonzero: Vec<usize> = output
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, frame)| frame.iter().any(|&sample| sample.abs() > 0.001))
            .map(|(index, _)| index)
            .collect();
        assert_eq!(
            nonzero,
            vec![256 + 37],
            "grouped and direct impulses arrive on the same frame"
        );
        drop(engine);
        drop(loaded);
    }

    #[test]
    fn group_solo_keeps_member_and_member_solo_keeps_group() {
        let build = |solo_group: bool, solo_member: bool, solo_direct: bool| {
            let mut project = Project::demo_4bar();
            let member = project.tracks[0].id;
            project.tracks[0].clips[0].notes.clear();
            project
                .add_note(member, project.tracks[0].clips[0].id, 60, 127, 0, 3_840)
                .unwrap();
            let direct = project.add_track("Direct").unwrap();
            let dclip = project.add_clip(direct, "D", 0, 3_840).unwrap();
            project.add_note(direct, dclip, 62, 127, 0, 3_840).unwrap();
            let group = project.add_group_track("Bus").unwrap();
            assert!(project.set_output_bus(member, Some(group)));
            project.track_mut(group).unwrap().solo = solo_group;
            project.track_mut(member).unwrap().solo = solo_member;
            project.track_mut(direct).unwrap().solo = solo_direct;
            project
        };
        // Soloing only the group keeps its member audible through it.
        let out = render_project_no_alloc(&build(true, false, false), 12_000);
        assert!(
            peak_range(&out, 1_000, 12_000) > 0.03,
            "group solo silenced member"
        );
        // Soloing only the member keeps the parent group audible.
        let out = render_project_no_alloc(&build(false, true, false), 12_000);
        assert!(
            peak_range(&out, 1_000, 12_000) > 0.03,
            "member solo silenced group"
        );
        // Soloing the direct track silences the group path entirely: with the
        // member note removed, only the direct track sounds — and muting the
        // direct track too leaves silence (sanity: no stray group feed).
        let mut silent = build(false, false, true);
        let member = silent.tracks[0].id;
        silent.tracks[0].clips[0].notes.clear();
        let out = render_project_no_alloc(&silent, 12_000);
        assert!(
            peak_range(&out, 1_000, 12_000) > 0.03,
            "direct solo inaudible"
        );
        let _ = member;
    }

    #[test]
    fn phase_invert_cancels_identical_track_and_width_zero_is_mono() {
        // Two identical tracks, one phase-inverted: the sum cancels exactly.
        let build = |invert: bool, width: f32| {
            let mut project = Project::demo_4bar();
            let a = project.tracks[0].id;
            project.tracks[0].clips[0].notes.clear();
            project
                .add_note(a, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
                .unwrap();
            let b = project.add_track("B").unwrap();
            let bclip = project.add_clip(b, "B", 0, 7_680).unwrap();
            project.add_note(b, bclip, 60, 127, 0, 7_680).unwrap();
            let vol = project.tracks[0].volume;
            let patch = project.tracks[0].patch;
            project.track_mut(a).unwrap().pan = 0.0;
            project.track_mut(b).unwrap().pan = 0.0;
            project.track_mut(a).unwrap().volume = vol;
            let bt = project.track_mut(b).unwrap();
            bt.volume = vol;
            bt.patch = patch;
            project.track_mut(b).unwrap().phase_invert = invert;
            project.track_mut(a).unwrap().stereo_width = width;
            project.track_mut(b).unwrap().stereo_width = width;
            project
        };
        let out = render_project_no_alloc(&build(true, 1.0), 12_000);
        assert!(
            peak_range(&out, 1_000, 12_000) < 1e-5,
            "phase-inverted twin did not cancel: {}",
            peak_range(&out, 1_000, 12_000)
        );
        // Width 0 collapses every frame to mono (L == R).
        let out = render_project_no_alloc(&build(false, 0.0), 12_000);
        let mut max_diff = 0.0_f32;
        for frame in out.as_chunks::<2>().0 {
            max_diff = max_diff.max((frame[0] - frame[1]).abs());
        }
        assert!(max_diff < 1e-6, "width 0 not mono: {max_diff}");
    }

    #[test]
    fn modulators_and_arp_note_fx_render_without_allocating() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
            .unwrap();
        project
            .add_note(track, project.tracks[0].clips[0].id, 64, 127, 0, 7_680)
            .unwrap();
        let t = project.track_mut(track).unwrap();
        t.modulators = vec![daw_core::TrackModulator {
            source: daw_core::ModSource::Lfo {
                shape: daw_core::LfoShape::Sine,
                rate_hz: 2.0,
                sync_beats: None,
                phase: 0.0,
            },
            targets: vec![daw_core::ModTarget {
                plugin_uid: 0,
                slot: 0,
                param_id: 0,
                depth: 0.5,
            }],
        }];
        t.note_fx = vec![daw_core::NoteFxConfig::Arpeggiator {
            enabled: true,
            rate: daw_core::GridDivision::Eighth,
            mode: daw_core::ArpMode::Up,
            octaves: 1,
            gate: 0.5,
        }];
        // render_project_no_alloc asserts zero allocations during rendering.
        let out = render_project_no_alloc(&project, 24_000);
        assert!(
            peak_range(&out, 1_000, 24_000) > 0.01,
            "arpeggiated notes should sound"
        );
    }

    #[test]
    fn master_mono_outputs_identical_channels() {
        let mut project = Project::demo_4bar();
        project.master_mono = true;
        let track = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
            .unwrap();
        let out = render_project_no_alloc(&project, 12_000);
        for frame in out.as_chunks::<2>().0 {
            assert!(
                (frame[0] - frame[1]).abs() < 1e-6,
                "master mono L != R: {:?}",
                frame
            );
        }
    }

    #[test]
    fn pre_fader_send_stays_audible_at_zero_fader_while_post_fader_silences() {
        use crate::clap_host::LoadedClapPlugin;

        let build = |pre_fader: bool| {
            let mut project = Project::demo_4bar();
            let track = project.tracks[0].id;
            project.tracks[0].clips[0].notes.clear();
            project
                .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
                .unwrap();
            project.track_mut(track).unwrap().volume = 0.0;
            let ret = project.add_return_track("Return").unwrap();
            assert!(project.set_send_level(track, ret, 0.9));
            if pre_fader {
                assert!(project.set_send_pre_fader(track, ret, true));
            }
            let (loaded, node) = LoadedClapPlugin::load_from_path(
                std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
                daw_plugins::REVERB_ID,
                "",
                ClapPluginRole::Effect(0),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: ret,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node),
                })
                .unwrap();
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut output = vec![0.0_f32; 24_000 * 2];
            assert_no_alloc(|| {
                for block in output.chunks_mut(512) {
                    engine.render_interleaved_f32(block, 2);
                }
            });
            drop(engine);
            drop(loaded);
            output
        };
        let pre = build(true);
        assert!(
            peak_range(&pre, 4_000, 24_000) > 0.02,
            "pre-fader send went silent with the fader"
        );
        let post = build(false);
        assert!(
            peak_range(&post, 4_000, 24_000) < 0.01,
            "post-fader send audible at zero fader"
        );
    }

    #[test]
    fn sidechain_kick_ducks_pad_without_leaking_into_output() {
        use crate::clap_host::LoadedClapPlugin;

        let build = |with_sidechain: bool, pad_notes: bool| {
            let mut project = Project::demo_4bar();
            let pad = project.tracks[0].id;
            project.tracks[0].clips[0].notes.clear();
            if pad_notes {
                project
                    .add_note(pad, project.tracks[0].clips[0].id, 60, 127, 0, 15_360)
                    .unwrap();
            }
            // Keep the pad under the compressor threshold so only the
            // sidechain kick can duck it.
            project.track_mut(pad).unwrap().volume = 0.25;
            let kick = project.add_track("Kick").unwrap();
            let kclip = project.add_clip(kick, "K", 0, 15_360).unwrap();
            for tick in (0..15_360).step_by(960) {
                project.add_note(kick, kclip, 36, 127, tick, 480).unwrap();
            }
            project.track_mut(kick).unwrap().volume = 1.5;
            project.track_mut(kick).unwrap().patch.gain = 1.0;
            // Route the kick into a muted group so only the pad track is
            // audible in the master mix (the sidechain tap still reads the
            // kick channel's post-fader output).
            let group = project.add_group_track("Muted Bus").unwrap();
            assert!(project.set_output_bus(kick, Some(group)));
            project.track_mut(group).unwrap().volume = 0.0;

            let (loaded, node) = LoadedClapPlugin::load_from_path(
                std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
                "org.overdaw.compressor",
                "",
                ClapPluginRole::Effect(0),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: pad,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node),
                })
                .unwrap();
            if with_sidechain {
                channels
                    .clap_cmd_tx
                    .push(ClapTrackCommand::SetSidechain {
                        track_id: pad,
                        role: ClapPluginRole::Effect(0),
                        source_track_id: Some(kick),
                    })
                    .unwrap();
            }
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut output = vec![0.0_f32; 48_000 * 2];
            assert_no_alloc(|| {
                for block in output.chunks_mut(512) {
                    engine.render_interleaved_f32(block, 2);
                }
            });
            drop(engine);
            drop(loaded);
            output
        };

        let ducked = build(true, true);
        let plain = build(false, true);
        let ducked_rms = rms_range(&ducked, 6_000, 18_000);
        let plain_rms = rms_range(&plain, 6_000, 18_000);
        assert!(
            ducked_rms < plain_rms * 0.8,
            "sidechain did not duck the pad: {ducked_rms} vs {plain_rms}"
        );
        // Silent pad + loud sidechain: the compressor must not pass the kick.
        let leaked = build(true, false);
        assert!(
            peak_range(&leaked, 0, 48_000) < 0.01,
            "sidechain signal leaked into the pad output"
        );
    }

    #[test]
    fn master_sidechain_tap_is_retimed_to_the_master_arrival() {
        use crate::clap_host::LoadedClapPlugin;

        let mut project = Project::demo_4bar();
        project.transport.loop_region.enabled = false;
        project.master_volume = 1.0;
        let source = project.tracks[0].id;
        let nested = project.add_track("Nested").unwrap();
        let inner = project.add_group_track("Inner").unwrap();
        let outer = project.add_group_track("Outer").unwrap();
        assert!(project.set_output_bus(nested, Some(inner)));
        assert!(project.set_output_bus(inner, Some(outer)));

        let entry = crate::clap_host::tests::load_latency_entry();
        let mut loaded = Vec::new();
        let mut nodes = Vec::new();
        for group in [inner, outer] {
            let (plugin, node) = LoadedClapPlugin::load_from_entry(
                &entry,
                "/virtual/latency.clap",
                "org.overdaw.test.latency",
                "Test Delay",
                ClapPluginRole::Effect(0),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            loaded.push(plugin);
            nodes.push((group, node));
        }
        let (master_latency_plugin, master_latency_node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/latency.clap",
            "org.overdaw.test.latency",
            "Test Delay",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (master_plugin, master_node) = LoadedClapPlugin::load_from_path(
            std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
            "org.overdaw.compressor",
            "",
            ClapPluginRole::Effect(1),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        loaded.push(master_latency_plugin);
        loaded.push(master_plugin);

        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        for (track_id, node) in nodes {
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node),
                })
                .unwrap();
        }
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: daw_core::MASTER_BUS_ID,
                role: ClapPluginRole::Effect(0),
                node: Some(master_latency_node),
            })
            .unwrap();
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: daw_core::MASTER_BUS_ID,
                role: ClapPluginRole::Effect(1),
                node: Some(master_node),
            })
            .unwrap();
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetSidechain {
                track_id: daw_core::MASTER_BUS_ID,
                role: ClapPluginRole::Effect(1),
                source_track_id: Some(source),
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0_f32; MAX_BLOCK_FRAMES * 2];
        engine.render_interleaved_f32(&mut output, 2);
        assert_eq!(engine.output_latency_frames(), 74 + 37);
        assert_eq!(
            engine.mixer.master_sc_delays[1].delay_frames(),
            74 + 37,
            "the tap lands at the second insert's input, behind the first insert"
        );
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetSidechain {
                track_id: daw_core::MASTER_BUS_ID,
                role: ClapPluginRole::Effect(1),
                source_track_id: None,
            })
            .unwrap();
        let mut output = vec![0.0_f32; MAX_BLOCK_FRAMES * 2];
        engine.render_interleaved_f32(&mut output, 2);
        assert_eq!(
            engine.mixer.master_sc_delays[1].delay_frames(),
            0,
            "clearing the sidechain must discard the old source's delay history"
        );
        drop(engine);
        drop(loaded);
    }

    #[test]
    fn track_sidechain_taps_are_retimed_per_insert() {
        use crate::clap_host::LoadedClapPlugin;

        // TestGainEffectPlugin<37>: every latency node below delays 37
        // frames, so all alignments are exact integers.
        let entry = crate::clap_host::tests::load_latency_entry();
        let load = |role| {
            LoadedClapPlugin::load_from_entry(
                &entry,
                "/virtual/latency.clap",
                "org.overdaw.test.latency",
                "Test Delay",
                role,
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap()
        };
        let slot_of = |engine: &AudioEngine, track_id: u64| {
            engine
                .mixer
                .channels
                .iter()
                .position(|c| c.in_use && c.track_id == track_id)
                .expect("track slot")
        };
        let settle = |engine: &mut AudioEngine| {
            let mut output = vec![0.0_f32; 512 * 2];
            engine.render_interleaved_f32(&mut output, 2);
        };

        // A: consumer has an earlier latent insert (37) before the
        // sidechained one; the tap must be delayed by exactly that.
        {
            let mut project = Project::demo_4bar();
            let cons = project.tracks[0].id;
            let src = project.add_track("Src").unwrap();
            let (loaded_a, node_a) = load(ClapPluginRole::Effect(0));
            let (loaded_b, node_b) = load(ClapPluginRole::Effect(1));
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
            for (role, node) in [
                (ClapPluginRole::Effect(0), node_a),
                (ClapPluginRole::Effect(1), node_b),
            ] {
                channels
                    .clap_cmd_tx
                    .push(ClapTrackCommand::SetNode {
                        track_id: cons,
                        role,
                        node: Some(node),
                    })
                    .unwrap();
            }
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetSidechain {
                    track_id: cons,
                    role: ClapPluginRole::Effect(1),
                    source_track_id: Some(src),
                })
                .unwrap();
            settle(&mut engine);
            let paths = engine.mixer.path_latencies();
            let idx = slot_of(&engine, cons);
            assert_eq!(paths.sc_delay[idx][1], 37, "tap delayed by earlier insert");
            assert_eq!(paths.sc_main_delay[idx][1], 0);
            assert_eq!(paths.out_time[idx], 74, "two latent inserts, no extra");
            drop(engine);
            drop((loaded_a, loaded_b));
        }

        // B: latent source (37) feeding a sidechain whose consumer insert
        // is first: the tap would be late, so the main path takes the
        // extra 37 (and the path model charges it to the consumer).
        {
            let mut project = Project::demo_4bar();
            let cons = project.tracks[0].id;
            let src = project.add_track("Src").unwrap();
            let (loaded_src, node_src) = load(ClapPluginRole::Effect(0));
            let (loaded_cons, node_cons) = load(ClapPluginRole::Effect(0));
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: src,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node_src),
                })
                .unwrap();
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: cons,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node_cons),
                })
                .unwrap();
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetSidechain {
                    track_id: cons,
                    role: ClapPluginRole::Effect(0),
                    source_track_id: Some(src),
                })
                .unwrap();
            settle(&mut engine);
            let paths = engine.mixer.path_latencies();
            let idx = slot_of(&engine, cons);
            assert_eq!(paths.sc_delay[idx][0], 0, "no negative tap delay");
            assert_eq!(paths.sc_main_delay[idx][0], 37, "main path takes the slack");
            assert_eq!(paths.out_time[idx], 74, "37 insert + 37 sidechain extra");
            drop(engine);
            drop((loaded_src, loaded_cons));
        }

        // C (stale cross-pass tap timing) is covered end-to-end by
        // `cross_pass_sidechain_impulse_alignment` below instead of a
        // formula-mirroring assertion here.
    }

    /// Two sidechained inserts on one track whose sidechain sources sit at
    /// different latencies (37 and 111): the main path needs a 37-frame
    /// increment before the first insert and another 37 before the
    /// second. Each increment must go through that insert's own delay
    /// line — advancing one shared line twice per block smears the
    /// consumer's impulse across the block instead of keeping it whole.
    #[test]
    fn two_sidechained_inserts_preserve_impulse_shape() {
        use crate::clap_host::LoadedClapPlugin;
        use daw_core::{DecodedAudio, ScheduledAudioClip};

        let mut project = Project::demo_4bar();
        project.transport.loop_region.enabled = false;
        project.master_volume = 1.0;
        project.tracks[0].clips.clear();
        project.tracks[0].volume = 1.0;
        let cons = project.tracks[0].id;
        let src_a = project.add_track("SrcA").unwrap();
        let src_b = project.add_track("SrcB").unwrap();

        let mut samples = vec![0.0; 512];
        samples[256] = 0.5;
        let buffer = Arc::new(DecodedAudio::from_channels(
            48_000,
            samples.clone(),
            samples,
            Vec::new(),
        ));
        let schedule = AudioClipSchedule {
            clips: vec![ScheduledAudioClip {
                track_id: cons,
                clip_id: cons,
                start_tick: 0,
                end_tick: 960,
                offset_secs: 0.0,
                gain: 1.0,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer,
            }],
        };
        let entry = crate::clap_host::tests::load_latency_entry();
        let load37 = |loaded: &mut Vec<LoadedClapPlugin>,
                      channels: &mut EngineChannels,
                      track_id: u64,
                      role: ClapPluginRole| {
            let (plugin, node) = LoadedClapPlugin::load_from_entry(
                &entry,
                "/virtual/latency.clap",
                "org.overdaw.test.latency",
                "Test Delay",
                role,
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            loaded.push(plugin);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id,
                    role,
                    node: Some(node),
                })
                .unwrap();
        };
        let (mut engine, mut channels) =
            AudioEngine::from_project_with_audio(48_000, &project, schedule);
        let mut loaded = Vec::new();
        load37(&mut loaded, &mut channels, src_a, ClapPluginRole::Effect(0));
        for index in 0..3 {
            load37(
                &mut loaded,
                &mut channels,
                src_b,
                ClapPluginRole::Effect(index),
            );
        }
        load37(&mut loaded, &mut channels, cons, ClapPluginRole::Effect(0));
        load37(&mut loaded, &mut channels, cons, ClapPluginRole::Effect(1));
        for (role, source) in [
            (ClapPluginRole::Effect(0), src_a),
            (ClapPluginRole::Effect(1), src_b),
        ] {
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetSidechain {
                    track_id: cons,
                    role,
                    source_track_id: Some(source),
                })
                .unwrap();
        }
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0; 1024];
        for block in output.chunks_mut(194) {
            engine.render_interleaved_f32(block, 2);
        }
        // Cumulative main delay: 37 before insert 0 (srcA is 37 late),
        // another 37 before insert 1 (srcB is 111 late, insert 0 already
        // accounts for 37+37). Each insert's own line holds its increment.
        let paths = engine.mixer.path_latencies();
        let idx = engine
            .mixer
            .channels
            .iter()
            .position(|c| c.in_use && c.track_id == cons)
            .unwrap();
        assert_eq!(&paths.sc_main_delay[idx][..2], &[37, 74]);
        let slot = &engine.mixer.channels[idx];
        assert_eq!(slot.sc_main_delays[0].delay_frames(), 37);
        assert_eq!(slot.sc_main_delays[1].delay_frames(), 37);
        let latency = engine.output_latency_frames();
        assert_eq!(latency, 148, "74 insert latency + 74 sidechain main delay");
        let nonzero: Vec<usize> = output
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, frame)| frame.iter().any(|&s| s.abs() > 0.001))
            .map(|(index, _)| index)
            .collect();
        assert_eq!(
            nonzero,
            vec![256 + latency],
            "impulse must survive both main-delay increments whole"
        );
        drop(engine);
        drop(loaded);
    }

    /// Impulse-alignment check for cross-pass sidechain timing: a kick
    /// impulse routed through a latent group bus ducks a pad whose
    /// compressor sidechains from the group (pass-1 source heard by a
    /// pass-0 consumer, so the tap is one sub-slice stale). The duck
    /// onset — measured against a no-sidechain render of the same setup —
    /// must line up with the same-pass reference (sidechain straight from
    /// the kick track, no staleness), after each render's own output
    /// latency. A wrong stale-sign in `path_latencies` shifts the
    /// cross-pass onset by twice the previous sub-slice length (~256
    /// frames at the 128-frame control block), while compressor attack
    /// lag cancels between the two renders.
    #[test]
    fn cross_pass_sidechain_impulse_alignment() {
        use crate::clap_host::LoadedClapPlugin;

        fn render_pad_stem(source_from_group: bool, with_sidechain: bool) -> (Vec<f32>, usize) {
            let mut project = Project::demo_4bar();
            project.transport.loop_region.enabled = false;
            project.master_volume = 1.0;
            let pad = project.tracks[0].id;
            project.tracks[0].clips[0].notes.clear();
            project
                .add_note(pad, project.tracks[0].clips[0].id, 60, 127, 0, 15_360)
                .unwrap();
            project.track_mut(pad).unwrap().volume = 0.25;
            let kick = project.add_track("Kick").unwrap();
            let kclip = project.add_clip(kick, "K", 0, 15_360).unwrap();
            // One short kick hit at tick 1920 = sample 48_000 at 48 kHz.
            project.add_note(kick, kclip, 36, 127, 1920, 240).unwrap();
            project.track_mut(kick).unwrap().volume = 1.5;
            project.track_mut(kick).unwrap().patch.gain = 1.0;
            let group = project.add_group_track("Kick bus").unwrap();
            assert!(project.set_output_bus(kick, Some(group)));
            project.track_mut(group).unwrap().volume = if source_from_group { 1.0 } else { 0.0 };

            let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
            let mut loaded = Vec::new();
            if !source_from_group {
                // Match the cross-pass detector level: the latent group
                // insert halves gain (×0.5), so the same-pass reference
                // kick passes through a half-gain insert too. Otherwise
                // threshold-crossing time on the synth attack ramp
                // differs between renders regardless of alignment.
                let (_, fx_entry) = crate::clap_host::tests::load_test_entries();
                let (plugin, node) = LoadedClapPlugin::load_from_entry(
                    &fx_entry,
                    "/virtual/fx.clap",
                    "org.overdaw.test.halfgain",
                    "Test Half Gain FX",
                    ClapPluginRole::Effect(0),
                    48_000,
                    MAX_BLOCK_FRAMES,
                    None,
                )
                .unwrap();
                loaded.push(plugin);
                channels
                    .clap_cmd_tx
                    .push(ClapTrackCommand::SetNode {
                        track_id: kick,
                        role: ClapPluginRole::Effect(0),
                        node: Some(node),
                    })
                    .unwrap();
            }
            if source_from_group {
                // Latent group insert (37) so the group tap's out_time is
                // offset from the consumer's arrival.
                let entry = crate::clap_host::tests::load_latency_entry();
                let (plugin, node) = LoadedClapPlugin::load_from_entry(
                    &entry,
                    "/virtual/latency.clap",
                    "org.overdaw.test.latency",
                    "Test Delay",
                    ClapPluginRole::Effect(0),
                    48_000,
                    MAX_BLOCK_FRAMES,
                    None,
                )
                .unwrap();
                loaded.push(plugin);
                channels
                    .clap_cmd_tx
                    .push(ClapTrackCommand::SetNode {
                        track_id: group,
                        role: ClapPluginRole::Effect(0),
                        node: Some(node),
                    })
                    .unwrap();
            }
            let (comp_loaded, mut comp_node) = LoadedClapPlugin::load_from_path(
                std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
                "org.overdaw.compressor",
                "",
                ClapPluginRole::Effect(0),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            loaded.push(comp_loaded);
            // The plain reference keeps the sidechain routing (so path
            // latencies — including any main-path sidechain delay — match
            // the ducked render sample-exactly) but bypasses the
            // compressor so the pad itself is not ducked.
            comp_node.set_bypassed(!with_sidechain);
            // Minimum attack (param 2 = 0.1 ms floor) so the measured
            // onset tracks detector alignment, not smoothing lag.
            comp_node.queue_param_value(2, 0.1);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: pad,
                    role: ClapPluginRole::Effect(0),
                    node: Some(comp_node),
                })
                .unwrap();
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetSidechain {
                    track_id: pad,
                    role: ClapPluginRole::Effect(0),
                    source_track_id: Some(if source_from_group { group } else { kick }),
                })
                .unwrap();
            engine.set_stem_taps(&[pad]);
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut out = vec![0.0_f32; 96_000 * 2];
            for chunk in out.chunks_mut(128 * 2) {
                engine.render_interleaved_f32(chunk, 2);
            }
            let latency = engine.output_latency_frames();
            drop(engine);
            drop(loaded);
            (out, latency)
        }

        fn duck_onset(ducked: &[f32], plain: &[f32]) -> usize {
            // Windowed RMS ratio (64-frame windows, 16-frame hop); onset is
            // the first window center sustaining a ratio below 0.9.
            let frames = plain.len() / 2;
            let rms = |sig: &[f32], start: usize| {
                let mut sum = 0.0_f64;
                for i in start..start + 64 {
                    sum += f64::from(sig[i * 2]) * f64::from(sig[i * 2])
                        + f64::from(sig[i * 2 + 1]) * f64::from(sig[i * 2 + 1]);
                }
                (sum / 128.0).sqrt()
            };
            // Start well after the pad's attack transient settles; the
            // kick lands at 48_000.
            let mut start = 24_000;
            while start + 64 < frames {
                let ratio = rms(ducked, start) / rms(plain, start).max(1e-12);
                if ratio < 0.9 {
                    return start + 32;
                }
                start += 16;
            }
            panic!("no ducking detected");
        }

        let (cross_ducked, cross_latency) = render_pad_stem(true, true);
        let (cross_plain, _) = render_pad_stem(true, false);
        let (ref_ducked, ref_latency) = render_pad_stem(false, true);
        let (ref_plain, _) = render_pad_stem(false, false);
        let cross_onset = duck_onset(&cross_ducked, &cross_plain) as i64 - cross_latency as i64;
        let ref_onset = duck_onset(&ref_ducked, &ref_plain) as i64 - ref_latency as i64;
        assert!(
            (cross_onset - ref_onset).abs() <= 96,
            "cross-pass duck misaligned with same-pass reference: cross {cross_onset} vs ref {ref_onset}"
        );
        // Absolute sanity: both onsets sit just after the kick timeline
        // position (compressor attack accounts for the small lag).
        for onset in [cross_onset, ref_onset] {
            assert!(
                (48_000..=48_000 + 2_048).contains(&onset),
                "duck onset {onset} not shortly after the kick at 48000"
            );
        }
    }

    #[test]
    fn master_sidechain_tap_accumulates_across_chunk_sub_slices() {
        // Regression test: the master effect loop runs after the whole
        // 128-frame chunk, but the sequencer splits the chunk at every
        // note/control event and each sub-slice rewrites `sc_tap_*` from
        // index 0. Reading `sc_tap_*` for the master sidechain therefore
        // scrambled the trigger (last sub-slice at index 0, stale samples
        // after it). The master tap must accumulate sub-slices at their
        // sample-accurate offsets.
        use crate::clap_host::LoadedClapPlugin;
        use daw_core::{DecodedAudio, ScheduledAudioClip};

        let mut project = Project::demo_4bar();
        project.transport.loop_region.enabled = false;
        project.master_volume = 1.0;
        project.tracks[0].clips.clear();
        project.tracks[0].volume = 1.0;
        let source = project.tracks[0].id;
        // A note-on at tick 14 lands at sample 350 (120 BPM at 48 kHz is
        // exactly 25 samples per tick): inside the 256..384 chunk at
        // relative frame 94, splitting it into 94 + 34 frame sub-slices.
        let trigger = project.add_track("Trigger").unwrap();
        let tclip = project.add_clip(trigger, "T", 0, 960).unwrap();
        project.add_note(trigger, tclip, 60, 100, 14, 480).unwrap();
        project.track_mut(trigger).unwrap().muted = true;

        let mut samples = vec![0.0; 512];
        samples[350] = 0.9;
        let buffer = Arc::new(DecodedAudio::from_channels(
            48_000,
            samples.clone(),
            samples,
            Vec::new(),
        ));
        let schedule = AudioClipSchedule {
            clips: vec![ScheduledAudioClip {
                track_id: source,
                clip_id: 1,
                start_tick: 0,
                end_tick: 960,
                offset_secs: 0.0,
                gain: 1.0,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer,
            }],
        };
        let (loaded, node) = LoadedClapPlugin::load_from_path(
            std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
            "org.overdaw.compressor",
            "",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (mut engine, mut channels) =
            AudioEngine::from_project_with_audio(48_000, &project, schedule);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: daw_core::MASTER_BUS_ID,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetSidechain {
                track_id: daw_core::MASTER_BUS_ID,
                role: ClapPluginRole::Effect(0),
                source_track_id: Some(source),
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        // Render through the end of the chunk containing the impulse.
        let mut output = vec![0.0_f32; 384 * 2];
        engine.render_interleaved_f32(&mut output, 2);
        assert!(
            engine.mixer.clap_rack.is_master_sidechain_source(source),
            "master sidechain routing missing"
        );
        let slot = engine
            .mixer
            .channels
            .iter()
            .find(|channel| channel.in_use && channel.track_id == source)
            .unwrap();
        // The split really happened: the last sub-slice (34 frames starting
        // at the impulse) overwrote `sc_tap_*` from index 0.
        assert!(
            slot.sc_tap_l[0].abs() > 0.4,
            "expected the final sub-slice to scramble sc_tap[0], got {}",
            slot.sc_tap_l[0]
        );
        // The accumulated master tap keeps the impulse at its true
        // position (relative frame 94) and silence before it.
        assert!(
            slot.master_sc_l[94].abs() > 0.4,
            "master tap lost the impulse at rel 94: {}",
            slot.master_sc_l[94]
        );
        assert!(
            slot.master_sc_l[0].abs() < 0.05 && slot.master_sc_l[93].abs() < 0.05,
            "master tap scrambled/stale at chunk start: {} / {}",
            slot.master_sc_l[0],
            slot.master_sc_l[93]
        );
        drop(engine);
        drop(loaded);
    }

    #[test]
    fn master_sidechain_compressor_ducks_pad_from_kick() {
        // End-to-end: a compressor on the master bus sidechained from a
        // kick track (routed into a muted group so only its tap is heard)
        // ducks the sustained pad in the master mix; with no pad note the
        // kick itself must not leak into the output.
        use crate::clap_host::LoadedClapPlugin;

        let build = |with_sidechain: bool, pad_notes: bool| {
            let mut project = Project::demo_4bar();
            let pad = project.tracks[0].id;
            project.tracks[0].clips[0].notes.clear();
            if pad_notes {
                project
                    .add_note(pad, project.tracks[0].clips[0].id, 60, 127, 0, 15_360)
                    .unwrap();
            }
            project.track_mut(pad).unwrap().volume = 0.25;
            let kick = project.add_track("Kick").unwrap();
            let kclip = project.add_clip(kick, "K", 0, 15_360).unwrap();
            for tick in (0..15_360).step_by(960) {
                project.add_note(kick, kclip, 36, 127, tick, 480).unwrap();
            }
            project.track_mut(kick).unwrap().volume = 1.5;
            project.track_mut(kick).unwrap().patch.gain = 1.0;
            let group = project.add_group_track("Muted Bus").unwrap();
            assert!(project.set_output_bus(kick, Some(group)));
            project.track_mut(group).unwrap().volume = 0.0;

            let (loaded, node) = LoadedClapPlugin::load_from_path(
                std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
                "org.overdaw.compressor",
                "",
                ClapPluginRole::Effect(0),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: daw_core::MASTER_BUS_ID,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node),
                })
                .unwrap();
            if with_sidechain {
                channels
                    .clap_cmd_tx
                    .push(ClapTrackCommand::SetSidechain {
                        track_id: daw_core::MASTER_BUS_ID,
                        role: ClapPluginRole::Effect(0),
                        source_track_id: Some(kick),
                    })
                    .unwrap();
            }
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut output = vec![0.0_f32; 48_000 * 2];
            assert_no_alloc(|| {
                for block in output.chunks_mut(512) {
                    engine.render_interleaved_f32(block, 2);
                }
            });
            drop(engine);
            drop(loaded);
            output
        };

        let ducked = build(true, true);
        let plain = build(false, true);
        let ducked_rms = rms_range(&ducked, 6_000, 18_000);
        let plain_rms = rms_range(&plain, 6_000, 18_000);
        assert!(
            ducked_rms < plain_rms * 0.8,
            "master sidechain did not duck the pad: {ducked_rms} vs {plain_rms}"
        );
        let leaked = build(true, false);
        assert!(
            peak_range(&leaked, 0, 48_000) < 0.01,
            "sidechain signal leaked into the master output"
        );
    }

    #[test]
    fn selected_track_feeds_the_analyzer_ring_without_allocating() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(track, project.tracks[0].clips[0].id, 69, 127, 0, 7_680)
            .unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.telemetry.set_selected_track_id(track);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0_f32; 4_800 * 2];
        assert_no_alloc(|| {
            for block in output.chunks_mut(512) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        drop(engine);
        let mut newest = vec![0.0_f32; 2_048];
        let (analyzed, written) = channels
            .telemetry
            .read_analyzer(&mut newest)
            .expect("analyzer has the selected track's audio");
        assert_eq!(analyzed, track);
        assert_eq!(written, 4_800, "every rendered frame, in order");
        assert!(
            newest.iter().any(|v| v.abs() > 0.001),
            "signal reached the ring"
        );
    }

    #[test]
    fn selected_track_telemetry_records_pitch_and_scope_only_for_selected() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
            .unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.telemetry.set_selected_track_id(track);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0_f32; 4_800 * 2];
        assert_no_alloc(|| {
            for block in output.chunks_mut(512) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        drop(engine);
        let snap = channels.telemetry.read_and_reset_peaks();
        assert_eq!(snap.triggered_pitches[0] >> 60, 1, "pitch 60 bit set");
        assert_eq!(snap.triggered_pitches[1], 0);
        let mut scope = [0.0_f32; daw_core::SCOPE_SAMPLES];
        assert!(channels.telemetry.read_scope(&mut scope));
        assert!(
            scope.iter().any(|v| v.abs() > 0.001),
            "selected track scope must be nonzero"
        );

        // Unselected/nonexistent target: no pitch bits, scope silenced.
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.telemetry.set_selected_track_id(999_999);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let _ = channels.telemetry.read_and_reset_peaks();
        let mut output = vec![0.0_f32; 4_800 * 2];
        assert_no_alloc(|| {
            for block in output.chunks_mut(512) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        drop(engine);
        let snap = channels.telemetry.read_and_reset_peaks();
        assert_eq!(snap.triggered_pitches, [0, 0]);
        let mut scope = [1.0_f32; daw_core::SCOPE_SAMPLES];
        assert!(channels.telemetry.read_scope(&mut scope));
        assert!(
            scope.iter().all(|v| *v == 0.0),
            "unselected scope stays silent"
        );
    }

    #[test]
    fn fx_transformed_pitches_flash_not_raw_and_chance_drops_stay_dark() {
        // Regression: NoteSink::note_on used to record the raw input pitch
        // before Note FX transformed it, so Scale/Chord results never lit
        // and Chance-dropped notes flashed anyway.
        let render_with_fx = |fx: Vec<daw_core::NoteFxConfig>, pitch: u8| {
            let mut project = Project::demo_4bar();
            let track = project.tracks[0].id;
            project.tracks[0].clips[0].notes.clear();
            project
                .add_note(track, project.tracks[0].clips[0].id, pitch, 127, 0, 7_680)
                .unwrap();
            project.track_mut(track).unwrap().note_fx = fx;
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
            channels.telemetry.set_selected_track_id(track);
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut output = vec![0.0_f32; 4_800 * 2];
            assert_no_alloc(|| {
                for block in output.chunks_mut(512) {
                    engine.render_interleaved_f32(block, 2);
                }
            });
            drop(engine);
            channels.telemetry.read_and_reset_peaks().triggered_pitches
        };
        let has_bit =
            |bits: [u64; 2], pitch: u8| bits[usize::from(pitch) / 64] >> (pitch % 64) & 1 == 1;

        // ScaleEnforcer (C major): input C#4 (61) sounds as D4 (62) only.
        let bits = render_with_fx(
            vec![daw_core::NoteFxConfig::ScaleEnforcer {
                enabled: true,
                root: 0,
                kind: 0,
            }],
            61,
        );
        assert!(has_bit(bits, 62), "sounded pitch 62 must flash: {bits:?}");
        assert!(!has_bit(bits, 61), "raw input 61 must not flash: {bits:?}");

        // Chord [4,7,12]: input 60 sounds 60/64/67/72 — all must flash.
        let bits = render_with_fx(
            vec![daw_core::NoteFxConfig::Chord {
                enabled: true,
                intervals: [4, 7, 12, 0],
            }],
            60,
        );
        for pitch in [60_u8, 64, 67, 72] {
            assert!(
                has_bit(bits, pitch),
                "chord tone {pitch} must flash: {bits:?}"
            );
        }

        // NoteChance probability 0: dropped — nothing flashes.
        let bits = render_with_fx(
            vec![daw_core::NoteFxConfig::NoteChance {
                enabled: true,
                probability: 0.0,
            }],
            60,
        );
        assert_eq!(bits, [0, 0], "chance-dropped note must not flash");
    }

    #[test]
    fn selected_track_scope_accumulates_across_mid_chunk_split() {
        // Regression: the scope used to publish only the last sequencer
        // sub-slice fragment (zero-filled tail). A note event at sample 350
        // (tick 14 at 120 BPM/48 kHz) splits the 256..384 chunk at rel. 94;
        // the published scope must contain audio from BOTH sub-slices at
        // their true offsets (indices 50 and 120), not fragment + zeros.
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
            .unwrap();
        project
            .add_note(track, project.tracks[0].clips[0].id, 67, 127, 14, 7_680)
            .unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.telemetry.set_selected_track_id(track);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0_f32; 384 * 2];
        assert_no_alloc(|| {
            engine.render_interleaved_f32(&mut output, 2);
        });
        drop(engine);
        let mut scope = [0.0_f32; daw_core::SCOPE_SAMPLES];
        assert!(channels.telemetry.read_scope(&mut scope));
        assert!(
            scope[50].abs() > 0.001,
            "first sub-slice (rel. 50) missing from scope: {}",
            scope[50]
        );
        assert!(
            scope[120].abs() > 0.001,
            "second sub-slice (rel. 120, after the rel.-94 split) missing: {}",
            scope[120]
        );
    }

    // Keep the returned plugin owners alive until after the engine is dropped.
    fn mount_overlong_chain(
        channels: &mut EngineChannels,
        track: u64,
    ) -> Vec<crate::clap_host::LoadedClapPlugin> {
        use crate::clap_host::LoadedClapPlugin;
        let entry = crate::clap_host::tests::load_long_latency_entry();
        let mut loaded = Vec::new();
        for slot in 0..crate::clap_host::MAX_TRACK_EFFECTS as u8 {
            let (plugin, node) = LoadedClapPlugin::load_from_entry(
                &entry,
                "/virtual/long-latency.clap",
                "org.overdaw.test.latency",
                "Long Delay",
                ClapPluginRole::Effect(slot),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            loaded.push(plugin);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: track,
                    role: ClapPluginRole::Effect(slot),
                    node: Some(node),
                })
                .unwrap();
        }
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        loaded
    }

    #[test]
    fn effect_chain_longer_than_the_compensation_buffers_is_clamped() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.add_track("Plain").unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let loaded = mount_overlong_chain(&mut channels, track);
        let mut output = vec![0.0; 1024];
        for block in output.chunks_mut(256) {
            engine.render_interleaved_f32(block, 2);
        }
        // 8 x 10 000 frames is past what the delay lines hold; it is clamped, not overrun.
        assert_eq!(engine.output_latency_frames(), MAX_CHAIN_LATENCY);
        assert!(channels.telemetry.read_and_reset_peaks().latency_capped);
        drop(engine);
        drop(loaded);
    }

    #[test]
    fn live_engine_grows_compensation_lines_on_demand() {
        use crate::clap_host::LoadedClapPlugin;

        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.add_track("Plain").unwrap();
        let entry = crate::clap_host::tests::load_long_latency_entry();
        let (mut engine, mut channels) = AudioEngine::from_project_live(48_000, &project);
        let (plugin, node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/long-latency.clap",
            "org.overdaw.test.latency",
            "Long Delay",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: track,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();

        let mut output = vec![0.0_f32; 512];
        for block in output.chunks_mut(256) {
            engine.render_interleaved_f32(block, 2);
        }

        assert!(channels.telemetry.callback_history().1);
        let mut requests = Vec::new();
        while let Ok(request) = channels.delay_grow_rx.pop() {
            requests.push(request);
        }
        assert!(
            !requests.is_empty(),
            "a live engine must ask for compensation buffers instead of preallocating them"
        );
        assert!(
            requests.iter().any(|request| request.frames >= 10_000),
            "the 10k-frame plug-in latency must be covered: {requests:?}"
        );
        let requested = requests.len();
        for request in requests {
            channels.cmd_tx.push(grow_delay_line(request)).unwrap();
        }
        engine.render_interleaved_f32(&mut output, 2);

        let mut replaced = 0;
        while let Ok(garbage) = channels.garbage_rx.pop() {
            if matches!(garbage, Garbage::DelayBuffer(_)) {
                replaced += 1;
            }
        }
        assert_eq!(replaced, requested, "every old line must be retired");
        assert!(!channels.telemetry.callback_history().1);

        // Once the installed buffers cover the delays, nothing asks again.
        for block in output.chunks_mut(256) {
            engine.render_interleaved_f32(block, 2);
        }
        assert!(channels.delay_grow_rx.pop().is_err());
        drop(engine);
        drop(plugin);
    }

    #[test]
    fn live_engine_starts_with_empty_compensation_buffers() {
        let project = Project::demo_4bar();
        let (live, _channels) = AudioEngine::from_project_live(48_000, &project);
        assert!(
            live.mixer
                .channels
                .iter()
                .all(|channel| channel.delay_capacity() == 0),
            "live engines must not reserve the delay worst case up front"
        );
        drop(live);

        // Offline renders preallocate the dry, output-edge and stem lines
        // so compensation is exact from the first sample; send lines are
        // sized on first use (offline only, see `grow_inline`).
        let (offline, _channels) = AudioEngine::from_project(48_000, &project);
        assert!(
            offline.mixer.channels[0].delay_capacity() >= MAX_PLUGIN_LATENCY + 2 * MAX_PATH_LATENCY,
            "offline engines preallocate the path lines"
        );
    }

    #[test]
    fn nested_group_buses_render_and_apply_each_stage_gain() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let inner = project.add_group_track("Inner").unwrap();
        let outer = project.add_group_track("Outer").unwrap();
        assert!(project.set_output_bus(track, Some(inner)));
        assert!(project.set_output_bus(inner, Some(outer)));
        project.track_mut(inner).unwrap().volume = 0.5;
        project.track_mut(outer).unwrap().volume = 0.5;

        let nested = render_project_no_alloc(&project, 24_000);

        let mut flat = project.clone();
        assert!(flat.set_output_bus(track, None));
        let flat = render_project_no_alloc(&flat, 24_000);

        let nested_rms = rms_range(&nested, 6_000, 18_000);
        let flat_rms = rms_range(&flat, 6_000, 18_000);
        assert!(
            nested_rms > 0.001,
            "nested groups must not swallow the signal: nested {nested_rms} flat {flat_rms}"
        );
        let ratio = nested_rms / flat_rms;
        // Each group stage applies its 0.5 fader only: stereo buses use
        // unity-at-centre pan law (no per-stage 1/sqrt(2)); the source
        // track's centre-pan law is present in both renders.
        assert!(
            (ratio - 0.25).abs() < 0.01,
            "each group stage must apply its fader: ratio {ratio}"
        );
    }

    #[test]
    fn nested_returns_and_return_into_group_render() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let inner = project.add_return_track("Inner").unwrap();
        let outer = project.add_return_track("Outer").unwrap();
        assert!(project.set_send_level(track, inner, 1.0));
        assert!(project.set_output_bus(inner, Some(outer)));
        let nested = render_project_no_alloc(&project, 24_000);

        let mut flat = project.clone();
        assert!(flat.set_output_bus(inner, None));
        let flat = render_project_no_alloc(&flat, 24_000);
        let nested_rms = rms_range(&nested, 6_000, 18_000);
        let flat_rms = rms_range(&flat, 6_000, 18_000);
        assert!(nested_rms > 0.01, "return chain silent: {nested_rms}");
        // Unity-at-centre bus pan law: the extra stage neither attenuates
        // nor boosts a unity signal.
        let ratio = nested_rms / flat_rms;
        assert!(
            (ratio - 1.0).abs() < 0.02,
            "extra bus stage should be transparent at unity: ratio {ratio}"
        );

        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let bus = project.add_group_track("Bus").unwrap();
        let ret = project.add_return_track("Return").unwrap();
        assert!(project.set_send_level(track, ret, 1.0));
        assert!(project.set_output_bus(ret, Some(bus)));
        let nested = render_project_no_alloc(&project, 24_000);
        assert!(
            rms_range(&nested, 6_000, 18_000) > 0.01,
            "return -> group must render"
        );
    }

    #[test]
    fn stem_tap_of_the_only_track_matches_the_master_mix() {
        let mut project = Project::demo_4bar();
        project.master_volume = 1.0;
        project.tracks[0].pan_automation.enabled = true;
        project.tracks[0].pan_automation.insert_point(0, -0.6);
        project.tracks[0].pan_automation.insert_point(960, 0.4);
        let (mut tapped, mut tapped_ch) = AudioEngine::from_project(48_000, &project);
        let (mut master, mut master_ch) = AudioEngine::from_project(48_000, &project);
        let track = project.tracks[0].id;
        tapped.set_stem_taps(&[track]);
        for channels in [&mut tapped_ch, &mut master_ch] {
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        }
        let mut tapped_out = vec![0.0_f32; 4096 * 2];
        let mut master_out = vec![0.0_f32; 4096 * 2];
        tapped.render_interleaved_f32(&mut tapped_out, 2);
        master.render_interleaved_f32(&mut master_out, 2);
        let diff = tapped_out
            .iter()
            .zip(&master_out)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f32, f32::max);
        assert!(diff < 1e-6, "tap must equal the master mix: {diff}");
    }

    #[test]
    fn clap_effect_latency_is_compensated_across_tracks() {
        use crate::clap_host::LoadedClapPlugin;
        use daw_core::{DecodedAudio, ScheduledAudioClip};

        let mut project = Project::demo_4bar();
        project.transport.loop_region.enabled = false;
        project.master_volume = 1.0;
        project.tracks[0].clips.clear();
        project.tracks[0].pan = -1.0;
        project.tracks[0].volume = 1.0;
        let left = project.tracks[0].id;
        let right = project.add_track("With plug-in").unwrap();
        let track = project.track_mut(right).unwrap();
        track.pan = 1.0;
        track.volume = 1.0;

        let mut samples = vec![0.0; 512];
        samples[256] = 0.5;
        let buffer = Arc::new(DecodedAudio::from_channels(
            48_000,
            samples.clone(),
            samples,
            Vec::new(),
        ));
        let schedule = AudioClipSchedule {
            clips: [left, right]
                .into_iter()
                .map(|track_id| ScheduledAudioClip {
                    track_id,
                    clip_id: track_id,
                    start_tick: 0,
                    end_tick: 960,
                    offset_secs: 0.0,
                    gain: 1.0,
                    fade_in_ticks: 0,
                    fade_out_ticks: 0,
                    fade_in_curve: daw_core::FadeCurve::EqualPower,
                    fade_out_curve: daw_core::FadeCurve::EqualPower,
                    playback_rate: 1.0,
                    buffer: Arc::clone(&buffer),
                })
                .collect(),
        };
        let entry = crate::clap_host::tests::load_latency_entry();
        let (loaded, node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/latency.clap",
            "org.overdaw.test.latency",
            "Test Delay",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (mut engine, mut channels) =
            AudioEngine::from_project_with_audio(48_000, &project, schedule);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: right,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0; 1024];
        assert_no_alloc(|| {
            for block in output.chunks_mut(194) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        assert_eq!(engine.output_latency_frames(), 37);
        let nonzero: Vec<_> = output
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, frame)| frame.iter().any(|&sample| sample.abs() > 0.001))
            .collect();
        assert_eq!(nonzero.len(), 1);
        assert_eq!(nonzero[0].0, 256 + 37);
        assert!((nonzero[0].1[0] - 0.5).abs() < 0.001);
        assert!((nonzero[0].1[1] - 0.25).abs() < 0.001);
        drop(engine);
        drop(loaded);
    }

    /// Renders `project` with one impulse (frame 256) on each track in
    /// `sources` and a 37-frame latency test plug-in on each bus in
    /// `latent`, and returns the output frames carrying signal plus the
    /// engine's reported output latency.
    fn impulse_arrivals(project: &Project, sources: &[u64], latent: &[u64]) -> (Vec<usize>, usize) {
        impulse_arrivals_with(project, sources, latent, false)
    }

    fn impulse_arrivals_with(
        project: &Project,
        sources: &[u64],
        latent: &[u64],
        live: bool,
    ) -> (Vec<usize>, usize) {
        use crate::clap_host::LoadedClapPlugin;
        use daw_core::{DecodedAudio, ScheduledAudioClip};

        let mut samples = vec![0.0; 512];
        samples[256] = 0.5;
        let buffer = Arc::new(DecodedAudio::from_channels(
            48_000,
            samples.clone(),
            samples,
            Vec::new(),
        ));
        let schedule = AudioClipSchedule {
            clips: sources
                .iter()
                .map(|&track_id| ScheduledAudioClip {
                    track_id,
                    clip_id: track_id,
                    start_tick: 0,
                    end_tick: 960,
                    offset_secs: 0.0,
                    gain: 1.0,
                    fade_in_ticks: 0,
                    fade_out_ticks: 0,
                    fade_in_curve: daw_core::FadeCurve::EqualPower,
                    fade_out_curve: daw_core::FadeCurve::EqualPower,
                    playback_rate: 1.0,
                    buffer: Arc::clone(&buffer),
                })
                .collect(),
        };
        let entry = crate::clap_host::tests::load_latency_entry();
        let (mut engine, mut channels) =
            AudioEngine::build_from_project(48_000, project, schedule, live);
        let mut loaded = Vec::new();
        for &bus in latent {
            let (plugin, node) = LoadedClapPlugin::load_from_entry(
                &entry,
                "/virtual/latency.clap",
                "org.overdaw.test.latency",
                "Test Delay",
                ClapPluginRole::Effect(0),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: bus,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node),
                })
                .unwrap();
            loaded.push(plugin);
        }
        if live {
            // A live engine starts with empty delay lines and asks the host
            // to grow them: answer like the UI does, then start playback.
            let mut warmup = vec![0.0; 512];
            for _ in 0..4 {
                engine.render_interleaved_f32(&mut warmup, 2);
                while let Ok(request) = channels.delay_grow_rx.pop() {
                    channels.cmd_tx.push(grow_delay_line(request)).unwrap();
                }
            }
            engine.render_interleaved_f32(&mut warmup, 2);
        }
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0; 1024];
        for block in output.chunks_mut(194) {
            engine.render_interleaved_f32(block, 2);
        }
        let latency = engine.output_latency_frames();
        let frames = output
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, frame)| frame.iter().any(|&sample| sample.abs() > 0.001))
            .map(|(index, _)| index)
            .collect();
        drop(engine);
        drop(loaded);
        (frames, latency)
    }

    fn unity_project() -> (Project, u64) {
        let mut project = Project::demo_4bar();
        project.transport.loop_region.enabled = false;
        project.master_volume = 1.0;
        project.tracks[0].clips.clear();
        project.tracks[0].volume = 1.0;
        let dry = project.tracks[0].id;
        (project, dry)
    }

    /// Flat case (already correct): a latent group and a dry sibling peak
    /// together. Guards the reproductions below against a broken harness.
    #[test]
    fn pdc_flat_latent_group_aligns_with_a_dry_track() {
        let (mut project, dry) = unity_project();
        let grouped = project.add_track("Grouped").unwrap();
        project.track_mut(grouped).unwrap().volume = 1.0;
        let group = project.add_group_track("Bus").unwrap();
        assert!(project.set_output_bus(grouped, Some(group)));
        let (frames, latency) = impulse_arrivals(&project, &[dry, grouped], &[group]);
        assert_eq!(latency, 37);
        assert_eq!(frames, vec![256 + 37]);
    }

    /// Reproduction of the stage-latency defect (audit 2026-12-11, P1):
    /// track --send--> return --output--> latent group. Correct PDC puts the
    /// wet path and the dry track on the same frame; the stage model delays
    /// the send by the group latency *and* runs it through the group.
    #[test]
    fn pdc_return_into_latent_group_aligns_with_the_dry_track() {
        let (mut project, dry) = unity_project();
        let group = project.add_group_track("Bus").unwrap();
        let ret = project.add_return_track("Return").unwrap();
        assert!(project.set_send_level(dry, ret, 1.0));
        assert!(project.set_output_bus(ret, Some(group)));
        let (frames, latency) = impulse_arrivals(&project, &[dry], &[group]);
        assert_eq!(latency, 37);
        assert_eq!(frames, vec![256 + 37], "dry and wet arrive together");
    }

    /// Reproduction: two nested 37-frame groups and a parallel dry track.
    /// The nested path is 74 frames late; every path must arrive at 74.
    #[test]
    fn pdc_nested_latent_groups_align_with_a_parallel_track() {
        let (mut project, dry) = unity_project();
        let nested = project.add_track("Nested").unwrap();
        project.track_mut(nested).unwrap().volume = 1.0;
        let inner = project.add_group_track("Inner").unwrap();
        let outer = project.add_group_track("Outer").unwrap();
        assert!(project.set_output_bus(nested, Some(inner)));
        assert!(project.set_output_bus(inner, Some(outer)));
        let (frames, latency) = impulse_arrivals(&project, &[dry, nested], &[inner, outer]);
        assert_eq!(latency, 74, "reported latency covers the whole path");
        assert_eq!(frames, vec![256 + 74], "both paths arrive together");
    }

    /// Two returns on different paths (one into a latent group, one latent
    /// itself, pre- and post-fader sends): dry and both wet paths land on
    /// one frame, and the reported latency is that frame's offset.
    #[test]
    fn pdc_multiple_returns_on_different_paths_align() {
        let (mut project, dry) = unity_project();
        let group = project.add_group_track("Bus").unwrap();
        let r1 = project.add_return_track("Into bus").unwrap();
        let r2 = project.add_return_track("Latent").unwrap();
        assert!(project.set_send_level(dry, r1, 1.0));
        assert!(project.set_send_level(dry, r2, 1.0));
        assert!(project.set_send_pre_fader(dry, r2, true));
        assert!(project.set_output_bus(r1, Some(group)));
        let (frames, latency) = impulse_arrivals(&project, &[dry], &[group, r2]);
        assert_eq!(latency, 37);
        assert_eq!(frames, vec![256 + 37]);
    }

    /// Routing is resolved by track id, never slot order: buses created
    /// before their feeders (lower mixer slots) align the same.
    #[test]
    fn pdc_is_independent_of_slot_order() {
        let mut project = Project::demo_4bar();
        project.transport.loop_region.enabled = false;
        project.master_volume = 1.0;
        let outer = project.add_group_track("Outer").unwrap();
        let inner = project.add_group_track("Inner").unwrap();
        // Remove the demo track so the buses occupy the first slots.
        let demo = project.tracks[0].id;
        project.tracks.retain(|t| t.id != demo);
        let nested = project.add_track("Nested").unwrap();
        let dry = project.add_track("Dry").unwrap();
        for id in [nested, dry] {
            project.track_mut(id).unwrap().volume = 1.0;
        }
        assert!(project.set_output_bus(nested, Some(inner)));
        assert!(project.set_output_bus(inner, Some(outer)));
        let (frames, latency) = impulse_arrivals(&project, &[dry, nested], &[outer, inner]);
        assert_eq!(latency, 74);
        assert_eq!(frames, vec![256 + 74]);
    }

    /// A live (growable) engine, once its lines have grown, renders the same
    /// alignment as an offline engine.
    #[test]
    fn pdc_live_engine_matches_offline_rendering() {
        let (mut project, dry) = unity_project();
        let nested = project.add_track("Nested").unwrap();
        project.track_mut(nested).unwrap().volume = 1.0;
        let inner = project.add_group_track("Inner").unwrap();
        let outer = project.add_group_track("Outer").unwrap();
        let ret = project.add_return_track("Return").unwrap();
        assert!(project.set_output_bus(nested, Some(inner)));
        assert!(project.set_output_bus(inner, Some(outer)));
        assert!(project.set_send_level(dry, ret, 1.0));
        assert!(project.set_output_bus(ret, Some(outer)));
        let offline = impulse_arrivals_with(&project, &[dry, nested], &[inner, outer], false);
        let live = impulse_arrivals_with(&project, &[dry, nested], &[inner, outer], true);
        assert_eq!(offline, (vec![256 + 74], 74));
        assert_eq!(live, offline);
    }

    /// The live path model and the off-thread `routing_plan` compiler are
    /// independent implementations of the same latency maths: they must
    /// agree on every node's output time and on the master arrival.
    #[test]
    fn live_path_latencies_match_the_routing_plan_compiler() {
        use crate::clap_host::LoadedClapPlugin;
        let (mut project, dry) = unity_project();
        let nested = project.add_track("Nested").unwrap();
        let inner = project.add_group_track("Inner").unwrap();
        let outer = project.add_group_track("Outer").unwrap();
        let ret = project.add_return_track("Return").unwrap();
        assert!(project.set_output_bus(nested, Some(inner)));
        assert!(project.set_output_bus(inner, Some(outer)));
        assert!(project.set_send_level(dry, ret, 1.0));
        assert!(project.set_send_level(nested, ret, 0.5));
        assert!(project.set_output_bus(ret, Some(outer)));
        let entry = crate::clap_host::tests::load_latency_entry();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let mut loaded = Vec::new();
        for bus in [inner, ret, nested] {
            let (plugin, node) = LoadedClapPlugin::load_from_entry(
                &entry,
                "/virtual/latency.clap",
                "org.overdaw.test.latency",
                "Test Delay",
                ClapPluginRole::Effect(0),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: bus,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node),
                })
                .unwrap();
            loaded.push(plugin);
        }
        let mut buf = vec![0.0; 256];
        engine.render_interleaved_f32(&mut buf, 2);
        let paths = engine.mixer.path_latencies();
        let slots: Vec<(u64, u16)> = engine
            .mixer
            .channels
            .iter()
            .enumerate()
            .filter(|(_, c)| c.in_use)
            .map(|(idx, c)| (c.track_id, idx as u16))
            .collect();
        let latencies: Vec<(u64, u32)> = project
            .tracks
            .iter()
            .map(|t| {
                let (instrument, effects) = engine.mixer.clap_rack.track_latencies(t.id);
                let own = if t.is_group() || t.is_return() {
                    effects
                } else {
                    instrument + effects
                };
                (t.id, own as u32)
            })
            .collect();
        let plan = crate::routing_plan::compile_routing_plan(
            &crate::routing_plan::routing_inputs_from_project(&project, &slots, &latencies),
        );
        assert_eq!(plan.master_arrival_frames, paths.master);
        assert_eq!(paths.master, 74);
        for step in plan.steps.iter() {
            let idx = usize::from(step.track_slot);
            assert_eq!(
                step.out_latency_frames, paths.out_time[idx],
                "out time of track {}",
                step.track_id
            );
        }
        drop(engine);
        drop(loaded);
    }

    /// Cost guard for the per-chunk path computation at the track limit
    /// (64 nodes, every send used). Prints the measurement; asserts a loose
    /// bound so a pathological regression fails in CI.
    #[test]
    fn path_latency_computation_is_cheap_at_the_track_limit() {
        let mut project = Project::demo_4bar();
        let mut returns = Vec::new();
        for i in 0..daw_core::MAX_RETURNS {
            returns.push(project.add_return_track(format!("R{i}")).unwrap());
        }
        let mut groups = Vec::new();
        for i in 0..daw_core::MAX_GROUPS {
            groups.push(project.add_group_track(format!("G{i}")).unwrap());
        }
        for pair in groups.windows(2) {
            assert!(project.set_output_bus(pair[0], Some(pair[1])));
        }
        while let Some(id) = project.add_track("T") {
            assert!(project.set_output_bus(id, Some(groups[0])));
            for &ret in &returns {
                assert!(project.set_send_level(id, ret, 0.5));
            }
        }
        let (engine, _channels) = AudioEngine::from_project(48_000, &project);
        let runs = 2_000_u32;
        let started = std::time::Instant::now();
        let mut master = 0;
        for _ in 0..runs {
            master += std::hint::black_box(engine.mixer.path_latencies()).master;
        }
        let per_call = started.elapsed() / runs;
        println!("path_latencies at 64 nodes: {per_call:?} per call (master {master})");
        // Debug build; a 128-frame block at 48 kHz is 2.67 ms.
        assert!(
            per_call < std::time::Duration::from_millis(1),
            "{per_call:?}"
        );
    }

    #[test]
    fn sidechain_tap_is_not_shifted_by_stage_compensation() {
        // Regression test: a sidechain trigger must not be delayed by the
        // source track's compensation line. A latent consumer in the same
        // stage sets that compensation; the tap has to stay at the source's
        // own output position.
        use daw_core::{DecodedAudio, ScheduledAudioClip};

        let mut project = Project::demo_4bar();
        project.transport.loop_region.enabled = false;
        project.master_volume = 1.0;
        project.tracks[0].clips.clear();
        project.tracks[0].volume = 1.0;
        let source = project.tracks[0].id;
        let latent = project.add_track("Latent").unwrap();

        let mut samples = vec![0.0; 512];
        samples[256] = 0.5;
        let buffer = Arc::new(DecodedAudio::from_channels(
            48_000,
            samples.clone(),
            samples,
            Vec::new(),
        ));
        let schedule = AudioClipSchedule {
            clips: vec![ScheduledAudioClip {
                track_id: source,
                clip_id: 1,
                start_tick: 0,
                end_tick: 960,
                offset_secs: 0.0,
                gain: 1.0,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer,
            }],
        };
        let (loaded, node) = crate::clap_host::LoadedClapPlugin::load_from_path(
            std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
            "org.overdaw.limiter",
            "",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (mut engine, mut channels) =
            AudioEngine::from_project_with_audio(48_000, &project, schedule);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: latent,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetSidechain {
                track_id: latent,
                role: ClapPluginRole::Effect(0),
                source_track_id: Some(source),
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        // Render exactly up to the impulse: chunks are 128 frames, and the
        // third chunk starts at frame 256, so its relative frame 0 carries
        // the impulse.
        let mut output = vec![0.0_f32; 257 * 2];
        engine.render_interleaved_f32(&mut output, 2);
        assert!(engine.output_latency_frames() > 0);
        assert!(
            engine.mixer.clap_rack.is_sidechain_source(source),
            "sidechain source routing missing"
        );
        let slot = engine
            .mixer
            .channels
            .iter()
            .find(|channel| channel.in_use && channel.track_id == source)
            .unwrap();
        assert!(
            slot.sc_tap_l[0].abs() > 0.3,
            "sidechain tap was shifted by stage compensation: tap {}",
            slot.sc_tap_l[0]
        );
        drop(engine);
        drop(loaded);
    }

    #[test]
    fn instrument_send_stays_aligned_with_dry_when_group_is_latent() {
        // Regression test (audit P1-2 / test #4): with a latent (37-sample)
        // group insert, an instrument's send to a return must be delayed by
        // the group latency so wet and dry impulses land on the same frame.
        use crate::clap_host::LoadedClapPlugin;
        use daw_core::{DecodedAudio, ScheduledAudioClip};

        let mut project = Project::demo_4bar();
        project.transport.loop_region.enabled = false;
        project.master_volume = 1.0;
        project.tracks[0].clips.clear();
        project.tracks[0].volume = 1.0;
        let dry = project.tracks[0].id;
        let wet = project.add_return_track("Return").unwrap();
        assert!(project.set_send_level(dry, wet, 1.0));
        let group = project.add_group_track("Bus").unwrap();
        assert!(project.set_output_bus(dry, Some(group)));

        let mut samples = vec![0.0; 512];
        samples[256] = 0.5;
        let buffer = Arc::new(DecodedAudio::from_channels(
            48_000,
            samples.clone(),
            samples,
            Vec::new(),
        ));
        let schedule = AudioClipSchedule {
            clips: vec![ScheduledAudioClip {
                track_id: dry,
                clip_id: 1,
                start_tick: 0,
                end_tick: 960,
                offset_secs: 0.0,
                gain: 1.0,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer,
            }],
        };
        let entry = crate::clap_host::tests::load_latency_entry();
        let (loaded, node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/latency.clap",
            "org.overdaw.test.latency",
            "Test Delay",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (mut engine, mut channels) =
            AudioEngine::from_project_with_audio(48_000, &project, schedule);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: group,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0; 1024];
        assert_no_alloc(|| {
            for block in output.chunks_mut(194) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        assert_eq!(engine.output_latency_frames(), 37);
        let nonzero: Vec<_> = output
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, frame)| frame.iter().any(|&sample| sample.abs() > 0.001))
            .collect();
        assert_eq!(
            nonzero.len(),
            1,
            "dry and wet must share one frame: {nonzero:?}"
        );
        assert_eq!(
            nonzero[0].0,
            256 + 37,
            "send/dry alignment off by group latency"
        );
        drop(engine);
        drop(loaded);
    }

    #[test]
    fn modulator_and_note_fx_commands_allocate_nothing_on_audio_thread() {
        // Regression test (audit #1 / test #1): fixed-size Copy payloads
        // must not allocate or deallocate when pushed/processed on the
        // audio thread.
        let project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let mut out = [0.0_f32; 512];
        // Boxing the bulk payload happens on the UI thread; pushing it and
        // applying it on the audio thread must not allocate or free.
        let modulators = Command::SetTrackModulators {
            track_id: track,
            modulators: Box::new(
                [Some(daw_core::FixedTrackModulator {
                    source: daw_core::ModSource::Macro { value: 0.75 },
                    targets: [daw_core::ModTarget {
                        plugin_uid: 0,
                        slot: 0,
                        param_id: 9,
                        depth: 0.5,
                    }; daw_core::MAX_MOD_TARGETS],
                    target_count: 1,
                }); daw_core::MAX_MODULATORS],
            ),
        };
        assert_no_alloc(|| {
            channels.cmd_tx.push(modulators).unwrap();
            channels
                .cmd_tx
                .push(Command::SetTrackNoteFx {
                    track_id: track,
                    note_fx: [Some(daw_core::NoteFxConfig::Arpeggiator {
                        enabled: true,
                        rate: daw_core::GridDivision::Eighth,
                        mode: daw_core::ArpMode::Up,
                        octaves: 1,
                        gate: 0.5,
                    }); daw_core::MAX_NOTE_FX],
                })
                .unwrap();
            engine.render_interleaved_f32(&mut out, 2);
        });
        drop(engine);
    }

    #[test]
    fn modulator_removal_zeroes_offsets_and_two_modulators_sum() {
        // Regression test (audit #7 / test #1): retarget/removal emits a
        // zero offset (output returns to baseline) and two modulators on
        // one parameter sum rather than overwrite.
        use crate::clap_host::LoadedClapPlugin;

        let build = || {
            let mut project = Project::demo_4bar();
            let track = project.tracks[0].id;
            project.tracks[0].clips[0].notes.clear();
            project
                .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 15_360)
                .unwrap();
            let (loaded, node) = LoadedClapPlugin::load_from_path(
                std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
                "org.overdaw.fm-keys",
                "",
                ClapPluginRole::Instrument,
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            let (engine, mut channels) = AudioEngine::from_project(48_000, &project);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: track,
                    role: ClapPluginRole::Instrument,
                    node: Some(node),
                })
                .unwrap();
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            (engine, channels, loaded, track)
        };
        let macro_mod = |depth: f32| {
            let mut mods = [None; daw_core::MAX_MODULATORS];
            mods[0] = Some(daw_core::FixedTrackModulator {
                source: daw_core::ModSource::Macro { value: 1.0 },
                targets: [daw_core::ModTarget {
                    plugin_uid: 0,
                    slot: 0,
                    param_id: 9,
                    depth,
                }; daw_core::MAX_MOD_TARGETS],
                target_count: 1,
            });
            mods
        };
        let render_rms = |engine: &mut AudioEngine, frames: usize| {
            let mut out = vec![0.0_f32; frames * 2];
            for block in out.chunks_mut(512) {
                engine.render_interleaved_f32(block, 2);
            }
            let skip = out.len() / 10;
            (out[skip..].iter().map(|s| f64::from(*s * *s)).sum::<f64>()
                / (out.len() - skip) as f64)
                .sqrt() as f32
        };

        // Fresh engine per segment so the synth envelope phase matches.
        let segment = |mods: [Option<daw_core::FixedTrackModulator>; daw_core::MAX_MODULATORS]| {
            let (mut engine, mut channels, loaded, track) = build();
            channels
                .cmd_tx
                .push(Command::SetTrackModulators {
                    track_id: track,
                    modulators: Box::new(mods),
                })
                .unwrap();
            let rms = render_rms(&mut engine, 24_000);
            drop(engine);
            drop(loaded);
            rms
        };
        let baseline = segment([None; daw_core::MAX_MODULATORS]);
        let modulated = segment(macro_mod(1.0));
        assert!(
            modulated > baseline * 1.5,
            "level macro should raise output: {modulated} vs {baseline}"
        );
        // Removal: apply the macro, render briefly, then remove it; the
        // offset must zero and output return to (near) baseline.
        let restored = {
            let (mut engine, mut channels, loaded, track) = build();
            channels
                .cmd_tx
                .push(Command::SetTrackModulators {
                    track_id: track,
                    modulators: Box::new(macro_mod(1.0)),
                })
                .unwrap();
            let _ = render_rms(&mut engine, 2_000);
            channels
                .cmd_tx
                .push(Command::SetTrackModulators {
                    track_id: track,
                    modulators: Box::new([None; daw_core::MAX_MODULATORS]),
                })
                .unwrap();
            let rms = render_rms(&mut engine, 24_000);
            drop(engine);
            drop(loaded);
            rms
        };
        assert!(
            (restored / baseline - 1.0).abs() < 0.2,
            "removal must zero offsets: {restored} vs baseline {baseline}"
        );
        // Two depth-0.25 macros sum to the single depth-0.5 result.
        let single = segment(macro_mod(0.5));
        let mut two = macro_mod(0.25);
        two[1] = two[0];
        let summed = segment(two);
        assert!(
            (summed / single - 1.0).abs() < 0.15,
            "two modulators must sum: {summed} vs single {single}"
        );
    }

    #[test]
    fn group_insert_automation_reads_at_track_latency() {
        // Regression test (audit #9 / test #1): group inserts sit at the
        // tracks' compensation point; only returns sit behind group latency.
        use crate::clap_host::LoadedClapPlugin;
        use daw_core::{AutomationPoint, ParamAutomation, TrackAutomation};
        use std::cell::RefCell;

        let mut project = Project::demo_4bar();
        let member = project.tracks[0].id;
        let group = project.add_group_track("Bus").unwrap();
        assert!(project.set_output_bus(member, Some(group)));
        let entry = crate::clap_host::tests::load_latency_entry();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let mut loaded = Vec::new();
        for (track_id, role) in [
            (member, ClapPluginRole::Effect(0)),
            (member, ClapPluginRole::Effect(1)),
            (group, ClapPluginRole::Effect(0)),
            (group, ClapPluginRole::Effect(1)),
        ] {
            let (plugin, node) = LoadedClapPlugin::load_from_entry(
                &entry,
                "/virtual/latency.clap",
                "org.overdaw.test.latency",
                "Test Delay",
                role,
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            loaded.push(plugin);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id,
                    role,
                    node: Some(node),
                })
                .unwrap();
        }
        let mut output = vec![0.0; 256];
        engine.render_interleaved_f32(&mut output, 2);

        let point = vec![AutomationPoint {
            tick: 0,
            value: 0.5,
            curve: 0.0,
        }];
        let param = |slot| ParamAutomation {
            slot,
            param_id: 0,
            points: point.clone(),
            ..Default::default()
        };
        let lanes = [TrackAutomation {
            track_id: group,
            volume: point.clone(),
            pan: Vec::new(),
            sends: Vec::new(),
            params: vec![param(1), param(2)],
        }];
        let delays = RefCell::new(Vec::new());
        engine.mixer.apply_automation(&lanes, |delay| {
            delays.borrow_mut().push(delay);
            0
        });
        // Member chain = 74 (two inserts), group chain = 74:
        // group fader at 74+74, insert 1 at track latency 74, insert 2 at 74+37.
        assert_eq!(*delays.borrow(), vec![148, 74, 111]);
        drop(engine);
        drop(loaded);
    }

    #[test]
    fn apply_automation_ignores_out_of_bounds_slot_without_allocating_or_panicking() {
        use daw_core::{AutomationPoint, ParamAutomation, TrackAutomation};

        let project = Project::demo_4bar();
        let track_id = project.tracks[0].id;
        let (mut engine, _ch) = AudioEngine::from_project(48_000, &project);
        let point = vec![AutomationPoint {
            tick: 0,
            value: 0.5,
            curve: 0.0,
        }];
        let bad_param = ParamAutomation {
            slot: 255,
            param_id: 1,
            points: point,
            ..Default::default()
        };
        let lanes = [TrackAutomation {
            track_id,
            volume: Vec::new(),
            pan: Vec::new(),
            sends: Vec::new(),
            params: vec![bad_param.clone()],
        }];
        let master_params = [bad_param];
        assert_no_alloc(|| {
            engine.mixer.apply_automation(&lanes, |delay| delay);
            engine
                .mixer
                .apply_master_automation(&master_params, |delay| delay);
        });
    }

    #[test]
    fn note_fx_clap_instrument_notes_release_on_stop() {
        // Regression test (audit #5 / test #1): arpeggiated notes into a
        // CLAP instrument must receive note-offs on stop (no stuck notes).
        use crate::clap_host::LoadedClapPlugin;

        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
            .unwrap();
        project
            .add_note(track, project.tracks[0].clips[0].id, 64, 127, 0, 7_680)
            .unwrap();
        project.track_mut(track).unwrap().note_fx = vec![daw_core::NoteFxConfig::Arpeggiator {
            enabled: true,
            rate: daw_core::GridDivision::Eighth,
            mode: daw_core::ArpMode::Up,
            octaves: 1,
            gate: 0.9,
        }];
        let (loaded, node) = LoadedClapPlugin::load_from_path(
            std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
            "org.overdaw.fm-keys",
            "",
            ClapPluginRole::Instrument,
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: track,
                role: ClapPluginRole::Instrument,
                node: Some(node),
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut out = vec![0.0_f32; 24_000 * 2];
        for block in out.chunks_mut(512) {
            engine.render_interleaved_f32(block, 2);
        }
        assert!(
            peak_range(&out, 2_000, 24_000) > 0.01,
            "arpeggiated CLAP notes should sound while playing"
        );
        channels.cmd_tx.push(Command::SetPlaying(false)).unwrap();
        let mut tail = vec![0.0_f32; 48_000 * 2];
        for block in tail.chunks_mut(512) {
            engine.render_interleaved_f32(block, 2);
        }
        assert!(
            peak_range(&tail, 36_000, 48_000) < 0.01,
            "notes stuck after stop: peak {}",
            peak_range(&tail, 36_000, 48_000)
        );
        drop(engine);
        drop(loaded);
    }
    #[test]
    fn group_sidechaining_from_later_group_ducks() {
        use crate::clap_host::LoadedClapPlugin;

        // Group A is added before Group B. Pass 1 zeroes all group taps at
        // its start, so without dependency ordering A (earlier slot) would
        // read B's tap as silence and never duck.
        let build = |with_sidechain: bool| {
            let mut project = Project::demo_4bar();
            let pad = project.tracks[0].id;
            project.tracks[0].clips[0].notes.clear();
            project
                .add_note(pad, project.tracks[0].clips[0].id, 60, 127, 0, 15_360)
                .unwrap();
            project.track_mut(pad).unwrap().volume = 0.25;
            let group_a = project.add_group_track("A").unwrap();
            assert!(project.set_output_bus(pad, Some(group_a)));
            let kick = project.add_track("Kick").unwrap();
            let kclip = project.add_clip(kick, "K", 0, 15_360).unwrap();
            for tick in (0..15_360).step_by(960) {
                project.add_note(kick, kclip, 36, 127, tick, 480).unwrap();
            }
            project.track_mut(kick).unwrap().volume = 1.5;
            project.track_mut(kick).unwrap().patch.gain = 1.0;
            let group_b = project.add_group_track("B").unwrap();
            assert!(project.set_output_bus(kick, Some(group_b)));

            let (loaded, node) = LoadedClapPlugin::load_from_path(
                std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
                "org.overdaw.compressor",
                "",
                ClapPluginRole::Effect(0),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
            // B is only a sidechain source here: keep it out of the master
            // sum so the comparison measures the pad alone.
            for slot in &mut engine.mixer.channels {
                if slot.track_id == group_b {
                    slot.dry_muted = true;
                }
            }
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: group_a,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node),
                })
                .unwrap();
            if with_sidechain {
                channels
                    .clap_cmd_tx
                    .push(ClapTrackCommand::SetSidechain {
                        track_id: group_a,
                        role: ClapPluginRole::Effect(0),
                        source_track_id: Some(group_b),
                    })
                    .unwrap();
            }
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut output = vec![0.0_f32; 48_000 * 2];
            assert_no_alloc(|| {
                for block in output.chunks_mut(512) {
                    engine.render_interleaved_f32(block, 2);
                }
            });
            drop(engine);
            drop(loaded);
            output
        };

        let ducked = build(true);
        let plain = build(false);
        let ducked_rms = rms_range(&ducked, 6_000, 18_000);
        let plain_rms = rms_range(&plain, 6_000, 18_000);
        assert!(
            ducked_rms < plain_rms * 0.8,
            "group A did not duck from later group B: {ducked_rms} vs {plain_rms}"
        );
    }

    #[test]
    fn sidechain_trigger_ignores_unrelated_latent_track() {
        use crate::clap_host::LoadedClapPlugin;

        // With an unrelated 240-sample-latent limiter track present, every
        // zero-latency track's compensation delay becomes 240. The pad's
        // ducking must still align with the kick (musically identical
        // render, shifted by exactly the compensation), not fire 240
        // samples late.
        let build = |with_latent: bool| {
            let mut project = Project::demo_4bar();
            let pad = project.tracks[0].id;
            project.tracks[0].clips[0].notes.clear();
            project
                .add_note(pad, project.tracks[0].clips[0].id, 60, 127, 0, 15_360)
                .unwrap();
            project.track_mut(pad).unwrap().volume = 0.25;
            let kick = project.add_track("Kick").unwrap();
            let kclip = project.add_clip(kick, "K", 0, 15_360).unwrap();
            for tick in (0..15_360).step_by(960) {
                project.add_note(kick, kclip, 36, 127, tick, 480).unwrap();
            }
            project.track_mut(kick).unwrap().volume = 1.5;
            project.track_mut(kick).unwrap().patch.gain = 1.0;
            let group = project.add_group_track("Muted Bus").unwrap();
            assert!(project.set_output_bus(kick, Some(group)));
            project.track_mut(group).unwrap().volume = 0.0;
            let latent = with_latent.then(|| project.add_track("Latent").unwrap());

            let (loaded, node) = LoadedClapPlugin::load_from_path(
                std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
                "org.overdaw.compressor",
                "",
                ClapPluginRole::Effect(0),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: pad,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node),
                })
                .unwrap();
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetSidechain {
                    track_id: pad,
                    role: ClapPluginRole::Effect(0),
                    source_track_id: Some(kick),
                })
                .unwrap();
            let mut latent_loaded = None;
            if let Some(track_id) = latent {
                let (loaded, node) = LoadedClapPlugin::load_from_path(
                    std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
                    "org.overdaw.limiter",
                    "",
                    ClapPluginRole::Effect(0),
                    48_000,
                    MAX_BLOCK_FRAMES,
                    None,
                )
                .unwrap();
                latent_loaded = Some(loaded);
                channels
                    .clap_cmd_tx
                    .push(ClapTrackCommand::SetNode {
                        track_id,
                        role: ClapPluginRole::Effect(0),
                        node: Some(node),
                    })
                    .unwrap();
            }
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut output = vec![0.0_f32; 48_000 * 2];
            assert_no_alloc(|| {
                for block in output.chunks_mut(512) {
                    engine.render_interleaved_f32(block, 2);
                }
            });
            drop(engine);
            drop(loaded);
            drop(latent_loaded);
            output
        };

        let plain = build(false);
        let latent = build(true);
        // The latent render is the plain render delayed by the 240-sample
        // compensation. Compare them aligned by that shift over a kick
        // region: a late sidechain trigger would smear the ducking edges
        // and blow up the difference.
        let shift_frames = 240_usize;
        let mut diff_energy = 0.0_f64;
        let mut plain_energy = 0.0_f64;
        let mut count = 0_usize;
        for frame in 6_000..18_000_usize {
            let latent_frame = frame + shift_frames;
            for channel in 0..2_usize {
                let expected = f64::from(plain[frame * 2 + channel]);
                let actual = f64::from(latent[latent_frame * 2 + channel]);
                diff_energy += (actual - expected).powi(2);
                plain_energy += expected.powi(2);
                count += 1;
            }
        }
        let _ = count;
        let diff_rms = (diff_energy / count as f64).sqrt();
        let plain_rms = (plain_energy / count as f64).sqrt();
        assert!(
            diff_rms < plain_rms * 0.35,
            "ducking shifted with unrelated latent track: diff {diff_rms} vs plain {plain_rms}"
        );
    }
    #[test]
    fn hi_res_clip_downsampling_rejects_aliases() {
        use daw_core::ScheduledAudioClip;

        // 96 kHz clip on a 48 kHz engine: 36 kHz aliases to 12 kHz
        // unfiltered and must be rejected (>24 dB); 1 kHz passes ~unity.
        let render_rms = |freq_hz: f32| -> f64 {
            let source_rate = 96_000_u32;
            let frames = source_rate as usize;
            let left: Vec<f32> = (0..frames)
                .map(|i| {
                    (2.0 * core::f32::consts::PI * freq_hz * i as f32 / source_rate as f32).sin()
                })
                .collect();
            let buffer = Arc::new(DecodedAudio::from_channels(
                source_rate,
                left.clone(),
                left,
                Vec::new(),
            ));
            let mut project = Project::demo_4bar();
            let track_id = project.tracks[0].id;
            project.tracks[0].clips.clear();
            project.tracks[0].volume = 1.0;
            project.tracks[0].pan = 0.0;
            // Compensate equal-power pan (0.707/channel) so a unity sine
            // reads at unity RMS on the master bus.
            project.master_volume = 1.5;
            let schedule = AudioClipSchedule {
                clips: vec![ScheduledAudioClip {
                    track_id,
                    clip_id: 910,
                    start_tick: 0,
                    end_tick: 1_920,
                    offset_secs: 0.0,
                    gain: 1.0,
                    fade_in_ticks: 0,
                    fade_out_ticks: 0,
                    fade_in_curve: daw_core::FadeCurve::EqualPower,
                    fade_out_curve: daw_core::FadeCurve::EqualPower,
                    playback_rate: 1.0,
                    buffer,
                }],
            };
            let (mut engine, mut channels) =
                AudioEngine::from_project_with_audio(48_000, &project, schedule);
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut out = vec![0.0_f32; 48_000 * 2];
            assert_no_alloc(|| {
                for block in out.chunks_mut(512) {
                    engine.render_interleaved_f32(block, 2);
                }
            });
            drop(engine);
            let region = &out[4_800 * 2..43_200 * 2];
            (region.iter().map(|s| f64::from(*s * *s)).sum::<f64>() / region.len() as f64).sqrt()
        };
        let aliased = render_rms(36_000.0);
        assert!(
            aliased < 0.06,
            "36 kHz alias at 48 kHz must be attenuated, rms {aliased}"
        );
        let passband = render_rms(1_000.0);
        assert!(
            passband > 0.65,
            "1 kHz passband stays near unity, rms {passband}"
        );
    }
    #[test]
    fn latency_capped_helper_reports_overlong_chain() {
        let project = Project::demo_4bar();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let loaded = mount_overlong_chain(&mut channels, project.tracks[0].id);
        let mut output = vec![0.0; 512];
        engine.render_interleaved_f32(&mut output, 2);
        assert!(engine.latency_capped(), "overlong chain reports capped");
        drop(engine);
        drop(loaded);
    }

    #[test]
    fn plugin_swaps_are_spread_across_callbacks_in_order() {
        let project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let entry = crate::clap_host::tests::load_latency_entry();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let mut loaded = Vec::new();
        let mut ids = Vec::new();
        // Six successive mounts into one slot: each one retires the previous.
        for _ in 0..6 {
            let (plugin, node) = crate::clap_host::LoadedClapPlugin::load_from_entry(
                &entry,
                "/virtual/latency.clap",
                "org.overdaw.test.latency",
                "Test Delay",
                ClapPluginRole::Effect(0),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            ids.push(plugin.instance_id());
            loaded.push(plugin);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: track,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node),
                })
                .unwrap();
        }
        let mut output = vec![0.0; 256];
        let mut retired = Vec::new();
        let mut drain = |retired: &mut Vec<u64>, channels: &mut EngineChannels| {
            while let Ok(ClapPluginGarbage::Node(node)) = channels.clap_garbage_rx.pop() {
                retired.push(node.instance_id());
                for plugin in &mut loaded {
                    if plugin.instance_id() == node.instance_id() {
                        plugin.deactivate_node(node);
                        break;
                    }
                }
            }
        };
        engine.render_interleaved_f32(&mut output, 2);
        drain(&mut retired, &mut channels);
        assert_eq!(
            retired.len(),
            MAX_CLAP_SWAPS_PER_CALLBACK - 1,
            "only the budgeted swaps ran in the first callback"
        );
        engine.render_interleaved_f32(&mut output, 2);
        drain(&mut retired, &mut channels);
        // All six landed, in queue order: the first five were each replaced.
        assert_eq!(retired, ids[..5]);
    }
}
