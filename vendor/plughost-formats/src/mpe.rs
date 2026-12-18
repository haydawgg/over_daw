//! MPE as notes with IDs and note expressions, for a VST3 plugin with note expressions or a CLAP
//! port that takes CLAP notes and not MIDI with MPE, while the application turns MPE on. The notes
//! on a zone's member channels get IDs, and the pitch bend, CC74 and channel pressure of a member
//! channel become note expressions of its notes, of the kinds the plugin maps those gestures to
//! (a VST3 plugin's `INoteExpressionPhysicalUIMapping`, and for CLAP tuning, brightness and
//! pressure); a gesture mapped to no expression goes on as MIDI. A note's bend is its member
//! channel's plus its zone's manager channel's, and a bend, CC74 or pressure that came before a
//! note is the note's from its start.
//! The MPE configuration message (RPN 6) on a manager channel sets its zone, with bend ranges of
//! 48 semitones for the members and 2 for the manager, and RPN 0 sets a range: a member
//! channel's that of every member of its zone. Before any configuration message, the lower zone
//! has the 15 channels after the first.

use plughost_core::{Event, EventData, ExpressionKind, MAX_NOTE_ID, Message, Note, NoteExpression};

pub(crate) const CHANNELS: usize = 16;
const KEYS: usize = 128;
const BEND_CENTER: u16 = 8192;
const MEMBER_RANGE: f64 = 48.0;
const MANAGER_RANGE: f64 = 2.0;
/// The registered parameter numbers of the bend range and of the MPE configuration message.
const BEND_RANGE: (u8, u8) = (0, 0);
const CONFIGURATION: (u8, u8) = (0, 6);
const NO_PARAMETER: (u8, u8) = (127, 127);

/// The expressions the plugin maps a channel's gestures to.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Gestures {
    /// Pitch bend.
    pub x: Option<ExpressionKind>,
    /// CC74.
    pub y: Option<ExpressionKind>,
    /// Channel pressure.
    pub pressure: Option<ExpressionKind>,
}

/// The expressions a CLAP port gets for a channel's gestures.
#[cfg(feature = "clap")]
pub(crate) const CLAP_GESTURES: Gestures = Gestures {
    x: Some(ExpressionKind::Tuning),
    y: Some(ExpressionKind::Brightness),
    pressure: Some(ExpressionKind::Pressure),
};

#[derive(Clone, Copy, Debug, PartialEq)]
struct Zone {
    members: u8,
    member_range: f64,
    manager_range: f64,
}

impl Zone {
    const fn new(members: u8) -> Zone {
        Zone {
            members,
            member_range: MEMBER_RANGE,
            manager_range: MANAGER_RANGE,
        }
    }

    const fn carried(self) -> CarriedZone {
        (self.members, self.member_range, self.manager_range)
    }

    const fn from_carried((members, member_range, manager_range): CarriedZone) -> Zone {
        Zone {
            members,
            member_range,
            manager_range,
        }
    }
}

/// A zone's members, member bend range and manager bend range, as `MpeZones` carries them.
pub(crate) type CarriedZone = (u8, f64, f64);

/// The MPE state of one event bus. Cloning it copies it without allocating.
#[derive(Clone)]
pub(crate) struct Mpe {
    lower: Zone,
    upper: Zone,
    bend: [u16; CHANNELS],
    /// Each channel's last CC74 and channel pressure.
    y: [Option<u8>; CHANNELS],
    pressure: [Option<u8>; CHANNELS],
    /// The registered parameter each channel selected.
    parameter: [(u8, u8); CHANNELS],
    /// The last data entry of each channel's selected parameter.
    entry: [u8; CHANNELS],
    /// The ID of the note on each member channel and key, 0 for none.
    ids: [[u32; KEYS]; CHANNELS],
    next_id: u32,
}

impl Mpe {
    pub fn new() -> Mpe {
        Mpe {
            lower: Zone::new(15),
            upper: Zone::new(0),
            bend: [BEND_CENTER; CHANNELS],
            y: [None; CHANNELS],
            pressure: [None; CHANNELS],
            parameter: [NO_PARAMETER; CHANNELS],
            entry: [0; CHANNELS],
            ids: [[0; KEYS]; CHANNELS],
            next_id: 1,
        }
    }

    /// The lower and upper zones.
    fn zones(&self) -> [CarriedZone; 2] {
        [self.lower.carried(), self.upper.carried()]
    }

    fn set_zones(&mut self, [lower, upper]: [CarriedZone; 2]) {
        self.lower = Zone::from_carried(lower);
        self.upper = Zone::from_carried(upper);
    }

    /// The zone `channel` is a member of, with its manager channel.
    fn member_of(&self, channel: u8) -> Option<(&Zone, u8)> {
        let channel = usize::from(channel);
        let lower = usize::from(self.lower.members);
        let upper = usize::from(self.upper.members);
        if (1..=lower).contains(&channel) {
            Some((&self.lower, 0))
        } else if upper > 0 && (15 - upper..15).contains(&channel) {
            Some((&self.upper, 15))
        } else {
            None
        }
    }

    /// The member channels of the zone `channel` manages.
    fn members_of(&self, channel: u8) -> Option<std::ops::Range<u8>> {
        match channel {
            0 if self.lower.members > 0 => Some(1..1 + self.lower.members),
            15 if self.upper.members > 0 => Some(15 - self.upper.members..15),
            _ => None,
        }
    }

    /// Adds to `out` what `event` becomes, and returns whether it became that; an event it does
    /// not take goes on as it is. `gestures` are each channel's on the event's bus.
    pub fn convert(
        &mut self,
        event: &Event<'_>,
        gestures: &[Gestures; CHANNELS],
        out: &mut Vec<Event<'static>>,
    ) -> bool {
        if !matches!(event.data, EventData::Midi(_)) {
            return false;
        }
        let Some(message) = event.message() else {
            return false;
        };
        let (offset, port) = (event.offset, event.port);
        let at = |data| Event::new(offset, data).on_port(port);
        match message {
            Message::NoteOn {
                channel,
                key,
                velocity,
            } if self.member_of(channel).is_some() => {
                let id = self.next_id;
                self.next_id = if id == MAX_NOTE_ID { 1 } else { id + 1 };
                self.ids[usize::from(channel)][usize::from(key)] = id;
                let note = Note::new(channel, key, f64::from(velocity) / 127.0).with_id(id);
                out.push(at(EventData::NoteOn(note)));
                let index = usize::from(channel);
                let gestures = gestures[index];
                let bend = gestures
                    .x
                    .filter(|&kind| self.bent(channel, kind))
                    .and_then(|kind| Some((kind, self.bend_value(channel, kind)?)));
                let initial = |kind: Option<ExpressionKind>, value: Option<u8>| {
                    Some((kind?, scaled(kind?, f64::from(value?) / 127.0)))
                };
                let y = initial(gestures.y, self.y[index]);
                let pressure = initial(gestures.pressure, self.pressure[index]);
                for (kind, value) in [bend, y, pressure].into_iter().flatten() {
                    let expression = NoteExpression::new(channel, key, kind, value).with_id(id);
                    out.push(at(EventData::Expression(expression)));
                }
                true
            }
            Message::NoteOff {
                channel,
                key,
                velocity,
            } if self.member_of(channel).is_some() => {
                let id = std::mem::take(&mut self.ids[usize::from(channel)][usize::from(key)]);
                let mut note = Note::new(channel, key, f64::from(velocity) / 127.0);
                if id != 0 {
                    note = note.with_id(id);
                }
                out.push(at(EventData::NoteOff(note)));
                true
            }
            Message::PitchBend { channel, value } => {
                // A manager's bend tunes its members' notes; it moves no other expression.
                if let Some(members) = self.members_of(channel) {
                    let tuned = |member: u8| {
                        gestures[usize::from(member)].x == Some(ExpressionKind::Tuning)
                    };
                    if !members.clone().any(tuned) {
                        return false;
                    }
                    self.bend[usize::from(channel)] = value;
                    for member in members.filter(|&member| tuned(member)) {
                        let kind = ExpressionKind::Tuning;
                        self.express(member, kind, |mpe| mpe.bend_value(member, kind), &at, out);
                    }
                    return true;
                }
                let Some(kind) = self.mapped(channel, gestures, |g| g.x) else {
                    return false;
                };
                self.bend[usize::from(channel)] = value;
                self.express(channel, kind, |mpe| mpe.bend_value(channel, kind), &at, out);
                true
            }
            Message::ChannelPressure { channel, pressure } => {
                let Some(kind) = self.mapped(channel, gestures, |g| g.pressure) else {
                    return false;
                };
                self.pressure[usize::from(channel)] = Some(pressure);
                let value = scaled(kind, f64::from(pressure) / 127.0);
                self.express(channel, kind, |_| Some(value), &at, out);
                true
            }
            Message::ControlChange {
                channel,
                controller: 74,
                value,
            } => {
                let Some(kind) = self.mapped(channel, gestures, |g| g.y) else {
                    return false;
                };
                self.y[usize::from(channel)] = Some(value);
                let value = scaled(kind, f64::from(value) / 127.0);
                self.express(channel, kind, |_| Some(value), &at, out);
                true
            }
            Message::ControlChange {
                channel,
                controller,
                value,
            } => {
                self.parameter_change(channel, controller, value);
                false
            }
            _ => false,
        }
    }

    /// The expression a member channel maps a gesture to.
    fn mapped(
        &self,
        channel: u8,
        gestures: &[Gestures; CHANNELS],
        gesture: impl Fn(&Gestures) -> Option<ExpressionKind>,
    ) -> Option<ExpressionKind> {
        self.member_of(channel)?;
        gesture(&gestures[usize::from(channel)])
    }

    /// Adds an expression of `kind` at `value` for each note on `channel` that has an ID.
    fn express(
        &self,
        channel: u8,
        kind: ExpressionKind,
        value: impl Fn(&Mpe) -> Option<f64>,
        at: &impl Fn(EventData<'static>) -> Event<'static>,
        out: &mut Vec<Event<'static>>,
    ) {
        let Some(value) = value(self) else {
            return;
        };
        for (key, &id) in self.ids[usize::from(channel)].iter().enumerate() {
            if id != 0 {
                let expression = NoteExpression::new(channel, key as u8, kind, value).with_id(id);
                out.push(at(EventData::Expression(expression)));
            }
        }
    }

    /// Whether the bend of member `channel` moves `kind` from where it rests: its own, and for
    /// tuning its manager's.
    fn bent(&self, channel: u8, kind: ExpressionKind) -> bool {
        let Some((_, manager)) = self.member_of(channel) else {
            return false;
        };
        self.bend[usize::from(channel)] != BEND_CENTER
            || kind == ExpressionKind::Tuning && self.bend[usize::from(manager)] != BEND_CENTER
    }

    /// The value of `kind` the bend of member `channel` gives: for tuning, the semitones of its
    /// bend and its manager's, and otherwise the member's bend across the range of `kind`.
    fn bend_value(&self, channel: u8, kind: ExpressionKind) -> Option<f64> {
        let (zone, manager) = self.member_of(channel)?;
        let bend = |channel: u8| {
            (f64::from(self.bend[usize::from(channel)]) - f64::from(BEND_CENTER))
                / f64::from(BEND_CENTER)
        };
        Some(match kind {
            ExpressionKind::Tuning => (bend(channel) * zone.member_range
                + bend(manager) * zone.manager_range)
                .clamp(-120.0, 120.0),
            _ => scaled(kind, f64::from(self.bend[usize::from(channel)]) / 16383.0),
        })
    }

    /// Follows the registered parameter a channel selects and sets: the bend ranges and the
    /// zones. Selecting a non-registered parameter leaves no registered one selected.
    fn parameter_change(&mut self, channel: u8, controller: u8, value: u8) {
        let index = usize::from(channel);
        match controller {
            101 => self.parameter[index].0 = value,
            100 => self.parameter[index].1 = value,
            98 | 99 => self.parameter[index] = NO_PARAMETER,
            6 | 38 => {
                let parameter = self.parameter[index];
                if controller == 6 {
                    self.entry[index] = value;
                }
                if parameter == BEND_RANGE {
                    let range = f64::from(self.entry[index])
                        + if controller == 38 {
                            f64::from(value) / 100.0
                        } else {
                            0.0
                        };
                    self.set_range(channel, range);
                } else if parameter == CONFIGURATION && controller == 6 {
                    self.configure(channel, value.min(15));
                }
            }
            _ => {}
        }
    }

    fn set_range(&mut self, channel: u8, range: f64) {
        match channel {
            0 if self.lower.members > 0 => self.lower.manager_range = range,
            15 if self.upper.members > 0 => self.upper.manager_range = range,
            _ => {
                let lower = self.member_of(channel).map(|(_, manager)| manager == 0);
                match lower {
                    Some(true) => self.lower.member_range = range,
                    Some(false) => self.upper.member_range = range,
                    None => {}
                }
            }
        }
    }

    /// Sets the zone `channel` manages to `members` channels; the other zone gives up the
    /// channels they take, and none for a zone turned off. The notes of channels that leave a zone end as MIDI notes do, by key.
    fn configure(&mut self, channel: u8, members: u8) {
        let (zone, other) = match channel {
            0 => (&mut self.lower, &mut self.upper),
            15 => (&mut self.upper, &mut self.lower),
            _ => return,
        };
        *zone = Zone::new(members);
        if members > 0 && members + other.members > 14 {
            other.members = 14u8.saturating_sub(members);
        }
        for channel in 0..CHANNELS as u8 {
            if self.member_of(channel).is_none() {
                self.ids[usize::from(channel)] = [0; KEYS];
            }
        }
    }
}

/// MPE for the event buses of a prepared plugin with note expressions. A block's events change
/// a copy of the state, which becomes the state once the block goes to the plugin.
pub(crate) struct MpeInput {
    on: bool,
    gestures: Vec<[Gestures; CHANNELS]>,
    state: Vec<Mpe>,
    staged: Vec<Mpe>,
    /// Whether `staged` follows the block being staged.
    ready: bool,
}

/// The most events one event becomes: an expression for each note of a zone.
pub(crate) const MAX_EXPANSION: usize = CHANNELS * KEYS;

impl MpeInput {
    /// MPE for event buses with `gestures`, on or off.
    pub fn new(gestures: Vec<[Gestures; CHANNELS]>, on: bool) -> MpeInput {
        let state = vec![Mpe::new(); gestures.len()];
        MpeInput {
            on,
            staged: state.clone(),
            state,
            gestures,
            ready: false,
        }
    }

    /// Maps the gestures anew, as a plugin that changed its note expressions asks; MPE goes on
    /// from where it is.
    #[cfg(feature = "vst3")]
    pub fn set_gestures(&mut self, gestures: Vec<[Gestures; CHANNELS]>) {
        if gestures.len() == self.gestures.len() {
            self.gestures = gestures;
        }
    }

    /// Turns MPE on or off, from the state before any message.
    pub fn set(&mut self, on: bool) {
        self.on = on;
        self.state.fill(Mpe::new());
    }

    /// Starts staging a block.
    pub fn begin(&mut self) {
        self.ready = self.on;
        if self.on {
            self.staged.clone_from_slice(&self.state);
        }
    }

    /// As [`Mpe::convert`] for the staged block, for an event on a bus the plugin has.
    pub fn convert(&mut self, event: &Event<'_>, out: &mut Vec<Event<'static>>) -> bool {
        if !self.on {
            return false;
        }
        match self.staged.get_mut(event.port) {
            Some(mpe) => mpe.convert(event, &self.gestures[event.port], out),
            None => false,
        }
    }

    /// The staged block went to the plugin.
    pub fn commit(&mut self) {
        if std::mem::take(&mut self.ready) {
            std::mem::swap(&mut self.state, &mut self.staged);
        }
    }

    /// The zones of each bus.
    pub fn zones(&self) -> Vec<[CarriedZone; 2]> {
        self.state.iter().map(Mpe::zones).collect()
    }

    /// Sets the zones of the buses `zones` has, as another instance's [`MpeInput::zones`].
    pub fn set_zones(&mut self, zones: &[[CarriedZone; 2]]) {
        for (mpe, &zones) in self.state.iter_mut().zip(zones) {
            mpe.set_zones(zones);
        }
    }

    /// The plugin was reset: its notes ended.
    pub fn end_notes(&mut self) {
        for mpe in &mut self.state {
            mpe.ids = [[0; KEYS]; CHANNELS];
        }
    }
}

/// The value of `kind` at `normalized` across its range.
fn scaled(kind: ExpressionKind, normalized: f64) -> f64 {
    let range = kind.range();
    range.start() + normalized * (range.end() - range.start())
}

#[cfg(test)]
#[path = "mpe_tests.rs"]
mod tests;
