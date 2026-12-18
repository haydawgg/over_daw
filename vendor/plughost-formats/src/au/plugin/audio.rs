//! AU bus negotiation. Channel counts are constraints, not speaker arrangements.
use std::ops::Range;
use std::ptr::NonNull;

use objc2::rc::Retained;
use objc2::{AnyThread, Message, msg_send};
use objc2_audio_toolbox::{
    AUAudioUnit, AUAudioUnitBus, AUAudioUnitBusArray, AUAudioUnitV2Bridge, AudioUnitScope,
    AudioUnitSetProperty, kAudioUnitErr_InvalidProperty as INVALID_PROPERTY,
    kAudioUnitProperty_AudioChannelLayout, kAudioUnitScope_Input, kAudioUnitScope_Output,
    kAudioUnitType_Generator, kAudioUnitType_MIDIProcessor, kAudioUnitType_MusicDevice,
};
use objc2_avf_audio::{AVAudioChannelLayout, AVAudioFormat};
use objc2_core_audio_types::{
    AudioChannelBitmap, AudioChannelDescription, AudioChannelFlags, AudioChannelLayout,
    kAudioChannelLayoutTag_Atmos_5_1_2 as SURROUND_512,
    kAudioChannelLayoutTag_Atmos_5_1_4 as SURROUND_514,
    kAudioChannelLayoutTag_Atmos_7_1_2 as SURROUND_712,
    kAudioChannelLayoutTag_Atmos_7_1_4 as SURROUND_714,
    kAudioChannelLayoutTag_Atmos_9_1_6 as SURROUND_916,
    kAudioChannelLayoutTag_AudioUnit_7_0 as SURROUND_70,
    kAudioChannelLayoutTag_DiscreteInOrder as DISCRETE_IN_ORDER,
    kAudioChannelLayoutTag_HOA_ACN_SN3D as HOA_ACN_SN3D, kAudioChannelLayoutTag_MPEG_3_0_A as LCR,
    kAudioChannelLayoutTag_MPEG_5_0_A as SURROUND_50, kAudioChannelLayoutTag_Mono as MONO,
    kAudioChannelLayoutTag_Quadraphonic as QUAD, kAudioChannelLayoutTag_Stereo as STEREO,
    kAudioChannelLayoutTag_WAVE_5_1_A as SURROUND_51,
    kAudioChannelLayoutTag_WAVE_7_1 as SURROUND_71,
};
use objc2_foundation::{NSError, NSOSStatusErrorDomain};
use plughost_core::{
    AudioBusConfig, AudioBusInfo, AudioBusRole, AudioConfig, AudioConfiguration, AudioDirection,
    Layout, ProcessConfig, Support,
};

use super::{AuError, Plugin, describe, lock};

#[derive(Clone)]
pub(super) struct BusBuffer {
    pub index: usize,
    pub channels: Range<usize>,
    /// The portable channel of each native channel, when the orders differ.
    pub order: Option<&'static [usize]>,
}

impl BusBuffer {
    /// The portable channel, within this bus, of native channel `native`.
    pub fn portable(&self, native: usize) -> usize {
        self.order.map_or(native, |order| order[native])
    }
}

impl Plugin {
    pub(crate) fn audio_buses(&self) -> Result<Vec<AudioBusInfo>, AuError> {
        let unit = self.shared_unit()?;
        let config = lock(&self.engine)
            .prepared
            .as_ref()
            .map(|prepared| prepared.config.clone());
        buses(&unit, config.as_ref())
    }

    /// AU reports channel-count constraints, not enumerated configuration identities.
    pub(crate) fn audio_configurations(&self) -> Result<Vec<AudioConfiguration>, AuError> {
        let engine = lock(&self.engine);
        engine.unit()?;
        Ok(Vec::new())
    }

    /// The unit's MIDI input, which a unit that schedules MIDI events has, and its MIDI outputs,
    /// one per cable, whose IDs are cable numbers. Units take MIDI 1.0 alone, system messages
    /// included, so expressions other than pressure do not reach them; a unit declares whether it
    /// takes MPE.
    pub(crate) fn event_ports(&self) -> Result<Vec<plughost_core::EventPortInfo>, AuError> {
        let unit = self.shared_unit()?;
        // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
        let mpe = Support::from(unsafe { unit.supportsMPE() });
        let port = |index: u32, name: String, direction| {
            let mut event_port_info =
                plughost_core::EventPortInfo::new(u64::from(index), index, name, direction);
            event_port_info.midi = Support::Supported;
            event_port_info.sysex = Support::Supported;
            event_port_info.system = Support::Supported;
            event_port_info.note_expression = Support::Unsupported;
            event_port_info.mpe = match direction {
                AudioDirection::Input => mpe,
                _ => Support::Unknown,
            };
            event_port_info
        };
        let outputs = midi_output_names(&unit);
        Ok(self
            .midi_input()?
            .then(|| port(0, String::new(), AudioDirection::Input))
            .into_iter()
            .chain(
                outputs
                    .into_iter()
                    .zip(0..)
                    .map(|(name, index)| port(index, name, AudioDirection::Output)),
            )
            .collect())
    }

    /// Whether the unit takes MIDI: it gives the block that schedules MIDI events, as
    /// `Capabilities::note_input` tells. Events for a unit without it would have nowhere to go.
    pub(super) fn midi_input(&self) -> Result<bool, AuError> {
        let unit = self.shared_unit()?;
        // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
        Ok(!unsafe { unit.scheduleMIDIEventBlock() }.is_null())
    }

    /// Negotiates every native bus and reserves host audio storage for the maximum block size.
    /// Failure after deallocation leaves this instance unprepared; callers needing atomic
    /// reconfiguration must stage a replacement instance.
    pub(crate) fn prepare_audio(
        &mut self,
        config: &AudioConfig,
    ) -> Result<Vec<AudioBusInfo>, AuError> {
        let midi_input = self.midi_input()?;
        if self.restored_unprepared.is_some() && std::mem::take(&mut self.edited) {
            super::run_loop_for(super::EDIT_SETTLE);
        }
        let mut engine = lock(&self.engine);
        let outputs = midi_output_names(engine.unit()?).len() as u64;
        if let Some(&id) = config
            .events
            .outputs
            .iter()
            .filter(|&&id| id >= outputs)
            .chain(
                config
                    .events
                    .inputs
                    .iter()
                    .filter(|&&id| id != 0 || !midi_input),
            )
            .next()
        {
            return Err(AuError::UnknownEventPort { id });
        }
        let prepared = engine.prepare_audio(config, self.restored_unprepared.as_ref());
        // A state the unit refused once allocated is dropped, so the next preparation goes on
        // with the unit's own.
        if matches!(prepared, Err(AuError::StateRefused(_))) {
            self.restored_unprepared = None;
        }
        prepared?;
        self.restored_unprepared = None;
        buses(engine.unit()?, Some(config))
    }
}

/// The names of the unit's MIDI outputs, one per cable.
pub(super) fn midi_output_names(unit: &AUAudioUnit) -> Vec<String> {
    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
    let names = unsafe { unit.MIDIOutputNames() };
    (0..names.count())
        .map(|index| super::text(&names.objectAtIndex(index)))
        .collect()
}

fn format(bus: &AUAudioUnitBus) -> Result<Retained<AVAudioFormat>, AuError> {
    // SAFETY: `format` takes no arguments and returns an AVAudioFormat or nil.
    let format: Option<Retained<AVAudioFormat>> = unsafe { msg_send![bus, format] };
    format.ok_or(AuError::AudioBusMetadata)
}

fn layout(format: &AVAudioFormat, requested: Option<Layout>) -> Option<Layout> {
    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
    match unsafe { format.channelLayout() } {
        // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
        Some(layout) => match unsafe { layout.layoutTag() } {
            // DiscreteInOrder explicitly preserves lane order, without assigning speakers.
            // Preserve the caller's negotiated labels; never infer them from channel count.
            tag if tag & 0xffff_0000 == DISCRETE_IN_ORDER => requested.filter(|layout| {
                layout.channels() == (tag & 0xffff) as usize
                    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
                    && layout.channels() == unsafe { format.channelCount() } as usize
            }),
            tag => Layout::ALL
                .into_iter()
                .find(|&layout| self::tag(layout).is_ok_and(|candidate| candidate == tag)),
        },
        // AVAudioFormat explicitly permits omitted layouts for mono and stereo only.
        // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
        None => match unsafe { format.channelCount() } {
            1 => Some(Layout::Mono),
            2 => Some(Layout::Stereo),
            _ => None,
        },
    }
}

fn arrays(unit: &AUAudioUnit) -> [(AudioDirection, Retained<AUAudioUnitBusArray>); 2] {
    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
    unsafe {
        [
            (AudioDirection::Input, unit.inputBusses()),
            (AudioDirection::Output, unit.outputBusses()),
        ]
    }
}

pub(super) fn buses(
    unit: &AUAudioUnit,
    config: Option<&AudioConfig>,
) -> Result<Vec<AudioBusInfo>, AuError> {
    let mut result = Vec::new();
    for (direction, array) in arrays(unit) {
        // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
        let count = unsafe { array.count() };
        if count > plughost_core::MAX_AUDIO_BUSES {
            return Err(AuError::AudioBusMetadata);
        }
        for index in 0..count {
            // SAFETY: a Retained keeps the array alive, and `index` is below its count.
            let bus = unsafe { array.objectAtIndexedSubscript(index) };
            let format = format(&bus)?;
            // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
            let channels = unsafe { format.channelCount() };
            // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
            if unsafe { bus.index() } != index
                || channels as usize > plughost_core::MAX_AUDIO_CHANNELS
            {
                return Err(AuError::AudioBusMetadata);
            }
            result.push({
                // AU's primary input/output is element zero; additional elements are auxiliaries.
                let mut audio_bus_info = AudioBusInfo::new(
                    index as u64,
                    index as u32,
                    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
                    unsafe { bus.name() }
                        .map(|name| super::text(&name))
                        .unwrap_or_default(),
                    direction,
                    if index == 0 {
                        AudioBusRole::Main
                    } else {
                        AudioBusRole::Auxiliary
                    },
                    channels,
                );
                audio_bus_info.layout = layout(
                    &format,
                    config.and_then(|config| {
                        let requested = match direction {
                            AudioDirection::Input => &config.inputs,
                            AudioDirection::Output => &config.outputs,
                            _ => return None,
                        };
                        requested
                            .iter()
                            .find(|bus| bus.id == index as u64 && bus.active)
                            .map(|bus| bus.layout)
                    }),
                );
                // The output a unit renders into host scratch while every output is off is off
                // as far as the host's buses go.
                audio_bus_info.active =
                    if direction == AudioDirection::Output && config.is_some_and(outputs_off) {
                        Some(false)
                    } else {
                        // SAFETY: a Retained keeps the object alive, and the getter takes no
                        // arguments.
                        Some(unsafe { bus.isEnabled() })
                    };
                // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
                audio_bus_info.f32 = if unsafe { format.isStandard() } {
                    Support::Supported
                } else {
                    Support::Unknown
                };
                audio_bus_info.f64 = Support::Unsupported;
                audio_bus_info
            });
        }
    }
    Ok(result)
}

pub(super) fn main_bus_config(
    unit: &AUAudioUnit,
    config: &ProcessConfig,
    midi_input: bool,
) -> Result<AudioConfig, AuError> {
    config.validate().map_err(AuError::Input)?;
    let buses = buses(unit, None)?;
    let configs = |direction, requested| {
        buses
            .iter()
            .filter(|bus| bus.direction == direction)
            .map(|bus| {
                AudioBusConfig::new(
                    bus.id,
                    if bus.index == 0 {
                        requested
                    } else {
                        Layout::None
                    },
                    bus.index == 0 && requested != Layout::None,
                )
            })
            .collect()
    };
    if config.input != Layout::None
        && !buses
            .iter()
            .any(|bus| bus.direction == AudioDirection::Input)
    {
        return Err(AuError::NoBus(config.input));
    }
    if config.output != Layout::None
        && !buses
            .iter()
            .any(|bus| bus.direction == AudioDirection::Output)
    {
        return Err(AuError::NoBus(config.output));
    }
    Ok(AudioConfig::new(
        config.sample_rate,
        config.max_block_size,
        config.sample_format,
        configs(AudioDirection::Input, config.input),
        configs(AudioDirection::Output, config.output),
    )
    .with_mode(config.mode)
    .with_events(plughost_core::EventConfig::new(
        midi_input.then_some(0).into_iter().collect(),
        (!midi_output_names(unit).is_empty())
            .then_some(0)
            .into_iter()
            .collect(),
    )))
}

fn tag(layout: Layout) -> Result<u32, AuError> {
    match layout {
        Layout::Mono => Ok(MONO),
        Layout::Stereo => Ok(STEREO),
        Layout::Surround51 => Ok(SURROUND_51),
        Layout::Surround71 => Ok(SURROUND_71),
        Layout::Lcr => Ok(LCR),
        Layout::Quad => Ok(QUAD),
        Layout::Surround50 => Ok(SURROUND_50),
        Layout::Surround70 => Ok(SURROUND_70),
        Layout::Surround512 => Ok(SURROUND_512),
        Layout::Surround514 => Ok(SURROUND_514),
        Layout::Surround712 => Ok(SURROUND_712),
        Layout::Surround714 => Ok(SURROUND_714),
        Layout::Surround916 => Ok(SURROUND_916),
        // The ambisonic tag carries the channel count, not the order.
        Layout::Ambisonics1 | Layout::Ambisonics2 | Layout::Ambisonics3 | Layout::Ambisonics4 => {
            Ok(HOA_ACN_SN3D | layout.channels() as u32)
        }
        _ => Err(AuError::AudioConfiguration),
    }
}

/// Gives `layout` to element `element` of `scope` of the bridge's version 2 unit, as the bridge
/// did, for the unit's own answer. A unit without the layout property takes channel counts alone.
fn take_layout(
    bridge: &AUAudioUnitV2Bridge,
    scope: AudioUnitScope,
    element: u32,
    layout: Layout,
) -> Result<(), AuError> {
    let channel_layout = AudioChannelLayout {
        mChannelLayoutTag: tag(layout)?,
        mChannelBitmap: AudioChannelBitmap(0),
        mNumberChannelDescriptions: 0,
        mChannelDescriptions: [AudioChannelDescription {
            mChannelLabel: 0,
            mChannelFlags: AudioChannelFlags(0),
            mCoordinates: [0.0; 3],
        }],
    };
    // SAFETY: the bridge's AudioUnit lives as long as the bridge, and the layout is a local of
    // the size given.
    let status = unsafe {
        AudioUnitSetProperty(
            bridge.audioUnit(),
            kAudioUnitProperty_AudioChannelLayout,
            scope,
            element,
            (&raw const channel_layout).cast(),
            size_of::<AudioChannelLayout>() as u32,
        )
    };
    match status {
        0 | INVALID_PROPERTY => Ok(()),
        status => {
            // SAFETY: the domain is the system's constant, and the error takes plain values.
            let error = unsafe {
                NSError::errorWithDomain_code_userInfo(NSOSStatusErrorDomain, status as isize, None)
            };
            Err(AuError::LayoutRefused(layout, describe(&error)))
        }
    }
}

/// The portable channel of each channel of the layout's tag, for tags whose speaker order differs
/// from the portable order.
fn native_order(layout: Layout) -> Option<&'static [usize]> {
    match layout {
        // L R Ls Rs C Rls Rrs
        Layout::Surround70 => Some(&[0, 1, 5, 6, 2, 3, 4]),
        // L R C LFE Ls Rs Rls Rrs Ltm Rtm
        Layout::Surround712 => Some(&[0, 1, 2, 3, 6, 7, 4, 5, 8, 9]),
        // L R C LFE Ls Rs Rls Rrs Vhl Vhr Ltr Rtr
        Layout::Surround714 => Some(&[0, 1, 2, 3, 6, 7, 4, 5, 8, 9, 10, 11]),
        // L R C LFE Ls Rs Rls Rrs Lw Rw Vhl Vhr Ltm Rtm Ltr Rtr
        Layout::Surround916 => Some(&[0, 1, 2, 3, 6, 7, 4, 5, 14, 15, 8, 9, 12, 13, 10, 11]),
        _ => None,
    }
}

/// Whether the configuration leaves every output off. A unit renders only when the host asks one
/// of its outputs for audio, and consumes the MIDI scheduled for it and sends its own only as it
/// renders; such a unit renders its first output into host scratch, or, without outputs, output 0
/// into a list of no buffers.
///
/// Preparation does not try that render, so a unit that refuses it still prepares, and then fails
/// every block with its render error. A version 2 unit with no output element, built on Apple's
/// AudioUnitSDK, may do so: `AUBase::DoRender` can throw `kAudioUnitErr_InvalidElement` for output
/// element 0 when the unit has none.
pub(super) fn outputs_off(config: &AudioConfig) -> bool {
    !config.outputs.iter().any(|bus| bus.active)
}

/// The format of the first output a unit renders into host scratch while every output is off:
/// standard samples in the layout `layout`, or of `channels` in the output's own layout. No
/// channels stands for a unit without outputs, which renders into a list of no buffers.
#[derive(Clone, Copy)]
pub(super) struct ScratchOutput {
    channels: usize,
    layout: Option<Layout>,
}

/// The formats the unit's first output may take for host scratch, in order of preference: the
/// output's own channel count, then the main input's, which a unit that takes as many channels
/// out as in needs.
fn scratch_candidates(
    unit: &AUAudioUnit,
    config: &AudioConfig,
) -> Result<Vec<ScratchOutput>, AuError> {
    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
    let outputs = unsafe { unit.outputBusses() };
    // SAFETY: a Retained keeps the array alive, and the getter takes no arguments.
    if unsafe { outputs.count() } == 0 {
        return Ok(vec![ScratchOutput {
            channels: 0,
            layout: None,
        }]);
    }
    // SAFETY: a Retained keeps the array alive, and index 0 is below its count.
    let bus = unsafe { outputs.objectAtIndexedSubscript(0) };
    let mut candidates = vec![ScratchOutput {
        // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
        channels: unsafe { format(&bus)?.channelCount() } as usize,
        layout: None,
    }];
    if let Some(input) = config.inputs.iter().find(|bus| bus.id == 0 && bus.active) {
        candidates.push(ScratchOutput {
            channels: input.layout.channels(),
            layout: Some(input.layout),
        });
    }
    candidates
        .retain(|candidate| (1..=plughost_core::MAX_AUDIO_CHANNELS).contains(&candidate.channels));
    Ok(candidates)
}

/// Checks the configuration against what the unit takes, and returns the format its first
/// output renders into host scratch in when every output is off.
pub(super) fn validate_configuration(
    unit: &AUAudioUnit,
    config: &AudioConfig,
) -> Result<Option<ScratchOutput>, AuError> {
    if config.max_block_size > (u32::MAX as usize / size_of::<f32>())
        || config.configuration.is_some()
    {
        return Err(AuError::AudioConfiguration);
    }
    let candidates = if outputs_off(config) {
        scratch_candidates(unit, config)?
    } else {
        Vec::new()
    };
    // Formats are negotiated with setFormat when configuring; channel capabilities are the only
    // constraint checked beforehand.
    for ((_, array), requested) in arrays(unit)
        .into_iter()
        .zip([&config.inputs, &config.outputs])
    {
        // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
        let count = unsafe { array.count() };
        if requested.iter().any(|bus| bus.id >= count as u64) {
            return Err(AuError::AudioConfiguration);
        }
    }
    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
    let capabilities = unsafe { unit.channelCapabilities() }.filter(|list| !list.is_empty());
    if capabilities
        .as_ref()
        .is_some_and(|list| list.count() % 2 != 0)
    {
        return Err(AuError::AudioBusMetadata);
    }
    let fits = |outputs: Option<(i64, i64)>| {
        let Some(capabilities) = &capabilities else {
            return true;
        };
        let counts = |buses: &[AudioBusConfig]| {
            let main = buses
                .iter()
                .find(|bus| bus.id == 0 && bus.active)
                .map_or(0, |bus| bus.layout.channels() as i64);
            let total = buses
                .iter()
                .filter(|bus| bus.active)
                .map(|bus| bus.layout.channels() as i64)
                .sum();
            (main, total)
        };
        let input = counts(&config.inputs);
        let output = outputs.unwrap_or_else(|| counts(&config.outputs));
        // Instruments, generators and MIDI processors may leave their input off whatever channel
        // pairs they list (JUCE lists only the pairs with the input on).
        let input_off = input.1 == 0 && input_optional(unit);
        (0..capabilities.count()).step_by(2).any(|index| {
            matches_capability(
                capabilities.objectAtIndex(index).longLongValue(),
                capabilities.objectAtIndex(index + 1).longLongValue(),
                input,
                output,
            ) || input_off
                && matches_capability(
                    -2,
                    capabilities.objectAtIndex(index + 1).longLongValue(),
                    input,
                    output,
                )
        })
    };
    if !outputs_off(config) {
        return if fits(None) {
            Ok(None)
        } else {
            Err(AuError::AudioConfiguration)
        };
    }
    candidates
        .into_iter()
        .find(|candidate| {
            let channels = candidate.channels as i64;
            fits(Some((channels, channels)))
        })
        .map(Some)
        .ok_or(AuError::AudioConfiguration)
}

/// Whether the unit's type makes audio input optional.
fn input_optional(unit: &AUAudioUnit) -> bool {
    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
    let kind = unsafe { unit.componentDescription() }.componentType;
    [
        kAudioUnitType_MusicDevice,
        kAudioUnitType_Generator,
        kAudioUnitType_MIDIProcessor,
    ]
    .contains(&kind)
}

fn matches_capability(input: i64, output: i64, inputs: (i64, i64), outputs: (i64, i64)) -> bool {
    let side = |constraint: i64, counts: (i64, i64)| match constraint {
        -1 | -2 => true,
        value if value < -2 => value.checked_neg().is_some_and(|limit| counts.1 <= limit),
        0 => counts.1 == 0,
        value => counts.0 == value,
    };
    side(input, inputs)
        && side(output, outputs)
        && (!(input == -1 && output == -1) || inputs.0 == outputs.0)
}

/// The buses [`configure`] enabled for the host's buffers, and the output the unit renders into
/// host scratch while every output is off: one of no channels for a unit without outputs.
pub(super) struct Configured {
    pub inputs: Vec<BusBuffer>,
    pub outputs: Vec<BusBuffer>,
    pub scratch: Option<BusBuffer>,
}

/// Gives the unit's first output `bus` the standard format `output` describes at `sample_rate`,
/// for host scratch.
fn take_scratch_format(
    unit: &AUAudioUnit,
    bus: &AUAudioUnitBus,
    output: ScratchOutput,
    sample_rate: f64,
) -> Result<(), AuError> {
    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
    let own = unsafe { format(bus)?.channelLayout() };
    // SAFETY: the allocations are fresh, and the layouts live objects.
    let format = unsafe {
        match (output.layout, own) {
            (Some(layout), _) => Some(
                AVAudioFormat::initStandardFormatWithSampleRate_channelLayout(
                    AVAudioFormat::alloc(),
                    sample_rate,
                    &AVAudioChannelLayout::layoutWithLayoutTag(tag(layout)?),
                ),
            ),
            (None, Some(own)) => Some(
                AVAudioFormat::initStandardFormatWithSampleRate_channelLayout(
                    AVAudioFormat::alloc(),
                    sample_rate,
                    &own,
                ),
            ),
            (None, None) => AVAudioFormat::initStandardFormatWithSampleRate_channels(
                AVAudioFormat::alloc(),
                sample_rate,
                output.channels as u32,
            ),
        }
    }
    .ok_or(AuError::AudioConfiguration)?;
    let set: Result<(), Retained<NSError>> =
        // SAFETY: the bus and format are live, and `setFormat:error:` returns its error through
        // objc2's out-parameter.
        unsafe { msg_send![bus, setFormat: &*format, error: _] };
    set.map_err(|_| AuError::AudioConfiguration)?;
    if let Some(layout) = output.layout.filter(|layout| layout.channels() > 2)
        && let Some(bridge) = unit.downcast_ref::<AUAudioUnitV2Bridge>()
    {
        take_layout(bridge, kAudioUnitScope_Output, 0, layout)?;
    }
    let actual = self::format(bus)?;
    // SAFETY: a Retained keeps the object alive, and the getters take no arguments.
    let (rate, standard, channels) = unsafe {
        (
            actual.sampleRate(),
            actual.isStandard(),
            actual.channelCount() as usize,
        )
    };
    if rate != sample_rate || !standard || channels != output.channels {
        return Err(AuError::AudioConfiguration);
    }
    Ok(())
}

/// Turns the unit's first output off again when dropped armed: a preparation that fails after
/// turning it on for host scratch leaves it off, as the host's buses have it.
pub(super) struct ScratchGuard(Option<Retained<AUAudioUnit>>);

impl ScratchGuard {
    pub fn new(unit: &AUAudioUnit, scratch: Option<ScratchOutput>) -> ScratchGuard {
        ScratchGuard(
            scratch
                .filter(|output| output.channels > 0)
                .map(|_| unit.retain()),
        )
    }

    /// Keeps the output on: the preparation succeeded.
    pub fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for ScratchGuard {
    fn drop(&mut self) {
        if let Some(unit) = self.0.take() {
            // SAFETY: a Retained keeps the unit and its buses alive, the getters take no
            // arguments, and the call takes plain values.
            unsafe {
                let outputs = unit.outputBusses();
                if outputs.count() > 0 {
                    outputs.objectAtIndexedSubscript(0).setEnabled(false);
                }
            }
        }
    }
}

/// Gives the unit's buses the formats of `config`, turning on the active ones and, when every
/// output is off, the first output in the format `scratch` for host scratch.
pub(super) fn configure(
    unit: &AUAudioUnit,
    config: &AudioConfig,
    scratch_output: Option<ScratchOutput>,
) -> Result<Configured, AuError> {
    let mut sides = [Vec::new(), Vec::new()];
    let mut scratch = scratch_output
        .filter(|output| output.channels == 0)
        .map(|_| BusBuffer {
            index: 0,
            channels: 0..0,
            order: None,
        });
    for (((direction, array), requested), buffers) in arrays(unit)
        .into_iter()
        .zip([&config.inputs, &config.outputs])
        .zip(&mut sides)
    {
        let mut offset = 0;
        // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
        for index in 0..unsafe { array.count() } {
            let request = requested.iter().find(|bus| bus.id == index as u64);
            let active = request.is_some_and(|request| request.active);
            let renders_to_scratch = scratch_output
                .filter(|_| direction == AudioDirection::Output && index == 0 && !active);
            // SAFETY: a Retained keeps the array alive, and `index` is below its count.
            let bus = unsafe { array.objectAtIndexedSubscript(index) };
            if let Some(request) = request.filter(|request| request.active) {
                // SAFETY: the allocation is fresh, and the layout a live object.
                let format = unsafe {
                    AVAudioFormat::initStandardFormatWithSampleRate_channelLayout(
                        AVAudioFormat::alloc(),
                        config.sample_rate,
                        &AVAudioChannelLayout::layoutWithLayoutTag(tag(request.layout)?),
                    )
                };
                let set: Result<(), Retained<NSError>> =
                    // SAFETY: the bus and format are live, and `setFormat:error:` returns its error
                    // through objc2's out-parameter.
                    unsafe { msg_send![&*bus, setFormat: &*format, error: _] };
                set.map_err(|error| AuError::LayoutRefused(request.layout, describe(&error)))?;
                // The v2 bridge takes a layout its unit refuses as the bus's format all the same,
                // and reads it back as taken. Mono and stereo need no layout.
                if request.layout.channels() > 2
                    && let Some(bridge) = unit.downcast_ref::<AUAudioUnitV2Bridge>()
                {
                    let scope = match direction {
                        AudioDirection::Input => kAudioUnitScope_Input,
                        _ => kAudioUnitScope_Output,
                    };
                    take_layout(bridge, scope, index as u32, request.layout)?;
                }
                let actual = self::format(&bus)?;
                // A unit that took the format as discrete lanes keeps them in portable order.
                // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
                let order = unsafe { actual.channelLayout() }
                    .filter(|native| {
                        // SAFETY: a Retained keeps the object alive, and the getter takes no
                        // arguments.
                        tag(request.layout).ok() == Some(unsafe { native.layoutTag() })
                    })
                    .and_then(|_| native_order(request.layout));
                if layout(&actual, Some(request.layout)) != Some(request.layout)
                    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
                    || unsafe { actual.sampleRate() } != config.sample_rate
                    // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
                    || !unsafe { actual.isStandard() }
                {
                    return Err(AuError::AudioConfiguration);
                }
                let end = offset + request.layout.channels();
                buffers.push(BusBuffer {
                    index,
                    channels: offset..end,
                    order,
                });
                offset = end;
            } else if let Some(output) = renders_to_scratch {
                take_scratch_format(unit, &bus, output, config.sample_rate)?;
                scratch = Some(BusBuffer {
                    index,
                    channels: 0..output.channels,
                    order: None,
                });
            } else {
                // Units may refuse to allocate while any bus, enabled or not, has another rate.
                let current = self::format(&bus)?;
                // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
                if unsafe { current.sampleRate() } != config.sample_rate {
                    // SAFETY: the format's stream description is valid while the format lives.
                    let mut description = unsafe { *current.streamDescription().as_ptr() };
                    description.mSampleRate = config.sample_rate;
                    // SAFETY: the allocation is fresh, `description` a local, and the layout live
                    // or none.
                    let format = unsafe {
                        AVAudioFormat::initWithStreamDescription_channelLayout(
                            AVAudioFormat::alloc(),
                            NonNull::from(&description),
                            current.channelLayout().as_deref(),
                        )
                    }
                    .ok_or(AuError::AudioConfiguration)?;
                    let set: Result<(), Retained<NSError>> =
                        // SAFETY: the bus and format are live, and `setFormat:error:` returns its
                        // error through objc2's out-parameter.
                        unsafe { msg_send![&*bus, setFormat: &*format, error: _] };
                    set.map_err(|error| AuError::RateRefused(describe(&error)))?;
                }
            }
            let enabled = active || renders_to_scratch.is_some();
            // SAFETY: a Retained keeps the object alive, and the call takes plain values.
            unsafe { bus.setEnabled(enabled) };
            // SAFETY: a Retained keeps the object alive, and the getter takes no arguments.
            if unsafe { bus.isEnabled() } != enabled {
                return Err(AuError::AudioConfiguration);
            }
        }
    }
    let [inputs, outputs] = sides;
    Ok(Configured {
        inputs,
        outputs,
        scratch,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discrete_order_retains_only_explicit_matching_channel_labels() {
        // SAFETY: the allocation is fresh, and the layout a live object.
        let format = |tag| unsafe {
            AVAudioFormat::initStandardFormatWithSampleRate_channelLayout(
                AVAudioFormat::alloc(),
                48_000.0,
                &AVAudioChannelLayout::layoutWithLayoutTag(tag),
            )
        };
        let discrete = format(DISCRETE_IN_ORDER | 6);
        assert_eq!(layout(&discrete, None), None);
        assert_eq!(
            layout(&discrete, Some(Layout::Surround51)),
            Some(Layout::Surround51)
        );
        assert_eq!(layout(&discrete, Some(Layout::Surround71)), None);
        let different_order = format(objc2_core_audio_types::kAudioChannelLayoutTag_MPEG_5_1_B);
        assert_eq!(layout(&different_order, Some(Layout::Surround51)), None);
        let unknown = format(objc2_core_audio_types::kAudioChannelLayoutTag_Unknown | 6);
        assert_eq!(layout(&unknown, Some(Layout::Surround51)), None);
    }

    /// The system's channel labels of a layout tag, in native order.
    fn system_labels(tag: u32) -> Vec<u32> {
        use objc2_audio_toolbox::{
            AudioFormatGetProperty, AudioFormatGetPropertyInfo,
            kAudioFormatProperty_ChannelLayoutForTag,
        };
        use objc2_core_audio_types::{AudioChannelDescription, AudioChannelLayout};
        let specifier = (&raw const tag).cast();
        let mut size = 0u32;
        // SAFETY: `specifier` points to the local tag, and `size` is a local.
        let status = unsafe {
            AudioFormatGetPropertyInfo(
                kAudioFormatProperty_ChannelLayoutForTag,
                size_of::<u32>() as u32,
                specifier,
                std::ptr::NonNull::from(&mut size),
            )
        };
        assert_eq!(status, 0, "{tag:#x}");
        // u64 storage keeps the layout aligned.
        let mut storage = vec![0u64; (size as usize).div_ceil(size_of::<u64>())];
        let layout = storage.as_mut_ptr().cast::<AudioChannelLayout>();
        // SAFETY: `layout` points to `size` bytes of aligned local storage.
        let status = unsafe {
            AudioFormatGetProperty(
                kAudioFormatProperty_ChannelLayoutForTag,
                size_of::<u32>() as u32,
                specifier,
                &mut size,
                layout.cast(),
            )
        };
        assert_eq!(status, 0, "{tag:#x}");
        // SAFETY: the system wrote a layout of `mNumberChannelDescriptions` descriptions into the
        // storage.
        let descriptions: &[AudioChannelDescription] = unsafe {
            std::slice::from_raw_parts(
                (*layout).mChannelDescriptions.as_ptr(),
                (*layout).mNumberChannelDescriptions as usize,
            )
        };
        descriptions.iter().map(|d| d.mChannelLabel).collect()
    }

    #[test]
    fn native_orders_place_every_portable_channel_where_the_tag_has_its_speaker() {
        use objc2_core_audio_types::{
            kAudioChannelLabel_Center as C, kAudioChannelLabel_HOA_ACN_0 as ACN,
            kAudioChannelLabel_LFEScreen as LFE, kAudioChannelLabel_Left as L,
            kAudioChannelLabel_LeftSurround as LS, kAudioChannelLabel_LeftTopMiddle as LTM,
            kAudioChannelLabel_LeftTopRear as LTR, kAudioChannelLabel_LeftWide as LW,
            kAudioChannelLabel_Mono as M, kAudioChannelLabel_RearSurroundLeft as RLS,
            kAudioChannelLabel_RearSurroundRight as RRS, kAudioChannelLabel_Right as R,
            kAudioChannelLabel_RightSurround as RS, kAudioChannelLabel_RightTopMiddle as RTM,
            kAudioChannelLabel_RightTopRear as RTR, kAudioChannelLabel_RightWide as RW,
            kAudioChannelLabel_VerticalHeightLeft as LTF,
            kAudioChannelLabel_VerticalHeightRight as RTF,
        };
        // The system's speaker for each portable channel. Layouts with side surrounds have the
        // portable Ls Rs at the rear.
        let portable = |layout| -> Vec<u32> {
            match layout {
                Layout::Mono => vec![M],
                Layout::Stereo => vec![L, R],
                Layout::Lcr => vec![L, R, C],
                Layout::Quad => vec![L, R, LS, RS],
                Layout::Surround50 => vec![L, R, C, LS, RS],
                Layout::Surround51 => vec![L, R, C, LFE, LS, RS],
                Layout::Surround70 => vec![L, R, C, RLS, RRS, LS, RS],
                Layout::Surround71 => vec![L, R, C, LFE, RLS, RRS, LS, RS],
                Layout::Surround512 => vec![L, R, C, LFE, LS, RS, LTM, RTM],
                Layout::Surround514 => vec![L, R, C, LFE, LS, RS, LTF, RTF, LTR, RTR],
                Layout::Surround712 => vec![L, R, C, LFE, RLS, RRS, LS, RS, LTM, RTM],
                Layout::Surround714 => {
                    vec![L, R, C, LFE, RLS, RRS, LS, RS, LTF, RTF, LTR, RTR]
                }
                Layout::Surround916 => vec![
                    L, R, C, LFE, RLS, RRS, LS, RS, LTF, RTF, LTR, RTR, LTM, RTM, LW, RW,
                ],
                Layout::Ambisonics1
                | Layout::Ambisonics2
                | Layout::Ambisonics3
                | Layout::Ambisonics4 => (0..layout.channels() as u32).map(|n| ACN | n).collect(),
                _ => Vec::new(),
            }
        };
        for layout in Layout::ALL
            .into_iter()
            .filter(|&layout| layout != Layout::None)
        {
            let expected = portable(layout);
            assert_eq!(expected.len(), layout.channels(), "{layout:?}");
            let labels = system_labels(tag(layout).unwrap());
            let order = native_order(layout);
            let placed: Vec<_> = (0..labels.len())
                .map(|native| expected[order.map_or(native, |order| order[native])])
                .collect();
            assert_eq!(placed, labels, "{layout:?}");
        }
    }

    #[test]
    fn channel_constraints_keep_equality_independence_and_total_limits_distinct() {
        assert!(matches_capability(-1, -1, (2, 3), (2, 2)));
        assert!(!matches_capability(-1, -1, (1, 1), (2, 2)));
        assert!(matches_capability(-1, -2, (1, 1), (8, 8)));
        assert!(matches_capability(-16, 2, (8, 16), (2, 2)));
        assert!(!matches_capability(-16, 2, (8, 17), (2, 2)));
        assert!(matches_capability(0, 2, (0, 0), (2, 2)));
        assert!(!matches_capability(0, 2, (0, 1), (2, 2)));
    }
}
