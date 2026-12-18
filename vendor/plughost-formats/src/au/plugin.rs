//! One Audio Unit, v2 (through the system bridge) or v3, through `AUAudioUnit`.

mod audio;
mod bypass;
mod editor;
mod events;
mod invalidation;
mod midi_output;
mod musical_context;
mod parameters;
mod programs;
mod render_audio;
#[cfg(test)]
mod text_tests;
#[cfg(test)]
mod timing_tests;
use std::collections::HashMap;
use std::path::Path;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::Bool;
use objc2::{Message, msg_send};
use objc2_audio_toolbox::{
    AUAudioFrameCount, AUAudioUnit, AUAudioUnitStatus, AUAudioUnitV2Bridge, AUEventSampleTime,
    AUHostTransportStateFlags, AUParameter, AUParameterAddress, AUParameterListenerNotify, AUValue,
    AudioComponentDescription, AudioComponentInstantiationOptions, AudioUnitGetParameter,
    AudioUnitGetPropertyInfo, AudioUnitParameter, AudioUnitParameterOptions,
    AudioUnitParameterUnit, AudioUnitRenderActionFlags, AudioUnitSetParameter,
    AudioUnitSetProperty, kAudioUnitErr_Uninitialized, kAudioUnitProperty_ClassInfo,
    kAudioUnitProperty_ClassInfoFromDocument, kAudioUnitScope_Global,
};
use objc2_core_audio_types::{AudioBufferList, AudioTimeStamp};
use objc2_core_foundation::CFString;
use objc2_foundation::{NSError, NSInteger, NSPropertyListFormat, NSString};
use plughost_core::render::Tail;
use plughost_core::{Capabilities, Support};
use plughost_core::{
    Event, EventData, ParameterInfo, PluginFormat, PluginInfo, PluginState, PluginTiming,
    ProcessConfig, ProcessMode, SampleFormat,
};

use super::bundle;
use super::components::{component, parse_class_id};
use super::errors::{AuError, NativeError};
use super::plist::{self, State};
use super::wait::{Slot, run_loop_for};

type PullInput = dyn Fn(
    NonNull<AudioUnitRenderActionFlags>,
    NonNull<AudioTimeStamp>,
    AUAudioFrameCount,
    NSInteger,
    NonNull<AudioBufferList>,
) -> AUAudioUnitStatus;
type Render = dyn Fn(
    NonNull<AudioUnitRenderActionFlags>,
    NonNull<AudioTimeStamp>,
    AUAudioFrameCount,
    NSInteger,
    NonNull<AudioBufferList>,
    *mut DynBlock<PullInput>,
) -> AUAudioUnitStatus;
type Schedule = dyn Fn(AUEventSampleTime, AUAudioFrameCount, AUParameterAddress, AUValue);
type ScheduleMidi = dyn Fn(AUEventSampleTime, u8, NSInteger, NonNull<u8>);
type MusicalContext =
    dyn Fn(*mut f64, *mut f64, *mut NSInteger, *mut f64, *mut NSInteger, *mut f64) -> Bool;
type Transport = dyn Fn(*mut AUHostTransportStateFlags, *mut f64, *mut f64, *mut f64) -> Bool;

/// How long the run loop runs before saving after host edits. Some v2 units (Softube's, measured)
/// update the model they save from parameter listener notifications, which arrive through the
/// run loop about 20 ms after the edit.
pub const EDIT_SETTLE: Duration = Duration::from_millis(100);
/// How long a v2 unit must stay alive after a parameter listener notification. AudioToolbox sets
/// up the bridge's delivery of it asynchronously and crashes if the unit is released first.
const NOTIFY_SETTLE: Duration = Duration::from_millis(50);
/// Tails reported this long or longer are treated as infinite: plugframe's glue reports an
/// infinite tail as an hour.
const MAX_TAIL_SECONDS: f64 = 3600.0;
/// How long after this host notified a v2 unit's listeners of an edit the bridge stamps its
/// report of it: some tens of microseconds, the delivery itself coming some 50 ms later.
const ECHO_STAMP: Duration = Duration::from_millis(10);
/// How many of a parameter's host edits wait for the v2 bridge to report them back; the oldest
/// is forgotten past this.
const HOST_VALUES: usize = 64;
/// `AUMIDIEvent.length` is 16 bits.
const MAX_NATIVE_SYSEX_BYTES: usize = u16::MAX as usize;

/// Values handed between the completion queue of an asynchronous call and the waiting thread.
struct Handoff<T>(T);
// SAFETY: the value is only moved from the completion handler to the thread that waits for it.
unsafe impl<T> Send for Handoff<T> {}

struct Engine {
    unit: Option<Retained<AUAudioUnit>>,
    prepared: Option<Prepared>,
    invalidated: Arc<AtomicBool>,
    announced: Arc<AnnouncedTiming>,
    /// MIDI output messages with no MIDI 1.0 event form, since diagnostics last took them.
    unconvertible: Arc<AtomicU64>,
}

// SAFETY: AUAudioUnit may be rendered from a processing thread and configured from the owning
// thread; the engine mutex serializes the calls this crate makes.
unsafe impl Send for Engine {}

struct Prepared {
    config: plughost_core::AudioConfig,
    buffers: render_audio::Buffers,
    input_channels: usize,
    output_channels: usize,
    /// The unit's blocks, copied: the getters return them autoreleased.
    render: RcBlock<Render>,
    schedule: RcBlock<Schedule>,
    /// None for units without MIDI input.
    schedule_midi: Option<RcBlock<ScheduleMidi>>,
    /// Collects the unit's MIDI output when event outputs were requested.
    midi_output: Option<midi_output::Output>,
    /// Parameter ranges, to turn normalized changes into plain values.
    ranges: HashMap<u64, (f32, f32, ParameterInfo)>,
    /// Validated parameter addresses, offsets and plain values for the whole next block.
    automation: Vec<(u64, usize, f32)>,
    /// Samples rendered so far: the render timestamp of the next block.
    position: f64,
    timeline: Arc<Mutex<Option<plughost_core::Transport>>>,
    transport_changed: Arc<AtomicBool>,
    /// The length of the last block rendered.
    last_frames: usize,
    /// The latency as render resources were allocated or the unit was last reset, which holds
    /// until either happens again, and whether the unit has reported another one since.
    latency: u32,
    latency_changed: bool,
    /// The tail the owning thread last read.
    tail: Tail,
    _context: RcBlock<MusicalContext>,
    _transport: RcBlock<Transport>,
}

/// The timing the owning thread read after a v2 unit announced it, without the engine lock, which
/// the processing thread takes with the timing of its next block; and what the owning thread
/// reads it against, as the engine last set it.
#[derive(Default)]
struct AnnouncedTiming {
    /// A read the engine has not taken.
    pending: AtomicBool,
    latency: AtomicU32,
    /// The tail in frames, [`INFINITE_TAIL`] for an infinite one.
    tail: AtomicU64,
    /// The prepared sample rate's bits; zero while the unit is not prepared.
    sample_rate: AtomicU64,
    /// The latency the host aligns to, and whether the unit has reported another since.
    aligned: AtomicU32,
    changed: AtomicBool,
}

const INFINITE_TAIL: u64 = u64::MAX;

impl AnnouncedTiming {
    fn offer(&self, latency: u32, tail: Tail) {
        self.latency.store(latency, Ordering::Relaxed);
        self.tail.store(
            match tail {
                Tail::Samples(frames) => u64::from(frames),
                _ => INFINITE_TAIL,
            },
            Ordering::Relaxed,
        );
        self.pending.store(true, Ordering::Release);
    }

    /// The read the owning thread offered since the last take.
    fn take(&self) -> Option<(u32, Tail)> {
        if !self.pending.swap(false, Ordering::Acquire) {
            return None;
        }
        let tail = match self.tail.load(Ordering::Relaxed) {
            INFINITE_TAIL => Tail::Infinite,
            frames => Tail::Samples(u32::try_from(frames).unwrap_or(u32::MAX)),
        };
        Some((self.latency.load(Ordering::Relaxed), tail))
    }

    /// Records what the engine aligns to, and drops a read made before it.
    fn align(&self, prepared: Option<&Prepared>) {
        self.pending.store(false, Ordering::Relaxed);
        let (sample_rate, latency, changed) = prepared.map_or((0.0, 0, false), |prepared| {
            (
                prepared.config.sample_rate,
                prepared.latency,
                prepared.latency_changed,
            )
        });
        self.sample_rate
            .store(sample_rate.to_bits(), Ordering::Relaxed);
        self.aligned.store(latency, Ordering::Relaxed);
        self.changed.store(changed, Ordering::Release);
    }
}

/// Writes through an output pointer the Audio Unit may pass as null.
fn put<T>(pointer: *mut T, value: T) {
    // SAFETY: the Audio Unit passes either null or a valid pointer.
    if let Some(slot) = unsafe { pointer.as_mut() } {
        *slot = value;
    }
}

fn lock(engine: &Mutex<Engine>) -> MutexGuard<'_, Engine> {
    engine
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn describe(error: &NSError) -> NativeError {
    NativeError {
        code: error.code(),
        description: text(&error.localizedDescription()),
    }
}

/// `string` as Rust text, with U+FFFD for what is not valid UTF-16, such as an unpaired
/// surrogate. The text a unit gives cannot use `NSString`'s `to_string`: it reads `UTF8String`,
/// which is null for such a string, without checking it.
fn text(string: &NSString) -> String {
    // SAFETY: NSString is toll-free bridged with CFString, whose conversion replaces them.
    unsafe { &*(string as *const NSString).cast::<CFString>() }.to_string()
}

/// An in-process native plugin owned and controlled by the thread that created it.
pub struct Plugin {
    info: PluginInfo,
    engine: Arc<Mutex<Engine>>,
    editor: Option<editor::Editor>,
    /// Parameters were set since the last save; see [`EDIT_SETTLE`].
    edited: bool,
    /// A state restored before render resources were first allocated, applied again after. Some
    /// v2 units (Soundtoys EchoBoy) set up their parameters on allocation and drop a state
    /// restored earlier.
    restored_unprepared: Option<Restored>,
    observation: Option<events::Observation>,
    /// The properties a v2 unit announces; None for v3 units, which announce none.
    properties: Option<events::Properties>,
    _invalidation: invalidation::Observation,
    /// The engine's invalidation flag and announced timing, used without its lock.
    invalidated: Arc<AtomicBool>,
    announced: Arc<AnnouncedTiming>,
    parameter_metadata_changed: bool,
    /// When this host notified a v2 unit's listeners of each edit per parameter that the bridge
    /// has not reported back yet, oldest first, in clock ticks. The v2 bridge reports host edits
    /// back as if the unit made them, one report per notification, some 50 ms later, each
    /// stamped just after its notification and carrying the value the parameter has when it is
    /// delivered, not the one notified; quick edits are still waiting when the next one is made.
    host_edits: HashMap<u64, std::collections::VecDeque<u64>>,
    /// When this host last notified a v2 unit's parameter listeners; see [`NOTIFY_SETTLE`].
    notified: Option<std::time::Instant>,
    unconvertible: Arc<AtomicU64>,
}

impl std::fmt::Debug for Plugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plugin")
            .field("info", &self.info)
            .field("editor_open", &self.editor.is_some())
            .finish_non_exhaustive()
    }
}

impl Plugin {
    /// Instantiates the registered Audio Unit with `class_id`. AUv3 units run in their extension
    /// process, as macOS does by default.
    ///
    /// # Safety
    ///
    /// The plugin's code runs in this process unchecked and can corrupt or end it. Load only
    /// trusted plugins, or load them in a separate process as `plughost`'s helper does.
    ///
    /// # Errors
    ///
    /// Fails with `FailureKind::InvalidInput` for a class ID that is not one,
    /// `FailureKind::NotFound` for a unit that is not registered, and when the unit does not
    /// instantiate.
    pub unsafe fn new(class_id: &str) -> Result<Plugin, crate::Error> {
        let description = parse_class_id(class_id)?;
        // Zero codes match any component, so the found one must have the requested ID.
        let id = plughost_core::PluginId::new(PluginFormat::AudioUnit, class_id);
        let info = component(description)
            .filter(|info| info.id == id)
            .ok_or_else(|| AuError::ClassNotFound(class_id.to_owned()))?;
        Plugin::instantiate(description, info)
    }

    /// Instantiates the unit with `class_id` that the version 2 `.component` bundle at `bundle`
    /// lists, which need not be installed: the bundle's units are registered in this process at
    /// the highest version, so an installed unit with the same class ID is not the one made.
    ///
    /// # Safety
    ///
    /// Loading the bundle and instantiating its unit runs the bundle's code in this process, as
    /// for [`Plugin::new`].
    ///
    /// # Errors
    ///
    /// As [`Plugin::new`], and when the bundle does not list the unit or cannot be registered.
    pub unsafe fn from_bundle(bundle: &Path, class_id: &str) -> Result<Plugin, crate::Error> {
        let description = parse_class_id(class_id)?;
        let id = plughost_core::PluginId::new(PluginFormat::AudioUnit, class_id);
        let info = bundle::unit(bundle, &id)?;
        Plugin::instantiate(description, info)
    }

    fn instantiate(
        description: AudioComponentDescription,
        info: PluginInfo,
    ) -> Result<Plugin, crate::Error> {
        let unit = instantiate(description)?;
        let invalidated = Arc::new(AtomicBool::new(false));
        let announced = Arc::new(AnnouncedTiming::default());
        let invalidation = invalidation::Observation::new(&unit, invalidated.clone());
        let properties = events::Properties::new(&unit);
        let unconvertible = Arc::new(AtomicU64::new(0));
        let mut plugin = Plugin {
            info,
            engine: Arc::new(Mutex::new(Engine {
                unit: Some(unit),
                prepared: None,
                invalidated: Arc::clone(&invalidated),
                announced: Arc::clone(&announced),
                unconvertible: Arc::clone(&unconvertible),
            })),
            invalidated,
            announced,
            editor: None,
            edited: false,
            restored_unprepared: None,
            observation: None,
            properties,
            _invalidation: invalidation,
            parameter_metadata_changed: false,
            host_edits: HashMap::new(),
            notified: None,
            unconvertible,
        };
        plugin.refresh_parameter_observer();
        plugin.parameter_metadata_changed = false;
        Ok(plugin)
    }

    pub(crate) fn info(&self) -> &PluginInfo {
        &self.info
    }

    /// Reports MIDI output messages that have no MIDI 1.0 event form, which are not delivered.
    pub(crate) fn take_diagnostics(&self) -> plughost_core::DiagnosticBatch {
        let unconvertible = self.unconvertible.swap(0, Ordering::Relaxed);
        plughost_core::DiagnosticBatch::new(
            (unconvertible > 0)
                .then(|| {
                    plughost_core::Diagnostic::new(
                        plughost_core::DiagnosticSeverity::Warning,
                        super::errors::unconvertible_output_events(unconvertible),
                        None,
                        None,
                        None,
                        false,
                    )
                })
                .into_iter()
                .collect(),
            0,
        )
    }

    /// The unit, for the calls an Audio Unit answers on the owning thread while it renders, such
    /// as its full state, bypass, factory presets, buses, capabilities, parameters, parameter
    /// edits and editor views. They run without the engine lock, which the processing thread
    /// takes for each block, so that native work on the main thread does not hold up a block.
    fn shared_unit(&self) -> Result<Retained<AUAudioUnit>, AuError> {
        lock(&self.engine).unit().map(|unit| unit.retain())
    }

    /// Queries native metadata without requesting a view controller or saving state.
    pub(crate) fn capabilities(&self) -> Result<Capabilities, AuError> {
        let unit = self.shared_unit()?;
        let prepared = lock(&self.engine).prepared.is_some();
        Ok({
            let mut capabilities = Capabilities::default();
            capabilities.embedded_editor = if self.editor.is_some() {
                Support::Supported
            } else {
                Support::Unknown
            };
            capabilities.bus_discovery = Support::Supported;
            // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
            capabilities.note_input = (!unsafe { unit.scheduleMIDIEventBlock() }.is_null()).into();
            // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
            capabilities.note_output = (!unsafe { unit.MIDIOutputNames() }.is_empty()).into();
            capabilities.sample_accurate_automation =
                // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
                (!unsafe { unit.scheduleParameterBlock() }.is_null()).into();
            // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
            capabilities.factory_presets = unsafe { unit.factoryPresets() }
                .is_some_and(|presets| !presets.is_empty())
                .into();
            capabilities.f32 = if prepared {
                Support::Supported
            } else {
                Support::Unknown
            };
            capabilities.f64 = Support::Unsupported;
            capabilities
        })
    }

    /// Reserves host audio storage for the maximum block size. Larger maxima increase memory
    /// requirements; native plugin code and control callbacks may still allocate while processing.
    pub(crate) fn prepare(&mut self, config: &ProcessConfig) -> Result<(), AuError> {
        let midi_input = self.midi_input()?;
        let audio_config = {
            let engine = lock(&self.engine);
            audio::main_bus_config(engine.unit()?, config, midi_input)?
        };
        self.prepare_audio(&audio_config).map(|_| ())
    }

    /// Processes one block; `events` go to the unit's MIDI input on port 0 when preparation
    /// requested it. `produced` receives the MIDI the unit sent on the prepared outputs.
    ///
    /// # Errors
    ///
    /// Fails for input that does not fit the block or the preparation, before the unit is
    /// prepared, and when the unit fails to render.
    pub fn process(
        &mut self,
        context: &plughost_core::BlockContext,
        input: &[&[f32]],
        output: &mut [&mut [f32]],
        automation: &[plughost_core::ParameterChange],
        events: &plughost_core::Events,
        produced: &mut plughost_core::Events,
    ) -> Result<(), crate::Error> {
        produced.clear();
        Ok(lock(&self.engine).process(context, input, output, automation, events, produced)?)
    }

    pub(crate) fn processor(&self) -> Processor {
        Processor {
            engine: Arc::clone(&self.engine),
            invalidated: Arc::clone(&lock(&self.engine).invalidated),
        }
    }

    /// The prepared unit's timing, with its latency and tail read again on this thread.
    pub(crate) fn timing(&self) -> Result<PluginTiming, AuError> {
        let mut engine = lock(&self.engine);
        self.take_timing_announced();
        engine.refresh_timing()?;
        engine.timing()
    }

    /// The timing a v2 unit announced since it was last read, read on this thread with the v2
    /// API without the engine lock, so not waiting for a block; the processing thread takes it
    /// with its next block. `None` when the unit announced nothing or is not prepared.
    pub(crate) fn poll_timing(&self) -> Option<PluginTiming> {
        let properties = self.properties.as_ref()?;
        if !properties.timing() {
            return None;
        }
        properties.take_timing();
        let sample_rate = f64::from_bits(self.announced.sample_rate.load(Ordering::Acquire));
        if sample_rate == 0.0 {
            return None;
        }
        let (latency, tail) = properties.read_timing();
        let (latency, tail) = (
            latency_frames(latency, sample_rate),
            tail_frames(tail, sample_rate),
        );
        self.announced.offer(latency, tail);
        let aligned = self.announced.aligned.load(Ordering::Relaxed);
        let mut timing = PluginTiming::new(aligned, tail);
        timing.latency_changed =
            latency != aligned || self.announced.changed.load(Ordering::Acquire);
        timing.restart_required = self.invalidated.load(Ordering::Acquire);
        Some(timing)
    }

    /// Whether a v2 unit announced its latency or tail since the timing was last read. AUv3
    /// units announce neither; their changes, and those a v2 unit does not announce, are seen
    /// when the timing is read, as when the unit is prepared, reset or given a state.
    pub(crate) fn timing_announced(&self) -> bool {
        self.properties
            .as_ref()
            .is_some_and(events::Properties::timing)
    }

    fn take_timing_announced(&self) {
        if let Some(properties) = &self.properties {
            properties.take_timing();
        }
    }

    /// Each parameter with its current value, normalized over its range and clamped to it, or
    /// `None` when a v2 unit refuses it or it or its range is not finite.
    pub(crate) fn parameters(&self) -> Vec<(ParameterInfo, Option<f64>)> {
        self.shared_unit()
            .ok()
            .map(|unit| {
                all_parameters(&unit)
                    .iter()
                    .map(|p| {
                        let value = plain_value(&unit, p).and_then(|plain| normalized(p, plain));
                        (parameter_info(p), value)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// One parameter's current value as [`Self::parameters`] gives it.
    pub(crate) fn parameter_value(&self, id: u64) -> Result<Option<f64>, AuError> {
        let unit = self.shared_unit()?;
        let parameter = parameter_at(&unit, id)?;
        Ok(plain_value(&unit, &parameter).and_then(|plain| normalized(&parameter, plain)))
    }

    /// Sets a parameter's normalized value; the Audio Unit passes it to its render thread.
    pub(crate) fn set_parameter(&mut self, id: u64, value: f64) -> Result<(), AuError> {
        let unit = self.shared_unit()?;
        let parameter = parameter_at(&unit, id)?;
        let info = parameter_info(&parameter);
        info.validate_edit(value).map_err(AuError::Input)?;
        // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
        let (min, max) = unsafe { (parameter.minValue(), parameter.maxValue()) };
        let plain = plain(min, max, &info, value).ok_or(AuError::ParameterResult)?;
        // For a v2 unit, set the parameter the way v2 hosts do and notify listeners, which is how
        // some plugins keep their own model, and so their saved state, in step. The v3 path
        // updates the DSP of such plugins but not their saved state.
        if let (Some(bridge), Ok(parameter_id)) = (
            unit.downcast_ref::<AUAudioUnitV2Bridge>(),
            u32::try_from(id),
        ) {
            // SAFETY: a Retained keeps the bridge alive, and its AudioUnit with it.
            let audio_unit = unsafe { bridge.audioUnit() };
            let mut target = AudioUnitParameter {
                mAudioUnit: audio_unit,
                mParameterID: parameter_id,
                mScope: kAudioUnitScope_Global,
                mElement: 0,
            };
            // SAFETY: `audio_unit` is the bridge's live unit, and the call takes plain values.
            let status = unsafe {
                AudioUnitSetParameter(
                    audio_unit,
                    parameter_id,
                    kAudioUnitScope_Global,
                    0,
                    plain,
                    0,
                )
            };
            if status != 0 {
                return Err(AuError::SetParameter(status));
            }
            let notified = plughost_core::ipc::shared::clock::now();
            // SAFETY: `target` is a local naming the live unit; null listener and object mean every
            // listener.
            unsafe {
                AUParameterListenerNotify(
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    NonNull::from(&mut target),
                );
            }
            let sent = self.host_edits.entry(id).or_default();
            if sent.len() == HOST_VALUES {
                sent.pop_front();
            }
            sent.push_back(notified);
            self.notified = Some(std::time::Instant::now());
        } else {
            // The observer token as originator keeps the edit from being reported back.
            let token = self
                .observation
                .as_ref()
                .map_or(std::ptr::null_mut(), events::Observation::token);
            // SAFETY: the parameter is live, and `token` is null or the live observer's token.
            unsafe { parameter.setValue_originator(plain, token) };
        }
        self.edited = true;
        Ok(())
    }

    /// Saves the full state. After [`Plugin::set_parameter`], the run loop runs briefly first,
    /// so plugins that follow host edits through parameter listeners include them in their state.
    pub(crate) fn save_state(
        &mut self,
        purpose: plughost_core::StatePurpose,
    ) -> Result<PluginState, AuError> {
        if purpose == plughost_core::StatePurpose::Duplicate {
            return Err(AuError::StatePurposeUnsupported);
        }
        if std::mem::take(&mut self.edited) {
            run_loop_for(EDIT_SETTLE);
        }
        let unit = self.shared_unit()?;
        let state = current_state(&unit, purpose)?;
        let component = plist::encode(&state, NSPropertyListFormat::BinaryFormat_v1_0)?;
        if component.len() > plughost_core::MAX_STATE_BYTES {
            return Err(AuError::StateTooLarge);
        }
        Ok(PluginState::new(&self.info, component, None))
    }

    pub(crate) fn restore_state(
        &mut self,
        state: &PluginState,
        purpose: plughost_core::StatePurpose,
    ) -> Result<(), AuError> {
        state.validate().map_err(AuError::Input)?;
        if purpose == plughost_core::StatePurpose::Duplicate {
            return Err(AuError::StatePurposeUnsupported);
        }
        if state.id() != &self.info.id {
            return Err(AuError::StateMismatch);
        }
        let dictionary = plist::decode(state.component())?;
        let engine = lock(&self.engine);
        let unit = engine.unit()?;
        let before = engine.prepared.is_none().then(|| snapshot(unit, purpose));
        // A unit that takes a state only once initialized is given it again after allocation,
        // and a refusal then fails the preparation.
        let deferred = match apply_state(unit, &dictionary, purpose) {
            Err(AuError::StateRefused(status))
                if status == kAudioUnitErr_Uninitialized && before.is_some() =>
            {
                true
            }
            result => {
                result?;
                false
            }
        };
        self.restored_unprepared = before.map(|before| {
            let mut restored = Restored::new(unit, before, dictionary, purpose);
            restored.taken &= !deferred;
            restored
        });
        Ok(())
    }

    /// Clears the unit's internal audio state with its native `reset`, keeping its settings. A
    /// prepared unit's latency is read again, and the host aligns to it from here on.
    pub(crate) fn reset(&mut self) -> Result<(), AuError> {
        let mut engine = lock(&self.engine);
        let unit = engine.unit()?;
        {
            let _call = crate::float_mode::PluginCall::enter();
            // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
            unsafe { unit.reset() };
        }
        if let Some(prepared) = &engine.prepared {
            if let Some(midi_output) = &prepared.midi_output {
                midi_output.reset();
            }
            engine.take_latency()?;
        }
        Ok(())
    }
}

impl Drop for Plugin {
    fn drop(&mut self) {
        self.close_editor();
        self.observation = None;
        if let Some(notified) = self.notified {
            std::thread::sleep(NOTIFY_SETTLE.saturating_sub(notified.elapsed()));
        }
        let mut engine = lock(&self.engine);
        engine.unprepare();
        // A processor of this plugin renders under the engine lock and not once unprepared, so
        // no render can announce a property while the listeners go; the unit outlives them.
        self.properties = None;
        engine.unit = None;
    }
}

fn instantiate(description: AudioComponentDescription) -> Result<Retained<AUAudioUnit>, AuError> {
    let slot: Slot<Handoff<Result<Retained<AUAudioUnit>, Option<NativeError>>>> = Slot::new();
    let fill = slot.clone();
    let completion = RcBlock::new(move |unit: *mut AUAudioUnit, error: *mut NSError| {
        // SAFETY: the completion handler gets a unit or null, which it retains.
        let result = match unsafe { Retained::retain(unit) } {
            Some(unit) => Ok(unit),
            // SAFETY: a non-null error is a live NSError for the call.
            None => Err(unsafe { error.as_ref() }.map(describe)),
        };
        fill.fill(Handoff(result));
    });
    // SAFETY: the completion block captures only Send state, and AudioToolbox retains it while it
    // needs it.
    unsafe {
        AUAudioUnit::instantiateWithComponentDescription_options_completionHandler(
            description,
            AudioComponentInstantiationOptions::empty(),
            &completion,
        );
    }
    slot.wait().0.map_err(AuError::Instantiate)
}

/// The parameter at `id`, or an input error for an address the unit does not have.
fn parameter_at(unit: &AUAudioUnit, id: u64) -> Result<Retained<AUParameter>, AuError> {
    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
    (unsafe { unit.parameterTree() })
        // SAFETY: a Retained keeps the object alive, and the call takes plain values.
        .and_then(|tree| unsafe { tree.parameterWithAddress(id) })
        .ok_or(AuError::Input(
            plughost_core::InputError::UnknownParameter { id },
        ))
}

fn all_parameters(unit: &AUAudioUnit) -> Vec<Retained<AUParameter>> {
    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
    let Some(tree) = (unsafe { unit.parameterTree() }) else {
        return Vec::new();
    };
    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
    let parameters = unsafe { tree.allParameters() };
    (0..parameters.count())
        .map(|i| parameters.objectAtIndex(i))
        .collect()
}

/// Each parameter's range and description, to turn normalized changes into plain values.
fn ranges(unit: &AUAudioUnit) -> HashMap<u64, (f32, f32, ParameterInfo)> {
    all_parameters(unit)
        .iter()
        // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
        .map(|p| unsafe { (p.address(), (p.minValue(), p.maxValue(), parameter_info(p))) })
        .collect()
}

/// A parameter's current plain value, or `None` when a v2 unit refuses it. A v2 unit's own value
/// is read the way [`Plugin::set_parameter`] writes it: the bridge's parameter tree catches up
/// with edits asynchronously, and a tree it rebuilds after allocation can hold values from before
/// them.
fn plain_value(unit: &AUAudioUnit, parameter: &AUParameter) -> Option<f32> {
    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
    let address = unsafe { parameter.address() };
    if let (Some(bridge), Ok(id)) = (
        unit.downcast_ref::<AUAudioUnitV2Bridge>(),
        u32::try_from(address),
    ) {
        let mut value = 0.0;
        // SAFETY: the bridge's AudioUnit lives as long as the bridge, and `value` is a local.
        let status = unsafe {
            AudioUnitGetParameter(
                bridge.audioUnit(),
                id,
                kAudioUnitScope_Global,
                0,
                NonNull::from(&mut value),
            )
        };
        return (status == 0).then_some(value);
    }
    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
    Some(unsafe { parameter.value() })
}

/// The plain value of normalized `value` over `min..=max`, whole for a discrete parameter, or
/// `None` when the range is not finite. It is computed in double precision: in single precision
/// 13 / 22 of 22 is 12.999999, which units that truncate read as 12.
fn plain(min: f32, max: f32, info: &ParameterInfo, value: f64) -> Option<f32> {
    let (min, max) = crate::parameter_values::range(f64::from(min), f64::from(max))?;
    let plain = min + value * (max - min);
    Some(
        (if info.flags.discrete {
            plain.round()
        } else {
            plain
        }) as f32,
    )
}

/// `plain` normalized over the parameter's range and clamped to it, or `None` when either is not
/// finite.
fn normalized(parameter: &AUParameter, plain: f32) -> Option<f64> {
    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
    let (min, max) = unsafe { (parameter.minValue(), parameter.maxValue()) };
    crate::parameter_values::normalized(f64::from(plain), f64::from(min), f64::from(max))
}

fn parameter_info(parameter: &AUParameter) -> ParameterInfo {
    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
    let (min, max) = unsafe { (parameter.minValue(), parameter.maxValue()) };
    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
    let options = unsafe { parameter.flags() };
    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
    let unit = unsafe { parameter.unit() };
    let discrete =
        unit == AudioUnitParameterUnit::Indexed || unit == AudioUnitParameterUnit::Boolean;
    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
    let title = text(&*unsafe { parameter.displayName() });
    // AUParameter does not expose a default; never substitute the current value.
    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
    let mut info = ParameterInfo::new(unsafe { parameter.address() }, title.clone());
    info.short_title = title.chars().take(8).collect();
    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
    info.units = unsafe { parameter.unitName() }
        .map(|name| text(&name))
        .unwrap_or_default();
    info.step_count = if discrete {
        (max - min).round().max(0.0) as u32
    } else {
        0
    };
    let writable = options.contains(AudioUnitParameterOptions::Flag_IsWritable);
    info.flags.discrete = discrete;
    info.flags.automatable =
        writable && !options.contains(AudioUnitParameterOptions::Flag_NonRealTime);
    info.flags.read_only = !writable;
    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
    info.flags.list = unsafe { parameter.valueStrings() }.is_some();
    info
}

impl Engine {
    fn unit(&self) -> Result<&AUAudioUnit, AuError> {
        if self.invalidated.load(Ordering::Acquire) {
            return Err(AuError::Invalidated);
        }
        self.unit.as_deref().ok_or(AuError::Closed)
    }
    fn parts(&self) -> Result<(&AUAudioUnit, &Prepared), AuError> {
        let unit = self.unit()?;
        let prepared = self.prepared.as_ref().ok_or(AuError::NotPrepared)?;
        Ok((unit, prepared))
    }

    fn prepare_audio(
        &mut self,
        audio_config: &plughost_core::AudioConfig,
        restored: Option<&Restored>,
    ) -> Result<(), AuError> {
        audio_config.validate().map_err(AuError::Input)?;
        if audio_config.sample_format != SampleFormat::F32 {
            return Err(AuError::SampleFormatUnsupported(audio_config.sample_format));
        }
        let unit = self.unit()?;
        let scratch = audio::validate_configuration(unit, audio_config)?;
        self.unprepare();
        let unit = self.unit()?;
        let scratch_guard = audio::ScratchGuard::new(unit, scratch);
        let configured = audio::configure(unit, audio_config, scratch)?;
        let input_channels = configured.inputs.iter().map(|bus| bus.channels.len()).sum();
        let output_channels = configured
            .outputs
            .iter()
            .map(|bus| bus.channels.len())
            .sum();
        let buffers = render_audio::Buffers::new(
            configured.inputs,
            configured.outputs,
            configured.scratch,
            audio_config.max_block_size,
        )?;
        let mut automation = Vec::new();
        automation
            .try_reserve_exact(plughost_core::MAX_BLOCK_EVENTS)
            .map_err(|_| AuError::ProcessingStorage)?;
        let config = audio_config;
        // AUAudioFrameCount is 32 bits, but the v2 bridge declares this property with NSUInteger;
        // objc2's message check requires the width the receiving class declares.
        let class = unit.class();
        let wide_setter = class
            .instance_method(objc2::sel!(setMaximumFramesToRender:))
            .and_then(|method| method.argument_type(2))
            .is_some_and(|encoding| encoding.to_bytes() == b"Q");
        let wide_getter = class
            .instance_method(objc2::sel!(maximumFramesToRender))
            .is_some_and(|method| method.return_type().to_bytes() == b"Q");
        // A unit may lower the maximum it is given; blocks above it would fail or overrun.
        // SAFETY: the selectors' argument and return widths match the class's, checked above, and
        // the unit is live.
        let accepted = unsafe {
            if wide_setter {
                let () = msg_send![unit, setMaximumFramesToRender: config.max_block_size as u64];
            } else {
                unit.setMaximumFramesToRender(config.max_block_size as AUAudioFrameCount);
            }
            unit.setRenderingOffline(config.mode == ProcessMode::Offline);
            if wide_getter {
                let frames: u64 = msg_send![unit, maximumFramesToRender];
                frames
            } else {
                u64::from(unit.maximumFramesToRender())
            }
        };
        if accepted < config.max_block_size as u64 {
            return Err(AuError::MaximumFrames {
                requested: config.max_block_size,
                accepted,
            });
        }

        let sample_rate = config.sample_rate;
        let timeline: Arc<Mutex<Option<plughost_core::Transport>>> = Arc::new(Mutex::new(None));
        let context_timeline = Arc::clone(&timeline);
        let context: RcBlock<MusicalContext> = RcBlock::new(
            move |tempo: *mut f64,
                  numerator: *mut f64,
                  denominator: *mut NSInteger,
                  beat: *mut f64,
                  to_next_beat: *mut NSInteger,
                  downbeat: *mut f64| {
                let _audit = plughost_core::audit::callback();
                let snapshot = *context_timeline.lock().unwrap_or_else(|p| p.into_inner());
                musical_context::fill(
                    snapshot,
                    sample_rate,
                    musical_context::Outputs {
                        tempo,
                        numerator,
                        denominator,
                        beat,
                        to_next_beat,
                        downbeat,
                    },
                )
            },
        );
        let transport_timeline = Arc::clone(&timeline);
        let transport_changed = Arc::new(AtomicBool::new(false));
        let changed = Arc::clone(&transport_changed);
        let transport: RcBlock<Transport> = RcBlock::new(
            move |flags: *mut AUHostTransportStateFlags,
                  sample: *mut f64,
                  cycle_start: *mut f64,
                  cycle_end: *mut f64| {
                let _audit = plughost_core::audit::callback();
                let snapshot = *transport_timeline.lock().unwrap_or_else(|p| p.into_inner());
                let Some(value) = snapshot else {
                    return Bool::NO;
                };
                let mut state = AUHostTransportStateFlags::empty();
                state.set(
                    AUHostTransportStateFlags::Changed,
                    changed.load(Ordering::Relaxed),
                );
                state.set(AUHostTransportStateFlags::Moving, value.playing);
                state.set(
                    AUHostTransportStateFlags::Cycling,
                    value.loop_region.is_some(),
                );
                put(flags, state);
                put(sample, value.sample_position as f64);
                if let Some(region) = value.loop_region {
                    put(cycle_start, region.start);
                    put(cycle_end, region.end);
                }
                Bool::YES
            },
        );
        // SAFETY: the unit copies the blocks it is given.
        unsafe {
            unit.setMusicalContextBlock(RcBlock::as_ptr(&context));
            unit.setTransportStateBlock(RcBlock::as_ptr(&transport));
        }
        // Units read the output block when they allocate render resources.
        let midi_output = if audio_config.events.outputs.is_empty() {
            // SAFETY: the unit takes a null block to mean none.
            unsafe { unit.setMIDIOutputEventBlock(std::ptr::null_mut()) };
            None
        } else {
            Some(midi_output::Output::install(
                unit,
                audio_config.events.outputs.clone(),
                Arc::clone(&self.unconvertible),
            )?)
        };
        // Allocation can reset an unprepared unit's restored state. A unit whose state changed
        // when it was restored holds it now, with the host, editor and bypass edits made since:
        // capture that. Otherwise the unit may have dropped it; apply the restored state itself.
        let state = match restored {
            Some(restored) if restored.taken => {
                Some((current_state(unit, restored.purpose)?, restored.purpose))
            }
            Some(restored) => Some((restored.state.clone(), restored.purpose)),
            None => None,
        };
        // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
        unsafe {
            unit.allocateRenderResourcesAndReturnError()
                .map_err(|error| AuError::Allocate(describe(&error)))?;
        }
        if let Some((state, purpose)) = state
            && let Err(error) = apply_state(unit, &state, purpose)
        {
            // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
            unsafe { unit.deallocateRenderResources() };
            return Err(error);
        }
        let ranges = ranges(unit);
        let latency = read_latency(unit, audio_config.sample_rate);
        let tail = read_tail(unit, audio_config.sample_rate);
        // SAFETY: the getters return valid blocks of these types, or null.
        let (render, schedule, schedule_midi) = unsafe {
            (
                RcBlock::copy(unit.renderBlock().cast()),
                RcBlock::copy(unit.scheduleParameterBlock().cast()),
                RcBlock::copy(unit.scheduleMIDIEventBlock().cast()),
            )
        };
        // An allocated unit refuses the format changes of the next preparation.
        let (Some(render), Some(schedule)) = (render, schedule) else {
            // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
            unsafe { unit.deallocateRenderResources() };
            return Err(AuError::RenderBlocks);
        };
        scratch_guard.disarm();
        self.prepared = Some(Prepared {
            config: audio_config.clone(),
            buffers,
            input_channels,
            output_channels,
            render,
            schedule,
            schedule_midi,
            midi_output,
            ranges,
            automation,
            position: 0.0,
            timeline,
            transport_changed,
            last_frames: 0,
            latency,
            latency_changed: false,
            tail,
            _context: context,
            _transport: transport,
        });
        self.announced.align(self.prepared.as_ref());
        Ok(())
    }

    fn unprepare(&mut self) {
        self.announced.align(None);
        if let (Some(_), Ok(unit)) = (self.prepared.take(), self.unit()) {
            // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
            unsafe { unit.deallocateRenderResources() };
        }
    }

    /// The timing read on the owning thread; no call into the unit.
    fn timing(&self) -> Result<PluginTiming, AuError> {
        let (_, prepared) = self.parts()?;
        let mut timing = PluginTiming::new(prepared.latency, prepared.tail);
        timing.restart_required = self.invalidated.load(Ordering::Acquire);
        timing.latency_changed = prepared.latency_changed;
        Ok(timing)
    }

    /// Reads the latency and tail again on the owning thread. A unit changes its latency
    /// whenever it likes; the host keeps the alignment of the latency it was prepared or last
    /// reset with and reports the change.
    fn refresh_timing(&mut self) -> Result<(), AuError> {
        let (unit, prepared) = self.parts()?;
        let sample_rate = prepared.config.sample_rate;
        let (latency, tail) = (
            read_latency(unit, sample_rate),
            read_tail(unit, sample_rate),
        );
        let prepared = self.prepared.as_mut().ok_or(AuError::NotPrepared)?;
        prepared.latency_changed |= latency != prepared.latency;
        prepared.tail = tail;
        self.announced.align(self.prepared.as_ref());
        Ok(())
    }

    /// Takes the latency the unit reports now as the one the host aligns to, and its tail.
    fn take_latency(&mut self) -> Result<(), AuError> {
        let (unit, prepared) = self.parts()?;
        let sample_rate = prepared.config.sample_rate;
        let (latency, tail) = (
            read_latency(unit, sample_rate),
            read_tail(unit, sample_rate),
        );
        let prepared = self.prepared.as_mut().ok_or(AuError::NotPrepared)?;
        prepared.latency = latency;
        prepared.latency_changed = false;
        prepared.tail = tail;
        self.announced.align(self.prepared.as_ref());
        Ok(())
    }

    /// Takes the timing the owning thread read after the unit announced it.
    fn take_announced(&mut self) {
        let Some((latency, tail)) = self.announced.take() else {
            return;
        };
        if let Some(prepared) = &mut self.prepared {
            prepared.latency_changed |= latency != prepared.latency;
            prepared.tail = tail;
            self.announced
                .changed
                .store(prepared.latency_changed, Ordering::Release);
        }
    }

    fn process(
        &mut self,
        context: &plughost_core::BlockContext,
        input: &[&[f32]],
        output: &mut [&mut [f32]],
        automation: &[plughost_core::ParameterChange],
        events: &plughost_core::Events,
        produced: &mut plughost_core::Events,
    ) -> Result<(), AuError> {
        self.unit()?;
        let prepared = self.prepared.as_mut().ok_or(AuError::NotPrepared)?;
        let midi_input = !prepared.config.events.inputs.is_empty();
        plughost_core::internal::validate_block(
            context,
            prepared.config.sample_rate,
            automation.len(),
            events,
            |port| port == 0 && midi_input,
        )
        .map_err(AuError::Input)?;
        // An AU MIDI event carries at most 65,535 bytes; longer messages fail before any part of
        // the block is scheduled.
        let native = |event: Event<'_>| match event.data {
            EventData::SysEx(bytes) => bytes.len() <= MAX_NATIVE_SYSEX_BYTES,
            _ => true,
        };
        if !events.iter().all(native) {
            return Err(AuError::Input(plughost_core::InputError::EventCapacity));
        }
        let frames = context.frames;
        if !plughost_core::internal::buffers_fit(
            input,
            output,
            (prepared.input_channels, prepared.output_channels),
            frames,
            prepared.config.max_block_size,
        ) {
            return Err(AuError::Input(plughost_core::InputError::AudioBuffers));
        }
        if !plughost_core::internal::changes_fit(automation, frames) {
            return Err(AuError::Input(plughost_core::InputError::Automation));
        }
        if frames == 0 {
            return Ok(());
        }
        // Resolve, validate and convert once, before scheduling any part of the block.
        prepared.automation.clear();
        for change in automation {
            let (min, max, info) = prepared.ranges.get(&change.id).ok_or(AuError::Input(
                plughost_core::InputError::UnknownParameter { id: change.id },
            ))?;
            let value = info
                .automation_value(change.value)
                .map_err(AuError::Input)?;
            prepared.automation.push((
                change.id,
                change.offset,
                plain(*min, *max, info, value).ok_or(AuError::ParameterResult)?,
            ));
        }
        for &(id, offset, value) in &prepared.automation {
            let _call = crate::float_mode::PluginCall::enter();
            prepared.schedule.call((
                prepared.position as AUEventSampleTime + offset as AUEventSampleTime,
                0,
                id,
                value,
            ));
        }
        {
            let mut timeline = prepared.timeline.lock().unwrap_or_else(|p| p.into_inner());
            let changed = match (*timeline, context.transport) {
                (Some(before), Some(now)) => {
                    let expected = before.sample_position.checked_add(if before.playing {
                        prepared.last_frames as i64
                    } else {
                        0
                    });
                    expected != Some(now.sample_position)
                        || before.playing != now.playing
                        || before.loop_region != now.loop_region
                }
                (None, None) => false,
                _ => true,
            };
            prepared.transport_changed.store(changed, Ordering::Relaxed);
            *timeline = context.transport;
        }
        let position = prepared.position;
        if let Some(midi_output) = &prepared.midi_output {
            midi_output.begin(position, frames);
        }
        if let Some(schedule) = &prepared.schedule_midi {
            for event in events {
                // The block takes complete MIDI messages, each at its own length, system
                // exclusive included. Notes and pressure go in their MIDI 1.0 form; other
                // expressions have none. A version 2 unit gets system exclusive through
                // `MusicDeviceSysEx`, which carries no time, so it lands at the start of the block
                // whatever its offset.
                let midi = event.data.to_midi();
                let bytes = match (event.data, &midi) {
                    (EventData::SysEx(bytes), _) => bytes,
                    (_, Some(midi)) => {
                        let length = plughost_core::internal::midi_length(midi[0]);
                        &midi[..length.unwrap_or(midi.len())]
                    }
                    (_, None) => continue,
                };
                let _call = crate::float_mode::PluginCall::enter();
                schedule.call((
                    position as AUEventSampleTime + event.offset as AUEventSampleTime,
                    0,
                    bytes.len() as NSInteger,
                    NonNull::from(bytes).cast(),
                ));
            }
        }

        let prepared = self.prepared.as_mut().unwrap();
        // The timeline moves on whether or not the unit rendered, as VST3's does: a unit asked
        // for the same time again can hand back the output it made for it.
        let rendered = render_audio::render(prepared, input, output, frames, position);
        prepared.position += frames as f64;
        prepared.last_frames = frames;
        rendered?;
        if let Some(midi_output) = &prepared.midi_output {
            midi_output.take(produced);
        }
        Ok(())
    }

    /// Schedules a normalized parameter change `offset` samples into the next render call.
    fn schedule(&self, id: u64, offset: usize, value: f64) -> Result<(), AuError> {
        let (_, prepared) = self.parts()?;
        let (min, max, info) = prepared.ranges.get(&id).ok_or(AuError::Input(
            plughost_core::InputError::UnknownParameter { id },
        ))?;
        info.validate_edit(value).map_err(AuError::Input)?;
        if offset >= prepared.config.max_block_size {
            return Err(AuError::Input(plughost_core::InputError::Automation));
        }
        let plain = plain(*min, *max, info, value).ok_or(AuError::ParameterResult)?;
        let _call = crate::float_mode::PluginCall::enter();
        prepared.schedule.call((
            prepared.position as AUEventSampleTime + offset as AUEventSampleTime,
            0,
            id,
            plain,
        ));
        Ok(())
    }
}

/// Processes an Audio Unit from a processing thread.
#[derive(Clone)]
pub struct Processor {
    engine: Arc<Mutex<Engine>>,
    /// The engine's invalidation flag, read without its lock.
    invalidated: Arc<AtomicBool>,
}

impl std::fmt::Debug for Processor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Processor")
            .field("engine", &Arc::as_ptr(&self.engine))
            .finish_non_exhaustive()
    }
}

impl Processor {
    /// Sticky after the system reports loss of this extension connection. A new instance is needed.
    pub(crate) fn restart_required(&self) -> bool {
        self.invalidated.load(Ordering::Acquire)
    }
    /// Processes one block; `events` go to the unit's MIDI input on port 0. `produced` receives
    /// the MIDI the unit sent on the prepared outputs.
    pub(crate) fn process(
        &self,
        context: &plughost_core::BlockContext,
        input: &[&[f32]],
        output: &mut [&mut [f32]],
        automation: &[plughost_core::ParameterChange],
        events: &plughost_core::Events,
        produced: &mut plughost_core::Events,
    ) -> Result<(), AuError> {
        produced.clear();
        lock(&self.engine).process(context, input, output, automation, events, produced)
    }

    /// Schedules normalized parameter changes for the next block.
    ///
    /// # Errors
    ///
    /// Fails before the unit is prepared, and for an unknown or read-only parameter, a value
    /// outside `0..=1`, or an offset not within the prepared maximum block size.
    pub fn schedule(&self, id: u64, offset: usize, value: f64) -> Result<(), crate::Error> {
        Ok(lock(&self.engine).schedule(id, offset, value)?)
    }

    /// The timing the owning thread last read; no call into the unit.
    pub(crate) fn timing(&self) -> Result<PluginTiming, AuError> {
        let mut engine = lock(&self.engine);
        engine.take_announced();
        engine.timing()
    }

    pub(crate) fn take_refused_events(&self) -> u64 {
        lock(&self.engine)
            .prepared
            .as_ref()
            .and_then(|prepared| prepared.midi_output.as_ref())
            .map_or(0, midi_output::Output::take_refused)
    }
}

fn read_latency(unit: &AUAudioUnit, sample_rate: f64) -> u32 {
    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
    latency_frames(unsafe { unit.latency() }, sample_rate)
}

fn read_tail(unit: &AUAudioUnit, sample_rate: f64) -> Tail {
    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
    tail_frames(unsafe { unit.tailTime() }, sample_rate)
}

fn latency_frames(seconds: f64, sample_rate: f64) -> u32 {
    (seconds * sample_rate).round() as u32
}

fn tail_frames(seconds: f64, sample_rate: f64) -> Tail {
    if !seconds.is_finite() || seconds >= MAX_TAIL_SECONDS {
        Tail::Infinite
    } else {
        Tail::Samples((seconds * sample_rate).round() as u32)
    }
}

fn current_state(
    unit: &AUAudioUnit,
    purpose: plughost_core::StatePurpose,
) -> Result<Retained<State>, AuError> {
    snapshot(unit, purpose).ok_or(AuError::State)
}

fn snapshot(unit: &AUAudioUnit, purpose: plughost_core::StatePurpose) -> Option<Retained<State>> {
    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
    unsafe {
        match purpose {
            plughost_core::StatePurpose::Project => unit.fullStateForDocument(),
            _ => unit.fullState(),
        }
    }
}

/// A state restored before first allocation.
struct Restored {
    state: Retained<State>,
    purpose: plughost_core::StatePurpose,
    /// The unit's own state changed when it was restored.
    taken: bool,
}

impl Restored {
    /// `before` is the unit's state just before `state` was applied.
    fn new(
        unit: &AUAudioUnit,
        before: Option<Retained<State>>,
        state: Retained<State>,
        purpose: plughost_core::StatePurpose,
    ) -> Self {
        let taken = snapshot(unit, purpose) != before;
        Self {
            state,
            purpose,
            taken,
        }
    }
}

/// Restores `state`. A version 2 unit takes it through `kAudioUnitProperty_ClassInfo`, or for a
/// project first through `kAudioUnitProperty_ClassInfoFromDocument` when that property is
/// writable, whose status tells a state the unit refused: the bridge's `fullState` setters drop it. A version 3
/// unit takes it through those setters, and its refusal goes unnoticed, as `AUAudioUnit` has no
/// state setter that reports one.
fn apply_state(
    unit: &AUAudioUnit,
    state: &State,
    purpose: plughost_core::StatePurpose,
) -> Result<(), AuError> {
    let Some(bridge) = unit.downcast_ref::<AUAudioUnitV2Bridge>() else {
        // SAFETY: a Retained keeps the unit alive, and `state` is a live dictionary.
        unsafe {
            match purpose {
                plughost_core::StatePurpose::Project => unit.setFullStateForDocument(Some(state)),
                _ => unit.setFullState(Some(state)),
            }
        }
        return Ok(());
    };
    // SAFETY: the bridge's AudioUnit lives as long as the bridge.
    let audio_unit = unsafe { bridge.audioUnit() };
    // An NSDictionary is a CFDictionary, the property list the properties take by reference.
    let plist: *const State = state;
    let set = |property| {
        // SAFETY: the unit lives as long as the bridge, and the unit reads the local reference,
        // of the size given, to a live dictionary during the call.
        unsafe {
            AudioUnitSetProperty(
                audio_unit,
                property,
                kAudioUnitScope_Global,
                0,
                (&raw const plist).cast(),
                size_of::<*const State>() as u32,
            )
        }
    };
    let document = purpose == plughost_core::StatePurpose::Project && {
        let mut writable = 0;
        // SAFETY: the unit lives as long as the bridge, the output is a local, and a null size
        // pointer is allowed.
        let status = unsafe {
            AudioUnitGetPropertyInfo(
                audio_unit,
                kAudioUnitProperty_ClassInfoFromDocument,
                kAudioUnitScope_Global,
                0,
                std::ptr::null_mut(),
                &mut writable,
            )
        };
        status == 0 && writable != 0
    };
    // A unit that refuses the state as a document may still take it as a state of its class; one
    // that refuses it as a document until it is initialized still says so when it fails both.
    let status = match document {
        true => match set(kAudioUnitProperty_ClassInfoFromDocument) {
            0 => 0,
            status if status == kAudioUnitErr_Uninitialized => {
                match set(kAudioUnitProperty_ClassInfo) {
                    0 => 0,
                    _ => kAudioUnitErr_Uninitialized,
                }
            }
            _ => set(kAudioUnitProperty_ClassInfo),
        },
        false => set(kAudioUnitProperty_ClassInfo),
    };
    match status {
        0 => Ok(()),
        status => Err(AuError::StateRefused(status)),
    }
}
