//! The notes and pedals one stream of events holds: what a slot received or sent, or what reached
//! the application. Counts are kept per port, channel and key, so a key pressed twice ends twice,
//! and a note is told by its key: the releases the ledger sends name no note ID. The tables have a
//! fixed size, reserved when the ledger is made, so following and admitting events never
//! allocates.

use super::{Event, EventData, Events, MAX_BLOCK_EVENTS, Message, Note};
use crate::MAX_EVENT_PORTS;

const CHANNELS: usize = 16;
const KEYS: usize = 128;
const SUSTAIN: u8 = 64;
const SOSTENUTO: u8 = 66;
const ALL_SOUND_OFF: u8 = 120;
const ALL_NOTES_OFF: u8 = 123;
/// The pedals a ledger follows, by bit: sustain and sostenuto.
const PEDALS: [u8; 2] = [SUSTAIN, SOSTENUTO];

/// What an event does to the notes and pedals a ledger holds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Starts a note or presses a pedal, which the ledger then owes a release for.
    Start,
    /// Ends notes or releases a pedal the ledger holds.
    Release,
    /// Anything else, a note off or pedal release the ledger does not hold included.
    Other,
}

/// How a held note started, which is how its release goes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    /// A MIDI 1.0 note on; a MIDI note off ends it.
    Midi,
    /// A note event; a note off without an ID ends it.
    Note,
}

/// The notes and pedals held on one port.
struct Port {
    port: usize,
    /// Held MIDI notes, then held note events, per channel and key.
    counts: Box<[u8]>,
    /// Per channel, a bit per pedal in [`PEDALS`].
    pedals: [u8; CHANNELS],
    /// Held notes per channel, of either form.
    channel_notes: [u16; CHANNELS],
}

impl Port {
    fn new() -> Port {
        Port {
            port: usize::MAX,
            counts: vec![0; 2 * CHANNELS * KEYS].into_boxed_slice(),
            pedals: [0; CHANNELS],
            channel_notes: [0; CHANNELS],
        }
    }

    fn count(&mut self, form: Form, channel: u8, key: u8) -> &mut u8 {
        let table = match form {
            Form::Midi => 0,
            Form::Note => CHANNELS * KEYS,
        };
        &mut self.counts[table + usize::from(channel) * KEYS + usize::from(key)]
    }
}

/// The notes and pedals one stream of events holds: note ons not yet ended, and sustain
/// (controller 64) and sostenuto (controller 66) pressed and not released. A note off ends one
/// note on its port, channel and key; all notes off and all sound off (controllers 123 and 120) end
/// every note on their channel.
///
/// A ledger also admits events into a block's room so that what it holds can always be released:
/// it keeps a place for each release it owes, and once the room left is that, it refuses new notes
/// and other events while it still admits the releases of what it holds, in place.
///
/// It follows up to [`MAX_EVENT_PORTS`] ports; events on further ports pass as other events.
pub struct NoteLedger {
    ports: Vec<Port>,
    used: usize,
    /// Releases owed: held notes and pressed pedals.
    owed: usize,
}

impl std::fmt::Debug for NoteLedger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NoteLedger")
            .field("used", &self.used)
            .field("owed", &self.owed)
            .finish_non_exhaustive()
    }
}

impl Default for NoteLedger {
    fn default() -> Self {
        NoteLedger::new()
    }
}

impl NoteLedger {
    /// An empty ledger, with its tables reserved.
    #[must_use]
    pub fn new() -> NoteLedger {
        NoteLedger {
            ports: (0..MAX_EVENT_PORTS).map(|_| Port::new()).collect(),
            used: 0,
            owed: 0,
        }
    }

    /// How many releases the ledger owes: one for each held note and each pressed pedal.
    #[must_use]
    pub fn owed(&self) -> usize {
        self.owed
    }

    /// Whether the ledger holds no note and no pedal.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.owed == 0
    }

    /// Forgets every note and pedal, as after a reset ended them.
    pub fn clear(&mut self) {
        for port in &mut self.ports[..self.used] {
            port.counts.fill(0);
            port.pedals = [0; CHANNELS];
            port.channel_notes = [0; CHANNELS];
            port.port = usize::MAX;
        }
        self.used = 0;
        self.owed = 0;
    }

    /// Follows `event`, which went out.
    pub fn record(&mut self, event: &Event<'_>) {
        self.apply(event);
    }

    /// Follows every event of `events`, which went out.
    pub fn record_all(&mut self, events: &Events) {
        for event in events {
            self.apply(&event);
        }
    }

    /// Pushes `event` into `into` and follows it, unless `into` would then have no place left for
    /// the releases the ledger owes among its first `limit` events. A note on or a pressed pedal
    /// needs a place for its own release too. A release of something the ledger holds always has
    /// its place. Returns whether it pushed the event; one beyond the room `into` reserved is
    /// refused alike.
    pub fn admit(&mut self, event: Event<'_>, into: &mut Events, limit: usize) -> bool {
        let needed = match self.kind(&event) {
            Kind::Release => 1,
            Kind::Start => self.owed + 2,
            Kind::Other => self.owed + 1,
        };
        if limit.saturating_sub(into.len()) < needed || !into.push_within_capacity(event) {
            return false;
        }
        self.apply(&event);
        true
    }

    /// Pushes into `into`, at `offset`, a release for each note and pedal the ledger holds, a
    /// note off for each time a key was pressed, and keeps them. Returns how many releases found
    /// no room in `into`.
    pub fn releases(&self, offset: usize, into: &mut Events) -> u64 {
        let mut lost = 0;
        let mut push = |event: Event<'_>| {
            if !into.push_within_capacity(event) {
                lost += 1;
            }
        };
        for port in &self.ports[..self.used] {
            for channel in 0..CHANNELS as u8 {
                if port.channel_notes[usize::from(channel)] > 0 {
                    for (table, form) in [Form::Midi, Form::Note].into_iter().enumerate() {
                        for key in 0..KEYS as u8 {
                            let index = table * CHANNELS * KEYS
                                + usize::from(channel) * KEYS
                                + usize::from(key);
                            for _ in 0..port.counts[index] {
                                let data = match form {
                                    Form::Midi => EventData::Midi([0x80 | channel, key, 0]),
                                    Form::Note => EventData::NoteOff(Note::new(channel, key, 0.0)),
                                };
                                push(Event::new(offset, data).on_port(port.port));
                            }
                        }
                    }
                }
                for (bit, controller) in PEDALS.into_iter().enumerate() {
                    if port.pedals[usize::from(channel)] & (1 << bit) != 0 {
                        let data = EventData::Midi([0xB0 | channel, controller, 0]);
                        push(Event::new(offset, data).on_port(port.port));
                    }
                }
            }
        }
        lost
    }

    /// Takes over what `other` holds on top of what this ledger holds, and empties `other`. A
    /// key's presses beyond 255 are not kept, and ports beyond [`MAX_EVENT_PORTS`] neither.
    pub fn absorb(&mut self, other: &mut NoteLedger) {
        for from in &other.ports[..other.used] {
            let index = match self.port(from.port) {
                Some(index) => index,
                None if self.used < self.ports.len() => {
                    self.ports[self.used].port = from.port;
                    self.used += 1;
                    self.used - 1
                }
                None => continue,
            };
            let into = &mut self.ports[index];
            for (index, &count) in from.counts.iter().enumerate() {
                let added = count.min(u8::MAX - into.counts[index]);
                into.counts[index] += added;
                into.channel_notes[index % (CHANNELS * KEYS) / KEYS] += u16::from(added);
                self.owed += usize::from(added);
            }
            for (channel, &pedals) in from.pedals.iter().enumerate() {
                let added = pedals & !into.pedals[channel];
                into.pedals[channel] |= added;
                self.owed += added.count_ones() as usize;
            }
        }
        other.clear();
    }

    fn port(&self, port: usize) -> Option<usize> {
        self.ports[..self.used]
            .iter()
            .position(|held| held.port == port)
    }

    fn kind(&self, event: &Event<'_>) -> Kind {
        let held = self.port(event.port).map(|index| &self.ports[index]);
        let pressed = |channel: u8, bit: u8| {
            held.is_some_and(|port| port.pedals[usize::from(channel)] & bit != 0)
        };
        match change(event) {
            Some(Change::On { .. }) => Kind::Start,
            Some(Change::Press { channel, bit }) if !pressed(channel, bit) => Kind::Start,
            Some(Change::Off { channel, key, .. }) => {
                let index = usize::from(channel) * KEYS + usize::from(key);
                let holds = held.is_some_and(|port| {
                    port.counts[index] > 0 || port.counts[CHANNELS * KEYS + index] > 0
                });
                if holds { Kind::Release } else { Kind::Other }
            }
            Some(Change::Lift { channel, bit }) if pressed(channel, bit) => Kind::Release,
            Some(Change::AllOff { channel })
                if held.is_some_and(|port| port.channel_notes[usize::from(channel)] > 0) =>
            {
                Kind::Release
            }
            _ => Kind::Other,
        }
    }

    fn apply(&mut self, event: &Event<'_>) {
        let Some(change) = change(event) else {
            return;
        };
        let index = match self.port(event.port) {
            Some(index) => index,
            None => {
                // Only a start makes a port held.
                if !matches!(change, Change::On { .. } | Change::Press { .. })
                    || self.used == self.ports.len()
                {
                    return;
                }
                self.ports[self.used].port = event.port;
                self.used += 1;
                self.used - 1
            }
        };
        let port = &mut self.ports[index];
        match change {
            Change::On { form, channel, key } => {
                let count = port.count(form, channel, key);
                if *count < u8::MAX {
                    *count += 1;
                    port.channel_notes[usize::from(channel)] += 1;
                    self.owed += 1;
                }
            }
            Change::Off { form, channel, key } => {
                let other = match form {
                    Form::Midi => Form::Note,
                    Form::Note => Form::Midi,
                };
                for form in [form, other] {
                    let count = port.count(form, channel, key);
                    if *count > 0 {
                        *count -= 1;
                        port.channel_notes[usize::from(channel)] -= 1;
                        self.owed -= 1;
                        break;
                    }
                }
            }
            Change::Press { channel, bit } => {
                let pedals = &mut port.pedals[usize::from(channel)];
                if *pedals & bit == 0 {
                    *pedals |= bit;
                    self.owed += 1;
                }
            }
            Change::Lift { channel, bit } => {
                let pedals = &mut port.pedals[usize::from(channel)];
                if *pedals & bit != 0 {
                    *pedals &= !bit;
                    self.owed -= 1;
                }
            }
            Change::AllOff { channel } => {
                let notes = std::mem::take(&mut port.channel_notes[usize::from(channel)]);
                if notes > 0 {
                    for table in [0, CHANNELS * KEYS] {
                        let start = table + usize::from(channel) * KEYS;
                        port.counts[start..start + KEYS].fill(0);
                    }
                    self.owed -= usize::from(notes);
                }
            }
        }
    }
}

/// What an event changes of the notes and pedals on its port.
#[derive(Clone, Copy)]
enum Change {
    On {
        form: Form,
        channel: u8,
        key: u8,
    },
    Off {
        form: Form,
        channel: u8,
        key: u8,
    },
    /// A pedal pressed, by its bit.
    Press {
        channel: u8,
        bit: u8,
    },
    /// A pedal released, by its bit.
    Lift {
        channel: u8,
        bit: u8,
    },
    AllOff {
        channel: u8,
    },
}

fn change(event: &Event<'_>) -> Option<Change> {
    match event.data {
        EventData::NoteOn(note) => valid(note.channel, note.key).then_some(Change::On {
            form: Form::Note,
            channel: note.channel,
            key: note.key,
        }),
        EventData::NoteOff(note) | EventData::Choke(note) => valid(note.channel, note.key)
            .then_some(Change::Off {
                form: Form::Note,
                channel: note.channel,
                key: note.key,
            }),
        EventData::Midi(_) => match event.message()? {
            Message::NoteOn { channel, key, .. } => Some(Change::On {
                form: Form::Midi,
                channel,
                key,
            }),
            Message::NoteOff { channel, key, .. } => Some(Change::Off {
                form: Form::Midi,
                channel,
                key,
            }),
            Message::ControlChange {
                channel,
                controller: ALL_SOUND_OFF | ALL_NOTES_OFF,
                ..
            } => Some(Change::AllOff { channel }),
            Message::ControlChange {
                channel,
                controller,
                value,
            } => {
                let bit = 1 << PEDALS.iter().position(|&pedal| pedal == controller)?;
                Some(if value >= 64 {
                    Change::Press { channel, bit }
                } else {
                    Change::Lift { channel, bit }
                })
            }
            _ => None,
        },
        _ => None,
    }
}

fn valid(channel: u8, key: u8) -> bool {
    usize::from(channel) < CHANNELS && usize::from(key) < KEYS
}

/// Room for a block's events and for as many releases again: what a slot sends on, its own events
/// after the releases of what it held.
#[must_use]
pub fn sent_events() -> Events {
    Events::with_room(2 * MAX_BLOCK_EVENTS, super::MAX_BLOCK_SYSEX_BYTES)
}

#[cfg(test)]
mod tests;
