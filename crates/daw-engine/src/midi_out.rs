//! Lock-free MIDI output to hardware ports.
//!
//! The audio thread only pushes fixed-size [`MidiOutPacket`]s into an SPSC
//! ring buffer; the UI thread polls the consumer and writes to `midir`
//! output connections. No locks or OS calls ever run on the audio thread.

use core::fmt;

use daw_core::{MAX_MIDI_OUT_PORTS, MidiOutPacket};
use midir::{ConnectErrorKind, InitError, MidiOutput, MidiOutputConnection};
use rtrb::Consumer;

const CLIENT_NAME: &str = "OverDAW MIDI Output";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MidiOutputError {
    Init(String),
    PortNotFound(String),
    Connect(String),
}

impl fmt::Display for MidiOutputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Init(message) => write!(f, "failed to initialize MIDI output: {message}"),
            Self::PortNotFound(name) => write!(f, "MIDI output port not found: {name}"),
            Self::Connect(message) => write!(f, "failed to open MIDI output port: {message}"),
        }
    }
}

impl std::error::Error for MidiOutputError {}

impl From<InitError> for MidiOutputError {
    fn from(value: InitError) -> Self {
        Self::Init(value.to_string())
    }
}

/// Lists all currently available OS MIDI output port names.
pub fn list_midi_output_ports() -> Result<Vec<String>, MidiOutputError> {
    let output = MidiOutput::new(CLIENT_NAME)?;
    let ports = output.ports();
    let mut names = Vec::with_capacity(ports.len());
    for port in ports {
        if let Ok(name) = output.port_name(&port) {
            names.push(name);
        }
    }
    Ok(names)
}

/// UI-thread owner of the hardware output connections.
pub struct MidiOutputHost {
    consumer: Consumer<MidiOutPacket>,
    connections: [Option<MidiOutputConnection>; MAX_MIDI_OUT_PORTS],
    names: [Option<String>; MAX_MIDI_OUT_PORTS],
}

impl MidiOutputHost {
    #[must_use]
    pub fn new(consumer: Consumer<MidiOutPacket>) -> Self {
        Self {
            consumer,
            connections: std::array::from_fn(|_| None),
            names: std::array::from_fn(|_| None),
        }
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

    pub fn connect_port(&mut self, port_name: &str) -> Result<u8, MidiOutputError> {
        if let Some((index, _)) = self
            .connected_ports()
            .into_iter()
            .find(|(_, name)| name == port_name)
        {
            return Ok(index);
        }
        let slot = self
            .connections
            .iter()
            .position(Option::is_none)
            .ok_or_else(|| MidiOutputError::Connect("all output slots are in use".to_owned()))?;
        let output = MidiOutput::new(CLIENT_NAME)?;
        let target = output
            .ports()
            .into_iter()
            .find(|port| output.port_name(port).ok().as_deref() == Some(port_name));
        let Some(port) = target else {
            return Err(MidiOutputError::PortNotFound(port_name.to_owned()));
        };
        let connection = output
            .connect(&port, CLIENT_NAME)
            .map_err(|err| match err.kind() {
                ConnectErrorKind::InvalidPort => {
                    MidiOutputError::Connect("invalid or disconnected port".to_owned())
                }
                ConnectErrorKind::Other(reason) => MidiOutputError::Connect(reason.to_owned()),
            })?;
        self.connections[slot] = Some(connection);
        self.names[slot] = Some(port_name.to_owned());
        Ok(u8::try_from(slot).unwrap_or(0))
    }

    pub fn disconnect_port(&mut self, port_name: &str) {
        if let Some(index) = self
            .names
            .iter()
            .position(|name| name.as_deref() == Some(port_name))
        {
            self.connections[index] = None;
            self.names[index] = None;
        }
    }

    /// Sends every queued packet. Call once per UI frame.
    pub fn poll(&mut self) {
        while let Ok(packet) = self.consumer.pop() {
            let Some(connection) = self
                .connections
                .get_mut(usize::from(packet.port_index))
                .and_then(Option::as_mut)
            else {
                continue;
            };
            let len = usize::from(packet.len).min(packet.bytes.len());
            let _ = connection.send(&packet.bytes[..len]);
        }
    }
}
