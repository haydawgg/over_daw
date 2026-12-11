//! Live MIDI input ports: every enabled hardware port feeds its own
//! lock-free queue into the audio engine.

use daw_core::{MAX_MIDI_IN_PORTS, TaggedMidiEvent};
use daw_engine::MultiMidiInputHost;
use rtrb::Producer;

/// Port bitmask for `port_name` from the backend's actual slot indices
/// (`connected_ports`): slots are first-free and disconnect leaves holes,
/// so a port's position in the enabled list is not its slot. `None` (all
/// ports) and unknown names yield `0xFF` (omni).
pub(crate) fn in_port_mask(connected_ports: &[(u8, String)], port_name: Option<&str>) -> u8 {
    port_name
        .and_then(|name| {
            connected_ports
                .iter()
                .find(|(_, connected)| connected == name)
                .map(|(slot, _)| *slot)
        })
        .and_then(|slot| 1_u8.checked_shl(u32::from(slot)))
        .unwrap_or(0xFF)
}

/// Output slot index for `port_name` from the backend's actual slots.
pub(crate) fn out_port_index(
    connected_ports: &[(u8, String)],
    port_name: Option<&str>,
) -> Option<u8> {
    let name = port_name?;
    connected_ports
        .iter()
        .find(|(_, connected)| connected == name)
        .map(|(slot, _)| *slot)
}

#[derive(Default)]
pub(crate) struct MidiInput {
    pub(crate) host: Option<MultiMidiInputHost>,
    pub(crate) available_ports: Vec<String>,
    /// First connected port (kept for the compact status display).
    pub(crate) selected_port: Option<String>,
    /// Ports the user enabled; reconnected after every engine restart.
    pub(crate) enabled_ports: Vec<String>,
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

    /// Points MIDI input at a newly started engine's queues, opening every
    /// enabled port the first time.
    pub(crate) fn attach(&mut self, midi_in_txs: [Producer<TaggedMidiEvent>; MAX_MIDI_IN_PORTS]) {
        if let Some(host) = &mut self.host {
            self.error = host
                .replace_producers(midi_in_txs)
                .err()
                .map(|err| err.to_string());
        } else {
            let mut host = MultiMidiInputHost::new(midi_in_txs);
            for port in &self.enabled_ports {
                if let Err(err) = host.connect_port(port) {
                    self.error = Some(err.to_string());
                }
            }
            self.host = Some(host);
        }
        self.selected_port = self
            .host
            .as_ref()
            .and_then(MultiMidiInputHost::connected_port_name)
            .map(str::to_owned);
    }

    /// Opens or closes one input port.
    pub(crate) fn set_port_enabled(&mut self, port: &str, enabled: bool) {
        if enabled {
            if !self.enabled_ports.iter().any(|name| name == port) {
                self.enabled_ports.push(port.to_owned());
            }
            if let Some(host) = &mut self.host
                && let Err(err) = host.connect_port(port)
            {
                self.error = Some(err.to_string());
            }
        } else {
            self.enabled_ports.retain(|name| name != port);
            if let Some(host) = &mut self.host {
                host.disconnect_port(port);
            }
        }
        self.selected_port = self
            .host
            .as_ref()
            .and_then(MultiMidiInputHost::connected_port_name)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_helpers_map_enabled_order_and_default_to_omni() {
        let enabled = vec![(0_u8, "Alpha".to_owned()), (1, "Beta".to_owned())];
        assert_eq!(in_port_mask(&enabled, None), 0xFF);
        assert_eq!(in_port_mask(&enabled, Some("Alpha")), 0b01);
        assert_eq!(in_port_mask(&enabled, Some("Beta")), 0b10);
        assert_eq!(in_port_mask(&enabled, Some("Missing")), 0xFF);
        assert_eq!(out_port_index(&enabled, Some("Beta")), Some(1));
        assert_eq!(out_port_index(&enabled, Some("Missing")), None);
        assert_eq!(out_port_index(&enabled, None), None);
    }

    #[test]
    fn port_helpers_use_backend_slots_with_holes() {
        // Alpha (slot 0) disconnected: Beta stays in slot 1 even though
        // it is now first in the enabled list. Mask/index must follow
        // the slot, not the enabled position.
        let connected = vec![(1_u8, "Beta".to_owned()), (3, "Delta".to_owned())];
        assert_eq!(in_port_mask(&connected, Some("Beta")), 0b10);
        assert_eq!(in_port_mask(&connected, Some("Delta")), 0b1000);
        assert_eq!(in_port_mask(&connected, Some("Alpha")), 0xFF);
        assert_eq!(out_port_index(&connected, Some("Beta")), Some(1));
        assert_eq!(out_port_index(&connected, Some("Delta")), Some(3));
    }
}
