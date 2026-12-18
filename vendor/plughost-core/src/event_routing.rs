//! A plugin's event ports, and the routes that carry events from a chain's event inputs through
//! its slots to its event outputs.

use crate::{AudioDirection, InputError, Support};

/// Maximum external event inputs of a chain, and event routes or collected outputs of one slot.
pub const MAX_EVENT_PORTS: usize = 16;

/// A native event port. IDs are scoped to a direction; `index` is the native position that
/// directly hosted plugins use as a [`Event::port`](crate::Event::port).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct EventPortInfo {
    /// Native event port ID, scoped to its direction.
    pub id: u64,
    /// Native port position used by directly hosted processing.
    pub index: u32,
    /// Native display name.
    pub name: String,
    /// Whether this port receives or produces events.
    pub direction: AudioDirection,
    /// MIDI 1.0 channel messages, natively or through the format's note events and parameter
    /// mapping. Which messages a plugin uses remains its own choice. The system messages
    /// [`EventData::Midi`](crate::EventData::Midi) carries are told by `system`.
    pub midi: Support,
    /// System exclusive messages.
    pub sysex: Support,
    /// The MIDI system messages that keep a plugin in time with a sequencer: song position,
    /// clock, start, continue and stop. For an input, whether the port passes them to the plugin;
    /// one that does not drops them, and the plugin's diagnostics count them as not delivered.
    /// For an output, whether the plugin can send them through the port.
    pub system: Support,
    /// Notes keep their IDs and the expressions of single notes arrive: CLAP ports that take the
    /// CLAP dialect, and VST3 buses whose controller lists note expressions for them. Pressure
    /// also reaches ports without it, as poly pressure.
    pub note_expression: Support,
    /// MPE: MIDI 1.0 with each note on its own channel, whose pitch bend, channel pressure and
    /// controller 74 shape that note: whether the plugin says the port takes it. With MPE off
    /// plughost delivers it as MIDI either way; with it on
    /// ([`Process::set_mpe`](crate::render::Process::set_mpe)), a VST3 bus with note expressions
    /// and a CLAP port that takes CLAP notes but not MIDI with MPE get notes with IDs and note
    /// expressions instead.
    pub mpe: Support,
}

impl EventPortInfo {
    /// A port whose support for each kind of event is unknown.
    #[must_use]
    pub fn new(id: u64, index: u32, name: impl Into<String>, direction: AudioDirection) -> Self {
        EventPortInfo {
            id,
            index,
            name: name.into(),
            direction,
            midi: Support::Unknown,
            sysex: Support::Unknown,
            system: Support::Unknown,
            note_expression: Support::Unknown,
            mpe: Support::Unknown,
        }
    }
}

/// Where a slot's event input port takes events from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EventSource {
    /// One of the chain's external event inputs, by index.
    External {
        /// Zero-based index into the chain’s external event inputs.
        port: usize,
    },
    /// An event output port of the previous slot, by native ID; it must be one of that slot's
    /// collected outputs.
    Previous {
        /// Native output port ID of the immediately preceding slot.
        port: u64,
    },
}

/// One source delivered to a native event input port. Several routes to one port merge in offset
/// order; at equal offsets, events keep the order of the routes, then their source order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct EventInputRoute {
    /// Native input port ID receiving this route.
    pub port: u64,
    /// External input or collected output of the preceding slot.
    pub source: EventSource,
}

impl EventInputRoute {
    /// Native event input `port` fed from `source`.
    #[must_use]
    pub const fn new(port: u64, source: EventSource) -> EventInputRoute {
        EventInputRoute { port, source }
    }
}

/// A slot's event routing. Native event ports not named here are left inactive where the format
/// allows. The last slot's collected outputs, in this order, are the chain's event outputs; an
/// earlier slot's reach the application too when
/// [`event_output_slots`](crate::RoutedChainConfig::event_output_slots) names it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SlotEventConfig {
    /// Routes merged by offset; equal-offset events retain route and source order.
    pub inputs: Vec<EventInputRoute>,
    /// Native event output ports whose events are collected.
    pub outputs: Vec<u64>,
}

/// The event ports a slot's native preparation activates.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct EventConfig {
    /// Native input port IDs to activate.
    pub inputs: Vec<u64>,
    /// Native output port IDs to activate and collect.
    pub outputs: Vec<u64>,
}

impl EventConfig {
    /// The native event inputs and outputs to activate.
    #[must_use]
    pub fn new(inputs: Vec<u64>, outputs: Vec<u64>) -> EventConfig {
        EventConfig { inputs, outputs }
    }
}

impl SlotEventConfig {
    /// A slot's routed event inputs and its active event outputs.
    #[must_use]
    pub fn new(inputs: Vec<EventInputRoute>, outputs: Vec<u64>) -> SlotEventConfig {
        SlotEventConfig { inputs, outputs }
    }

    /// The native input ports routes deliver to, each once, in route order.
    #[doc(hidden)]
    pub fn native(&self) -> EventConfig {
        let mut inputs: Vec<u64> = Vec::new();
        for route in &self.inputs {
            if !inputs.contains(&route.port) {
                inputs.push(route.port);
            }
        }
        EventConfig {
            inputs,
            outputs: self.outputs.clone(),
        }
    }

    /// Checks the counts, duplicate outputs, and each route's source; `previous` is the previous
    /// slot's routing, if any.
    pub(crate) fn validate(
        &self,
        slot: usize,
        event_inputs: usize,
        previous: Option<&SlotEventConfig>,
    ) -> Result<(), InputError> {
        if self.inputs.len() > MAX_EVENT_PORTS || self.outputs.len() > MAX_EVENT_PORTS {
            return Err(InputError::EventPortCount);
        }
        for (index, port) in self.outputs.iter().enumerate() {
            if self.outputs[..index].contains(port) {
                return Err(InputError::DuplicateEventPort { id: *port });
            }
        }
        for (index, route) in self.inputs.iter().enumerate() {
            let available = match route.source {
                EventSource::External { port } => port < event_inputs,
                EventSource::Previous { port } => {
                    previous.is_some_and(|previous| previous.outputs.contains(&port))
                }
            };
            if !available || self.inputs[..index].contains(route) {
                return Err(InputError::EventRoute {
                    slot,
                    port: route.port,
                });
            }
        }
        Ok(())
    }
}
