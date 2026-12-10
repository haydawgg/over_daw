//! Cross-platform live hardware MIDI input using `midir`.
//!
//! Parsed MIDI channel-voice events (`NoteOn`, `NoteOff`, CC `AllNotesOff`) are
//! forwarded lock-free over an SPSC `rtrb::Producer<LiveMidiEvent>` to `AudioEngine`.

use core::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use daw_core::{LiveMidiEvent, MAX_MIDI_IN_PORTS, TaggedMidiEvent, monotonic_ns};
use midir::{ConnectErrorKind, Ignore, InitError, MidiInput, MidiInputConnection};
use rtrb::{Consumer, Producer, RingBuffer};

const CLIENT_NAME: &str = "OverDAW MIDI Input";
const PORT_CONN_NAME: &str = "overdaw-midi-in";

/// Errors returned when enumerating or connecting hardware MIDI input ports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MidiInputError {
    Init(String),
    PortNotFound(String),
    Connect(String),
    MissingProducer,
}

impl fmt::Display for MidiInputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Init(msg) => write!(f, "failed to initialize MIDI input: {msg}"),
            Self::PortNotFound(name) => write!(f, "MIDI input port not found: {name}"),
            Self::Connect(msg) => write!(f, "failed to open MIDI input port: {msg}"),
            Self::MissingProducer => write!(f, "audio MIDI ring buffer is not attached"),
        }
    }
}

impl std::error::Error for MidiInputError {}

impl From<InitError> for MidiInputError {
    fn from(value: InitError) -> Self {
        Self::Init(value.to_string())
    }
}

/// Parses a single complete hardware MIDI packet into a [`LiveMidiEvent`].
///
/// Ignores unsupported messages (SysEx, clocks, pitch bend, generic CCs) and
/// maps Note On with velocity 0 to [`LiveMidiEvent::NoteOff`].
#[must_use]
pub fn parse_midi_bytes(data: &[u8]) -> Option<LiveMidiEvent> {
    parse_midi_bytes_with_channel(data).map(|(_, event)| event)
}

/// Like [`parse_midi_bytes`], also returning the channel (`0..=15`).
#[must_use]
pub fn parse_midi_bytes_with_channel(data: &[u8]) -> Option<(u8, LiveMidiEvent)> {
    if data.is_empty() {
        return None;
    }

    let status = data[0];
    // System Reset (0xFF)
    if status == 0xFF {
        return Some((0, LiveMidiEvent::AllNotesOff));
    }
    // System Common / Real-Time messages (< 0x80 or >= 0xF0) carry no note events.
    if !(0x80..0xF0).contains(&status) || data.len() < 3 {
        return None;
    }

    let channel = status & 0x0F;
    let kind = status & 0xF0;
    let d1 = data[1] & 0x7F;
    let d2 = data[2] & 0x7F;

    let event = match kind {
        0x90 => {
            if d2 == 0 {
                LiveMidiEvent::NoteOff { pitch: d1 }
            } else {
                LiveMidiEvent::NoteOn {
                    pitch: d1,
                    velocity: d2,
                }
            }
        }
        0x80 => LiveMidiEvent::NoteOff { pitch: d1 },
        // CC 120 (All Sound Off) and CC 123 (All Notes Off)
        0xB0 if d1 == 120 || d1 == 123 => LiveMidiEvent::AllNotesOff,
        0xB0 => LiveMidiEvent::ControlChange { cc: d1, value: d2 },
        0xE0 => LiveMidiEvent::PitchBend((i16::from(d2) << 7 | i16::from(d1)) - 8192),
        _ => return None,
    };
    Some((channel, event))
}

/// Lists all currently available OS MIDI input port names.
pub fn list_midi_input_ports() -> Result<Vec<String>, MidiInputError> {
    let midi_in = MidiInput::new(CLIENT_NAME)?;
    let ports = midi_in.ports();
    let mut names = Vec::with_capacity(ports.len());
    for port in ports {
        if let Ok(name) = midi_in.port_name(&port) {
            names.push(name);
        }
    }
    Ok(names)
}

/// A hardware MIDI event and its arrival time on the [`monotonic_ns`] clock.
pub type TimedMidiEvent = (LiveMidiEvent, u64);

struct MidiCallbackState {
    tx: Option<Producer<LiveMidiEvent>>,
    handoff: Arc<Mutex<Option<Producer<LiveMidiEvent>>>>,
    record_tx: Option<Producer<TimedMidiEvent>>,
    record_handoff: Arc<Mutex<Option<Producer<TimedMidiEvent>>>>,
    activity_count: Arc<AtomicU64>,
    dropped_count: Arc<AtomicU64>,
}

impl MidiCallbackState {
    fn into_producers(
        mut self,
    ) -> (
        Option<Producer<LiveMidiEvent>>,
        Option<Producer<TimedMidiEvent>>,
    ) {
        let tx = self
            .tx
            .take()
            .or_else(|| self.handoff.lock().ok().and_then(|mut g| g.take()));
        let record_tx = self
            .record_tx
            .take()
            .or_else(|| self.record_handoff.lock().ok().and_then(|mut g| g.take()));
        (tx, record_tx)
    }
}

/// Manages a live `midir` input connection feeding an [`AudioEngine`] MIDI ring buffer.
pub struct MidiInputHost {
    connection: Option<MidiInputConnection<MidiCallbackState>>,
    producer: Option<Producer<LiveMidiEvent>>,
    record_producer: Option<Producer<TimedMidiEvent>>,
    record_consumer: Consumer<TimedMidiEvent>,
    connected_port_name: Option<String>,
    activity_count: Arc<AtomicU64>,
    /// Events lost because the engine or recording ring was full.
    dropped_count: Arc<AtomicU64>,
}

impl MidiInputHost {
    /// Creates a disconnected host attached to the engine's `midi_tx` ring-buffer producer.
    #[must_use]
    pub fn new(midi_tx: Producer<LiveMidiEvent>) -> Self {
        let (record_producer, record_consumer) = RingBuffer::new(1024);
        Self {
            connection: None,
            producer: Some(midi_tx),
            record_producer: Some(record_producer),
            record_consumer,
            connected_port_name: None,
            activity_count: Arc::new(AtomicU64::new(0)),
            dropped_count: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Drains hardware MIDI events (with arrival timestamps) captured since the last poll.
    pub fn drain_recorded_events(&mut self, out: &mut Vec<TimedMidiEvent>) {
        while let Ok(ev) = self.record_consumer.pop() {
            out.push(ev);
        }
    }

    /// Replaces the engine's `midi_tx` producer (e.g., after an audio output device switch),
    /// automatically reconnecting to the previously active MIDI port if any.
    pub fn replace_producer(
        &mut self,
        midi_tx: Producer<LiveMidiEvent>,
    ) -> Result<(), MidiInputError> {
        let prev_port = self.connected_port_name.clone();
        self.disconnect();
        self.producer = Some(midi_tx);
        if let Some(port_name) = prev_port {
            self.connect(&port_name)?;
        }
        Ok(())
    }

    /// Returns the name of the currently connected MIDI input port, if connected.
    #[must_use]
    pub fn connected_port_name(&self) -> Option<&str> {
        self.connected_port_name.as_deref()
    }

    /// Returns a monotonic count of valid [`LiveMidiEvent`] packets pushed since creation.
    #[must_use]
    pub fn activity_count(&self) -> u64 {
        self.activity_count.load(Ordering::Relaxed)
    }

    /// Incoming events dropped because a ring buffer was full.
    #[must_use]
    pub fn dropped_count(&self) -> u64 {
        self.dropped_count.load(Ordering::Relaxed)
    }

    /// Connects to the first available OS MIDI input port matching `port_name`.
    pub fn connect(&mut self, port_name: &str) -> Result<(), MidiInputError> {
        self.disconnect();
        let producer = self
            .producer
            .take()
            .ok_or(MidiInputError::MissingProducer)?;

        let mut midi_in = match MidiInput::new(CLIENT_NAME) {
            Ok(m) => m,
            Err(err) => {
                self.producer = Some(producer);
                return Err(MidiInputError::from(err));
            }
        };
        midi_in.ignore(Ignore::All);

        let target_port = midi_in
            .ports()
            .into_iter()
            .find(|p| midi_in.port_name(p).ok().as_deref() == Some(port_name));

        let Some(port) = target_port else {
            self.producer = Some(producer);
            return Err(MidiInputError::PortNotFound(port_name.to_owned()));
        };

        // Keep handoff slots so if `midir::MidiInput::connect` drops callback data on
        // error, `self.producer` and `self.record_producer` are recovered cleanly.
        let handoff = Arc::new(Mutex::new(Some(producer)));
        let record_handoff = Arc::new(Mutex::new(self.record_producer.take()));
        let callback_state = MidiCallbackState {
            tx: None,
            handoff: Arc::clone(&handoff),
            record_tx: None,
            record_handoff: Arc::clone(&record_handoff),
            activity_count: Arc::clone(&self.activity_count),
            dropped_count: Arc::clone(&self.dropped_count),
        };

        match midi_in.connect(
            &port,
            PORT_CONN_NAME,
            |_timestamp_us, bytes, state| {
                if state.tx.is_none()
                    && let Ok(mut guard) = state.handoff.try_lock()
                {
                    state.tx = guard.take();
                }
                if state.record_tx.is_none()
                    && let Ok(mut guard) = state.record_handoff.try_lock()
                {
                    state.record_tx = guard.take();
                }
                if let Some(ev) = parse_midi_bytes(bytes) {
                    let mut dropped = false;
                    if let Some(rec) = state.record_tx.as_mut() {
                        dropped |= rec.push((ev, monotonic_ns())).is_err();
                    }
                    if let Some(tx) = state.tx.as_mut() {
                        if tx.push(ev).is_ok() {
                            state.activity_count.fetch_add(1, Ordering::Relaxed);
                        } else {
                            dropped = true;
                        }
                    }
                    if dropped {
                        state.dropped_count.fetch_add(1, Ordering::Relaxed);
                    }
                }
            },
            callback_state,
        ) {
            Ok(conn) => {
                self.connection = Some(conn);
                self.connected_port_name = Some(port_name.to_owned());
                Ok(())
            }
            Err(err) => {
                self.producer = handoff.lock().ok().and_then(|mut g| g.take());
                self.record_producer = record_handoff.lock().ok().and_then(|mut g| g.take());
                let msg = match err.kind() {
                    ConnectErrorKind::InvalidPort => "invalid or disconnected port".to_owned(),
                    ConnectErrorKind::Other(reason) => reason.to_owned(),
                };
                Err(MidiInputError::Connect(msg))
            }
        }
    }

    /// Closes the active MIDI connection (if any) and retains the SPSC `Producer`s.
    pub fn disconnect(&mut self) {
        if let Some(conn) = self.connection.take() {
            let (_midi_in, state) = conn.close();
            let (tx, record_tx) = state.into_producers();
            if self.producer.is_none() {
                self.producer = tx;
            }
            if self.record_producer.is_none() {
                self.record_producer = record_tx;
            }
        }
        self.connected_port_name = None;
    }
}

impl Drop for MidiInputHost {
    fn drop(&mut self) {
        self.disconnect();
    }
}

type RecordProducer = Producer<(TaggedMidiEvent, u64)>;
type RecordHandoff = Arc<Mutex<Option<RecordProducer>>>;

struct PortCallbackState {
    port_index: u8,
    tx: Option<Producer<TaggedMidiEvent>>,
    handoff: Arc<Mutex<Option<Producer<TaggedMidiEvent>>>>,
    record_tx: Option<RecordProducer>,
    record_handoff: RecordHandoff,
    activity_count: Arc<AtomicU64>,
    dropped_count: Arc<AtomicU64>,
}

/// Multi-port MIDI input host: up to [`MAX_MIDI_IN_PORTS`] simultaneous
/// connections, each with its own SPSC ring buffer and recording tap.
pub struct MultiMidiInputHost {
    connections: [Option<MidiInputConnection<PortCallbackState>>; MAX_MIDI_IN_PORTS],
    producers: [Option<Producer<TaggedMidiEvent>>; MAX_MIDI_IN_PORTS],
    record_producers: [Option<Producer<(TaggedMidiEvent, u64)>>; MAX_MIDI_IN_PORTS],
    record_consumers: Vec<Consumer<(TaggedMidiEvent, u64)>>,
    names: [Option<String>; MAX_MIDI_IN_PORTS],
    activity_count: Arc<AtomicU64>,
    dropped_count: Arc<AtomicU64>,
}

impl MultiMidiInputHost {
    #[must_use]
    pub fn new(txs: [Producer<TaggedMidiEvent>; MAX_MIDI_IN_PORTS]) -> Self {
        let producers = txs.map(Some);
        let mut record_producers = Vec::with_capacity(MAX_MIDI_IN_PORTS);
        let mut record_consumers = Vec::with_capacity(MAX_MIDI_IN_PORTS);
        for _ in 0..MAX_MIDI_IN_PORTS {
            let (producer, consumer) = RingBuffer::new(1024);
            record_producers.push(Some(producer));
            record_consumers.push(consumer);
        }
        Self {
            connections: std::array::from_fn(|_| None),
            producers,
            record_producers: record_producers
                .try_into()
                .unwrap_or_else(|_| std::array::from_fn(|_| None)),
            record_consumers,
            names: std::array::from_fn(|_| None),
            activity_count: Arc::new(AtomicU64::new(0)),
            dropped_count: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Replaces every engine producer (after an audio-device restart) and
    /// reopens the ports that were connected before.
    pub fn replace_producers(
        &mut self,
        txs: [Producer<TaggedMidiEvent>; MAX_MIDI_IN_PORTS],
    ) -> Result<(), MidiInputError> {
        let names: Vec<String> = self
            .connected_ports()
            .into_iter()
            .map(|(_, name)| name)
            .collect();
        for index in 0..MAX_MIDI_IN_PORTS {
            self.disconnect_slot(index);
        }
        self.producers = txs.map(Some);
        // Attempt every previously connected port: one unplugged controller
        // must not drop the remaining ports on audio restart.
        let mut first_err: Option<MidiInputError> = None;
        for name in &names {
            if let Err(err) = self.connect_port(name)
                && first_err.is_none()
            {
                first_err = Some(err);
            }
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Drains recorded (event, arrival timestamp) pairs from all ports.
    pub fn drain_recorded_events(&mut self, out: &mut Vec<(TaggedMidiEvent, u64)>) {
        for consumer in &mut self.record_consumers {
            while let Ok(event) = consumer.pop() {
                out.push(event);
            }
        }
    }

    #[must_use]
    pub fn activity_count(&self) -> u64 {
        self.activity_count.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn dropped_count(&self) -> u64 {
        self.dropped_count.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn connected_ports(&self) -> Vec<(u8, String)> {
        self.names
            .iter()
            .enumerate()
            .filter_map(|(index, name)| {
                name.as_ref()
                    .map(|name| (u8::try_from(index).unwrap_or(0), name.clone()))
            })
            .collect()
    }

    #[must_use]
    pub fn connected_port_name(&self) -> Option<&str> {
        self.names.iter().flatten().next().map(String::as_str)
    }

    /// Connects one more port to the first free slot.
    pub fn connect_port(&mut self, port_name: &str) -> Result<u8, MidiInputError> {
        if let Some((index, _)) = self
            .connected_ports()
            .into_iter()
            .find(|(_, name)| name == port_name)
        {
            return Ok(index);
        }
        let slot = self
            .producers
            .iter()
            .position(Option::is_some)
            .ok_or(MidiInputError::MissingProducer)?;
        let producer = self.producers[slot]
            .take()
            .ok_or(MidiInputError::MissingProducer)?;
        let mut midi_in = match MidiInput::new(CLIENT_NAME) {
            Ok(midi_in) => midi_in,
            Err(err) => {
                self.producers[slot] = Some(producer);
                return Err(MidiInputError::from(err));
            }
        };
        midi_in.ignore(Ignore::All);
        let target_port = midi_in
            .ports()
            .into_iter()
            .find(|port| midi_in.port_name(port).ok().as_deref() == Some(port_name));
        let Some(port) = target_port else {
            self.producers[slot] = Some(producer);
            return Err(MidiInputError::PortNotFound(port_name.to_owned()));
        };
        let handoff = Arc::new(Mutex::new(Some(producer)));
        let record_slot = self.record_producers[slot].take();
        let record_handoff = Arc::new(Mutex::new(record_slot));
        let port_index = u8::try_from(slot).unwrap_or(0);
        let state = PortCallbackState {
            port_index,
            tx: None,
            handoff: Arc::clone(&handoff),
            record_tx: None,
            record_handoff: Arc::clone(&record_handoff),
            activity_count: Arc::clone(&self.activity_count),
            dropped_count: Arc::clone(&self.dropped_count),
        };
        match midi_in.connect(
            &port,
            PORT_CONN_NAME,
            |_timestamp_us, bytes, state: &mut PortCallbackState| {
                if state.tx.is_none()
                    && let Ok(mut guard) = state.handoff.try_lock()
                {
                    state.tx = guard.take();
                }
                if state.record_tx.is_none()
                    && let Ok(mut guard) = state.record_handoff.try_lock()
                {
                    state.record_tx = guard.take();
                }
                let Some((channel, event)) = parse_midi_bytes_with_channel(bytes) else {
                    return;
                };
                let tagged = TaggedMidiEvent {
                    port_index: state.port_index,
                    channel,
                    event,
                };
                let mut dropped = false;
                if let Some(record) = state.record_tx.as_mut() {
                    dropped |= record.push((tagged, monotonic_ns())).is_err();
                }
                if let Some(tx) = state.tx.as_mut() {
                    if tx.push(tagged).is_ok() {
                        state.activity_count.fetch_add(1, Ordering::Relaxed);
                    } else {
                        dropped = true;
                    }
                }
                if dropped {
                    state.dropped_count.fetch_add(1, Ordering::Relaxed);
                }
            },
            state,
        ) {
            Ok(connection) => {
                self.connections[slot] = Some(connection);
                self.names[slot] = Some(port_name.to_owned());
                Ok(port_index)
            }
            Err(err) => {
                self.producers[slot] = handoff.lock().ok().and_then(|mut guard| guard.take());
                self.record_producers[slot] = record_handoff
                    .lock()
                    .ok()
                    .and_then(|mut guard| guard.take());
                let message = match err.kind() {
                    ConnectErrorKind::InvalidPort => "invalid or disconnected port".to_owned(),
                    ConnectErrorKind::Other(reason) => reason.to_owned(),
                };
                Err(MidiInputError::Connect(message))
            }
        }
    }

    /// Legacy single-port API: disconnects every port, then opens `port_name`.
    pub fn connect(&mut self, port_name: &str) -> Result<(), MidiInputError> {
        for index in 0..MAX_MIDI_IN_PORTS {
            self.disconnect_slot(index);
        }
        self.connect_port(port_name).map(|_| ())
    }

    pub fn disconnect_port(&mut self, port_name: &str) {
        if let Some(index) = self
            .names
            .iter()
            .position(|name| name.as_deref() == Some(port_name))
        {
            self.disconnect_slot(index);
        }
    }

    fn disconnect_slot(&mut self, slot: usize) {
        if let Some(connection) = self.connections.get_mut(slot).and_then(Option::take) {
            let (_midi_in, state) = connection.close();
            self.producers[slot] = state
                .tx
                .or_else(|| state.handoff.lock().ok().and_then(|mut guard| guard.take()));
            self.record_producers[slot] = state.record_tx.or_else(|| {
                state
                    .record_handoff
                    .lock()
                    .ok()
                    .and_then(|mut guard| guard.take())
            });
            self.names[slot] = None;
        }
    }
}

impl Drop for MultiMidiInputHost {
    fn drop(&mut self) {
        for index in 0..MAX_MIDI_IN_PORTS {
            self.disconnect_slot(index);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_midi_bytes_preserves_every_channel() {
        for channel in 0..16_u8 {
            assert_eq!(
                parse_midi_bytes_with_channel(&[0x90 | channel, 60, 100]),
                Some((
                    channel,
                    LiveMidiEvent::NoteOn {
                        pitch: 60,
                        velocity: 100
                    }
                ))
            );
            assert_eq!(
                parse_midi_bytes_with_channel(&[0x80 | channel, 64, 0]),
                Some((channel, LiveMidiEvent::NoteOff { pitch: 64 }))
            );
            assert_eq!(
                parse_midi_bytes_with_channel(&[0xB0 | channel, 74, 42]),
                Some((channel, LiveMidiEvent::ControlChange { cc: 74, value: 42 }))
            );
            assert_eq!(
                parse_midi_bytes_with_channel(&[0xE0 | channel, 0, 64]),
                Some((channel, LiveMidiEvent::PitchBend(0)))
            );
        }
    }

    #[test]
    fn parse_midi_bytes_decodes_notes_cc_and_ignores_unsupported_messages() {
        assert_eq!(
            parse_midi_bytes(&[0x90, 60, 100]),
            Some(LiveMidiEvent::NoteOn {
                pitch: 60,
                velocity: 100
            })
        );
        // Channel 4 Note On with velocity 0 must act as Note Off per MIDI spec.
        assert_eq!(
            parse_midi_bytes(&[0x93, 64, 0]),
            Some(LiveMidiEvent::NoteOff { pitch: 64 })
        );
        // Channel 16 Note Off
        assert_eq!(
            parse_midi_bytes(&[0x8F, 72, 64]),
            Some(LiveMidiEvent::NoteOff { pitch: 72 })
        );
        // CC 123 (All Notes Off) & CC 120 (All Sound Off)
        assert_eq!(
            parse_midi_bytes(&[0xB0, 123, 0]),
            Some(LiveMidiEvent::AllNotesOff)
        );
        assert_eq!(
            parse_midi_bytes(&[0xB2, 120, 0]),
            Some(LiveMidiEvent::AllNotesOff)
        );
        // System Reset
        assert_eq!(parse_midi_bytes(&[0xFF]), Some(LiveMidiEvent::AllNotesOff));

        // Ignored / malformed packets
        assert_eq!(parse_midi_bytes(&[]), None);
        assert_eq!(parse_midi_bytes(&[0x90, 60]), None);
        assert_eq!(parse_midi_bytes(&[0xF8]), None);
        assert_eq!(
            parse_midi_bytes(&[0xB0, 64, 127]),
            Some(LiveMidiEvent::ControlChange { cc: 64, value: 127 })
        );
        assert_eq!(
            parse_midi_bytes(&[0xE0, 0, 64]),
            Some(LiveMidiEvent::PitchBend(0))
        );
        assert_eq!(parse_midi_bytes(&[0xF0, 0x7E, 0x7F, 0xF7]), None);
    }
}
