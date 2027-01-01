//! Generic CLAP glue shared by every built-in plugin.
//!
//! A plugin only implements [`Kernel`]: its DSP, its note handling and a static parameter table.
//! [`BuiltinPlugin`] turns that into a full CLAP plugin with audio/note ports, automatable
//! parameters, saved state and sample-accurate event handling.

use std::ffi::CStr;
use std::io::{Read, Write};
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use clack_extensions::audio_ports::{
    AudioPortFlags, AudioPortInfo, AudioPortInfoWriter, AudioPortType, PluginAudioPorts,
    PluginAudioPortsImpl,
};
use clack_extensions::latency::{PluginLatency, PluginLatencyImpl};
use clack_extensions::note_ports::{
    NoteDialect, NoteDialects, NotePortInfo, NotePortInfoWriter, PluginNotePorts,
    PluginNotePortsImpl,
};
use clack_extensions::params::{
    HostParams, ParamDisplayWriter, ParamInfo, ParamInfoFlags, ParamInfoWriter, ParamRescanFlags,
    PluginAudioProcessorParams, PluginMainThreadParams, PluginParams,
};
use clack_extensions::state::{PluginState, PluginStateImpl};
use clack_extensions::tail::{HostTail, PluginTail, PluginTailImpl, TailLength};
use clack_plugin::events::Match;
use clack_plugin::events::event_types::TransportFlags;
use clack_plugin::events::spaces::CoreEventSpace;
use clack_plugin::host::HostInfo;
use clack_plugin::prelude::*;
use clack_plugin::stream::{InputStream, OutputStream};
use clack_plugin::utils::Cookie;

/// Upper bound on parameters per plugin, so the audio thread can keep a fixed-size copy.
pub const MAX_PARAMS: usize = 24;
/// Reserved read-only meter parameter id (standard CLAP param, hidden):
/// carries the kernel's published meter value (gain reduction dB as f32 for
/// dynamics plug-ins, active-voice bitmask for drums).
pub const METER_PARAM_ID: u32 = 0xFFFF_0001;
/// Largest effect input sample a kernel ever sees (+24 dBFS).
pub const MAX_INPUT_SAMPLE: f32 = 16.0;
/// Pitch-bend range applied to MIDI pitch-wheel messages, in semitones.
pub const PITCH_BEND_RANGE: f32 = 2.0;

pub(crate) const STATE_MAGIC: &[u8; 4] = b"ODP1";
/// Trailing marker for the extra (non-parameter) state section.
const EXTRA_MAGIC: &[u8; 4] = b"ODX1";

/// How a parameter value is shown to the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    /// 0..1 shown as 0..100 %.
    Percent,
    Decibels,
    Hertz,
    Milliseconds,
    Seconds,
    /// `n : 1` compression ratios.
    Ratio,
    /// Frequency multiples such as FM operator ratios.
    Multiplier,
    Cents,
    /// General MIDI program number (0..127) shown with its preset name.
    GmProgram,
    /// Delay grid index (Free, straight, triplet or dotted).
    DelayDivision,
    /// MIDI key number shown as a note name (60 is C4).
    Key,
    /// Plain number with two decimals.
    Plain,
}

const KEY_NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];

/// "c4", "f#3" or "bb2" as a MIDI key number.
fn parse_key(text: &str) -> Option<f64> {
    let mut chars = text.chars();
    let letter = match chars.next()? {
        'c' => 0,
        'd' => 2,
        'e' => 4,
        'f' => 5,
        'g' => 7,
        'a' => 9,
        'b' => 11,
        _ => return None,
    };
    let rest = chars.as_str();
    let (shift, octave) = if let Some(rest) = rest.strip_prefix('#') {
        (1, rest)
    } else if let Some(rest) = rest.strip_prefix('b') {
        (-1, rest)
    } else {
        (0, rest)
    };
    let octave: i32 = octave.parse().ok()?;
    Some(f64::from((octave + 1) * 12 + letter + shift))
}

/// Static description of one automatable parameter.
#[derive(Clone, Copy, Debug)]
pub struct ParamSpec {
    pub id: u32,
    pub name: &'static str,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    pub unit: Unit,
    pub stepped: bool,
}

impl ParamSpec {
    pub const fn new(
        id: u32,
        name: &'static str,
        min: f64,
        max: f64,
        default: f64,
        unit: Unit,
    ) -> Self {
        Self {
            id,
            name,
            min,
            max,
            default,
            unit,
            stepped: false,
        }
    }

    pub const fn stepped(mut self) -> Self {
        self.stepped = true;
        self
    }

    /// Two steps, 0 and 1: something that is on or off, not an amount.
    fn is_switch(&self) -> bool {
        self.stepped && self.min == 0.0 && self.max == 1.0
    }

    fn clamp(&self, value: f64) -> f64 {
        if !value.is_finite() {
            return self.default;
        }
        let value = value.clamp(self.min, self.max);
        if self.stepped { value.round() } else { value }
    }

    pub fn format(&self, value: f64, out: &mut impl std::fmt::Write) -> std::fmt::Result {
        match self.unit {
            _ if self.is_switch() => out.write_str(if value >= 0.5 { "On" } else { "Off" }),
            Unit::Percent => write!(out, "{:.0} %", value * 100.0),
            Unit::Decibels => write!(out, "{value:+.1} dB"),
            Unit::Hertz if value >= 1000.0 => write!(out, "{:.2} kHz", value / 1000.0),
            Unit::Hertz => write!(out, "{value:.2} Hz"),
            Unit::Milliseconds => write!(out, "{value:.1} ms"),
            Unit::Seconds => write!(out, "{value:.2} s"),
            Unit::Ratio => write!(out, "{value:.1} : 1"),
            Unit::Multiplier if self.stepped => write!(out, "x{value:.0}"),
            Unit::Multiplier => write!(out, "x{value:.2}"),
            Unit::Cents => write!(out, "{value:.1} ct"),
            Unit::GmProgram => {
                let idx = (value.round() as i64).clamp(0, 127) as usize;
                write!(out, "{idx}: {}", crate::gm_player::GM_PROGRAM_NAMES[idx])
            }
            Unit::DelayDivision => {
                out.write_str(crate::host_api::delay::DIVISIONS[self.clamp(value) as usize].0)
            }
            Unit::Key => {
                let key = value.round() as i64;
                let name = KEY_NAMES[key.rem_euclid(12) as usize];
                write!(out, "{name}{}", key.div_euclid(12) - 1)
            }
            Unit::Plain => write!(out, "{value:.2}"),
        }
    }

    fn parse(&self, text: &str) -> Option<f64> {
        if self.unit == Unit::DelayDivision {
            let text = text.trim();
            return crate::host_api::delay::DIVISIONS
                .iter()
                .position(|(label, _)| label.eq_ignore_ascii_case(text))
                .map(|i| i as f64)
                .or_else(|| {
                    text.parse::<usize>()
                        .ok()
                        .filter(|&i| i < crate::host_api::delay::DIVISIONS.len())
                        .map(|i| i as f64)
                });
        }
        let lower = text.trim().to_ascii_lowercase();
        if self.is_switch() && matches!(lower.as_str(), "on" | "off") {
            return Some(f64::from(u8::from(lower == "on")));
        }
        if self.unit == Unit::Key
            && let Some(key) = parse_key(&lower)
        {
            return Some(self.clamp(key));
        }
        let number: String = lower
            .trim_start_matches('x')
            .chars()
            .take_while(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+'))
            .collect();
        let mut value: f64 = number.parse().ok()?;
        match self.unit {
            Unit::Percent => value /= 100.0,
            Unit::Hertz if lower.ends_with("khz") => value *= 1000.0,
            Unit::Milliseconds
                if lower.ends_with(" s") || (lower.ends_with('s') && !lower.ends_with("ms")) =>
            {
                value *= 1000.0
            }
            _ => {}
        }
        Some(self.clamp(value))
    }
}

/// Static metadata for a built-in plugin.
pub struct PluginInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub features: &'static [&'static CStr],
    pub instrument: bool,
    /// Declares a second, non-main stereo input port used as a sidechain detector feed.
    pub has_sidechain: bool,
    pub params: &'static [ParamSpec],
}

impl PluginInfo {
    pub fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor::new(self.id, self.name)
            .with_vendor(crate::VENDOR)
            .with_url(crate::URL)
            .with_version(env!("CARGO_PKG_VERSION"))
            .with_description(self.description)
            .with_features(self.features.iter().copied())
    }

    fn spec(&self, id: u32) -> Option<(usize, &ParamSpec)> {
        self.params
            .iter()
            .enumerate()
            .find(|(_, spec)| spec.id == id)
    }
}

/// The DSP half of a built-in plugin. Everything here runs on the audio thread except `new`.
pub trait Kernel: Send + Sized + 'static {
    const INFO: PluginInfo;

    /// Allocates all buffers the kernel will ever need. Called during activation.
    fn new(sample_rate: f32, max_frames: usize) -> Self;
    fn reset(&mut self);
    /// A historical full preset without newer controls must restore their
    /// defaults even when loaded into an already edited, active instance.
    const LEGACY_PARAM_COUNT: Option<usize> = None;
    /// Current host tempo, at the same sample boundary as the event.
    fn set_tempo(&mut self, _bpm: f64) {}
    /// Current base controls at the exact note boundary, including preceding parameter events.
    fn before_attack(&mut self, _params: &[f32]) {}
    fn note_on(&mut self, _key: u8, _velocity: f32) {}
    fn note_off(&mut self, _key: u8) {}
    /// ID-aware note entry used by the CLAP event loop. `note_id` is `None`
    /// for live MIDI input and panic/all-notes-off paths; built-in kernels
    /// that can hold overlapping same-key voices override these and keep the
    /// legacy methods delegating with `None`.
    fn note_on_with_id(&mut self, key: u8, velocity: f32, _note_id: Option<u32>) {
        self.note_on(key, velocity);
    }
    fn note_off_with_id(&mut self, key: u8, _note_id: Option<u32>) {
        self.note_off(key);
    }
    /// Whether the kernel interprets sustain pedal (CC 64) itself, so the
    /// framework must pass it through instead of latching note-offs. Used by
    /// instruments whose engine (e.g. rustysynth) already tracks the pedal.
    fn handles_sustain(&self) -> bool {
        false
    }
    /// Raw MIDI controller change from the host (0..=127). Delivered for
    /// channel controllers (0..=119), except CC 64 on kernels that rely
    /// on the framework's sustain handling. Also receives CC 121 when
    /// the host resets all controllers or notes.
    fn control_change(&mut self, _cc: u8, _value: u8) {}
    /// Patch selection for instruments with a MIDI program table.
    fn program_change(&mut self, _program: u8) {}
    /// Copies the current effective parameter values into kernel-local
    /// state. Called before the event loop and after every parameter
    /// event, so events handled at sample 0 (and freshly loaded presets)
    /// already see current values instead of activation defaults. Kernels
    /// that cache parameters for `note_on`-time use override this.
    fn sync_params(&mut self, _params: &[f32]) {}
    /// Silences every voice immediately.
    fn choke(&mut self) {
        self.reset();
    }
    fn pitch_bend(&mut self, _semitones: f32) {}
    /// Receives the extra (non-parameter) state section saved by the host
    /// during activation, if any (e.g. a sampler's PCM). Runs off the
    /// process callback, so allocation is fine here.
    fn load_extra(&mut self, _data: &[u8]) {}
    /// Receives the sidechain port's samples for this span before `render`
    /// (empty slices when the host provides no sidechain signal).
    fn set_sidechain(&mut self, _left: &[f32], _right: &[f32]) {}
    /// Whether the host has a sidechain source connected this block,
    /// signalled explicitly (host constant-mask), independent of level —
    /// a connected but silent source must still drive the detector.
    fn set_sidechain_connected(&mut self, _connected: bool) {}
    /// Processing latency in samples at `sample_rate` (reported to hosts for
    /// plugin delay compensation; the kernel's own delay must match it).
    fn latency_samples(_sample_rate: f32) -> u32 {
        0
    }
    /// Estimated tail length in frames at the kernel's active sample rate
    /// (captured in [`Kernel::new`]) for the parameter snapshot `params`,
    /// indexed like [`PluginInfo::params`]. `0` means no tail. Reported to
    /// hosts through the CLAP `tail` extension, so it must stay cheap,
    /// allocation-free and lock-free.
    fn tail_frames(&self, _params: &[f32]) -> u32 {
        0
    }
    /// Renders one span of audio. Effects receive their input already in `left`/`right`;
    /// instruments receive silence. `params` is indexed like [`PluginInfo::params`].
    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]);
    /// Live meter value published after each process block (one relaxed
    /// atomic store, zero allocation). Default: no meter.
    fn publish_meter(&self) -> u32 {
        0
    }
    /// Main thread: decides whether a changed extra section can be applied
    /// live, without re-activation. Return `true` after encoding the live
    /// part of `new` into `live` when `new` differs from `old` only in
    /// fields [`Self::apply_live`] can apply (e.g. drum pad mix settings,
    /// not PCM). Default: every extra change needs a restart.
    fn live_extra_delta(_old: &[u8], _new: &[u8], _live: &mut [u8; LIVE_EXTRA_BYTES]) -> bool {
        false
    }
    /// Audio thread: applies a live snapshot produced by
    /// [`Self::live_extra_delta`]. Must not allocate.
    fn apply_live(&mut self, _live: &[u8; LIVE_EXTRA_BYTES]) {}
}

/// Size of the restart-free live extra snapshot (see [`Kernel::live_extra_delta`]).
pub const LIVE_EXTRA_BYTES: usize = 512;
const LIVE_WORDS: usize = LIVE_EXTRA_BYTES / 4;

/// Single-writer seqlock carrying a live extra snapshot from the main thread
/// to the audio thread without locks or allocation.
struct LiveExtra {
    seq: AtomicU32,
    words: [AtomicU32; LIVE_WORDS],
}

impl LiveExtra {
    fn new() -> Self {
        Self {
            seq: AtomicU32::new(0),
            words: std::array::from_fn(|_| AtomicU32::new(0)),
        }
    }

    /// Main thread only (single writer).
    fn publish(&self, bytes: &[u8; LIVE_EXTRA_BYTES]) {
        let seq = self.seq.load(Ordering::Relaxed);
        self.seq.store(seq.wrapping_add(1), Ordering::Release);
        std::sync::atomic::fence(Ordering::Release);
        for (word, chunk) in self.words.iter().zip(bytes.as_chunks::<4>().0) {
            word.store(u32::from_le_bytes(*chunk), Ordering::Relaxed);
        }
        self.seq.store(seq.wrapping_add(2), Ordering::Release);
    }

    /// Audio thread: copies a consistent snapshot newer than `seen`.
    fn read_if_newer(&self, seen: &mut u32, out: &mut [u8; LIVE_EXTRA_BYTES]) -> bool {
        let before = self.seq.load(Ordering::Acquire);
        if before == *seen || before & 1 == 1 {
            return false;
        }
        for (word, chunk) in self.words.iter().zip(out.as_chunks_mut::<4>().0) {
            *chunk = word.load(Ordering::Relaxed).to_le_bytes();
        }
        std::sync::atomic::fence(Ordering::Acquire);
        if self.seq.load(Ordering::Relaxed) != before {
            return false;
        }
        *seen = before;
        true
    }
}

/// Parameter values shared between the main and audio threads (f64 bits per slot).
pub struct SharedParams {
    values: [AtomicU64; MAX_PARAMS],
    latency: AtomicU32,
    /// Latest published meter bits (see [`METER_PARAM_ID`]).
    meter: AtomicU32,
    /// Extra non-parameter state bytes (e.g. sampler PCM) ferried from
    /// main-thread state loads to the next activation. Locked only on the
    /// main thread and during activation, never in `process`.
    extra: std::sync::Mutex<Vec<u8>>,
    /// Restart-free updates to the extra section (see [`Kernel::apply_live`]).
    live: LiveExtra,
    /// Whether an audio processor is currently active. A state load while
    /// inactive needs no restart: the next activation reads the new extra.
    active: std::sync::atomic::AtomicBool,
}

impl SharedParams {
    fn new(specs: &[ParamSpec]) -> Self {
        let values = std::array::from_fn(|index| {
            AtomicU64::new(specs.get(index).map_or(0.0, |spec| spec.default).to_bits())
        });
        Self {
            values,
            latency: AtomicU32::new(0),
            meter: AtomicU32::new(0),
            extra: std::sync::Mutex::new(Vec::new()),
            live: LiveExtra::new(),
            active: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn get(&self, index: usize) -> f64 {
        f64::from_bits(self.values[index].load(Ordering::Relaxed))
    }

    fn set(&self, index: usize, value: f64) {
        self.values[index].store(value.to_bits(), Ordering::Relaxed);
    }

    fn set_latency(&self, latency: u32) {
        self.latency.store(latency, Ordering::Relaxed);
    }

    fn latency(&self) -> u32 {
        self.latency.load(Ordering::Relaxed)
    }

    fn set_meter(&self, value: u32) {
        self.meter.store(value, Ordering::Relaxed);
    }

    fn meter(&self) -> u32 {
        self.meter.load(Ordering::Relaxed)
    }

    fn set_extra(&self, bytes: Vec<u8>) {
        if let Ok(mut slot) = self.extra.lock() {
            *slot = bytes;
        }
    }

    fn extra_equals(&self, bytes: &[u8]) -> bool {
        self.extra.lock().is_ok_and(|slot| slot.as_slice() == bytes)
    }

    fn extra_bytes(&self) -> Vec<u8> {
        self.extra
            .lock()
            .map_or_else(|_| Vec::new(), |slot| slot.clone())
    }
}

impl PluginShared<'_> for SharedParams {}

/// Turns a [`Kernel`] into a CLAP plugin.
pub struct BuiltinPlugin<K>(PhantomData<K>);

pub struct BuiltinMainThread<'a, K> {
    shared: &'a SharedParams,
    host: HostMainThreadHandle<'a>,
    host_params: Option<HostParams>,
    _kernel: PhantomData<fn() -> K>,
}

pub struct BuiltinProcessor<'a, K> {
    kernel: K,
    shared: &'a SharedParams,
    host: HostAudioProcessorHandle<'a>,
    /// The host's `tail` extension, notified when the reported tail changes.
    host_tail: Option<HostTail>,
    /// Tail length last reported to (or computed for) the host, in frames.
    reported_tail: u32,
    /// Sustain pedal (CC 64) state: while `damper` is down, note-offs are
    /// latched into `sustained` instead of reaching the kernel.
    damper: bool,
    sustained: Sustained,
    params: [f32; MAX_PARAMS],
    /// Non-destructive host modulation offsets (PARAM_MOD), indexed like params.
    mod_offsets: [f32; MAX_PARAMS],
    effective_params: [f32; MAX_PARAMS],
    scratch: Box<[f32]>,
    sidechain_l: Box<[f32]>,
    sidechain_r: Box<[f32]>,
    /// Last applied live-extra sequence and its receive buffer.
    live_seen: u32,
    live_buf: Box<[u8; LIVE_EXTRA_BYTES]>,
}

impl<K> Drop for BuiltinProcessor<'_, K> {
    fn drop(&mut self) {
        self.shared.active.store(false, Ordering::Release);
    }
}

impl<K: Kernel> Plugin for BuiltinPlugin<K> {
    type AudioProcessor<'a> = BuiltinProcessor<'a, K>;
    type Shared<'a> = SharedParams;
    type MainThread<'a> = BuiltinMainThread<'a, K>;

    fn declare_extensions(builder: &mut PluginExtensions<Self>, _shared: Option<&SharedParams>) {
        builder
            .register::<PluginAudioPorts>()
            .register::<PluginLatency>()
            .register::<PluginParams>()
            .register::<PluginState>()
            .register::<PluginTail>();
        if K::INFO.instrument {
            builder.register::<PluginNotePorts>();
        }
    }
}

impl<K: Kernel> BuiltinPlugin<K> {
    /// For plug-in factories: one instance of this device.
    pub fn instantiate<'a>(
        host_info: HostInfo<'a>,
        descriptor: &'a PluginDescriptor,
    ) -> clack_plugin::plugin::PluginInstance<'a> {
        clack_plugin::plugin::PluginInstance::new::<Self>(
            host_info,
            descriptor,
            |_host| Ok(SharedParams::new(K::INFO.params)),
            |host, shared| {
                let host_params = host.get_extension::<HostParams>();
                Ok(BuiltinMainThread {
                    shared,
                    host,
                    host_params,
                    _kernel: PhantomData,
                })
            },
        )
    }
}

fn apply_param_events<'e>(
    shared: &SharedParams,
    events: impl IntoIterator<Item = &'e UnknownEvent>,
    info: &PluginInfo,
    mut local: Option<&mut [f32; MAX_PARAMS]>,
) {
    for event in events {
        if let Some(CoreEventSpace::ParamValue(change)) = event.as_core_event()
            && let Some(id) = change.param_id()
            && let Some((index, spec)) = info.spec(id.get())
        {
            let value = spec.clamp(change.value());
            shared.set(index, value);
            if let Some(local) = local.as_deref_mut() {
                local[index] = value as f32;
            }
        }
    }
}

impl<'a, K: Kernel> PluginMainThread<'a, SharedParams> for BuiltinMainThread<'a, K> {}

impl<K: Kernel> PluginAudioPortsImpl for BuiltinMainThread<'_, K> {
    fn count(&self, is_input: bool) -> u32 {
        if is_input {
            (!K::INFO.instrument) as u32 + K::INFO.has_sidechain as u32
        } else {
            1
        }
    }

    fn get(&self, index: u32, is_input: bool, writer: &mut AudioPortInfoWriter) {
        match (is_input, index) {
            (true, 0) if !K::INFO.instrument => {
                writer.set(&AudioPortInfo {
                    id: ClapId::new(0),
                    name: b"Input",
                    channel_count: 2,
                    flags: AudioPortFlags::IS_MAIN,
                    port_type: Some(AudioPortType::STEREO),
                    in_place_pair: Some(ClapId::new(0)),
                });
            }
            (true, 1) if K::INFO.has_sidechain => {
                writer.set(&AudioPortInfo {
                    id: ClapId::new(1),
                    name: b"Sidechain",
                    channel_count: 2,
                    flags: AudioPortFlags::empty(),
                    port_type: Some(AudioPortType::STEREO),
                    in_place_pair: None,
                });
            }
            (false, 0) => {
                writer.set(&AudioPortInfo {
                    id: ClapId::new(0),
                    name: b"Output",
                    channel_count: 2,
                    flags: AudioPortFlags::IS_MAIN,
                    port_type: Some(AudioPortType::STEREO),
                    in_place_pair: (!K::INFO.instrument).then(|| ClapId::new(0)),
                });
            }
            _ => {}
        }
    }
}

impl<K: Kernel> PluginNotePortsImpl for BuiltinMainThread<'_, K> {
    fn count(&self, is_input: bool) -> u32 {
        u32::from(is_input && K::INFO.instrument)
    }

    fn get(&self, index: u32, is_input: bool, writer: &mut NotePortInfoWriter) {
        if index == 0 && PluginNotePortsImpl::count(self, is_input) == 1 {
            writer.set(&NotePortInfo {
                id: ClapId::new(0),
                name: b"Notes",
                supported_dialects: NoteDialects::CLAP | NoteDialects::MIDI,
                preferred_dialect: Some(NoteDialect::Clap),
            });
        }
    }
}

impl<K: Kernel> PluginMainThreadParams for BuiltinMainThread<'_, K> {
    fn count(&self) -> u32 {
        // Real params plus the hidden read-only meter parameter.
        K::INFO.params.len() as u32 + 1
    }

    fn get_info(&self, param_index: u32, info: &mut ParamInfoWriter) {
        if param_index as usize == K::INFO.params.len() {
            info.set(&ParamInfo {
                id: ClapId::new(METER_PARAM_ID),
                flags: ParamInfoFlags::IS_READONLY | ParamInfoFlags::IS_HIDDEN,
                cookie: Cookie::empty(),
                name: b"Meter",
                module: b"",
                min_value: 0.0,
                // Meter payloads exceed 1.0: dynamics GR in dB and the
                // drum voice bitmask (up to 2^16) must stay in range.
                max_value: 65536.0,
                default_value: 0.0,
            });
            return;
        }
        let Some(spec) = K::INFO.params.get(param_index as usize) else {
            return;
        };
        let mut flags = ParamInfoFlags::IS_AUTOMATABLE;
        if spec.stepped {
            flags |= ParamInfoFlags::IS_STEPPED;
        }
        info.set(&ParamInfo {
            id: ClapId::new(spec.id),
            flags,
            cookie: Cookie::empty(),
            name: spec.name.as_bytes(),
            module: b"",
            min_value: spec.min,
            max_value: spec.max,
            default_value: spec.default,
        });
    }

    fn get_value(&self, param_id: ClapId) -> Option<f64> {
        if param_id.get() == METER_PARAM_ID {
            return Some(f64::from(f32::from_bits(self.shared.meter())));
        }
        K::INFO
            .spec(param_id.get())
            .map(|(index, _)| self.shared.get(index))
    }

    fn value_to_text(
        &self,
        param_id: ClapId,
        value: f64,
        writer: &mut ParamDisplayWriter,
    ) -> std::fmt::Result {
        let (_, spec) = K::INFO.spec(param_id.get()).ok_or(std::fmt::Error)?;
        spec.format(value, writer)
    }

    fn text_to_value(&self, param_id: ClapId, text: &CStr) -> Option<f64> {
        let (_, spec) = K::INFO.spec(param_id.get())?;
        spec.parse(text.to_str().ok()?)
    }

    fn flush(&self, input: &InputEvents, _output: &mut OutputEvents) {
        apply_param_events(self.shared, input, &K::INFO, None);
    }
}

impl<K: Kernel> PluginLatencyImpl for BuiltinMainThread<'_, K> {
    fn get(&self) -> u32 {
        self.shared.latency()
    }
}

impl<K: Kernel> PluginStateImpl for BuiltinMainThread<'_, K> {
    fn save(&self, output: &mut OutputStream) -> Result<(), PluginError> {
        output.write_all(STATE_MAGIC)?;
        output.write_all(&(K::INFO.params.len() as u32).to_le_bytes())?;
        for (index, spec) in K::INFO.params.iter().enumerate() {
            output.write_all(&spec.id.to_le_bytes())?;
            output.write_all(&self.shared.get(index).to_le_bytes())?;
        }
        // Always emit the extra section, even when empty: an explicit
        // empty `ODX1` clears a previously loaded extra on load (e.g. Undo
        // restoring a sampler with no sample), while blobs written by
        // param-only presets carry no marker at all and stay
        // non-destructive.
        let extra = self.shared.extra_bytes();
        output.write_all(EXTRA_MAGIC)?;
        output.write_all(&(extra.len() as u32).to_le_bytes())?;
        output.write_all(&extra)?;
        Ok(())
    }

    fn load(&self, input: &mut InputStream) -> Result<(), PluginError> {
        let mut magic = [0_u8; 4];
        input.read_exact(&mut magic)?;
        if &magic != STATE_MAGIC {
            return Err(PluginError::Message("not an OverDAW plugin preset"));
        }
        // Buffer the whole blob first (parameters and the optional
        // extra section) and validate it completely *before* mutating
        // any parameter: a truncated extra must reject the load with
        // the previous state intact, not leave half-applied params
        // behind a silently-ignored read failure.
        let mut word = [0_u8; 4];
        input.read_exact(&mut word)?;
        let count = u32::from_le_bytes(word).min(1024);
        let mut buffered_params: Vec<(u32, [u8; 8])> = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let mut value = [0_u8; 8];
            input.read_exact(&mut word)?;
            input.read_exact(&mut value)?;
            buffered_params.push((u32::from_le_bytes(word), value));
        }
        // Optional trailing extra section (older blobs simply end above).
        // A blob without an extra section leaves any loaded extra untouched:
        // param-only presets must not clear e.g. a sampler's loaded sample.
        let mut extra_magic = [0_u8; 4];
        let mut filled = 0_usize;
        while filled < extra_magic.len() {
            match input.read(&mut extra_magic[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(err) => return Err(err.into()),
            }
        }
        let mut extra_bytes: Option<Vec<u8>> = None;
        if filled == extra_magic.len() && &extra_magic == EXTRA_MAGIC {
            let mut len_bytes = [0_u8; 4];
            input.read_exact(&mut len_bytes)?;
            let len = u32::from_le_bytes(len_bytes) as usize;
            if len > 64 * 1024 * 1024 {
                return Err(PluginError::Message(
                    "plug-in state extra section is too large",
                ));
            }
            let mut bytes = vec![0_u8; len];
            input.read_exact(&mut bytes)?;
            extra_bytes = Some(bytes);
        } else if filled != 0 && filled != extra_magic.len() {
            return Err(PluginError::Message(
                "plug-in state is truncated (partial extra header)",
            ));
        }
        // The blob is whole: now apply it.
        if let Some(n) = K::LEGACY_PARAM_COUNT
            && buffered_params.len() == n
            && K::INFO.params[..n]
                .iter()
                .all(|spec| buffered_params.iter().any(|(id, _)| *id == spec.id))
        {
            for (index, spec) in K::INFO.params.iter().enumerate().skip(n) {
                self.shared.set(index, spec.default);
            }
        }
        for (id, value) in buffered_params {
            // Unknown ids come from newer versions; skip them so old builds still load the rest.
            if let Some((index, spec)) = K::INFO.spec(id) {
                self.shared
                    .set(index, spec.clamp(f64::from_le_bytes(value)));
            }
        }
        if let Some(host_params) = &self.host_params {
            host_params.rescan(&self.host, ParamRescanFlags::VALUES);
        }
        if let Some(bytes) = extra_bytes {
            // Kernels consume extra only at activation, so a
            // changed extra section must re-activate the plug-in
            // (in-place/live state loads otherwise stay silent) —
            // unless the kernel can apply the change live.
            if !self.shared.extra_equals(&bytes) {
                let mut live = [0_u8; LIVE_EXTRA_BYTES];
                let live_ok = K::live_extra_delta(&self.shared.extra_bytes(), &bytes, &mut live);
                self.shared.set_extra(bytes);
                if live_ok {
                    self.shared.live.publish(&live);
                } else if self.shared.active.load(Ordering::Acquire) {
                    self.host.request_restart();
                }
            }
        }
        Ok(())
    }
}

impl<'a, K: Kernel> PluginAudioProcessor<'a, SharedParams, BuiltinMainThread<'a, K>>
    for BuiltinProcessor<'a, K>
{
    fn activate(
        host: HostAudioProcessorHandle<'a>,
        _main_thread: &BuiltinMainThread<'a, K>,
        shared: &'a SharedParams,
        audio_config: PluginAudioConfiguration,
    ) -> Result<Self, PluginError> {
        let max_frames = (audio_config.max_frames_count as usize).max(1);
        let mut kernel = K::new(audio_config.sample_rate as f32, max_frames);
        // Activation loads the latest extra in full, which supersedes any
        // live snapshot published before it.
        let live_seen = shared.live.seq.load(Ordering::Acquire) & !1;
        let extra = shared.extra_bytes();
        // Always deliver the extra, even when empty: kernels that need a
        // fallback for a manually inserted instance (GM Player with no
        // SoundFont stored yet) depend on seeing the empty case. Every
        // built-in kernel treats empty data as its fresh-insert state.
        kernel.load_extra(&extra);
        shared.set_latency(K::latency_samples(audio_config.sample_rate as f32));
        shared.active.store(true, Ordering::Release);
        let host_tail = host.get_extension::<HostTail>();
        let mut processor = Self {
            kernel,
            shared,
            host,
            host_tail,
            reported_tail: 0,
            damper: false,
            sustained: [None; 128],
            params: [0.0; MAX_PARAMS],
            mod_offsets: [0.0; MAX_PARAMS],
            effective_params: [0.0; MAX_PARAMS],
            scratch: vec![0.0; max_frames].into_boxed_slice(),
            sidechain_l: if K::INFO.has_sidechain {
                vec![0.0; max_frames].into_boxed_slice()
            } else {
                Vec::new().into_boxed_slice()
            },
            sidechain_r: if K::INFO.has_sidechain {
                vec![0.0; max_frames].into_boxed_slice()
            } else {
                Vec::new().into_boxed_slice()
            },
            live_seen,
            live_buf: Box::new([0; LIVE_EXTRA_BYTES]),
        };
        processor.reported_tail = processor.current_tail();
        Ok(processor)
    }

    fn process(
        &mut self,
        process: Process,
        mut audio: Audio,
        events: Events,
    ) -> Result<ProcessStatus, PluginError> {
        if let Some(transport) = process.transport
            && transport.flags.contains(TransportFlags::HAS_TEMPO)
        {
            self.kernel.set_tempo(transport.tempo);
        }
        if self
            .shared
            .live
            .read_if_newer(&mut self.live_seen, &mut self.live_buf)
        {
            self.kernel.apply_live(&self.live_buf);
        }
        for index in 0..K::INFO.params.len() {
            self.params[index] = self.shared.get(index) as f32;
        }
        // Publish current values into the kernel before any event runs, so
        // a note at sample 0 uses freshly loaded/edited parameters.
        compute_effective::<K>(&self.params, &self.mod_offsets, &mut self.effective_params);
        self.kernel.sync_params(&self.effective_params[..]);
        // Hosts may call process with no buffers just to deliver parameter changes, so the
        // event loop below always runs, rendering into empty slices when there is no audio.
        // Copy the sidechain port (if declared and connected) into scratch
        // before borrowing the main port, so spans can be fed to the kernel.
        let mut sidechain_len = 0_usize;
        let mut sidechain_connected = false;
        if K::INFO.has_sidechain
            && let Some(sc_port) = audio.input_port(1)
        {
            // Explicit connection signalling: hosts mark an unconnected
            // sidechain port constant (silence), a connected one variable —
            // even when the connected source is momentarily silent.
            sidechain_connected = !sc_port.constant_mask().is_channel_constant(0);
            if let Some(sc) = sc_port
                .channels()
                .ok()
                .and_then(|channels| channels.into_f32())
            {
                sidechain_len = sc
                    .channel(0)
                    .map_or(0, |ch| ch.len().min(self.sidechain_l.len()));
                // Zero first so a mono/short sidechain port can never leave
                // stale samples from a previous block in either channel.
                self.sidechain_l[..sidechain_len].fill(0.0);
                self.sidechain_r[..sidechain_len].fill(0.0);
                if let Some(ch) = sc.channel(0) {
                    let n = sidechain_len.min(ch.len());
                    self.sidechain_l[..n].copy_from_slice(&ch[..n]);
                }
                if let Some(ch) = sc.channel(1) {
                    let n = sidechain_len.min(ch.len());
                    self.sidechain_r[..n].copy_from_slice(&ch[..n]);
                }
            }
        }
        if K::INFO.has_sidechain {
            self.kernel.set_sidechain_connected(sidechain_connected);
        }
        let mut port = audio.port_pair(0);
        let channels = match port.as_mut() {
            Some(port) => Some(port.channels()?.into_f32().ok_or(PluginError::Message(
                "OverDAW plugins process 32-bit audio only",
            ))?),
            None => None,
        };
        let frames = channels
            .as_ref()
            .map_or(0, |channels| channels.frames_count() as usize);
        let (left, right, mono): (&mut [f32], &mut [f32], bool) = match channels {
            Some(mut channels) => {
                let left = channel_output(channels.channel_pair(0), K::INFO.instrument);
                let right = channel_output(channels.channel_pair(1), K::INFO.instrument);
                match (left, right) {
                    (Some(left), Some(right)) => (left, right, false),
                    (Some(mono), None) | (None, Some(mono)) => {
                        let len = frames.min(self.scratch.len()).min(mono.len());
                        let scratch = &mut self.scratch[..len];
                        scratch.copy_from_slice(&mono[..len]);
                        (mono, scratch, true)
                    }
                    (None, None) => (Default::default(), Default::default(), false),
                }
            }
            None => (Default::default(), Default::default(), false),
        };
        let frames = frames.min(left.len()).min(right.len());
        if !K::INFO.instrument {
            // One shared input policy for every effect kernel, so no kernel
            // has to defend its feedback state on its own: non-finite samples
            // become silence and huge finite ones are clamped (+24 dBFS) before
            // they can overflow comb/delay/detector state to `Inf`/`NaN`.
            for sample in left[..frames].iter_mut().chain(right[..frames].iter_mut()) {
                *sample = if sample.is_finite() {
                    sample.clamp(-MAX_INPUT_SAMPLE, MAX_INPUT_SAMPLE)
                } else {
                    0.0
                };
            }
        }

        let mut cursor = 0;
        for event in events.input {
            let at = (event.header().time() as usize).min(frames);
            if at > cursor {
                if K::INFO.has_sidechain {
                    let end = at.min(sidechain_len);
                    let (sl, sr): (&[f32], &[f32]) = if cursor < end {
                        (
                            &self.sidechain_l[cursor..end],
                            &self.sidechain_r[cursor..end],
                        )
                    } else {
                        (&[], &[])
                    };
                    self.kernel.set_sidechain(sl, sr);
                }
                compute_effective::<K>(&self.params, &self.mod_offsets, &mut self.effective_params);
                self.kernel.render(
                    &self.effective_params[..],
                    &mut left[cursor..at],
                    &mut right[cursor..at],
                );
                cursor = at;
            }
            handle_event(
                &mut self.kernel,
                self.shared,
                &mut self.params,
                &mut self.mod_offsets,
                &mut self.effective_params,
                &mut self.damper,
                &mut self.sustained,
                event,
            );
        }
        if frames > cursor {
            if K::INFO.has_sidechain {
                let end = frames.min(sidechain_len);
                let (sl, sr): (&[f32], &[f32]) = if cursor < end {
                    (
                        &self.sidechain_l[cursor..end],
                        &self.sidechain_r[cursor..end],
                    )
                } else {
                    (&[], &[])
                };
                self.kernel.set_sidechain(sl, sr);
            }
            compute_effective::<K>(&self.params, &self.mod_offsets, &mut self.effective_params);
            self.kernel.render(
                &self.effective_params[..],
                &mut left[cursor..frames],
                &mut right[cursor..frames],
            );
        }
        if mono {
            // A mono port hears both sides (ping-pong echoes, panned drums), not just the left.
            for (l, r) in left[..frames].iter_mut().zip(&right[..frames]) {
                *l = 0.5 * (*l + *r);
            }
        }
        // Publish the live meter for host UIs (one relaxed atomic store).
        self.shared.set_meter(self.kernel.publish_meter());
        // Tell the host when a parameter edit changed the tail length
        // (a few float ops, no allocation; `changed` is an audio-thread call).
        let tail = self.kernel.tail_frames(&self.effective_params[..]);
        if tail != self.reported_tail {
            self.reported_tail = tail;
            if let Some(host_tail) = self.host_tail {
                host_tail.changed(&mut self.host);
            }
        }
        Ok(ProcessStatus::Continue)
    }

    fn reset(&mut self) {
        self.mod_offsets.fill(0.0);
        self.damper = false;
        self.sustained.fill(None);
        self.kernel.reset();
    }
}

fn channel_output(pair: Option<ChannelPair<'_, f32>>, instrument: bool) -> Option<&mut [f32]> {
    match pair? {
        ChannelPair::InputOnly(_) => None,
        ChannelPair::OutputOnly(output) => {
            output.fill(0.0);
            Some(output)
        }
        ChannelPair::InputOutput(input, output) => {
            if instrument {
                output.fill(0.0);
            } else {
                output.copy_from_slice(input);
            }
            Some(output)
        }
        ChannelPair::InPlace(output) => {
            if instrument {
                output.fill(0.0);
            }
            Some(output)
        }
    }
}

/// `effective = clamp(base + mod_offset, spec range)` per parameter.
fn compute_effective<K: Kernel>(
    params: &[f32; MAX_PARAMS],
    offsets: &[f32; MAX_PARAMS],
    out: &mut [f32; MAX_PARAMS],
) {
    for (index, spec) in K::INFO.params.iter().enumerate() {
        out[index] = (params[index] + offsets[index]).clamp(spec.min as f32, spec.max as f32);
    }
}

/// One deferred note-off per voice, not per pitch. This exceeds the
/// polyphony of our ID-aware kernels and never grows in the callback.
type Sustained = [Option<(u8, Option<u32>)>; 128];

fn dispatch_note_off<K: Kernel>(
    kernel: &mut K,
    damper: &mut bool,
    sustained: &mut Sustained,
    key: u8,
    note_id: Option<u32>,
) {
    let key = key.min(127);
    if *damper && !kernel.handles_sustain() {
        let release = Some((key, note_id));
        if sustained.contains(&release) {
            return;
        }
        if let Some(slot) = sustained.iter_mut().find(|s| s.is_none()) {
            *slot = release;
            return;
        }
        // A long pedal run may have accumulated IDs of stolen voices.
        // Release now rather than lose an off when no slot is free.
    }
    kernel.note_off_with_id(key, note_id);
}

fn dispatch_note_on<K: Kernel>(
    kernel: &mut K,
    damper: bool,
    sustained: &mut Sustained,
    key: u8,
    velocity: f32,
    note_id: Option<u32>,
) {
    if damper && !kernel.handles_sustain() {
        for slot in sustained.iter_mut() {
            if *slot == Some((key, note_id)) {
                // A real retrigger of the same ID replaces its pending off.
                *slot = None;
            } else if *slot == Some((key, None)) {
                // A wildcard release must never cut a newer identified voice.
                kernel.note_off_with_id(key, None);
                *slot = None;
            }
        }
    }
    kernel.note_on_with_id(key, velocity, note_id);
}

fn release_sustained<K: Kernel>(kernel: &mut K, sustained: &mut Sustained) {
    for slot in sustained {
        if let Some((key, id)) = slot.take() {
            kernel.note_off_with_id(key, id);
        }
    }
}

fn clear_pedal(damper: &mut bool, sustained: &mut Sustained) {
    *damper = false;
    sustained.fill(None);
}

fn dispatch_choke<K: Kernel>(
    kernel: &mut K,
    effective_params: &[f32],
    damper: &mut bool,
    sustained: &mut Sustained,
) {
    clear_pedal(damper, sustained);
    kernel.choke();
    // A choke can invalidate the cached patch. Restore the host parameters
    // before any same-sample chased program, controller or note events.
    kernel.sync_params(effective_params);
}

#[allow(clippy::too_many_arguments)]
fn handle_event<K: Kernel>(
    kernel: &mut K,
    shared: &SharedParams,
    params: &mut [f32; MAX_PARAMS],
    mod_offsets: &mut [f32; MAX_PARAMS],
    effective_params: &mut [f32; MAX_PARAMS],
    damper: &mut bool,
    sustained: &mut Sustained,
    event: &UnknownEvent,
) {
    {
        match event.as_core_event() {
            Some(CoreEventSpace::Transport(t)) if t.flags.contains(TransportFlags::HAS_TEMPO) => {
                kernel.set_tempo(t.tempo);
            }
            Some(CoreEventSpace::NoteOn(note)) => {
                if let Match::Specific(key) = note.key() {
                    let key = key.min(127) as u8;
                    let note_id = match note.note_id() {
                        Match::Specific(id) => Some(id),
                        Match::All => None,
                    };
                    if note.velocity() > 0.0 {
                        kernel.before_attack(params);
                        dispatch_note_on(
                            kernel,
                            *damper,
                            sustained,
                            key,
                            note.velocity() as f32,
                            note_id,
                        );
                    } else {
                        dispatch_note_off(kernel, damper, sustained, key, note_id);
                    }
                }
            }
            Some(CoreEventSpace::NoteOff(note)) => {
                let note_id = match note.note_id() {
                    Match::Specific(id) => Some(id),
                    Match::All => None,
                };
                match note.key() {
                    Match::Specific(key) => {
                        dispatch_note_off(kernel, damper, sustained, key.min(127) as u8, note_id)
                    }
                    Match::All => {
                        // A match-all note-off is a panic, not 128 pedal latches:
                        // clear the pedal and release every key immediately.
                        clear_pedal(damper, sustained);
                        // Kernels with their own pedal state (GmPlayer) must
                        // clear it too, or sustained notes outlive the panic.
                        kernel.control_change(121, 0);
                        (0..128).for_each(|key| kernel.note_off_with_id(key as u8, None));
                    }
                }
            }
            Some(CoreEventSpace::NoteChoke(_)) => {
                dispatch_choke(kernel, effective_params, damper, sustained);
            }
            Some(CoreEventSpace::ParamValue(_)) => {
                apply_param_events(shared, [event], &K::INFO, Some(params));
                compute_effective::<K>(params, mod_offsets, effective_params);
                kernel.sync_params(&effective_params[..]);
            }
            Some(CoreEventSpace::ParamMod(ev)) => {
                // Non-destructive: only the offset changes; the shared
                // (host-visible) parameter value is never touched.
                if let Some(param_id) = ev.param_id()
                    && ev.amount().is_finite()
                    && let Some((index, _)) = K::INFO.spec(param_id.get())
                {
                    mod_offsets[index] = ev.amount() as f32;
                    compute_effective::<K>(params, mod_offsets, effective_params);
                    kernel.sync_params(&effective_params[..]);
                }
            }
            Some(CoreEventSpace::Midi(midi)) => {
                let [status, data1, data2] = midi.data();
                match status & 0xF0 {
                    0x90 if data2 > 0 => {
                        kernel.before_attack(params);
                        let key = data1 & 0x7F;
                        dispatch_note_on(
                            kernel,
                            *damper,
                            sustained,
                            key,
                            f32::from(data2) / 127.0,
                            None,
                        );
                    }
                    0x80 | 0x90 => dispatch_note_off(kernel, damper, sustained, data1 & 0x7F, None),
                    0xC0 => kernel.program_change(data1 & 0x7f),
                    0xE0 => {
                        let bend = (i32::from(data2 & 0x7F) << 7 | i32::from(data1 & 0x7F)) - 8192;
                        kernel.pitch_bend(bend as f32 / 8192.0 * PITCH_BEND_RANGE);
                    }
                    0xB0 if data1 == 64 => {
                        if kernel.handles_sustain() {
                            // The kernel owns the pedal state; changing it
                            // here as well would double-latch note-offs.
                            kernel.control_change(64, data2 & 0x7F);
                        } else if data2 >= 64 {
                            *damper = true;
                        } else {
                            *damper = false;
                            release_sustained(kernel, sustained);
                        }
                    }
                    0xB0 if data1 == 121 => {
                        // Reset All Controllers: release latched keys, damper
                        // off, bend centered.
                        release_sustained(kernel, sustained);
                        clear_pedal(damper, sustained);
                        kernel.control_change(121, 0);
                        kernel.pitch_bend(0.0);
                    }
                    0xB0 if data1 == 120 => {
                        dispatch_choke(kernel, effective_params, damper, sustained);
                    }
                    0xB0 if data1 == 123 => {
                        clear_pedal(damper, sustained);
                        kernel.control_change(121, 0);
                        (0..128).for_each(|key| kernel.note_off_with_id(key, None));
                    }
                    0xB0 if data1 < 120 => {
                        // Let the instrument interpret the complete controller
                        // stream in order, including RPN selection and Data
                        // Entry. Unsupported CCs are a no-op at the receiver.
                        kernel.control_change(data1, data2 & 0x7F);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

impl<K: Kernel> BuiltinProcessor<'_, K> {
    /// Tail for the latest shared parameter values plus any live modulation.
    /// Reads atomics into stack arrays only: safe on the main or audio thread.
    fn current_tail(&self) -> u32 {
        let mut params = [0.0_f32; MAX_PARAMS];
        for (index, value) in params.iter_mut().enumerate().take(K::INFO.params.len()) {
            *value = self.shared.get(index) as f32;
        }
        let mut effective = [0.0_f32; MAX_PARAMS];
        compute_effective::<K>(&params, &self.mod_offsets, &mut effective);
        self.kernel.tail_frames(&effective[..])
    }
}

impl<K: Kernel> PluginTailImpl for BuiltinProcessor<'_, K> {
    fn get(&self) -> TailLength {
        TailLength::from_raw(self.current_tail())
    }
}

impl<K: Kernel> PluginAudioProcessorParams for BuiltinProcessor<'_, K> {
    fn flush(&mut self, input: &InputEvents, _output: &mut OutputEvents) {
        apply_param_events(self.shared, input, &K::INFO, Some(&mut self.params));
        compute_effective::<K>(&self.params, &self.mod_offsets, &mut self.effective_params);
        self.kernel.sync_params(&self.effective_params[..]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn param_mod_offsets_are_non_destructive_and_clamped() {
        // A test kernel reusing the compressor's specs shape: offset shifts
        // the effective value but the base params array is untouched.
        struct K;
        impl Kernel for K {
            const INFO: PluginInfo = PluginInfo {
                id: "org.overdaw.test.mod",
                name: "Test Mod",
                description: "",
                features: &[],
                instrument: false,
                has_sidechain: false,
                params: &[
                    ParamSpec::new(0, "Cutoff", 20.0, 20_000.0, 1000.0, Unit::Hertz),
                    ParamSpec::new(1, "Mix", 0.0, 1.0, 0.5, Unit::Percent),
                ],
            };
            fn new(_sr: f32, _max: usize) -> Self {
                Self
            }
            fn reset(&mut self) {}
            fn render(&mut self, _p: &[f32], _l: &mut [f32], _r: &mut [f32]) {}
        }
        let mut params = [0.0_f32; MAX_PARAMS];
        params[0] = 1000.0;
        params[1] = 0.5;
        let offsets = [
            50_000.0_f32,
            -0.25,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
        ];
        let mut effective = [0.0_f32; MAX_PARAMS];
        compute_effective::<K>(&params, &offsets, &mut effective);
        assert_eq!(effective[0], 20_000.0, "clamped to spec max");
        assert_eq!(effective[1], 0.25);
        assert_eq!(params[0], 1000.0, "base value untouched (non-destructive)");
        assert_eq!(params[1], 0.5);
    }

    #[test]
    fn params_format_and_parse_round_trip() {
        let spec = ParamSpec::new(1, "Cutoff", 20.0, 20_000.0, 1000.0, Unit::Hertz);
        let mut text = String::new();
        spec.format(2500.0, &mut text).unwrap();
        assert_eq!(text, "2.50 kHz");
        assert_eq!(spec.parse(&text), Some(2500.0));
        assert_eq!(spec.parse("50000"), Some(20_000.0));

        let mix = ParamSpec::new(2, "Mix", 0.0, 1.0, 0.5, Unit::Percent);
        assert_eq!(mix.parse("25 %"), Some(0.25));
        let ms = ParamSpec::new(3, "Release", 1.0, 2000.0, 100.0, Unit::Milliseconds);
        assert_eq!(ms.parse("0.5 s"), Some(500.0));
        assert_eq!(ms.parse("250 ms"), Some(250.0));
        let stepped = ParamSpec::new(4, "Ratio", 1.0, 8.0, 2.0, Unit::Multiplier).stepped();
        assert_eq!(stepped.clamp(2.6), 3.0);
        assert_eq!(stepped.clamp(f64::NAN), 2.0);

        let shown = |spec: &ParamSpec, value| {
            let mut text = String::new();
            spec.format(value, &mut text).unwrap();
            text
        };
        let key = ParamSpec::new(5, "Root Key", 0.0, 127.0, 60.0, Unit::Key).stepped();
        for (value, name) in [(0.0, "C-1"), (60.0, "C4"), (66.0, "F#4"), (127.0, "G9")] {
            assert_eq!(shown(&key, value), name);
            assert_eq!(key.parse(name), Some(value));
        }
        assert_eq!(key.parse("Bb2"), Some(46.0));
        assert_eq!(key.parse("48"), Some(48.0));
        assert_eq!(key.parse("H4"), None);
        let switch = ParamSpec::new(6, "Loop", 0.0, 1.0, 0.0, Unit::Percent).stepped();
        for value in [0.0, 1.0] {
            assert_eq!(switch.parse(&shown(&switch, value)), Some(value));
        }
    }

    #[test]
    fn gm_program_chased_after_a_choke_survives_the_next_render() {
        use crate::gm_player::GmPlayer;
        use clack_plugin::events::{Event, event_types::MidiEvent};
        let render = |preset: f32, program: Option<u8>| {
            let mut player = GmPlayer::new(48_000.0, 256);
            player.load_extra(&[]);
            let shared = SharedParams::new(GmPlayer::INFO.params);
            let mut params = [0.0; MAX_PARAMS];
            params[0] = preset;
            let mut effective = params;
            player.sync_params(&effective);
            let mut left = [0.; 256];
            let mut right = [0.; 256];
            assert_no_alloc::assert_no_alloc(|| {
                for data in std::iter::once([0xb0, 120, 0]).chain(program.map(|p| [0xc0, p, 0])) {
                    handle_event(
                        &mut player,
                        &shared,
                        &mut params,
                        &mut [0.; MAX_PARAMS],
                        &mut effective,
                        &mut false,
                        &mut [None; 128],
                        MidiEvent::new(0, 0, data).as_unknown(),
                    );
                }
                player.render(&params, &mut left, &mut right);
                player.note_on(60, 0.8);
                player.render(&params, &mut left, &mut right);
            });
            left
        };
        // With a local GM SoundFont this compares actual audio; without one
        // both paths still exercise the allocation-free event dispatcher.
        let reference = render(40., None);
        let changed = render(0., Some(40));
        assert!(
            changed == reference,
            "the stale host patch overrode the MIDI program"
        );
    }

    #[test]
    fn gm_rpn_pitch_bend_range_reaches_the_soundfont() {
        use crate::gm_player::{GmPlayer, SOUNDFONT_MAGIC};
        use clack_plugin::events::{Event, event_types::MidiEvent};

        // The shared fixture uses a 150 Hz sine loop at key 60 (not the OS's
        // installed GM bank). Compare the dry sound, the default wheel range,
        // and the octave range requested by the same score via RPN 0.
        let file = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../daw-engine/tests/fixtures/two-banks.sf2"
        );
        let mut extra = SOUNDFONT_MAGIC.to_vec();
        extra.extend_from_slice(&(file.len() as u32).to_le_bytes());
        extra.extend_from_slice(file.as_bytes());
        let frequency = |range: Option<u8>, bent: bool| {
            let mut gm = GmPlayer::new(48_000., 256);
            gm.load_extra(&extra);
            let shared = SharedParams::new(GmPlayer::INFO.params);
            let mut params = [0.0; MAX_PARAMS];
            let mut effective = params;
            gm.sync_params(&params);
            let mut damper = false;
            let mut sustained = [None; 128];
            let channels = range.into_iter().flat_map(|n| {
                [
                    [0xb0, 101, 0],
                    [0xb0, 100, 0],
                    [0xb0, 6, n],
                    [0xb0, 101, 127],
                    [0xb0, 100, 127],
                ]
            });
            let mut prev = 0.0;
            let mut crossings = 0;
            assert_no_alloc::assert_no_alloc(|| {
                for data in channels
                    .chain(bent.then_some([0xe0, 127, 127]))
                    .chain([[0x90, 60, 115]])
                {
                    handle_event(
                        &mut gm,
                        &shared,
                        &mut params,
                        &mut [0.0; MAX_PARAMS],
                        &mut effective,
                        &mut damper,
                        &mut sustained,
                        MidiEvent::new(0, 0, data).as_unknown(),
                    );
                }
                for block in 0..104 {
                    let mut left = [0.; 256];
                    gm.render(&params, &mut left, &mut [0.; 256]);
                    for sample in left {
                        if block >= 8 && prev <= 0.0 && sample > 0.0 {
                            crossings += 1;
                        }
                        prev = sample;
                    }
                }
            });
            crossings as f32 * 48_000.0 / (96.0 * 256.0)
        };
        let unbent = frequency(None, false);
        let standard = frequency(None, true);
        let octave = frequency(Some(12), true);
        assert!((unbent - 150.).abs() < 3.0, "fixture: {unbent} Hz");
        assert!(
            (standard - 168.4).abs() < 3.0,
            "default two semitones: {standard} Hz"
        );
        assert!((octave - 300.).abs() < 3.0, "RPN octave: {octave} Hz");
    }

    #[test]
    fn pedal_up_releases_only_the_older_fm_key_after_an_id_restrike() {
        use crate::keys::FmKeys;
        use clack_plugin::events::{
            Event, Pckn,
            event_types::{MidiEvent, NoteOffEvent, NoteOnEvent},
        };
        let mut keys = FmKeys::new(48_000.0, 512);
        let shared = SharedParams::new(FmKeys::INFO.params);
        let mut damper = false;
        let mut sustained = [None; 128];
        let mut params = [0.0; MAX_PARAMS];
        for (p, s) in params.iter_mut().zip(FmKeys::INFO.params) {
            *p = s.default as f32;
        }
        let mut left = [0.0; 512];
        let mut right = [0.0; 512];
        let pckn = |id: u32| Pckn::new(0_u16, 0_u16, 60_u16, id);
        let mut event_params = params;
        let mut send = |keys: &mut FmKeys, event: &UnknownEvent| {
            assert_no_alloc::assert_no_alloc(|| {
                handle_event(
                    keys,
                    &shared,
                    &mut event_params,
                    &mut [0.0; MAX_PARAMS],
                    &mut [0.0; MAX_PARAMS],
                    &mut damper,
                    &mut sustained,
                    event,
                )
            });
        };
        send(
            &mut keys,
            MidiEvent::new(0, 0, [0xb0, 64, 127]).as_unknown(),
        );
        send(&mut keys, NoteOnEvent::new(0, pckn(17), 0.8).as_unknown());
        keys.render(&params, &mut left, &mut right);
        send(&mut keys, NoteOffEvent::new(0, pckn(17), 0.0).as_unknown());
        send(&mut keys, NoteOnEvent::new(0, pckn(18), 0.8).as_unknown());
        send(&mut keys, MidiEvent::new(0, 0, [0xb0, 64, 0]).as_unknown());
        let mut peak = |keys: &mut FmKeys| {
            for _ in 0..150 {
                left.fill(0.0);
                right.fill(0.0);
                keys.render(&params, &mut left, &mut right);
            }
            left.iter()
                .chain(&right)
                .fold(0.0_f32, |p, s| p.max(s.abs()))
        };
        assert!(peak(&mut keys) > 0.001, "the newer key is still down");
        send(&mut keys, NoteOffEvent::new(0, pckn(18), 0.0).as_unknown());
        assert!(
            peak(&mut keys) < 0.0001,
            "pedal-up lost the older ID and left it sounding"
        );
    }

    #[test]
    fn sustain_pedal_holds_fm_keys_until_pedal_up() {
        use crate::keys::FmKeys;

        let params: Vec<f32> = FmKeys::INFO
            .params
            .iter()
            .map(|spec| spec.default as f32)
            .collect();
        let mut keys = FmKeys::new(48_000.0, 512);
        let mut damper = false;
        let mut sustained = [None; 128];
        let mut left = vec![0.0_f32; 512];
        let mut right = vec![0.0_f32; 512];
        let render_peak = |keys: &mut FmKeys, left: &mut [f32], right: &mut [f32]| {
            left.fill(0.0);
            right.fill(0.0);
            keys.render(&params, left, right);
            left.iter()
                .chain(right.iter())
                .fold(0.0_f32, |peak, s| peak.max(s.abs()))
        };

        assert!(!damper);
        keys.note_on(60, 1.0);
        assert!(render_peak(&mut keys, &mut left, &mut right) > 0.01);

        // CC 64 down (127): the note-off latches instead of releasing.
        damper = true;
        dispatch_note_off(&mut keys, &mut damper, &mut sustained, 60, None);
        assert!(sustained.contains(&Some((60, None))));
        assert!(
            render_peak(&mut keys, &mut left, &mut right) > 0.01,
            "held by the pedal"
        );

        // CC 64 up (0): sustained keys finally release and decay away.
        damper = false;
        assert!(!damper);
        release_sustained(&mut keys, &mut sustained);
        assert!(sustained.iter().all(Option::is_none));
        for _ in 0..200 {
            render_peak(&mut keys, &mut left, &mut right);
        }
        assert!(
            render_peak(&mut keys, &mut left, &mut right) < 0.01,
            "released on pedal up"
        );
    }
}

#[cfg(test)]
mod grid_text_tests {
    use super::{ParamSpec, Unit};
    use crate::host_api::delay::{DIVISIONS, SYNC};

    #[test]
    fn delay_grid_text_round_trips_and_rejects_invalid_subdivisions() {
        let spec = ParamSpec::new(
            SYNC,
            "Sync",
            0.,
            (DIVISIONS.len() - 1) as f64,
            0.,
            Unit::DelayDivision,
        )
        .stepped();
        for (index, &(name, _)) in DIVISIONS.iter().enumerate() {
            let mut label = String::new();
            spec.format(index as f64, &mut label).unwrap();
            assert_eq!(label, name);
            assert_eq!(spec.parse(&label), Some(index as f64));
        }
        for text in ["1/7", "1/8x", "-1", "999", "NaN", "0.125"] {
            assert_eq!(spec.parse(text), None);
        }
    }
}
