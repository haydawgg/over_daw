//! Shared types and offline render rules for plughost.
//!
//! The `plughost` crate runs plugins in a helper process built on `plughost-helper`, so a plugin
//! that crashes or hangs ends only its helper. The types here describe the plugins, their audio,
//! events, parameters and states, and the failures reported across that process boundary.

#![warn(missing_docs)]

mod audio;
mod block;
mod capabilities;
mod channel_views;
pub use audio::{
    AudioBusConfig, AudioBusInfo, AudioBusRole, AudioConfig, AudioConfiguration, AudioDirection,
    AudioInputRoute, AudioSource, BypassState, ChannelAdaptation, MAX_ALIGNMENT_BYTES,
    MAX_AUDIO_BUSES, MAX_AUDIO_CHANNELS, RoutedChainConfig, SlotAudioConfig,
};
mod config;
mod diagnostics;
mod errors;
mod event;
mod event_routing;
mod host;
#[doc(hidden)]
pub mod ipc;
mod parameter;
mod programs;
pub use programs::{FactoryPreset, FactoryPresetId, MAX_FACTORY_PRESETS};
mod parameter_events;
mod plugin;
pub mod remote;
pub mod render;
mod sample;
mod state;
mod transport;

pub use capabilities::{Capabilities, CapabilityReport, Support};
pub use config::{ChainLayout, Layout, ProcessConfig, ProcessMode, SampleFormat};
pub use diagnostics::{
    DIAGNOSTIC_CAPACITY, DIAGNOSTIC_MESSAGE_BYTES, Diagnostic, DiagnosticBatch, DiagnosticSeverity,
};
pub use errors::{Failure, FailureKind, InputError, ParameterTitleError, RenderError};

/// Diagnostic messages shared by the plughost crates. Internal to plughost, plughost-formats,
/// plughost-helper and plughost-cli; exempt from semver.
#[doc(hidden)]
pub mod messages {
    pub use crate::errors::{
        AUDIT, CHAIN_NOT_PREPARED, MAIN_BUS, SOUND_AFTER_SLEEP, STATE_MISMATCH,
        TAIL_WITHOUT_EXTENSION, UNCONVERTIBLE_OUTPUT_EVENTS, UNDELIVERED_SYSTEM_MESSAGES,
        UNKNOWN_EVENT_PORT,
    };
}
/// The processing path's real-time audit. Internal to plughost-formats and plughost-helper;
/// exempt from semver.
#[doc(hidden)]
pub mod audit;
/// Buffers and checks the plughost crates share. Internal to plughost, plughost-formats, and
/// plughost-helper; exempt from semver.
#[doc(hidden)]
pub mod internal {
    pub use crate::block::{automation_fits, buffers_fit, validate_block};
    pub use crate::changes::ChangeBuffer;
    pub use crate::channel_views::ChannelViews;
    pub use crate::diagnostics::DiagnosticBuffer;
    pub use crate::event::{NoteLedger, midi_length, sent_events, validate_event_budget};
    pub use crate::parameter::{
        changes_fit, validate_choice_page, validate_normalized, validate_parameter_text,
    };
    pub use crate::parameter_events::ParameterEventBuffer;
    pub use crate::sample::{Level, SILENCE, level};
}
pub use event::{
    Event, EventData, Events, ExpressionKind, Iter as EventsIter, MAX_BLOCK_EVENTS,
    MAX_BLOCK_SYSEX_BYTES, MAX_NOTE_ID, Message, Note, NoteExpression,
};
pub use event_routing::{
    EventConfig, EventInputRoute, EventPortInfo, EventSource, MAX_EVENT_PORTS, SlotEventConfig,
};
pub use host::HostIdentity;
pub use parameter::{
    AutomationEvent, PARAMETER_TEXT_BYTES, ParameterChange, ParameterFlags, ParameterInfo,
};
pub use parameter_events::{PARAMETER_EVENT_CAPACITY, ParameterEvent, ParameterEventBatch};
pub use plugin::{ClassId, PluginFormat, PluginId, PluginInfo, PluginKind, PluginRef};
pub use sample::Sample;
pub use state::{MAX_STATE_BYTES, PluginState};
pub use transport::{BarPosition, BlockContext, LoopRegion, TimeSignature, Transport};

mod changes;
pub use changes::{CHANGE_CAPACITY, ChangeBatch, PluginTiming, SlotChange};

pub use state::{MAX_PRESET_BYTES, PresetInfo, PresetMetadata, StatePurpose};

pub use parameter::{
    PARAMETER_CHOICE_PAGE_SIZE, ParameterChoice, ParameterChoicePage, ParameterDetails,
    ParameterGroup,
};

mod preset_discovery;
pub use preset_discovery::{
    DiscoveredPreset, PRESET_DISCOVERY_TEXT_BYTES, PresetDiscovery, PresetDiscoveryTarget,
    PresetFileFailure, PresetFileType, PresetFlags, PresetLocation, PresetLocationInfo,
    PresetPluginId, PresetProviderInfo, PresetSoundpack,
};
