use std::collections::{HashMap, VecDeque};

use daw_core::Command;
use daw_engine::clap_host::ClapTrackCommand;
use rtrb::{Producer, PushError};

/// Most commands kept waiting while the audio callback is not consuming.
/// Beyond this the engine is stalled (device gone or hung); the backlog is
/// dropped — a restarted engine is rebuilt from the project anyway.
const MAX_PENDING_COMMANDS: usize = 4_096;

/// UI-side state only. Selection reconciliation runs twice per frame;
/// identical hardware routes need not cross the audio ring again.
#[derive(Default)]
struct MidiRoute {
    armed: Option<bool>,
    input: Option<(u8, Option<u8>)>,
    output: Option<(Option<u8>, u8)>,
}

/// Keeps pending UI commands in order until the audio callback can consume them.
pub(crate) struct EngineCommands {
    producer: Producer<Command>,
    pending: VecDeque<Command>,
    routes: HashMap<u64, MidiRoute>,
    overflowed: bool,
    dropped: u64,
}

impl EngineCommands {
    pub(crate) fn new(producer: Producer<Command>) -> Self {
        Self {
            producer,
            pending: VecDeque::new(),
            routes: HashMap::new(),
            overflowed: false,
            dropped: 0,
        }
    }

    fn unchanged_midi_route(&mut self, command: &Command) -> bool {
        match *command {
            Command::SetTrackMidiArmed { track_id, armed } => {
                self.routes
                    .entry(track_id)
                    .or_default()
                    .armed
                    .replace(armed)
                    == Some(armed)
            }
            Command::SetTrackMidiInput {
                track_id,
                port_mask,
                channel,
            } => {
                let route = (port_mask, channel);
                self.routes
                    .entry(track_id)
                    .or_default()
                    .input
                    .replace(route)
                    == Some(route)
            }
            Command::SetTrackMidiOutput {
                track_id,
                port_index,
                channel,
            } => {
                let route = (port_index, channel);
                self.routes
                    .entry(track_id)
                    .or_default()
                    .output
                    .replace(route)
                    == Some(route)
            }
            Command::UpsertTrack { track_id, .. } | Command::RemoveTrack { track_id } => {
                // The slot may have been replaced, or the preceding route
                // may have arrived before the engine created this track.
                self.routes.remove(&track_id);
                false
            }
            _ => false,
        }
    }

    pub(crate) fn send(&mut self, command: Command) {
        self.flush();
        if self.unchanged_midi_route(&command) {
            return;
        }
        // Every coalescing command is an idempotent "set state" command, so
        // the latest one supersedes any queued one for the same target, not
        // only the last queued command (alternating edits used to pile up).
        if let Some(index) = self
            .pending
            .iter()
            .rposition(|queued| coalesces(queued, &command))
        {
            self.pending.remove(index);
        }
        if self.pending.len() >= MAX_PENDING_COMMANDS {
            self.dropped = self.dropped.saturating_add(self.pending.len() as u64);
            self.pending.clear();
            self.routes.clear();
            self.overflowed = true;
        }
        self.pending.push_back(command);
        self.flush();
    }

    /// Whether the backlog overflowed (and was dropped) since the last call.
    pub(crate) fn take_overflowed(&mut self) -> bool {
        std::mem::take(&mut self.overflowed)
    }

    /// UI backlog plus commands still waiting in the audio ring.
    pub(crate) fn queue_stats(&self) -> (usize, u64) {
        let queued = self.producer.buffer().capacity() - self.producer.slots();
        (self.pending.len() + queued, self.dropped)
    }

    #[cfg(test)]
    fn pending_len(&self) -> usize {
        self.pending.len()
    }

    pub(crate) fn flush(&mut self) {
        while let Some(command) = self.pending.pop_front() {
            if let Err(PushError::Full(command)) = self.producer.push(command) {
                self.pending.push_front(command);
                break;
            }
        }
    }
}

fn coalesces(previous: &Command, next: &Command) -> bool {
    use Command::*;

    match (previous, next) {
        (SeekTick { .. }, SeekTick { .. })
        | (SetBpm(_), SetBpm(_))
        | (SwapTempoMap(_), SwapTempoMap(_))
        | (SwapSignatureMap(_), SwapSignatureMap(_))
        | (SetLoopRange { .. }, SetLoopRange { .. })
        | (SetMasterVolume(_), SetMasterVolume(_))
        | (SetMasterMono(_), SetMasterMono(_))
        | (SetMetronome { .. }, SetMetronome { .. })
        | (SwapPreparedSequence(_), SwapPreparedSequence(_))
        | (SwapPreparedAudioClips(_), SwapPreparedAudioClips(_))
        | (SetConsumedMidiCcs { .. }, SetConsumedMidiCcs { .. })
        | (SetReference { .. }, SetReference { .. })
        | (PreviewAudio(_), PreviewAudio(_))
        | (SetPreviewGain(_), SetPreviewGain(_)) => true,
        (SetTrackVolume { track_id: a, .. }, SetTrackVolume { track_id: b, .. })
        | (SetTrackPan { track_id: a, .. }, SetTrackPan { track_id: b, .. })
        | (SetTrackGain { track_id: a, .. }, SetTrackGain { track_id: b, .. })
        | (SetTrackAdsr { track_id: a, .. }, SetTrackAdsr { track_id: b, .. })
        | (SetTrackFilter { track_id: a, .. }, SetTrackFilter { track_id: b, .. })
        | (SetTrackUtility { track_id: a, .. }, SetTrackUtility { track_id: b, .. })
        | (SetTrackModulators { track_id: a, .. }, SetTrackModulators { track_id: b, .. })
        | (SetTrackNoteFx { track_id: a, .. }, SetTrackNoteFx { track_id: b, .. })
        | (SetTrackMidiInput { track_id: a, .. }, SetTrackMidiInput { track_id: b, .. })
        | (SetTrackMidiOutput { track_id: a, .. }, SetTrackMidiOutput { track_id: b, .. })
        | (SetTrackMidiArmed { track_id: a, .. }, SetTrackMidiArmed { track_id: b, .. })
        | (SetTrackRouting { track_id: a, .. }, SetTrackRouting { track_id: b, .. }) => a == b,
        _ => false,
    }
}

/// The CLAP command ring plus a UI-side backlog, so parameter and monitor commands wait for
/// room instead of being dropped when the ring is full.
pub(crate) struct ClapCommands {
    producer: Producer<ClapTrackCommand>,
    pending: VecDeque<ClapTrackCommand>,
}

impl ClapCommands {
    pub(crate) fn new(producer: Producer<ClapTrackCommand>) -> Self {
        Self {
            producer,
            pending: VecDeque::new(),
        }
    }

    pub(crate) fn pending_count(&self) -> usize {
        self.pending.len() + self.producer.buffer().capacity() - self.producer.slots()
    }

    /// Free ring slots right now, for callers that reserve room before pushing nodes.
    pub(crate) fn slots(&mut self) -> usize {
        self.flush();
        self.producer.slots()
    }

    /// Pushes straight into the ring (for node swaps whose room was reserved with
    /// [`Self::slots`]); fails instead of queueing.
    pub(crate) fn push(
        &mut self,
        command: ClapTrackCommand,
    ) -> Result<(), PushError<ClapTrackCommand>> {
        self.flush();
        self.producer.push(command)
    }

    /// Queues `command` behind any backlog; a newer value for the same parameter or monitor
    /// target replaces the queued one.
    pub(crate) fn send(&mut self, command: ClapTrackCommand) {
        self.flush();
        if let Some(index) = self
            .pending
            .iter()
            .rposition(|queued| clap_coalesces(queued, &command))
        {
            self.pending.remove(index);
        }
        self.pending.push_back(command);
        self.flush();
    }

    pub(crate) fn flush(&mut self) {
        while let Some(command) = self.pending.pop_front() {
            if let Err(PushError::Full(command)) = self.producer.push(command) {
                self.pending.push_front(command);
                break;
            }
        }
    }
}

fn clap_coalesces(previous: &ClapTrackCommand, next: &ClapTrackCommand) -> bool {
    use ClapTrackCommand::*;

    match (previous, next) {
        (
            SetParam {
                track_id: a,
                role: ra,
                param_id: pa,
                ..
            },
            SetParam {
                track_id: b,
                role: rb,
                param_id: pb,
                ..
            },
        ) => a == b && ra == rb && pa == pb,
        (
            SetSidechain {
                track_id: a,
                role: ra,
                ..
            },
            SetSidechain {
                track_id: b,
                role: rb,
                ..
            },
        )
        | (
            SetBypassed {
                track_id: a,
                role: ra,
                ..
            },
            SetBypassed {
                track_id: b,
                role: rb,
                ..
            },
        ) => a == b && ra == rb,
        (SetMonitorTrack { .. }, SetMonitorTrack { .. }) => true,
        (SetMonitorRoute { track_id: a, .. }, SetMonitorRoute { track_id: b, .. }) => a == b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saturated_queue_coalesces_seek_and_preserves_note_off_and_stop() {
        let (producer, mut consumer) = rtrb::RingBuffer::new(1);
        let mut commands = EngineCommands::new(producer);
        commands.send(Command::SetBpm(132.0));
        commands.send(Command::SeekTick {
            tick: 1,
            generation: 1,
        });
        commands.send(Command::SeekTick {
            tick: 2,
            generation: 2,
        });
        commands.send(Command::NoteOff {
            track_id: 1,
            pitch: 64,
        });
        commands.send(Command::StopAndRewind { generation: 3 });
        assert!(matches!(consumer.pop(), Ok(Command::SetBpm(132.0))));
        commands.flush();
        assert!(matches!(
            consumer.pop(),
            Ok(Command::SeekTick {
                tick: 2,
                generation: 2
            })
        ));
        commands.flush();
        assert!(matches!(
            consumer.pop(),
            Ok(Command::NoteOff { pitch: 64, .. })
        ));
        commands.flush();
        assert!(matches!(
            consumer.pop(),
            Ok(Command::StopAndRewind { generation: 3 })
        ));
    }

    #[test]
    fn midi_commands_coalesce_per_track_and_consumed_mask_globally() {
        let mask = [[0_u64; 2]; 16];
        assert!(coalesces(
            &Command::SetTrackMidiInput {
                track_id: 7,
                port_mask: 0b01,
                channel: None,
            },
            &Command::SetTrackMidiInput {
                track_id: 7,
                port_mask: 0b11,
                channel: Some(3),
            },
        ));
        assert!(!coalesces(
            &Command::SetTrackMidiInput {
                track_id: 7,
                port_mask: 0b01,
                channel: None,
            },
            &Command::SetTrackMidiInput {
                track_id: 8,
                port_mask: 0b11,
                channel: None,
            },
        ));
        assert!(coalesces(
            &Command::SetTrackMidiOutput {
                track_id: 7,
                port_index: None,
                channel: 0,
            },
            &Command::SetTrackMidiOutput {
                track_id: 7,
                port_index: Some(2),
                channel: 1,
            },
        ));
        assert!(coalesces(
            &Command::SetTrackMidiArmed {
                track_id: 7,
                armed: false,
            },
            &Command::SetTrackMidiArmed {
                track_id: 7,
                armed: true,
            },
        ));
        assert!(coalesces(
            &Command::SetConsumedMidiCcs {
                mask_by_channel: Box::new(mask),
            },
            &Command::SetConsumedMidiCcs {
                mask_by_channel: Box::new(mask),
            },
        ));
        assert!(!coalesces(
            &Command::SetTrackMidiArmed {
                track_id: 7,
                armed: true,
            },
            &Command::SetConsumedMidiCcs {
                mask_by_channel: Box::new(mask),
            },
        ));
    }

    #[test]
    fn alternating_edits_coalesce_across_the_backlog_and_stay_bounded() {
        let (producer, _consumer) = rtrb::RingBuffer::new(1);
        let mut commands = EngineCommands::new(producer);
        commands.send(Command::SetPlaying(true)); // fills the ring
        for i in 0..1_000 {
            commands.send(Command::SetTrackVolume {
                track_id: 1,
                volume: i as f32 / 1_000.0,
            });
            commands.send(Command::SetTrackPan {
                track_id: 1,
                pan: 0.0,
            });
        }
        assert_eq!(commands.pending_len(), 2, "one volume + one pan");
        assert!(!commands.take_overflowed());
        for i in 0..(MAX_PENDING_COMMANDS as u64 + 10) {
            commands.send(Command::SeekTick {
                tick: i,
                generation: i,
            });
            commands.send(Command::SetTrackMute {
                track_id: 1,
                muted: true,
            });
            commands.send(Command::NoteOn {
                track_id: 1,
                pitch: 60,
                velocity: 1,
            });
        }
        assert!(commands.pending_len() <= MAX_PENDING_COMMANDS);
        assert!(commands.take_overflowed());
        let (queued, dropped) = commands.queue_stats();
        assert_eq!(queued, commands.pending_len() + 1);
        assert!(dropped >= MAX_PENDING_COMMANDS as u64);
        assert!(!commands.take_overflowed());
        assert_eq!(commands.queue_stats().1, dropped);
    }

    #[test]
    fn full_clap_ring_keeps_the_latest_parameter_value() {
        let (producer, mut consumer) = rtrb::RingBuffer::new(1);
        let mut commands = ClapCommands::new(producer);
        let role = daw_engine::clap_host::ClapPluginRole::Instrument;
        for value in [0.1, 0.2, 0.3] {
            commands.send(ClapTrackCommand::SetParam {
                track_id: 1,
                role,
                param_id: 4,
                value,
            });
        }
        assert!(
            matches!(consumer.pop(), Ok(ClapTrackCommand::SetParam { value, .. }) if value == 0.1)
        );
        commands.flush();
        assert!(
            matches!(consumer.pop(), Ok(ClapTrackCommand::SetParam { value, .. }) if value == 0.3)
        );
        commands.flush();
        assert!(consumer.pop().is_err());
    }

    #[test]
    fn keyboard_layout_routes_skip_unchanged_frames_and_resend_after_replacement() {
        let (tx, mut rx) = rtrb::RingBuffer::new(32);
        let mut queue = EngineCommands::new(tx);
        let send = |queue: &mut EngineCommands| {
            queue.send(Command::SetTrackMidiArmed {
                track_id: 1,
                armed: true,
            });
            queue.send(Command::SetTrackMidiInput {
                track_id: 1,
                port_mask: 1,
                channel: None,
            });
            queue.send(Command::SetTrackMidiOutput {
                track_id: 1,
                port_index: Some(1),
                channel: 4,
            });
        };
        send(&mut queue);
        send(&mut queue);
        assert_eq!(rx.slots(), 3);
        queue.send(Command::SetTrackMidiOutput {
            track_id: 1,
            port_index: Some(1),
            channel: 9,
        });
        assert_eq!(rx.slots(), 4);
        queue.send(Command::RemoveTrack { track_id: 1 });
        send(&mut queue);
        assert_eq!(rx.slots(), 8);
        assert!(matches!(
            rx.pop(),
            Ok(Command::SetTrackMidiArmed { armed: true, .. })
        ));
    }
}
