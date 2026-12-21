//! Lock-free MIDI output to hardware ports.
//!
//! The audio thread only pushes fixed-size [`MidiOutPacket`]s into an SPSC
//! ring buffer. A dedicated `overdaw-midi-out` worker thread owns the
//! consumer and the `midir` output connections, draining packets every
//! ~500 µs so hardware timing never depends on the UI frame rate. The UI
//! thread manages ports through an `mpsc` command channel. No locks or OS
//! calls ever run on the audio thread.

use core::fmt;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;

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

/// Commands from the UI thread to the MIDI-out worker thread.
enum MidiOutCmd {
    Connect {
        name: String,
        reply: Sender<Result<u8, MidiOutputError>>,
    },
    Disconnect(String),
    ReplaceConsumer(Consumer<MidiOutPacket>),
    Shutdown,
}

/// All Notes Off, sustain pedal up and pitch bend centred on every channel:
/// what a device needs to stop sounding when its port closes mid-note.
fn release_messages() -> impl Iterator<Item = [u8; 3]> {
    (0..16_u8).flat_map(|channel| {
        [
            [0xB0 | channel, 64, 0],
            [0xB0 | channel, 123, 0],
            [0xE0 | channel, 0, 0x40],
        ]
    })
}

/// Opens one output port on the worker thread; returns its slot index.
fn connect_on_worker(
    connections: &mut [Option<MidiOutputConnection>; MAX_MIDI_OUT_PORTS],
    names: &mut [Option<String>; MAX_MIDI_OUT_PORTS],
    port_name: &str,
) -> Result<u8, MidiOutputError> {
    if let Some(index) = names
        .iter()
        .position(|name| name.as_deref() == Some(port_name))
    {
        return Ok(u8::try_from(index).unwrap_or(0));
    }
    let slot = connections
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
    connections[slot] = Some(connection);
    names[slot] = Some(port_name.to_owned());
    Ok(u8::try_from(slot).unwrap_or(0))
}

/// Applies one worker command; returns `false` on shutdown.
fn handle_cmd(
    cmd: MidiOutCmd,
    consumer: &mut Consumer<MidiOutPacket>,
    connections: &mut [Option<MidiOutputConnection>; MAX_MIDI_OUT_PORTS],
    names: &mut [Option<String>; MAX_MIDI_OUT_PORTS],
) -> bool {
    match cmd {
        MidiOutCmd::Connect { name, reply } => {
            let _ = reply.send(connect_on_worker(connections, names, &name));
        }
        MidiOutCmd::Disconnect(name) => {
            if let Some(index) = names
                .iter()
                .position(|n| n.as_deref() == Some(name.as_str()))
            {
                // The engine's note-offs for this port are still queued
                // behind the command (or not sent yet): silence the device
                // before the connection goes, or its notes keep sounding.
                if let Some(connection) = connections[index].as_mut() {
                    for message in release_messages() {
                        let _ = connection.send(&message);
                    }
                }
                connections[index] = None;
                names[index] = None;
            }
        }
        MidiOutCmd::ReplaceConsumer(new_consumer) => {
            *consumer = new_consumer;
        }
        MidiOutCmd::Shutdown => return false,
    }
    true
}

/// Worker loop: owns the consumer and connections, drains packets at a
/// sub-millisecond cadence independent of UI frame rate while any port is
/// open, and blocks (no wakeups) while none is.
fn run_worker(mut consumer: Consumer<MidiOutPacket>, cmd_rx: Receiver<MidiOutCmd>) {
    let mut connections: [Option<MidiOutputConnection>; MAX_MIDI_OUT_PORTS] =
        std::array::from_fn(|_| None);
    let mut names: [Option<String>; MAX_MIDI_OUT_PORTS] = std::array::from_fn(|_| None);
    loop {
        if connections.iter().all(Option::is_none) {
            // Nothing to send to: discard queued packets (so a later
            // connection never receives stale notes) and sleep until a
            // command arrives instead of polling 2000 times a second.
            while consumer.pop().is_ok() {}
            let Ok(cmd) = cmd_rx.recv() else {
                break;
            };
            if !handle_cmd(cmd, &mut consumer, &mut connections, &mut names) {
                break;
            }
            // Packets queued while no port was open are stale; a Connect
            // command must not replay them to the newly opened port.
            while consumer.pop().is_ok() {}
            continue;
        }
        // Handle every pending command before draining packets.
        let mut running = true;
        while let Ok(cmd) = cmd_rx.try_recv() {
            if !handle_cmd(cmd, &mut consumer, &mut connections, &mut names) {
                running = false;
                break;
            }
        }
        if !running {
            break;
        }
        let mut drained = false;
        while let Ok(packet) = consumer.pop() {
            drained = true;
            let Some(connection) = connections
                .get_mut(usize::from(packet.port_index))
                .and_then(Option::as_mut)
            else {
                continue;
            };
            let len = usize::from(packet.len).min(packet.bytes.len());
            let _ = connection.send(&packet.bytes[..len]);
        }
        if !drained {
            std::thread::sleep(Duration::from_micros(500));
        }
    }
}

/// UI-thread handle for hardware MIDI output. A dedicated worker thread
/// (spawned in [`Self::new`]) owns the consumer and connections; this
/// handle only mirrors port names and forwards commands, joining the
/// worker cleanly on drop.
pub struct MidiOutputHost {
    cmd_tx: Option<Sender<MidiOutCmd>>,
    worker: Option<JoinHandle<()>>,
    names: [Option<String>; MAX_MIDI_OUT_PORTS],
}

impl MidiOutputHost {
    #[must_use]
    pub fn new(consumer: Consumer<MidiOutPacket>) -> Self {
        let (cmd_tx, cmd_rx) = channel();
        let worker = std::thread::Builder::new()
            .name("overdaw-midi-out".to_owned())
            .spawn(move || run_worker(consumer, cmd_rx))
            .ok();
        Self {
            cmd_tx: worker.as_ref().map(|_| cmd_tx),
            worker,
            names: std::array::from_fn(|_| None),
        }
    }

    /// Hands the worker a fresh engine consumer (after a device restart).
    pub fn replace_consumer(&mut self, consumer: Consumer<MidiOutPacket>) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(MidiOutCmd::ReplaceConsumer(consumer));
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
        let Some(tx) = &self.cmd_tx else {
            return Err(MidiOutputError::Connect(
                "MIDI output thread is not running".to_owned(),
            ));
        };
        let (reply_tx, reply_rx) = channel();
        tx.send(MidiOutCmd::Connect {
            name: port_name.to_owned(),
            reply: reply_tx,
        })
        .map_err(|_| MidiOutputError::Connect("MIDI output thread is not running".to_owned()))?;
        let index = reply_rx
            .recv()
            .map_err(|_| MidiOutputError::Connect("MIDI output thread stopped".to_owned()))??;
        self.names[usize::from(index)] = Some(port_name.to_owned());
        Ok(index)
    }

    pub fn disconnect_port(&mut self, port_name: &str) {
        if let Some(index) = self
            .names
            .iter()
            .position(|name| name.as_deref() == Some(port_name))
        {
            self.names[index] = None;
        }
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(MidiOutCmd::Disconnect(port_name.to_owned()));
        }
    }

    /// Kept for call-site compatibility: the worker thread drains packets
    /// continuously, so there is nothing to poll on the UI thread.
    pub fn poll(&mut self) {}
}

impl Drop for MidiOutputHost {
    fn drop(&mut self) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(MidiOutCmd::Shutdown);
        }
        self.cmd_tx = None;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::release_messages;

    #[test]
    fn closing_a_port_releases_notes_pedal_and_bend_on_every_channel() {
        let messages: Vec<[u8; 3]> = release_messages().collect();
        assert_eq!(messages.len(), 48);
        for channel in 0..16_u8 {
            assert!(messages.contains(&[0xB0 | channel, 123, 0]));
            assert!(messages.contains(&[0xB0 | channel, 64, 0]));
            assert!(messages.contains(&[0xE0 | channel, 0, 0x40]));
        }
    }
}
