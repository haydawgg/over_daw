//! Real-time safe CLAP plugin discovery, lifecycle management, and DSP hosting
//! via `clack-host` and `clack-extensions`.

use core::fmt;
use std::collections::HashSet;
use std::ffi::CString;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use clack_extensions::audio_ports::{
    AudioPortFlags, AudioPortInfoBuffer, AudioPortRescanFlags, HostAudioPorts, HostAudioPortsImpl,
    PluginAudioPorts,
};
use clack_extensions::gui::{
    GuiApiType, GuiConfiguration, GuiSize, HostGui, HostGuiImpl, PluginGui,
};
use clack_extensions::latency::{HostLatency, HostLatencyImpl, PluginLatency};
use clack_extensions::log::{HostLog, HostLogImpl, LogSeverity};
use clack_extensions::note_ports::{
    HostNotePorts, HostNotePortsImpl, NoteDialect, NoteDialects, NotePortInfoBuffer,
    NotePortRescanFlags, PluginNotePorts,
};
use clack_extensions::params::{
    HostParams, HostParamsImplMainThread, HostParamsImplShared, ParamClearFlags, ParamInfoBuffer,
    ParamInfoFlags, ParamRescanFlags, PluginParams,
};
use clack_extensions::state::{HostState, HostStateImpl, PluginState};
use clack_extensions::tail::{HostTail, HostTailImpl, PluginTail, TailLength};
use clack_extensions::timer::{HostTimer, HostTimerImpl, PluginTimer, TimerError, TimerId};
use clack_host::events::event_types::{
    MidiEvent, NoteChokeEvent, NoteExpressionEvent, NoteExpressionType, NoteOffEvent, NoteOnEvent,
    ParamModEvent, ParamValueEvent, TransportEvent, TransportFlags,
};
use clack_host::events::io::{OutputEventBuffer, TryPushError};
use clack_host::events::spaces::CoreEventSpace;
use clack_host::events::{EventFlags, EventHeader, Match, Pckn, UnknownEvent};
use clack_host::prelude::*;
use clack_host::utils::{BeatTime, ClapId, SecondsTime};
use daw_core::{MAX_TRACKS, PPQ, SignatureMap};

use crate::sequencer::AudioRenderContext;

#[cfg(plugin_bridge)]
mod bridge;
mod child_node;
mod discovery;
mod handlers;
mod lv2;
mod node;
mod node_events;
mod node_process;
mod param_text;
mod plugin;
mod ports;
mod rack;

mod slot;
mod state;
mod vst3;
#[cfg(target_os = "linux")]
mod x11_editor;
pub use discovery::*;
pub use handlers::*;
#[cfg(any(lv2_host, target_os = "linux"))]
pub(crate) use lv2::lv2_midi_bytes;
pub use lv2::{
    LV2_ID_PREFIX, Lv2ScanRecord, default_lv2_search_paths, is_lv2_bundle, is_lv2_plugin_id,
    lv2_manifest_declares_plugin,
};
pub(crate) use lv2::{decode_lv2_state, parse_lv2_scan};
#[cfg(lv2_host)]
pub(crate) use lv2::{encode_lv2_state, write_lv2_scan};
#[cfg(lv2_host)]
pub(crate) use param_text::{LV2_UNITS, lv2_predefined_unit, template_from_symbol};
pub(crate) use ports::*;
pub use state::*;
pub use vst3::{
    VST3_ID_PREFIX, Vst3ScanRecord, default_vst3_search_paths, is_linux_vst3_bundle,
    is_vst3_plugin_id,
};
pub(crate) use vst3::{decode_vst3_state, parse_vst3_scan};
#[cfg(target_os = "linux")]
pub(crate) use vst3::{encode_vst3_state, write_vst3_scan};
#[cfg(test)]
mod child_node_tests;
#[cfg(test)]
pub(crate) mod tests;

/// Call at application startup, before initializing graphics or audio. This
/// lets a single-file installation also serve as its own plug-in helper.
pub fn initialize_plugin_host() -> Option<std::process::ExitCode> {
    #[cfg(plugin_bridge)]
    {
        if plughost_helper::started_as_helper() {
            return Some(plughost_helper::run());
        }
        if let Ok(path) = std::env::current_exe() {
            let _ = bridge::APPLICATION.set(path);
        }
    }
    None
}

enum MainInstance {
    Local(PluginInstance<OverDawClapHost>),
    #[cfg(plugin_bridge)]
    Remote(Box<bridge::Control>),
    /// No in-process instance: the plug-in lives only in a child process.
    Child(Box<child_node::ChildControl>),
}

enum AudioInstance {
    Local(PluginAudioProcessor<OverDawClapHost>),
    #[cfg(plugin_bridge)]
    Remote(Box<bridge::Audio>),
    /// Child-only node: audio always goes through `isolated`. The flag
    /// tells the main thread that an edit reached the child.
    Child(std::sync::Arc<AtomicBool>),
}

/// Input events per plug-in per block (preallocated; never grows on the RT thread).
const CLAP_EVENT_CAPACITY: usize = 1024;
/// Slots only note-offs, pedal releases and chokes may use, so a block
/// saturated by automation, modulation or chords can still release voices.
const RELEASE_RESERVE: usize = 128;
/// Slots parameter values and modulation may not use, so automation and
/// modulators can never starve notes (lowest-priority events drop first).
const PARAM_RESERVE: usize = 384;
const MAX_PLUGIN_CHANNELS: usize = 8;
const MAX_AUDIO_PORTS: usize = 64;
const MAX_SCAN_DEPTH: usize = 8;
pub(crate) const MAX_PLUGIN_LATENCY: usize = 32_768;

static NEXT_CLAP_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

/// Role of a CLAP plugin mounted on a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClapPluginRole {
    /// Instrument plugin generating track audio from MIDI / CLAP note events.
    Instrument,
    /// Stereo audio effect in slot `n` of the track's insert chain (processed in slot order).
    Effect(u8),
}

/// Insert-effect slots per track.
pub const MAX_TRACK_EFFECTS: usize = daw_core::MAX_TRACK_EFFECTS;

impl ClapPluginRole {
    #[must_use]
    pub const fn is_effect(self) -> bool {
        matches!(self, Self::Effect(_))
    }
}

/// Errors raised during CLAP plugin scanning, instantiation, activation, or state I/O.
#[derive(Debug)]
pub enum ClapHostError {
    InvalidInput(String),
    EntryLoad(String),
    NoPluginFactory,
    PluginNotFound { path: PathBuf, plugin_id: String },
    Instance(String),
    ActivationFailed(String),
    StartProcessingFailed(String),
    ProcessingFailed(String),
    LatencyTooHigh(u32),
    State(String),
    TrackCapacityReached,
    Editor(String),
}

impl fmt::Display for ClapHostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid plug-in input: {msg}"),
            Self::EntryLoad(msg) => write!(f, "failed to load plug-in bundle: {msg}"),
            Self::NoPluginFactory => write!(f, "CLAP bundle does not expose a plugin factory"),
            Self::PluginNotFound { path, plugin_id } => write!(
                f,
                "CLAP plugin '{plugin_id}' not found in {}",
                path.display()
            ),
            Self::Instance(msg) => write!(f, "Plug-in instantiation failed: {msg}"),
            Self::ActivationFailed(msg) => write!(f, "Plug-in activation failed: {msg}"),
            Self::StartProcessingFailed(msg) => {
                write!(f, "CLAP plugin failed to start processing: {msg}")
            }
            Self::ProcessingFailed(msg) => {
                write!(f, "CLAP plugin failed while processing audio: {msg}")
            }
            Self::LatencyTooHigh(samples) => write!(
                f,
                "plug-in latency of {samples} samples exceeds the supported {MAX_PLUGIN_LATENCY}"
            ),
            Self::State(msg) => write!(f, "Plug-in state error: {msg}"),
            Self::TrackCapacityReached => write!(f, "CLAP plugin rack track capacity reached"),
            Self::Editor(msg) => write!(f, "Plug-in editor: {msg}"),
        }
    }
}

impl std::error::Error for ClapHostError {}

/// Metadata and current value for a single CLAP plugin parameter.
#[derive(Debug, Clone, PartialEq)]
pub struct ClapParamInfo {
    pub id: u32,
    pub name: String,
    pub module: String,
    pub min_value: f64,
    pub max_value: f64,
    pub default_value: f64,
    pub value: f64,
    pub display: String,
    pub is_stepped: bool,
    pub is_readonly: bool,
}

/// Metadata discovered for a single CLAP plugin entry on disk.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredClapPlugin {
    pub path: PathBuf,
    pub id: String,
    pub name: String,
    pub vendor: Option<String>,
    pub version: Option<String>,
    pub description: Option<String>,
    pub features: Vec<String>,
    pub is_instrument: bool,
    pub is_effect: bool,
    /// Declares a second (sidechain) input port.
    #[serde(default)]
    pub has_sidechain: bool,
}

/// CLAP's infinite-tail sentinel (`clap/ext/tail.h`): any reported tail
/// `>= i32::MAX` means the plug-in rings forever. Tail queries in this module
/// are normalized so they never exceed this value; callers must cap it to a
/// finite render length instead of rendering that many frames.
pub const CLAP_INFINITE_TAIL: u32 = i32::MAX as u32;

/// Opt-in per-node timing. The audio thread is the only writer of the totals.
/// Readers use deltas so a sample boundary never resets a running callback.
#[derive(Default)]
struct ProcessMeter {
    remaining: AtomicU64,
    frames: AtomicU64,
    nanos: AtomicU64,
    latency: AtomicU64,
}

/// Cumulative processing time on the host audio thread, including IPC for
/// isolated nodes. The worker process runs independently of this thread.
#[derive(Clone, Copy, Default)]
pub struct ProcessingStats {
    pub frames: u64,
    pub nanos: u64,
    pub latency_frames: u64,
}

impl LoadedClapPlugin {
    pub fn measure_processing(&self, sample_rate: u32) -> ProcessingStats {
        self.meter
            .remaining
            .store(u64::from(sample_rate), Ordering::Relaxed);
        ProcessingStats {
            frames: self.meter.frames.load(Ordering::Acquire),
            nanos: self.meter.nanos.load(Ordering::Relaxed),
            latency_frames: self.meter.latency.load(Ordering::Relaxed),
        }
    }
}

/// Main-thread owner of an instantiated CLAP plugin and its metadata/state handles.
pub struct LoadedClapPlugin {
    meter: std::sync::Arc<ProcessMeter>,
    instance_id: u64,
    pub bundle_path: String,
    pub plugin_id: String,
    pub plugin_name: String,
    pub role: ClapPluginRole,
    instance: MainInstance,
    /// Whether the plug-in declared a second (sidechain) input port.
    has_sidechain: bool,
    /// Whether the plug-in's own floating editor window currently exists.
    gui_open: bool,
    /// Sticky "saved state is stale" flag, accumulated from `mark_dirty`,
    /// applied host parameter changes and plug-in parameter output until the
    /// host snapshots the state (see [`Self::save_state_if_dirty`]).
    dirty: bool,
    /// CLAP `tail` reported at the last activation (see [`Self::tail_frames`]).
    tail_frames: u32,
}

impl Drop for LoadedClapPlugin {
    fn drop(&mut self) {
        // The GUI must be destroyed before the plug-in instance goes away.
        self.close_editor();
    }
}

impl fmt::Debug for LoadedClapPlugin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoadedClapPlugin")
            .field("instance_id", &self.instance_id)
            .field("bundle_path", &self.bundle_path)
            .field("plugin_id", &self.plugin_id)
            .field("plugin_name", &self.plugin_name)
            .field("role", &self.role)
            .finish_non_exhaustive()
    }
}

/// Hand edits remembered per isolated node for re-sending.
const ISO_MANUAL_MEMORY: usize = 16;
/// Blocks an isolated hand edit may stay unacknowledged before it is sent
/// again. Edits normally land within the ring's two-quantum delay.
const ISO_EDIT_RESEND_BLOCKS: u32 = 16;

/// Real-time audio-thread DSP node wrapping a started CLAP audio processor and pre-allocated
/// audio/event buffers (`assert_no_alloc`-clean during processing).
pub struct ClapAudioNode {
    meter: std::sync::Arc<ProcessMeter>,
    instance_id: u64,
    plugin_id: String,
    plugin_name: String,
    role: ClapPluginRole,
    bypassed: bool,
    latency_samples: usize,
    /// CLAP `tail` queried right after activation (normalized, see
    /// [`CLAP_INFINITE_TAIL`]).
    tail_frames: u32,
    /// Parameter ranges (id, min, max, default, stepped) captured at
    /// activation, sorted by id for binary-search clamping on the audio
    /// thread. Plugins that rescan parameters dynamically can make this
    /// stale; unknown ids are then dropped rather than sent unclamped.
    param_specs: Vec<(u32, f64, f64, f64, bool)>,
    params: Option<PluginParams>,
    param_pending: bool,
    /// The plug-in emitted parameter output (e.g. its own editor moved a
    /// knob) since the last acknowledgement; its saved state is stale.
    plugin_param_output: bool,
    supports_clap_notes: bool,
    supports_midi_notes: bool,
    max_frames: usize,
    /// Started lazily on the audio thread (CLAP's `start_processing` is an audio-thread call)
    /// and stopped there again before the node is handed back for deactivation.
    processor: AudioInstance,
    /// `start_processing` failed; the node outputs silence (or passes audio through).
    start_failed: bool,
    input_ports: AudioPorts,
    output_ports: AudioPorts,
    in_bufs: Vec<Vec<Vec<f32>>>,
    out_bufs: Vec<Vec<Vec<f32>>>,
    in_map: PortMap,
    out_map: PortMap,
    input_events: EventBuffer,
    steady_time: u64,
    /// Sequenced notes currently sounding, with the CLAP note ID allocated
    /// for each. Sequencer/Note-FX note IDs are 64-bit; CLAP note IDs are
    /// 31-bit, so the node allocates its own per-voice IDs instead of
    /// truncating (which made loop repeats and chord voices collide).
    held_seq_notes: [Option<HeldNote>; MAX_HELD_SEQ_NOTES],
    /// Channels a sequenced note or controller used since the last stop.
    /// A pedal or bend can outlive the final note-off.
    sequencer_channels: u16,
    next_clap_note_id: u32,
    /// MIDI channel (0..=15) the node's notes, controllers and bends are
    /// sent on: the track's MIDI channel setting, so multi-timbral
    /// instruments can be addressed per channel. Built-ins are omni.
    midi_channel: u8,
    /// Out-of-process backend when this node is isolated (see
    /// `child_host`); audio processing delegates to the child then.
    isolated: Option<crate::child_host::IsolatedBackend>,
    /// Mirror of queued events for the isolated child (fixed-capacity,
    /// allocation-free like `input_events`).
    iso_events: crate::plugin_isolation::Events,
    dropped_mirror_events: u64,
    /// The newest hand edit per parameter sent to the isolated child, kept
    /// until the child acknowledges it: an edit lost on the way (full event
    /// queue, missed quantum, reset) is sent again instead of blocking every
    /// state save until the next knob move.
    iso_manual: [(u32, f64); ISO_MANUAL_MEMORY],
    iso_manual_len: usize,
    /// Blocks processed since the oldest unacknowledged hand edit.
    iso_edit_stall: u32,
    /// Scratch the isolation client writes into before the result is
    /// copied into the output ports (sized `max_frames` at activation).
    iso_scratch_l: Vec<f32>,
    iso_scratch_r: Vec<f32>,
    /// Always-zero input fed to the isolation client for plug-ins with no
    /// audio input port (instruments): their blocks are silence in, notes
    /// in the event stream, audio out.
    iso_silence: Vec<f32>,
}

/// Notes a CLAP-dialect instrument can hold with a stable note id. Sustain
/// pedals plus dense chords can exceed the old 64-slot ceiling; at 128 the
/// host refuses a note-on it could not match with a later note-off.
const MAX_HELD_SEQ_NOTES: usize = 128;

/// One sequenced voice held by a [`ClapAudioNode`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HeldNote {
    note_id: u64,
    pitch: u8,
    clap_id: u32,
    /// Channel the note-on was sent on; note-off must use the same one.
    channel: u8,
}

/// Highest CLAP note ID the node allocates; `0x4000_0000 + 128 * channel + pitch` is
/// reserved for ID-less (live keyboard) notes.
const CLAP_NOTE_ID_MASK: u32 = 0x3FFF_FFFF;

impl fmt::Debug for ClapAudioNode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClapAudioNode")
            .field("instance_id", &self.instance_id)
            .field("plugin_id", &self.plugin_id)
            .field("plugin_name", &self.plugin_name)
            .field("role", &self.role)
            .field("bypassed", &self.bypassed)
            .finish_non_exhaustive()
    }
}

/// Commands sent over the lock-free `rtrb` ring to attach, detach, or bypass CLAP nodes.
pub enum ClapTrackCommand {
    /// Mount or replace a track's instrument/effect [`ClapAudioNode`]; `None` detaches and returns
    /// the old node via [`ClapPluginGarbage`].
    SetNode {
        track_id: u64,
        role: ClapPluginRole,
        node: Option<Box<ClapAudioNode>>,
    },
    /// Toggle bypass state of a mounted track CLAP plugin.
    SetBypassed {
        track_id: u64,
        role: ClapPluginRole,
        bypassed: bool,
    },
    /// Queue a real-time parameter value edit on a mounted track CLAP plugin.
    SetParam {
        track_id: u64,
        role: ClapPluginRole,
        param_id: u32,
        value: f64,
    },
    /// Route (or clear, with `None`) a sidechain source track into an effect.
    SetSidechain {
        track_id: u64,
        role: ClapPluginRole,
        source_track_id: Option<u64>,
    },
    /// Install (or with `None`, remove) the live audio input monitor feed. The previous
    /// feed comes back through `EngineChannels::monitor_garbage_rx`.
    SetMonitor {
        feed: Option<Box<crate::audio_input::MonitorFeed>>,
    },
    /// Which track hears the monitor feed (`0` = none; the input is discarded).
    SetMonitorTrack { track_id: u64 },
    /// Route raw input channels to one mixer strip, or disable that strip.
    SetMonitorRoute {
        track_id: u64,
        map: Option<crate::audio_input::InputChannelMap>,
    },
}

/// Retired CLAP audio nodes pushed off the audio thread for main-thread deactivation and drop.
#[derive(Debug)]
pub enum ClapPluginGarbage {
    Node(Box<ClapAudioNode>),
}

/// Per-track instrument + insert effect CLAP plugin slot inside [`ClapPluginRack`].
#[derive(Debug, Default)]
pub struct ClapTrackSlot {
    pub track_id: u64,
    pub instrument: Option<Box<ClapAudioNode>>,
    pub effects: [Option<Box<ClapAudioNode>>; MAX_TRACK_EFFECTS],
    /// Sidechain source track per effect index (0 = none).
    pub sidechain_sources: [u64; MAX_TRACK_EFFECTS],
}

/// A rack slot resolved once by [`ClapPluginRack::resolve_slot`]. Only valid
/// until the rack's slots change (the next command drain), so callers use it
/// within one block and never store it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RackSlotRef {
    Master,
    Track(usize),
}

/// Pre-allocated, RT-safe rack of per-track CLAP instrument and insert effect nodes.
#[derive(Debug)]
pub struct ClapPluginRack {
    slots: Vec<ClapTrackSlot>,
    /// Dedicated master-bus slot, so master inserts never consume a track slot.
    master_slot: ClapTrackSlot,
    scratch_l: Vec<f32>,
    scratch_r: Vec<f32>,
}

/// Window APIs to try for a floating editor, best first. Under a Wayland session a
/// plug-in that speaks Wayland natively gets a real Wayland window; every other
/// plug-in falls back to the platform default (X11 through XWayland on Linux).
fn floating_api_candidates() -> [Option<GuiApiType<'static>>; 2] {
    let wayland = cfg!(all(unix, not(target_os = "macos")))
        && std::env::var_os("WAYLAND_DISPLAY").is_some_and(|display| !display.is_empty());
    [
        wayland.then_some(GuiApiType::WAYLAND),
        GuiApiType::default_for_current_platform(),
    ]
}
