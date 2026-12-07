//! The MIDI keyboard input: the open port and its activity counters.

use daw_core::LiveMidiEvent;
use daw_engine::MidiInputHost;
use rtrb::Producer;

#[derive(Default)]
pub(crate) struct MidiInput {
    pub(crate) host: Option<MidiInputHost>,
    pub(crate) available_ports: Vec<String>,
    pub(crate) selected_port: Option<String>,
    pub(crate) error: Option<String>,
    last_activity_count: u64,
    last_dropped_count: u64,
    pub(crate) last_activity_time: Option<f64>,
}

impl MidiInput {
    /// Starts with the ports found on the system, none of them open yet.
    pub(crate) fn new(available_ports: Vec<String>) -> Self {
        Self {
            available_ports,
            ..Self::default()
        }
    }

    /// Points MIDI input at a newly started engine's queue, opening the chosen port the
    /// first time.
    pub(crate) fn attach(&mut self, midi_tx: Producer<LiveMidiEvent>) {
        if let Some(host) = &mut self.host {
            self.error = host
                .replace_producer(midi_tx)
                .err()
                .map(|err| err.to_string());
        } else {
            let mut host = MidiInputHost::new(midi_tx);
            if let Some(port_name) = &self.selected_port {
                self.error = host.connect(port_name).err().map(|err| err.to_string());
            }
            self.host = Some(host);
        }
        self.selected_port = self
            .host
            .as_ref()
            .and_then(MidiInputHost::connected_port_name)
            .map(str::to_owned);
    }

    /// Notes input activity for the status bar. Returns `true` when events were dropped
    /// since the last call.
    pub(crate) fn poll_activity(&mut self, ui_time: f64) -> bool {
        let Some(host) = &self.host else {
            return false;
        };
        let count = host.activity_count();
        if count != self.last_activity_count {
            self.last_activity_count = count;
            self.last_activity_time = Some(ui_time);
        }
        let dropped = host.dropped_count();
        let increased = dropped > self.last_dropped_count;
        self.last_dropped_count = dropped;
        increased
    }
}
