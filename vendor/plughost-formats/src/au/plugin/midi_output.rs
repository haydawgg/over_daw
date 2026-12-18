//! MIDI the unit sends through its `MIDIOutputEventBlock` while it renders, split into messages
//! within the block's budgets, while the unit's bytes are still valid. Past the budgets new notes
//! and other messages are refused, and the releases of the notes and pedals the unit holds keep
//! their room (see [`NoteLedger`]). The unit reaches the
//! collected events without an OS lock. A call waits while another of the unit's calls collects;
//! one made while the host starts or takes the block's events, which happens outside the unit's
//! render, is dropped and answered with `kAudioUnitErr_CannotDoInCurrentContext`.
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use block2::RcBlock;
use objc2_audio_toolbox::{AUAudioUnit, AUEventSampleTime, kAudioUnitErr_CannotDoInCurrentContext};
use objc2_foundation::NSInteger;
use plughost_core::internal::{NoteLedger, midi_length};
use plughost_core::{Event, EventData, Events, MAX_BLOCK_EVENTS, MAX_BLOCK_SYSEX_BYTES};

use super::super::errors::AuError;
use crate::exclusive::Exclusive;

type OutputEvent = dyn Fn(AUEventSampleTime, u8, NSInteger, NonNull<u8>) -> i32;

struct Collected {
    /// Render timestamp and length of the block being rendered.
    start: AUEventSampleTime,
    frames: usize,
    /// The cables prepared for delivery; events on other cables are dropped.
    cables: Vec<u64>,
    /// Per cable, the system exclusive message an earlier call started and has not ended.
    partial: Vec<Partial>,
    /// One block's room, reserved: collecting allocates nothing for the events.
    events: Events,
    /// The notes and pedals the unit holds, which keep room for their releases. It follows what
    /// the unit sent, delivered or not: the unit ends the notes it started in a block that then
    /// failed, and those releases keep their room.
    ledger: NoteLedger,
    /// Messages the blocks' room could not take, since the last call.
    refused: u64,
}

/// What splitting a call's bytes left out: messages with no event form, and system exclusive
/// messages longer than a block's system exclusive bytes, which are dropped.
#[derive(Debug, Default, PartialEq, Eq)]
struct Skipped {
    unconvertible: u64,
    oversized: u64,
}

/// A system exclusive message a call started and a later one may end, in room reserved for one
/// block's system exclusive bytes so that joining it allocates nothing.
#[derive(Default)]
struct Partial {
    open: bool,
    /// A message too long for the block is being skipped to its end.
    dropping: bool,
    bytes: Vec<u8>,
}

impl Partial {
    fn reserved() -> Result<Partial, AuError> {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(MAX_BLOCK_SYSEX_BYTES)
            .map_err(|_| AuError::ProcessingStorage)?;
        Ok(Partial {
            open: false,
            dropping: false,
            bytes,
        })
    }

    fn start(&mut self, status: u8) {
        self.open = true;
        self.bytes.clear();
        self.bytes.push(status);
    }

    fn close(&mut self) {
        self.open = false;
        self.dropping = false;
        self.bytes.clear();
    }
}

impl Collected {
    fn push(&mut self, event: Event<'_>) {
        if !self.ledger.admit(event, &mut self.events, MAX_BLOCK_EVENTS) {
            self.refused += 1;
        }
    }
}

pub(super) struct Output {
    collected: Arc<Exclusive<Collected>>,
    _block: RcBlock<OutputEvent>,
}

impl Output {
    /// Installs the collector as the unit's MIDI output block, before render resources are
    /// allocated. Messages with no MIDI 1.0 event form are counted in `unconvertible`.
    pub fn install(
        unit: &AUAudioUnit,
        cables: Vec<u64>,
        unconvertible: Arc<AtomicU64>,
    ) -> Result<Output, AuError> {
        let events = Events::try_for_block().map_err(|_| AuError::ProcessingStorage)?;
        let partial = cables
            .iter()
            .map(|_| Partial::reserved())
            .collect::<Result<_, _>>()?;
        let collected = Arc::new(Exclusive::new(Collected {
            start: 0,
            frames: 0,
            partial,
            cables,
            events,
            ledger: NoteLedger::new(),
            refused: 0,
        }));
        let sink = Arc::clone(&collected);
        let block = RcBlock::new(
            move |time: AUEventSampleTime, cable: u8, length: NSInteger, bytes: NonNull<u8>| {
                let _audit = plughost_core::audit::callback();
                let Ok(length) = usize::try_from(length) else {
                    return 0;
                };
                // SAFETY: the unit passes `length` readable bytes, valid during this call.
                let bytes = unsafe { std::slice::from_raw_parts(bytes.as_ptr(), length) };
                let Some(mut collected) = sink.claim_as_callback() else {
                    return kAudioUnitErr_CannotDoInCurrentContext;
                };
                let Some(index) = collected
                    .cables
                    .iter()
                    .position(|&prepared| prepared == u64::from(cable))
                else {
                    return 0;
                };
                // Events outside the block, and immediate ones, land on its nearest frame.
                let last = collected.frames.saturating_sub(1);
                let offset = usize::try_from(time.saturating_sub(collected.start))
                    .unwrap_or(0)
                    .min(last);
                let mut partial = std::mem::take(&mut collected.partial[index]);
                let result = split(bytes, &mut partial, |data| {
                    collected.push(Event::new(offset, data).on_port(usize::from(cable)))
                });
                collected.partial[index] = partial;
                if result.unconvertible > 0 {
                    unconvertible.fetch_add(result.unconvertible, Ordering::Relaxed);
                }
                collected.refused += result.oversized;
                0
            },
        );
        // SAFETY: the block lives in the returned Output, which the plugin keeps while the unit can
        // call it.
        unsafe { unit.setMIDIOutputEventBlock(RcBlock::as_ptr(&block)) };
        Ok(Output {
            collected,
            _block: block,
        })
    }

    /// Starts collecting the block rendered at `start` for `frames` samples.
    pub fn begin(&self, start: f64, frames: usize) {
        let mut collected = self.collected.claim_as_host();
        collected.start = start as AUEventSampleTime;
        collected.frames = frames;
        collected.events.clear();
    }

    /// Forgets the system exclusive messages the unit started before it was reset, and the notes
    /// and pedals it held.
    pub fn reset(&self) {
        let mut collected = self.collected.claim_as_host();
        collected.partial.iter_mut().for_each(Partial::close);
        collected.ledger.clear();
    }

    /// Moves the block's events into `into` in offset order, keeping the unit's order at equal
    /// offsets.
    pub fn take(&self, into: &mut Events) {
        let mut collected = self.collected.claim_as_host();
        for event in &collected.events {
            // The events fit one block's budget, which `into` has room for.
            let _ = into.push(event);
        }
        collected.events.clear();
        into.sort_by_offset();
    }

    /// Messages the blocks' room could not take, since the last call.
    pub fn take_refused(&self) -> u64 {
        std::mem::take(&mut self.collected.claim_as_host().refused)
    }
}

/// Splits a MIDI byte stream into the messages `EventData::Midi` carries and complete system
/// exclusive messages, following running status. A system exclusive message the bytes do not end
/// stays open in `sysex` and goes on with the next call's bytes. Real-time messages inside a
/// system exclusive or other message come out as they arrive, so before the message that holds
/// them, when `EventData::Midi` carries them; the others are skipped. A system exclusive message
/// that cannot fit the block's system exclusive budget, including its terminator, is skipped to
/// its end, in this call or a later one, and the messages after it come out. Returns how many
/// messages had no such form (the other system common and real-time messages, or malformed
/// bytes, which end the stream), and how many were too long.
fn split(mut bytes: &[u8], sysex: &mut Partial, mut each: impl FnMut(EventData<'_>)) -> Skipped {
    let mut skipped = Skipped::default();
    let mut running = None;
    while let Some(&first) = bytes.first() {
        if sysex.dropping {
            let data = bytes
                .iter()
                .position(|&byte| byte >= 0x80)
                .unwrap_or(bytes.len());
            bytes = &bytes[data..];
            match bytes.first() {
                Some(0xF7) => {
                    sysex.dropping = false;
                    bytes = &bytes[1..];
                }
                Some(&real_time @ 0xF8..) => {
                    skipped.unconvertible += emit_real_time(real_time, &mut each);
                    bytes = &bytes[1..];
                }
                // Another status byte ends the message, as it does any system exclusive.
                Some(_) => sysex.dropping = false,
                None => {}
            }
            continue;
        }
        if sysex.open {
            let message = &mut sysex.bytes;
            let data = bytes
                .iter()
                .position(|&byte| byte >= 0x80)
                .unwrap_or(bytes.len());
            // Leave room for F7 before copying data, even when a clock follows this chunk.
            if message.len().saturating_add(data) >= MAX_BLOCK_SYSEX_BYTES {
                sysex.close();
                sysex.dropping = true;
                skipped.oversized += 1;
                continue;
            }
            message.extend_from_slice(&bytes[..data]);
            bytes = &bytes[data..];
            match bytes.first() {
                Some(0xF7) => {
                    message.push(0xF7);
                    bytes = &bytes[1..];
                }
                Some(&real_time @ 0xF8..) => {
                    skipped.unconvertible += emit_real_time(real_time, &mut each);
                    bytes = &bytes[1..];
                    continue;
                }
                Some(_) => {
                    sysex.close();
                    skipped.unconvertible += 1;
                    return skipped;
                }
                None => return skipped,
            }
            each(EventData::SysEx(&sysex.bytes));
            sysex.close();
            continue;
        }
        let (status, rest) = match (first, running) {
            (0x80.., _) => (first, &bytes[1..]),
            (_, Some(status)) => (status, bytes),
            _ => {
                skipped.unconvertible += 1;
                return skipped;
            }
        };
        if status == 0xF0 {
            sysex.start(status);
            running = None;
            bytes = rest;
            continue;
        }
        // Channel messages set running status, system common messages cancel it, and real-time
        // messages leave it.
        let follows = match status {
            0x80..=0xEF => Some(status),
            0xF0..=0xF7 => None,
            _ => running,
        };
        let Some(length) = midi_length(status) else {
            skipped.unconvertible += 1;
            let data = match status {
                0xF1 | 0xF3 => 1,
                _ => 0,
            };
            running = follows;
            bytes = rest.get(data..).unwrap_or_default();
            continue;
        };
        let mut message = [status, 0, 0];
        let mut filled = 1;
        bytes = rest;
        while filled < length {
            match bytes.first() {
                Some(&data @ ..0x80) => {
                    message[filled] = data;
                    filled += 1;
                }
                Some(&real_time @ 0xF8..) => {
                    skipped.unconvertible += emit_real_time(real_time, &mut each);
                }
                _ => {
                    skipped.unconvertible += 1;
                    return skipped;
                }
            }
            bytes = &bytes[1..];
        }
        each(EventData::Midi(message));
        running = follows;
    }
    skipped
}

/// Emits a real-time message that may come between any two bytes, even within another message,
/// or returns 1 for one with no event form.
fn emit_real_time(status: u8, each: &mut impl FnMut(EventData<'_>)) -> u64 {
    if midi_length(status).is_some() {
        each(EventData::Midi([status, 0, 0]));
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn messages(bytes: &[u8]) -> (Events, u64) {
        let mut found = Events::new();
        let skipped = split(bytes, &mut Partial::default(), |data| {
            found.push(Event::new(0, data)).unwrap()
        });
        assert_eq!(skipped.oversized, 0);
        (found, skipped.unconvertible)
    }

    #[test]
    fn a_byte_stream_splits_into_channel_system_and_system_exclusive_messages() {
        let (found, skipped) = messages(&[
            0x90, 60, 100, 62, 90,   // note on, then another under running status
            0xF8, // clock, between messages
            64, 80,   // a third note on: real-time messages keep running status
            0xFE, // active sensing, which has no event form
            0xC1, 5, // program change
            0xF0, 1, 2, 3, 0xF7, // system exclusive
            0xF2, 0x01, 0x02, // song position
            0xFA, 0xFB, 0xFC, // start, continue, stop
            0xB0, 7, 99,
        ]);
        assert_eq!(
            found,
            [
                Event::midi(0, [0x90, 60, 100]),
                Event::midi(0, [0x90, 62, 90]),
                Event::midi(0, [0xF8, 0, 0]),
                Event::midi(0, [0x90, 64, 80]),
                Event::midi(0, [0xC1, 5, 0]),
                Event::sysex(0, &[0xF0, 1, 2, 3, 0xF7]),
                Event::midi(0, [0xF2, 0x01, 0x02]),
                Event::midi(0, [0xFA, 0, 0]),
                Event::midi(0, [0xFB, 0, 0]),
                Event::midi(0, [0xFC, 0, 0]),
                Event::midi(0, [0xB0, 7, 99]),
            ]
        );
        assert!(found.iter().all(|event| event.is_valid()));
        assert_eq!(skipped, 1);
    }

    #[test]
    fn system_common_messages_end_running_status() {
        // The data bytes after them have no status left, which ends the stream.
        let (found, skipped) = messages(&[0x90, 60, 1, 0xF2, 0, 0, 62, 1]);
        assert_eq!(
            found,
            [Event::midi(0, [0x90, 60, 1]), Event::midi(0, [0xF2, 0, 0])]
        );
        assert_eq!(skipped, 1);
        // Tune request has no event form.
        let (found, skipped) = messages(&[0x90, 60, 1, 0xF6, 62, 1]);
        assert_eq!(found, [Event::midi(0, [0x90, 60, 1])]);
        assert_eq!(skipped, 2);
    }

    #[test]
    fn malformed_bytes_end_the_stream_as_unconvertible() {
        for bytes in [
            &[0x90, 60][..],           // truncated channel message
            &[60, 100][..],            // data without status
            &[0xF0, 1, 0x90, 60][..],  // system exclusive cut by a status byte
            &[0x90, 60, 0x80, 60][..], // status byte inside the data
            &[0xF2, 0x01][..],         // truncated song position
            &[0xF2, 0x01, 0x90][..],   // status byte inside the song position
        ] {
            let (found, skipped) = messages(bytes);
            assert!(found.is_empty(), "{bytes:?}");
            assert_eq!(skipped, 1, "{bytes:?}");
        }
        let (found, skipped) = messages(&[0xB0, 1, 2, 0xF2]);
        assert_eq!(found, [Event::new(0, EventData::Midi([0xB0, 1, 2]))]);
        assert_eq!(skipped, 1);
    }

    #[test]
    fn real_time_messages_inside_system_exclusive_come_before_it() {
        let (found, skipped) = messages(&[0xF0, 1, 0xF8, 2, 0xFE, 3, 0xFC, 0xF7, 0x80, 60, 0]);
        assert_eq!(
            found,
            [
                Event::midi(0, [0xF8, 0, 0]),
                Event::midi(0, [0xFC, 0, 0]),
                Event::sysex(0, &[0xF0, 1, 2, 3, 0xF7]),
                Event::new(0, EventData::Midi([0x80, 60, 0])),
            ]
        );
        // Active sensing has no event form.
        assert_eq!(skipped, 1);
    }

    #[test]
    fn real_time_messages_inside_other_messages_come_before_them() {
        let (found, skipped) = messages(&[
            0x90, 0x3C, 0xF8, 0x64, // a clock inside a note on
            0xF2, 0xFA, 0x01, 0xFE, 0x02, // start and active sensing inside a song position
            0xC1, 0xFC, 5, // stop inside a program change
            0xB2, 7, 99, 8, 0xFB, 100, // continue inside a controller under running status
        ]);
        assert_eq!(
            found,
            [
                Event::midi(0, [0xF8, 0, 0]),
                Event::midi(0, [0x90, 0x3C, 0x64]),
                Event::midi(0, [0xFA, 0, 0]),
                Event::midi(0, [0xF2, 0x01, 0x02]),
                Event::midi(0, [0xFC, 0, 0]),
                Event::midi(0, [0xC1, 5, 0]),
                Event::midi(0, [0xB2, 7, 99]),
                Event::midi(0, [0xFB, 0, 0]),
                Event::midi(0, [0xB2, 8, 100]),
            ]
        );
        // Active sensing has no event form.
        assert_eq!(skipped, 1);
    }

    #[test]
    fn system_exclusive_split_over_calls_is_joined() {
        let mut sysex = Partial::default();
        let mut found = Events::new();
        for bytes in [
            &[0x90, 60, 1, 0xF0, 1][..],
            &[2, 0xF8][..],
            &[3, 0xF7, 0xC0, 4][..],
        ] {
            split(bytes, &mut sysex, |data| {
                found.push(Event::new(0, data)).unwrap()
            });
        }
        assert_eq!(
            found,
            [
                Event::new(0, EventData::Midi([0x90, 60, 1])),
                Event::midi(0, [0xF8, 0, 0]),
                Event::sysex(0, &[0xF0, 1, 2, 3, 0xF7]),
                Event::new(0, EventData::Midi([0xC0, 4, 0])),
            ]
        );
        assert!(!sysex.open);
    }

    #[test]
    fn system_exclusive_beyond_the_block_budget_is_skipped_and_what_follows_comes_out() {
        let mut sysex = Partial::default();
        let mut found = Events::new();
        let mut push = |data: EventData<'_>| found.push(Event::new(0, data)).unwrap();
        let start = [0xF0, 1];
        let mut rest = vec![2; MAX_BLOCK_SYSEX_BYTES];
        // A clock inside the dropped message, and a note off after it in the same call.
        rest.extend([0xF8, 2, 0xF7, 0x80, 60, 0]);
        assert_eq!(split(&start, &mut sysex, &mut push), Skipped::default());
        assert_eq!(
            split(&rest, &mut sysex, &mut push),
            Skipped {
                unconvertible: 0,
                oversized: 1
            }
        );
        // One that goes on into the next call is skipped there too.
        let long = vec![3; MAX_BLOCK_SYSEX_BYTES];
        split(&[0xF0], &mut sysex, &mut push);
        assert_eq!(split(&long, &mut sysex, &mut push).oversized, 1);
        assert_eq!(
            split(&[4, 0xF7, 0x90, 61, 1], &mut sysex, &mut push),
            Skipped::default()
        );
        assert!(!sysex.open && !sysex.dropping);
        assert_eq!(
            found,
            [
                Event::midi(0, [0xF8, 0, 0]),
                Event::new(0, EventData::Midi([0x80, 60, 0])),
                Event::new(0, EventData::Midi([0x90, 61, 1])),
            ]
        );
    }
}
