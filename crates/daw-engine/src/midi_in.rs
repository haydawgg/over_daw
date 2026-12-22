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

/// Raw performance events retained for the UI on each hardware input.
pub(crate) const RECORD_RING_CAPACITY: usize = 1024;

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
    if !(0x80..0xF0).contains(&status) || data.len() < 2 {
        return None;
    }

    let channel = status & 0x0F;
    let kind = status & 0xF0;
    let d1 = data[1] & 0x7F;
    // Channel pressure (0xDn) is a 2-byte message; everything else we
    // understand needs both data bytes.
    if kind == 0xD0 {
        return Some((channel, LiveMidiEvent::ChannelPressure { value: d1 }));
    }
    if data.len() < 3 {
        return None;
    }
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
        0xA0 => LiveMidiEvent::PolyPressure {
            pitch: d1,
            value: d2,
        },
        _ => return None,
    };
    Some((channel, event))
}

/// System Reset belongs to the entire input port. CC 120 and CC 123
/// only release the originating channel, even on an omni track.
fn port_events(port_index: u8, bytes: &[u8]) -> impl Iterator<Item = TaggedMidiEvent> {
    let reset = bytes.first() == Some(&0xff);
    parse_midi_bytes_with_channel(bytes)
        .into_iter()
        .flat_map(move |(channel, event)| {
            let channels = if reset { 0..=15 } else { channel..=channel };
            channels.map(move |channel| TaggedMidiEvent {
                port_index,
                channel,
                event,
            })
        })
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
            let (producer, consumer) = RingBuffer::new(RECORD_RING_CAPACITY);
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
                let at_ns = monotonic_ns();
                for tagged in port_events(state.port_index, bytes) {
                    let mut dropped = false;
                    if let Some(record) = state.record_tx.as_mut() {
                        dropped |= record.push((tagged, at_ns)).is_err();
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
            let mut producer = state
                .tx
                .or_else(|| state.handoff.lock().ok().and_then(|mut guard| guard.take()));
            // The engine still holds this port's keys and sustain pedal; the
            // device can no longer send their note-offs, so release them as a
            // System Reset would before the slot is reused.
            if let (Some(tx), Ok(port_index)) = (producer.as_mut(), u8::try_from(slot)) {
                for event in port_events(port_index, &[0xFF]) {
                    let _ = tx.push(event);
                }
            }
            self.producers[slot] = producer;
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
    fn system_reset_releases_only_the_sending_port_across_all_channels() {
        let reset: Vec<_> = port_events(2, &[0xff]).collect();
        assert_eq!(reset.len(), 16);
        for (i, tagged) in reset.iter().enumerate() {
            assert_eq!((tagged.port_index, tagged.channel), (2, i as u8));
            assert_eq!(tagged.event, LiveMidiEvent::AllNotesOff);
        }
        assert_eq!(
            port_events(2, &[0xb4, 123, 0])
                .map(|e| e.channel)
                .collect::<Vec<_>>(),
            [4]
        );
    }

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

    #[test]
    fn parse_midi_bytes_decodes_two_byte_channel_and_three_byte_poly_pressure() {
        assert_eq!(
            parse_midi_bytes_with_channel(&[0xD5, 99]),
            Some((5, LiveMidiEvent::ChannelPressure { value: 99 }))
        );
        // A trailing running-status byte must not change the meaning.
        assert_eq!(
            parse_midi_bytes(&[0xD0, 12, 0]),
            Some(LiveMidiEvent::ChannelPressure { value: 12 })
        );
        assert_eq!(
            parse_midi_bytes_with_channel(&[0xA3, 60, 77]),
            Some((
                3,
                LiveMidiEvent::PolyPressure {
                    pitch: 60,
                    value: 77
                }
            ))
        );
        // Poly pressure needs both data bytes; program change stays ignored.
        assert_eq!(parse_midi_bytes(&[0xA0, 60]), None);
        assert_eq!(parse_midi_bytes(&[0xC0, 5]), None);
    }
}
