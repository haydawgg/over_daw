//! A plugin's processing side, shared between the thread that owns the plugin and one processing
//! thread.
//!
//! Lock ownership, following the VST3 threading model: the engine mutex guards the processor and
//! the component's processing lifecycle. `process` holds it for one block; the owning thread takes
//! it for `setupProcessing`, `setActive`, `setProcessing`, bus negotiation, component state, and
//! the flush that delivers pending edits. The edit controller is never called under this mutex
//! nor from the processing thread: the owning thread calls it directly, and values the processor
//! reports back reach it through [`ParameterCache`]. The latency and tail getters are owning
//! thread calls too: the latency is read as the plugin activates, the tail when the owning thread
//! asks for the timing, under this mutex so not while a block processes, and the processing
//! thread reads both from [`Prepared`]. The bus, event bus and sample size queries VST3 allows
//! only while the processor does not process are read before the plugin activates and answered
//! from [`Prepared`] while it is prepared.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use super::audio::Queried;
use super::{int32, uint32};
use plughost_core::render::Tail;
use plughost_core::{
    AudioBusInfo, AudioConfig, AudioDirection, EventData, ExpressionKind, Layout, Message,
    ParameterChange, PluginTiming, ProcessConfig, ProcessMode, Sample, SampleFormat,
};
use vst3::Steinberg::Vst::ControllerNumbers_::{
    kAfterTouch, kCountCtrlNumber, kCtrlProgramChange, kPitchBend,
};
use vst3::Steinberg::Vst::DataEvent_::DataTypes_;
use vst3::Steinberg::Vst::Event_::{EventTypes, EventTypes_};
use vst3::Steinberg::Vst::ProcessContext_::StatesAndFlags_;
use vst3::Steinberg::Vst::{
    AudioBusBuffers, DataEvent, Event, Event__type0, IAudioProcessor, IAudioProcessorTrait,
    IComponentTrait, NoteExpressionValueEvent, NoteOffEvent, NoteOnEvent, ParamID,
    PolyPressureEvent, ProcessContext, ProcessData, ProcessModes_, ProcessSetup, RestartFlags_,
    SymbolicSampleSizes_, kInfiniteTail,
};
use vst3::Steinberg::kResultOk;
use vst3::{ComPtr, ComWrapper};

use super::buffers::AudioBuffers;
use super::errors::Vst3Error;
use super::host::{ComponentHandler, EventList, OutputEventList, ParameterChanges, ParameterInput};
use super::input_notes::InputNotes;
use super::instance::{
    Instance, MidiAssignment, midi_assignments, note_expression_ranges, physical_ui_mappings,
};
use super::midi_learn::LiveControllers;
use super::note_expression;
use super::parameter_cache::ParameterCache;
use crate::mpe::{CarriedZone, MAX_EXPANSION, MpeInput};

const RESTART_REQUIRED: i32 = RestartFlags_::kIoChanged | RestartFlags_::kReloadComponent;

pub(crate) struct Engine {
    /// `None` once the plugin is closed. The owning thread takes the instance out for queries
    /// it may make while the plugin processes (see [`Engine::handle`]).
    pub instance: Option<Arc<Instance>>,
    pub prepared: Option<Prepared>,
    /// Blocks go on while a restart request waits (see `BlockProcessor::defer_restart`).
    pub restart_deferred: bool,
    /// Where blocks queue the controllers no MIDI mapping assigns, for a controller that
    /// implements MIDI learn (see `BlockProcessor::set_midi_learn`).
    pub midi_learn: Option<Arc<LiveControllers>>,
    /// Whether the application turned MPE on (see `BlockProcessor::set_mpe`).
    pub mpe: bool,
    /// The MPE zones the next preparation starts from: those of the last one, or another
    /// instance's (see `BlockProcessor::set_mpe_zones`).
    pub mpe_zones: Vec<[CarriedZone; 2]>,
}

pub(crate) struct Prepared {
    pub config: ProcessConfig,
    pub audio_config: AudioConfig,
    pub audio_buses: Vec<AudioBusInfo>,
    /// The other queries, read before the plugin activated.
    pub queried: Queried,
    pub context_requirements: Option<u32>,
    /// The latency the plugin reported as it activated, which holds until it activates again.
    latency: u32,
    tail: Tail,
    buffers: AudioBuffers,
    position: i64,
    parameters: Arc<ParameterCache>,
    /// Per cached parameter: the value the processor has, as far as the host knows.
    held: Vec<Held>,
    /// Metadata indices whose queue was resolved during the last assembly, including flushes.
    queued: Vec<usize>,
    /// The controller's edits the last block sent, kept queued until it succeeds; room for every
    /// pending edit, so copying them does not allocate.
    sent: Vec<(ParamID, vst3::Steinberg::Vst::ParamValue)>,
    /// The handler's count of takes when they were copied.
    taken: u64,
    values_generation: u32,
    /// The block's validated automation: parameter index, offset, value.
    automation: Vec<(usize, i32, f64)>,
    /// Translated block inputs, reused after their native event count has been checked.
    inputs: Vec<(usize, NativeInput)>,
    /// The staged block's MIDI system messages, which VST3 has no event for.
    undelivered_system: u64,
    changes: ComWrapper<ParameterChanges>,
    output_changes: ComWrapper<ParameterChanges>,
    events: ComWrapper<EventList>,
    /// The notes `events` started and have not ended.
    notes: InputNotes,
    /// Where a block's notes are followed while its native events are counted.
    counted: InputNotes,
    output_events: ComWrapper<OutputEventList>,
    /// Per event input port, whether it is active; events reach only active ports.
    pub event_inputs: Vec<bool>,
    /// Event input buses the plugin declares. A controller-only port beyond them takes
    /// controllers alone.
    pub event_buses: usize,
    /// MIDI controller assignments by (event bus, channel, controller number).
    pub midi_assignments: HashMap<(u8, u8, u8), MidiAssignment>,
    /// The ranges the plugin gives its own note expressions.
    pub expression_ranges: note_expression::Ranges,
    /// MPE, for a plugin with note expressions.
    pub mpe: Option<Box<MpeInput>>,
    /// What an event the MPE takes becomes.
    expanded: Vec<plughost_core::Event<'static>>,
}

/// A parameter's last point sent to the processor: its value (NaN when unknown) and the block
/// position and offset it was sent at.
#[derive(Clone, Copy)]
struct Held {
    value: f64,
    block: i64,
    offset: i32,
    /// The queue resolved for this parameter, cleared before the next input assembly.
    queue: Option<usize>,
}

impl Held {
    /// The point that keeps the previous value until a new point at `offset` of the block at
    /// `position`: none at the start of the block, when the value is unknown, or when this block
    /// already has a point right before or at `offset`.
    fn hold_before(self, position: i64, offset: i32) -> Option<(i32, f64)> {
        let queued_before = self.block == position && self.offset >= offset - 1;
        (offset > 0 && !self.value.is_nan() && !queued_before).then_some((offset - 1, self.value))
    }
}

const UNKNOWN: Held = Held {
    value: f64::NAN,
    block: -1,
    offset: 0,
    queue: None,
};

#[cfg(test)]
#[path = "engine_tests.rs"]
mod tests;

pub(crate) type Shared = Arc<Mutex<Engine>>;

pub(crate) fn lock(engine: &Shared) -> MutexGuard<'_, Engine> {
    engine
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Engine {
    /// Turns MPE on or off, unless it already is (see `BlockProcessor::set_mpe`).
    pub fn set_mpe(&mut self, enabled: bool) {
        if self.mpe == enabled {
            return;
        }
        self.mpe = enabled;
        self.mpe_zones.clear();
        if let Some(mpe) = self
            .prepared
            .as_mut()
            .and_then(|prepared| prepared.mpe.as_mut())
        {
            mpe.set(enabled);
        }
    }

    pub fn instance(&self) -> Result<&Instance, Vst3Error> {
        self.instance.as_deref().ok_or(Vst3Error::Closed)
    }

    /// The instance, for the owning thread's calls without the engine lock, which the processing
    /// thread takes for each block: `getState`, which VST3 allows while the processor processes,
    /// and the queries while the plugin is not prepared and nothing processes.
    pub fn handle(&self) -> Result<Arc<Instance>, Vst3Error> {
        self.instance.clone().ok_or(Vst3Error::Closed)
    }

    /// Negotiates the main bus layouts, sets up processing, and activates the plugin.
    pub fn prepare(
        &mut self,
        config: &ProcessConfig,
        parameters: &Arc<ParameterCache>,
    ) -> Result<(), Vst3Error> {
        let audio = self.instance()?.main_audio_config(config)?;
        self.prepare_audio(&audio, parameters)?;
        if let Some(prepared) = &mut self.prepared {
            prepared.config = *config;
        }
        Ok(())
    }

    pub fn prepare_audio(
        &mut self,
        config: &AudioConfig,
        parameters: &Arc<ParameterCache>,
    ) -> Result<Vec<AudioBusInfo>, Vst3Error> {
        config.validate().map_err(Vst3Error::Input)?;
        if config.configuration.is_some() {
            return Err(Vst3Error::AudioConfigurationsUnsupported);
        }
        self.unprepare();
        let instance = self.instance()?;
        let queried = instance.queried()?;
        instance.handler.take_restart_flags();
        let processor = &instance.processor;
        if process_mode(config.mode).is_none() {
            return Err(Vst3Error::ProcessModeUnsupported(config.mode));
        }
        let sample_size = symbolic_sample_size(config.sample_format);
        // SAFETY: a ComPtr keeps the interface alive, and the call takes plain values.
        if unsafe { processor.canProcessSampleSize(sample_size) } != kResultOk {
            return Err(Vst3Error::SampleFormatUnsupported(config.sample_format));
        }
        let audio_buses = instance.negotiate_audio(config)?;
        let buffers = AudioBuffers::new(&audio_buses, config.sample_format, config.max_block_size)?;
        let limit = plughost_core::MAX_BLOCK_EVENTS;
        // Pending edits and the block's inputs each take up to `limit` parameters. Inputs after
        // the start of the block take a second point that holds the previous value until them.
        let changes = ComWrapper::new(ParameterChanges::new(2 * limit, 3 * limit)?);
        let output_changes = ComWrapper::new(ParameterChanges::latest(limit)?);
        // A note off or an expression without an ID becomes one event per note on its key.
        let events = ComWrapper::new(EventList::new(2 * limit)?);
        let notes = InputNotes::new()?;
        let counted = InputNotes::new()?;
        let output_events = ComWrapper::new(OutputEventList::new()?);
        let automation = scratch(limit)?;
        let queued = scratch(2 * limit)?;
        let inputs = scratch(2 * limit)?;
        let mut setup = ProcessSetup {
            processMode: process_mode(config.mode).unwrap_or_default(),
            symbolicSampleSize: sample_size,
            maxSamplesPerBlock: config.max_block_size as i32,
            sampleRate: config.sample_rate,
        };
        // SAFETY: a ComPtr keeps the interface alive, and `setup` is a local.
        let result = unsafe { processor.setupProcessing(&mut setup) };
        if result != kResultOk {
            return Err(Vst3Error::SetupRejected(result));
        }
        let event_inputs = instance.activate_events(&config.events)?;
        let event_buses = instance.event_buses();
        let midi_assignments = midi_assignments(&instance.controller, parameters, &event_inputs);
        let expression_ranges = note_expression_ranges(&instance.controller, event_buses);
        let mpe = physical_ui_mappings(&instance.controller, event_buses).map(|gestures| {
            let mut mpe = Box::new(MpeInput::new(gestures, self.mpe));
            mpe.set_zones(&self.mpe_zones);
            mpe
        });
        let expanded = scratch(if mpe.is_some() { MAX_EXPANSION } else { 0 })?;
        // SAFETY: a ComPtr keeps the interface alive, and the call takes plain values.
        let result = unsafe { instance.component.setActive(1) };
        if result != kResultOk {
            return Err(Vst3Error::Activate(result));
        }
        let latency = activated(processor);
        let tail = tail(processor);
        // Restart requests made while taking this configuration are about the configuration
        // itself; kept, they would ask for the same preparation again forever.
        instance.handler.take_restart_flags();
        self.prepared = Some(Prepared {
            config: ProcessConfig::new(
                config.sample_rate,
                config.max_block_size,
                config.sample_format,
                main_layout(&audio_buses, AudioDirection::Input),
                main_layout(&audio_buses, AudioDirection::Output),
            )
            .with_mode(config.mode),
            audio_config: config.clone(),
            audio_buses: audio_buses.clone(),
            queried,
            context_requirements: {
                use vst3::Steinberg::Vst::{
                    IProcessContextRequirements, IProcessContextRequirementsTrait,
                };
                processor
                    .cast::<IProcessContextRequirements>()
                    // SAFETY: a ComPtr keeps the interface alive, and the call takes no arguments.
                    .map(|requirements| unsafe { requirements.getProcessContextRequirements() })
            },
            latency,
            tail,
            buffers,
            position: 0,
            parameters: Arc::clone(parameters),
            held: vec![UNKNOWN; parameters.len()],
            queued,
            sent: Vec::with_capacity(plughost_core::MAX_BLOCK_EVENTS),
            taken: 0,
            values_generation: instance.handler.values_generation(),
            automation,
            inputs,
            undelivered_system: 0,
            changes,
            output_changes,
            events,
            notes,
            counted,
            output_events,
            event_inputs,
            event_buses,
            midi_assignments,
            expression_ranges,
            mpe,
            expanded,
        });
        Ok(audio_buses)
    }

    /// Stops processing and deactivates the plugin.
    pub fn unprepare(&mut self) {
        if let Some(mpe) = self
            .prepared
            .as_ref()
            .and_then(|prepared| prepared.mpe.as_ref())
        {
            self.mpe_zones = mpe.zones();
        }
        if let (Some(_), Some(instance)) = (self.prepared.take(), &self.instance) {
            // SAFETY: ComPtrs keep the interfaces alive, and the calls take plain values.
            unsafe {
                instance.processor.setProcessing(0);
                instance.component.setActive(0);
            }
        }
    }

    /// Clears the processor's internal audio state the way VST3 defines it: deactivating and
    /// reactivating keeps the configuration and parameters. Does nothing unless prepared.
    pub fn reset(&mut self) -> Result<(), Vst3Error> {
        let instance = self.instance()?;
        if self.prepared.is_none() {
            return Ok(());
        }
        // Activating again applies a changed latency but not a new bus configuration, so a
        // restart the plugin asked for before still stands.
        let requested = instance.handler.restart_flags() & RESTART_REQUIRED;
        let activation = {
            let _call = crate::float_mode::PluginCall::enter();
            // SAFETY: ComPtrs keep the interfaces alive, and the calls take plain values.
            let result = unsafe {
                instance.processor.setProcessing(0);
                instance.component.setActive(0);
                instance.component.setActive(1)
            };
            if result == kResultOk {
                Ok(activated(&instance.processor))
            } else {
                Err(result)
            }
        };
        let latency = match activation {
            Ok(latency) => latency,
            Err(result) => {
                if let Some(mpe) = self.prepared.take().and_then(|prepared| prepared.mpe) {
                    self.mpe_zones = mpe.zones();
                }
                return Err(Vst3Error::Activate(result));
            }
        };
        let tail = tail(&instance.processor);
        // Requests made while activating again are about the configuration it keeps.
        instance.handler.take_restart_flags();
        instance.handler.restore_restart_flags(requested);
        if let Some(prepared) = &mut self.prepared {
            prepared.notes.clear();
            prepared.output_events.forget_notes();
            if let Some(mpe) = &mut prepared.mpe {
                mpe.end_notes();
            }
            prepared.latency = latency;
            prepared.tail = tail;
        }
        Ok(())
    }

    /// Processes one block; `produced` receives the plugin's output events in offset order, on
    /// their event bus indices.
    pub fn process<S: Sample>(
        &mut self,
        context: &plughost_core::BlockContext,
        input: &[&[S]],
        output: &mut [&mut [S]],
        changes: &[ParameterChange],
        events: &plughost_core::Events,
        produced: &mut plughost_core::Events,
    ) -> Result<(), Vst3Error> {
        produced.clear();
        let instance = self.instance.as_ref().ok_or(Vst3Error::Closed)?;
        // The owning thread deactivates and prepares again; the processing thread only reports,
        // unless the restart is deferred.
        let flags = instance.handler.restart_flags();
        if !self.restart_deferred && flags & RESTART_REQUIRED != 0 {
            return Err(Vst3Error::RestartRequired(flags));
        }
        let learn = self.midi_learn.as_deref();
        let prepared = self.prepared.as_mut().ok_or(Vst3Error::NotPrepared)?;
        if S::FORMAT != prepared.config.sample_format {
            return Err(Vst3Error::Input(
                plughost_core::InputError::AudioSampleFormat,
            ));
        }
        plughost_core::internal::validate_block(
            context,
            prepared.config.sample_rate,
            changes.len(),
            events,
            |port| prepared.event_inputs.get(port).copied().unwrap_or(false),
        )
        .map_err(Vst3Error::Input)?;
        let frames = context.frames;
        if !plughost_core::internal::buffers_fit(
            input,
            output,
            prepared.buffers.channels(),
            frames,
            prepared.config.max_block_size,
        ) {
            return Err(Vst3Error::Input(plughost_core::InputError::AudioBuffers));
        }
        if !plughost_core::internal::changes_fit(changes, frames) {
            return Err(Vst3Error::Input(plughost_core::InputError::Automation));
        }
        if frames == 0 {
            return Ok(());
        }
        // A note off or an expression without an ID becomes one event per note on its key.
        if prepared.stage_inputs(events) > prepared.events.limit() {
            return Err(Vst3Error::Input(plughost_core::InputError::EventCapacity));
        }
        prepared.stage_automation(changes)?;
        prepared.buffers.bind(input, output, 0..frames)?;
        // The block goes to the processor now; its system messages do not.
        instance
            .handler
            .add_undelivered_system_messages(prepared.undelivered_system);
        {
            // The cloned COM owner lets the writer borrow the queues while Prepared updates
            // held values and notes. Its locks are released before any plugin callback.
            let changes = prepared.changes.clone();
            let mut input = changes.begin_input();
            prepared.begin(&instance.handler, &mut input);
            prepared.push_inputs(&mut input, learn);
        }
        let result = call_process(instance, prepared, context);
        prepared.buffers.clear();
        prepared.position += frames as i64;
        prepared.take_outputs(&instance.handler);
        if result != kResultOk {
            prepared.output_events.discard();
            return Err(Vst3Error::Process(result));
        }
        prepared.delivered(&instance.handler);
        prepared.output_events.take(produced, frames);
        Ok(())
    }

    /// Delivers edits that have not reached the processor yet, with a process call that carries
    /// no audio (`numSamples = 0`). Events the plugin outputs meanwhile go with the next block.
    pub fn flush(&mut self, parameters: &ParameterCache) -> Result<(), Vst3Error> {
        let instance = self.instance.as_ref().ok_or(Vst3Error::Closed)?;
        if !instance.handler.has_pending() {
            return Ok(());
        }
        let Some(prepared) = self.prepared.as_mut() else {
            return flush_inactive(instance, parameters);
        };
        {
            let changes = prepared.changes.clone();
            let mut input = changes.begin_input();
            prepared.begin(&instance.handler, &mut input);
        }
        let result = call_process(instance, prepared, &plughost_core::BlockContext::new(0));
        prepared.take_outputs(&instance.handler);
        if result != kResultOk {
            return Err(Vst3Error::Process(result));
        }
        prepared.delivered(&instance.handler);
        Ok(())
    }

    /// The timing read on the owning thread; no native call. A latency the plugin announced with
    /// `kLatencyChanged` is valid once it activates again (VST3 asks the host to deactivate and
    /// activate it), so it is pending until then.
    pub fn timing(&self) -> Result<PluginTiming, Vst3Error> {
        let flags = self.instance()?.handler.restart_flags();
        let prepared = self.prepared.as_ref().ok_or(Vst3Error::NotPrepared)?;
        let mut timing = PluginTiming::new(prepared.latency, prepared.tail);
        timing.restart_required = flags & RESTART_REQUIRED != 0;
        timing.latency_changed = flags & RestartFlags_::kLatencyChanged != 0;
        Ok(timing)
    }

    /// Reads the prepared plugin's tail again, under the engine lock so not while it processes
    /// a block: VST3 has no notification for it.
    pub fn read_tail(&mut self) {
        if let (Some(prepared), Some(instance)) = (&mut self.prepared, &self.instance) {
            prepared.tail = tail(&instance.processor);
        }
    }
}

pub(crate) fn tail(processor: &ComPtr<IAudioProcessor>) -> Tail {
    // SAFETY: a ComPtr keeps the interface alive, and the call takes plain values.
    match unsafe { processor.getTailSamples() } {
        samples if samples == kInfiniteTail => Tail::Infinite,
        samples => Tail::Samples(samples),
    }
}

/// The processing setup of a flush or a state restore while unprepared. No audio is processed.
const FLUSH_SETUP: (f64, i32) = (48_000.0, 512);

/// Tells an unprepared plugin a sample rate and block size, without activating it. Some plugins
/// (LSP's) crash or refuse a state that arrives before their first `setupProcessing`; preparing
/// sets the real values up afterwards. A plugin that rejects this setup is left as it was.
pub(super) fn set_up_unprepared(instance: &Instance) {
    // SAFETY: a ComPtr keeps the interface alive, and the setup is a local.
    let _ = unsafe { instance.processor.setupProcessing(&mut flush_setup()) };
}

fn flush_setup() -> ProcessSetup {
    let (sample_rate, max_block_size) = FLUSH_SETUP;
    ProcessSetup {
        processMode: int32(ProcessModes_::kOffline),
        symbolicSampleSize: int32(SymbolicSampleSizes_::kSample32),
        maxSamplesPerBlock: max_block_size,
        sampleRate: sample_rate,
    }
}

/// Delivers pending edits to an unprepared plugin the way the SDK's validator flushes: activated
/// on its current buses for one process call without audio buffers, then deactivated.
fn flush_inactive(instance: &Instance, parameters: &ParameterCache) -> Result<(), Vst3Error> {
    let limit = plughost_core::MAX_BLOCK_EVENTS;
    let changes = ComWrapper::new(ParameterChanges::new(limit, limit)?);
    let output_changes = ComWrapper::new(ParameterChanges::latest(limit)?);
    let events = ComWrapper::new(EventList::new(limit)?);
    let output_events = ComWrapper::new(OutputEventList::new()?);
    let processor = &instance.processor;
    let mut setup = flush_setup();
    // SAFETY: a ComPtr keeps the interface alive, and `setup` is a local.
    let result = unsafe { processor.setupProcessing(&mut setup) };
    if result != kResultOk {
        return Err(Vst3Error::SetupRejected(result));
    }
    let result = {
        let _call = crate::float_mode::PluginCall::enter();
        // SAFETY: a ComPtr keeps the interface alive, and the call takes plain values.
        let result = unsafe { instance.component.setActive(1) };
        if result == kResultOk {
            activated(processor);
        }
        result
    };
    if result != kResultOk {
        return Err(Vst3Error::Activate(result));
    }
    let mut sent = Vec::with_capacity(limit);
    let taken = instance.handler.copy_pending(&mut sent);
    for &(id, value) in &sent {
        changes.push(id, 0, value);
    }
    let mut context = process_context(FLUSH_SETUP.0, 0);
    let mut data = ProcessData {
        processMode: setup.processMode,
        symbolicSampleSize: setup.symbolicSampleSize,
        numSamples: 0,
        numInputs: 0,
        numOutputs: 0,
        inputs: std::ptr::null_mut(),
        outputs: std::ptr::null_mut(),
        inputParameterChanges: ParameterChanges::ptr(&changes),
        outputParameterChanges: ParameterChanges::ptr(&output_changes),
        inputEvents: EventList::ptr(&events),
        outputEvents: OutputEventList::ptr(&output_events),
        processContext: &mut context,
    };
    let result = {
        let _call = crate::float_mode::PluginCall::enter();
        // SAFETY: ComPtrs keep the interfaces alive; `data` points to locals and to lists that
        // outlive the call.
        unsafe {
            let result = processor.process(&mut data);
            processor.setProcessing(0);
            instance.component.setActive(0);
            result
        }
    };
    output_changes.each_last_value(|id, value| {
        if let Some(index) = parameters.index(u64::from(id)) {
            parameters.hand_to_controller(index, value, true);
        }
    });
    if result != kResultOk {
        return Err(Vst3Error::Process(result));
    }
    instance.handler.forget_delivered(&sent, taken);
    Ok(())
}

/// Starts processing an activated plugin and returns its latency. The SDK's call sequence reads
/// the latency after every `setActive(true)` and before the first process call, which may be a
/// parameter flush.
fn activated(processor: &ComPtr<IAudioProcessor>) -> u32 {
    // SAFETY: ComPtrs keep the interface alive, and the calls take plain values.
    unsafe {
        let latency = processor.getLatencySamples();
        // Plugins without a processing state return kNotImplemented, which is not an error.
        processor.setProcessing(1);
        latency
    }
}

fn main_layout(buses: &[AudioBusInfo], direction: AudioDirection) -> Layout {
    buses
        .iter()
        .find(|bus| {
            bus.direction == direction
                && bus.role == plughost_core::AudioBusRole::Main
                && bus.active == Some(true)
        })
        .and_then(|bus| bus.layout)
        .unwrap_or(Layout::None)
}

/// Processes a plugin on a thread other than the one that owns it, for example while its editor
/// runs on the main thread. Calls wait for any other processor call on the same plugin. Once the
/// plugin is dropped, calls fail with `FailureKind::Closed`.
#[derive(Clone)]
pub struct Processor {
    engine: Shared,
}

impl std::fmt::Debug for Processor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Processor")
            .field("engine", &Arc::as_ptr(&self.engine))
            .finish_non_exhaustive()
    }
}

impl Processor {
    pub(crate) fn new(engine: &Shared) -> Processor {
        Processor {
            engine: Arc::clone(engine),
        }
    }

    /// See [`crate::vst3::Plugin::process`]. Channels are flattened in native active-bus order.
    pub(crate) fn process<S: Sample>(
        &self,
        context: &plughost_core::BlockContext,
        input: &[&[S]],
        output: &mut [&mut [S]],
        changes: &[ParameterChange],
        events: &plughost_core::Events,
        produced: &mut plughost_core::Events,
    ) -> Result<(), Vst3Error> {
        lock(&self.engine).process(context, input, output, changes, events, produced)
    }

    pub(crate) fn timing(&self) -> Result<PluginTiming, Vst3Error> {
        lock(&self.engine).timing()
    }

    pub(crate) fn take_refused_events(&self) -> u64 {
        lock(&self.engine)
            .prepared
            .as_ref()
            .map_or(0, |prepared| prepared.output_events.take_refused())
    }

    pub(crate) fn defer_restart(&self, deferred: bool) {
        lock(&self.engine).restart_deferred = deferred;
    }

    pub(crate) fn set_mpe(&self, enabled: bool) {
        lock(&self.engine).set_mpe(enabled);
    }

    pub(crate) fn mpe_zones(&self) -> Vec<[CarriedZone; 2]> {
        let engine = lock(&self.engine);
        match engine
            .prepared
            .as_ref()
            .and_then(|prepared| prepared.mpe.as_ref())
        {
            Some(mpe) => mpe.zones(),
            None => engine.mpe_zones.clone(),
        }
    }

    pub(crate) fn set_mpe_zones(&self, zones: &[[CarriedZone; 2]]) {
        let mut engine = lock(&self.engine);
        engine.mpe_zones = zones.to_vec();
        if let Some(mpe) = engine
            .prepared
            .as_mut()
            .and_then(|prepared| prepared.mpe.as_mut())
        {
            mpe.set_zones(zones);
        }
    }

    pub(crate) fn set_midi_learn(&self, enabled: bool) {
        if let Some(learn) = &lock(&self.engine).midi_learn {
            learn.set_enabled(enabled);
        }
    }

    /// The plugin asked to be prepared again (changed buses or a reload request).
    pub(crate) fn restart_required(&self) -> bool {
        lock(&self.engine)
            .instance()
            .is_ok_and(|instance| instance.handler.restart_flags() & RESTART_REQUIRED != 0)
    }
}

#[derive(Clone, Copy)]
enum NativeInput {
    Note(Event),
    /// A note expression value without an ID, for the notes on this channel and key.
    KeyExpression(Event, i16, i16),
    Parameter(ParamID, i32, f64),
    /// A MIDI controller the MIDI mapping does not assign: event bus, channel and VST3
    /// controller number.
    Unassigned(u8, u8, u8),
}

const NOTE_ON: u32 = uint32(EventTypes_::kNoteOnEvent);
const NOTE_OFF: u32 = uint32(EventTypes_::kNoteOffEvent);

fn scratch<T>(limit: usize) -> Result<Vec<T>, Vst3Error> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(limit)
        .map_err(|_| Vst3Error::EventStorage)?;
    Ok(values)
}

impl Prepared {
    /// Switches to a list the owning thread read again after the controller changed it.
    pub fn set_parameters(&mut self, parameters: &Arc<ParameterCache>) {
        self.held = vec![UNKNOWN; parameters.len()];
        self.queued.clear();
        self.parameters = Arc::clone(parameters);
    }

    /// The processor's values changed in a way the host did not send (restored state).
    pub fn forget_held_values(&mut self) {
        self.held.fill(UNKNOWN);
    }

    /// Takes the controller's values, read at `generation`, as the processor's: a first point
    /// after the start of a block then holds them until it instead of ramping from wherever the
    /// plugin is. `values` follow the cached parameter list and were read after the controller
    /// took the values handed to it: a parameter with a value handed since then, by a block that
    /// ran while they were read, keeps the newer value that block left.
    pub fn seed_held_values(&mut self, values: &[f64], generation: u32) {
        if values.len() != self.held.len() {
            return;
        }
        for (index, (held, &value)) in self.held.iter_mut().zip(values).enumerate() {
            if self.parameters.handed(index) {
                continue;
            }
            *held = Held {
                value,
                block: -1,
                offset: 0,
                queue: None,
            };
        }
        self.values_generation = generation;
    }

    /// Validates every automation point before the block consumes pending edits.
    fn stage_automation(&mut self, changes: &[ParameterChange]) -> Result<(), Vst3Error> {
        self.automation.clear();
        for change in changes {
            let index = self.parameters.index(change.id).ok_or(Vst3Error::Input(
                plughost_core::InputError::UnknownParameter { id: change.id },
            ))?;
            let value = self
                .parameters
                .info(index)
                .automation_value(change.value)
                .map_err(Vst3Error::Input)?;
            self.automation.push((index, change.offset as i32, value));
        }
        Ok(())
    }

    /// Clears the queues and sends the controller's pending edits at the start of the block,
    /// keeping them queued until the block succeeds ([`Prepared::delivered`]).
    fn begin(&mut self, handler: &ComponentHandler, changes: &mut ParameterInput<'_>) {
        for index in self.queued.drain(..) {
            self.held[index].queue = None;
        }
        self.output_changes.clear();
        self.events.clear();
        let generation = handler.values_generation();
        if generation != self.values_generation {
            self.values_generation = generation;
            self.forget_held_values();
        }
        let mut sent = std::mem::take(&mut self.sent);
        self.taken = handler.copy_pending(&mut sent);
        for &(id, value) in &sent {
            let queue = changes.push(id, 0, value);
            if let Some(index) = self.parameters.index(u64::from(id)) {
                if self.held[index].queue.is_none() && queue.is_some() {
                    self.queued.push(index);
                }
                self.held[index] = Held {
                    value,
                    block: self.position,
                    offset: 0,
                    queue,
                };
            }
        }
        self.sent = sent;
    }

    /// Forgets the controller's edits the block delivered, once it succeeded.
    fn delivered(&self, handler: &ComponentHandler) {
        handler.forget_delivered(&self.sent, self.taken);
    }

    /// Queues the staged automation and inputs in offset order; automation goes first at equal
    /// offsets. Controllers the MIDI mapping does not assign go to `learn`, which queues them
    /// while enabled.
    fn push_inputs(&mut self, changes: &mut ParameterInput<'_>, learn: Option<&LiveControllers>) {
        let mut staged = 0;
        for input in 0..self.inputs.len() {
            let (event_offset, event) = self.inputs[input];
            while let Some(&(index, offset, value)) = self.automation.get(staged)
                && offset as usize <= event_offset
            {
                self.push_point(changes, index, offset, value);
                staged += 1;
            }
            match event {
                NativeInput::Note(note) => self.push_note(note),
                NativeInput::KeyExpression(expression, channel, pitch) => {
                    for id in self.notes.ids(expression.busIndex, channel, pitch) {
                        // SAFETY: `native` built this event as a note expression value.
                        let mut value = unsafe { expression.__field0.noteExpressionValue };
                        value.noteId = id;
                        self.events.push(Event {
                            __field0: Event__type0 {
                                noteExpressionValue: value,
                            },
                            ..expression
                        });
                    }
                }
                NativeInput::Parameter(id, offset, value) => {
                    match self.parameters.index(u64::from(id)) {
                        Some(index) => self.push_point(changes, index, offset, value),
                        None => {
                            changes.push(id, offset, value);
                        }
                    }
                }
                NativeInput::Unassigned(bus, channel, controller) => {
                    if let Some(learn) = learn {
                        learn.push(bus, channel, controller);
                    }
                }
            }
        }
        self.inputs.clear();
        if let Some(mpe) = &mut self.mpe {
            mpe.commit();
        }
        while let Some(&(index, offset, value)) = self.automation.get(staged) {
            self.push_point(changes, index, offset, value);
            staged += 1;
        }
    }

    /// Translates the inputs once and counts their expansion on a copy of the tracked notes,
    /// so a block that does not fit is refused before it changes anything, and counts the MIDI
    /// system messages, which VST3 has no event for. SysEx pointers remain valid through this
    /// process call; staged inputs are overwritten before every use.
    fn stage_inputs(&mut self, events: &plughost_core::Events) -> usize {
        self.inputs.clear();
        self.undelivered_system = 0;
        if let Some(mpe) = &mut self.mpe {
            mpe.begin();
        }
        if events.is_empty() {
            return 0;
        }
        self.counted.copy_from(&self.notes);
        let mut count = 0;
        let mut expanded = std::mem::take(&mut self.expanded);
        for event in events {
            if matches!(event.data, EventData::Midi([0xF0..=0xFF, _, _])) {
                self.undelivered_system += 1;
                continue;
            }
            expanded.clear();
            let converted = self
                .mpe
                .as_mut()
                .is_some_and(|mpe| mpe.convert(&event, &mut expanded));
            if converted {
                for event in &expanded {
                    self.stage(event, &mut count);
                }
            } else {
                self.stage(&event, &mut count);
            }
        }
        self.expanded = expanded;
        count
    }

    /// Stages one event, counting the native events it becomes in `count`; past the room for
    /// staged inputs, it counts more than a block holds instead.
    fn stage(&mut self, event: &plughost_core::Event<'_>, count: &mut usize) {
        let Some(native) = self.translate(event) else {
            return;
        };
        if self.inputs.len() == self.inputs.capacity() {
            *count = (*count).max(self.events.limit() + 1);
            return;
        }
        self.inputs.push((event.offset, native));
        match native {
            NativeInput::Note(note) => match u32::from(note.r#type) {
                NOTE_ON => {
                    // SAFETY: `native` built this event with this type, so this union field is
                    // the one set.
                    let on = unsafe { note.__field0.noteOn };
                    self.counted
                        .note_on(note.busIndex, on.channel, on.pitch, on.noteId);
                    *count += 1;
                }
                NOTE_OFF => {
                    // SAFETY: `native` built this event with this type, so this union field is
                    // the one set.
                    let off = unsafe { note.__field0.noteOff };
                    self.counted.note_off(
                        note.busIndex,
                        off.channel,
                        off.pitch,
                        off.noteId,
                        |_| *count += 1,
                    );
                }
                _ => *count += 1,
            },
            NativeInput::KeyExpression(expression, channel, pitch) => {
                *count += self
                    .counted
                    .ids(expression.busIndex, channel, pitch)
                    .count();
            }
            NativeInput::Parameter(..) | NativeInput::Unassigned(..) => {}
        }
    }

    /// Queues a note event, following the notes it starts and ends. A note off without an ID
    /// ends each note on its key by that note's ID.
    fn push_note(&mut self, event: Event) {
        let (notes, events) = (&mut self.notes, &self.events);
        match u32::from(event.r#type) {
            NOTE_ON => {
                // SAFETY: the event was built with this type, so this union field is the one set.
                let on = unsafe { event.__field0.noteOn };
                notes.note_on(event.busIndex, on.channel, on.pitch, on.noteId);
                events.push(event);
            }
            NOTE_OFF => {
                // SAFETY: the event was built with this type, so this union field is the one set.
                let off = unsafe { event.__field0.noteOff };
                notes.note_off(event.busIndex, off.channel, off.pitch, off.noteId, |id| {
                    events.push(Event {
                        __field0: Event__type0 {
                            noteOff: NoteOffEvent { noteId: id, ..off },
                        },
                        ..event
                    });
                });
            }
            _ => events.push(event),
        }
    }

    /// Queues a point that holds from `offset` on. VST3 plugins may ramp between points, so a
    /// point after the start of the block is preceded by one that holds the previous value.
    fn push_point(
        &mut self,
        changes: &mut ParameterInput<'_>,
        index: usize,
        offset: i32,
        value: f64,
    ) {
        let id = self.parameters.native_id(index);
        let held = self.held[index];
        let queue = held.queue.or_else(|| {
            let queue = changes.slot(id);
            if queue.is_some() {
                self.queued.push(index);
            }
            queue
        });
        if let Some(queue) = queue {
            if let Some((hold, previous)) = held.hold_before(self.position, offset) {
                changes.push_at(queue, hold, previous);
            }
            changes.push_at(queue, offset, value);
        }
        self.held[index] = Held {
            value,
            block: self.position,
            offset,
            queue,
        };
        self.parameters.hand_to_controller(index, value, false);
    }

    /// Hands the processor's output parameter values to the controller and counts output events
    /// that have no MIDI form.
    fn take_outputs(&mut self, handler: &ComponentHandler) {
        let (parameters, held) = (&self.parameters, &mut self.held);
        self.output_changes.each_last_value(|id, value| {
            if let Some(index) = parameters.index(u64::from(id)) {
                held[index].value = value;
                parameters.hand_to_controller(index, value, true);
            }
        });
        handler.add_unconvertible_output_events(self.output_events.take_unconvertible());
    }

    /// The native form of a validated event on an active port. A controller-only port passes
    /// controllers alone, since it has no bus to carry notes or data.
    fn translate(&self, event: &plughost_core::Event) -> Option<NativeInput> {
        let native = self.native(event)?;
        (event.port < self.event_buses
            || matches!(
                native,
                NativeInput::Parameter(..) | NativeInput::Unassigned(..)
            ))
        .then_some(native)
    }

    /// The native form of an event. System exclusive data points into `event`, which outlives
    /// the process call. Notes keep their IDs; an expression other than pressure reaches a note
    /// by its ID alone, so one without an ID goes to the notes on its key that have one.
    fn native(&self, event: &plughost_core::Event) -> Option<NativeInput> {
        let native = |kind, body| {
            Some(NativeInput::Note(note_event(
                event.offset as i32,
                event.port as i32,
                kind,
                body,
            )))
        };
        let id = |id: Option<u32>| id.map_or(-1, |id| id as i32);
        let note_on = |channel: u8, key: u8, velocity: f32, id: i32| {
            native(
                EventTypes_::kNoteOnEvent,
                Event__type0 {
                    noteOn: NoteOnEvent {
                        channel: i16::from(channel),
                        pitch: i16::from(key),
                        tuning: 0.0,
                        velocity,
                        length: 0,
                        noteId: id,
                    },
                },
            )
        };
        let note_off = |channel: u8, key: u8, velocity: f32, id: i32| {
            native(
                EventTypes_::kNoteOffEvent,
                Event__type0 {
                    noteOff: NoteOffEvent {
                        channel: i16::from(channel),
                        pitch: i16::from(key),
                        velocity,
                        noteId: id,
                        tuning: 0.0,
                    },
                },
            )
        };
        let poly_pressure = |channel: u8, key: u8, pressure: f32, id: i32| {
            native(
                EventTypes_::kPolyPressureEvent,
                Event__type0 {
                    polyPressure: PolyPressureEvent {
                        channel: i16::from(channel),
                        pitch: i16::from(key),
                        pressure,
                        noteId: id,
                    },
                },
            )
        };
        match &event.data {
            EventData::SysEx(bytes) => {
                return native(
                    EventTypes_::kDataEvent,
                    Event__type0 {
                        data: DataEvent {
                            size: bytes.len() as u32,
                            r#type: uint32(DataTypes_::kMidiSysEx),
                            bytes: bytes.as_ptr(),
                        },
                    },
                );
            }
            EventData::NoteOn(note) => {
                return note_on(note.channel, note.key, note.velocity as f32, id(note.id));
            }
            EventData::NoteOff(note) => {
                return note_off(note.channel, note.key, note.velocity as f32, id(note.id));
            }
            // VST3 has no choke: the note ends as with a note off of no release velocity.
            EventData::Choke(note) => return note_off(note.channel, note.key, 0.0, id(note.id)),
            EventData::Expression(expression) if expression.kind == ExpressionKind::Pressure => {
                let (channel, key) = (expression.channel, expression.key);
                return poly_pressure(channel, key, expression.value as f32, id(expression.id));
            }
            EventData::Expression(expression) => {
                let value = note_event(
                    event.offset as i32,
                    event.port as i32,
                    EventTypes_::kNoteExpressionValueEvent,
                    Event__type0 {
                        noteExpressionValue: NoteExpressionValueEvent {
                            typeId: note_expression::type_id(expression.kind)?,
                            noteId: id(expression.id),
                            value: match expression.kind {
                                ExpressionKind::Custom(type_id) => {
                                    self.expression_ranges.normalized(
                                        event.port,
                                        expression.channel,
                                        type_id,
                                        expression.value,
                                    )
                                }
                                kind => note_expression::normalized(kind, expression.value),
                            },
                        },
                    },
                );
                return Some(match expression.id {
                    Some(_) => NativeInput::Note(value),
                    None => NativeInput::KeyExpression(
                        value,
                        i16::from(expression.channel),
                        i16::from(expression.key),
                    ),
                });
            }
            _ => {}
        }
        let (channel, controller, value) = match event.message() {
            Some(Message::NoteOn {
                channel,
                key,
                velocity,
            }) => return note_on(channel, key, f32::from(velocity) / 127.0, -1),
            Some(Message::NoteOff {
                channel,
                key,
                velocity,
            }) => return note_off(channel, key, f32::from(velocity) / 127.0, -1),
            Some(Message::PolyPressure {
                channel,
                key,
                pressure,
            }) => return poly_pressure(channel, key, f32::from(pressure) / 127.0, -1),
            Some(Message::ControlChange {
                channel,
                controller,
                value,
            }) => (channel, controller, u16::from(value)),
            Some(Message::ChannelPressure { channel, pressure }) => {
                (channel, kAfterTouch as u8, u16::from(pressure))
            }
            Some(Message::PitchBend { channel, value }) => (channel, kPitchBend as u8, value),
            Some(Message::ProgramChange { channel, program }) => {
                (channel, kCtrlProgramChange as u8, u16::from(program))
            }
            Some(_) | None => return None,
        };
        let bus = event.port as u8;
        Some(
            match self.midi_assignments.get(&(bus, channel, controller)) {
                Some(assignment) => {
                    let normalized = (f64::from(value) / assignment.full_scale).clamp(0.0, 1.0);
                    NativeInput::Parameter(assignment.id, event.offset as i32, normalized)
                }
                // A program change, numbered `kCountCtrlNumber`, is beyond the controller numbers
                // a controller takes as input.
                None if i32::from(controller) < int32(kCountCtrlNumber) => {
                    NativeInput::Unassigned(bus, channel, controller)
                }
                None => return None,
            },
        )
    }
}

fn note_event(offset: i32, bus: i32, kind: EventTypes, body: Event__type0) -> Event {
    Event {
        busIndex: bus,
        sampleOffset: offset,
        ppqPosition: 0.0,
        flags: 0,
        r#type: kind as u16,
        __field0: body,
    }
}

/// The VST3 processing mode, or `None` for a mode VST3 does not have.
fn process_mode(mode: ProcessMode) -> Option<i32> {
    match mode {
        ProcessMode::Offline => Some(int32(ProcessModes_::kOffline)),
        ProcessMode::Realtime => Some(int32(ProcessModes_::kRealtime)),
        _ => None,
    }
}

fn symbolic_sample_size(format: SampleFormat) -> i32 {
    match format {
        SampleFormat::F32 => int32(SymbolicSampleSizes_::kSample32),
        SampleFormat::F64 => int32(SymbolicSampleSizes_::kSample64),
        // No VST3 sample size; preparing fails with it, in `canProcessSampleSize` or in
        // `AudioBuffers::new`.
        _ => -1,
    }
}

/// Context present for every process call, including an inactive parameter flush.
fn process_context(sample_rate: f64, position: i64) -> ProcessContext {
    // SAFETY: ProcessContext is plain C data. Only the populated fields are marked valid.
    let mut context: ProcessContext = unsafe { std::mem::zeroed() };
    context.state = uint32(StatesAndFlags_::kContTimeValid);
    context.sampleRate = sample_rate;
    context.continousTimeSamples = position;
    context
}

fn call_process(
    instance: &Instance,
    prepared: &mut Prepared,
    block: &plughost_core::BlockContext,
) -> i32 {
    let config = &prepared.config;
    let mut context = process_context(config.sample_rate, prepared.position);
    if let Some(transport) = block.transport {
        context.projectTimeSamples = transport.sample_position;
        if transport.playing {
            context.state |= uint32(StatesAndFlags_::kPlaying);
        }
        if let Some(tempo) = transport.tempo {
            context.tempo = tempo;
            context.state |= uint32(StatesAndFlags_::kTempoValid);
        }
        if let Some(beat) = transport.beat_position {
            context.projectTimeMusic = beat;
            context.state |= uint32(StatesAndFlags_::kProjectTimeMusicValid);
        }
        if let Some(bar) = transport.bar_position {
            context.barPositionMusic = bar.start;
            context.state |= uint32(StatesAndFlags_::kBarPositionValid);
        }
        if let Some(meter) = transport.time_signature {
            context.timeSigNumerator = i32::from(meter.numerator);
            context.timeSigDenominator = i32::from(meter.denominator);
            context.state |= uint32(StatesAndFlags_::kTimeSigValid);
        }
        if let Some(region) = transport.loop_region {
            context.cycleStartMusic = region.start;
            context.cycleEndMusic = region.end;
            context.state |= uint32(StatesAndFlags_::kCycleActive | StatesAndFlags_::kCycleValid);
        }
    }
    let nullable = |buses: &mut [AudioBusBuffers]| {
        if buses.is_empty() {
            std::ptr::null_mut()
        } else {
            buses.as_mut_ptr()
        }
    };
    let (inputs, outputs) = if block.frames == 0 {
        (&mut [][..], &mut [][..])
    } else {
        prepared.buffers.raw()
    };
    let mut data = ProcessData {
        // Preparing refused modes VST3 does not have.
        processMode: process_mode(config.mode).unwrap_or_default(),
        symbolicSampleSize: symbolic_sample_size(config.sample_format),
        numSamples: block.frames as i32,
        numInputs: inputs.len() as i32,
        numOutputs: outputs.len() as i32,
        inputs: nullable(inputs),
        outputs: nullable(outputs),
        inputParameterChanges: ParameterChanges::ptr(&prepared.changes),
        outputParameterChanges: ParameterChanges::ptr(&prepared.output_changes),
        inputEvents: EventList::ptr(&prepared.events),
        outputEvents: OutputEventList::ptr(&prepared.output_events),
        // Always present: many plugins read the sample rate and time from it without checking.
        processContext: &mut context,
    };
    let _call = crate::float_mode::PluginCall::enter();
    // SAFETY: a ComPtr keeps the processor alive; `data` points to the prepared buffers, lists and
    // the local context, which outlive the call, and its counts match the arrays.
    unsafe { instance.processor.process(&mut data) }
}
