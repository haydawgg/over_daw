use std::collections::VecDeque;

use daw_core::Command;
use rtrb::{Producer, PushError};

/// Keeps pending UI commands in order until the audio callback can consume them.
pub(crate) struct EngineCommands {
    producer: Producer<Command>,
    pending: VecDeque<Command>,
}

impl EngineCommands {
    pub(crate) fn new(producer: Producer<Command>) -> Self {
        Self {
            producer,
            pending: VecDeque::new(),
        }
    }

    pub(crate) fn send(&mut self, command: Command) {
        self.flush();
        if self
            .pending
            .back()
            .is_some_and(|last| coalesces(last, &command))
        {
            self.pending.pop_back();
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

fn coalesces(previous: &Command, next: &Command) -> bool {
    use Command::*;

    match (previous, next) {
        (SeekTick { .. }, SeekTick { .. })
        | (SetBpm(_), SetBpm(_))
        | (SwapTempoMap(_), SwapTempoMap(_))
        | (SetLoopRange { .. }, SetLoopRange { .. })
        | (SetMasterVolume(_), SetMasterVolume(_))
        | (SetMasterDelay(_), SetMasterDelay(_))
        | (SetMasterReverb(_), SetMasterReverb(_))
        | (SetMetronome { .. }, SetMetronome { .. })
        | (SwapPreparedSequence(_), SwapPreparedSequence(_))
        | (SwapPreparedAudioClips(_), SwapPreparedAudioClips(_)) => true,
        (SetTrackVolume { track_id: a, .. }, SetTrackVolume { track_id: b, .. })
        | (SetTrackPan { track_id: a, .. }, SetTrackPan { track_id: b, .. })
        | (SetTrackGain { track_id: a, .. }, SetTrackGain { track_id: b, .. })
        | (SetTrackAdsr { track_id: a, .. }, SetTrackAdsr { track_id: b, .. })
        | (SetTrackFilter { track_id: a, .. }, SetTrackFilter { track_id: b, .. }) => a == b,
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
}
