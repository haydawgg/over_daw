//! Reconstructs sequenced controller state without replaying a song prefix.
//!
//! Bank Select (CC0/32) is different from a normal controller: a Program
//! Change latches the pending bank, and later selects do not change that patch.
//! Both the bank selected at the last Program Change and the bank pending at
//! the new playhead must survive seek, loop wrap and track re-chase.

use super::{ControlEvent, MidiControlKind};
use crate::{MAX_COMPILED_CONTROL_EVENTS, MAX_TRACKS};
use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
    ops::Range,
};

/// Control events between ordinary chase checkpoints.
pub const CHASE_CHECKPOINT_EVENTS: usize = 4_096;
const CHANNELS: usize = 16;
const RAW_CHANNELS: usize = CHANNELS + 1;
const BANK_CONTROLLERS: [u8; 2] = [0, 32];
const PROGRAM: usize = BANK_CONTROLLERS.len();
const KINDS: usize = 130;
const MASK_WORDS: usize = (RAW_CHANNELS * KINDS).div_ceil(64);
// At most two selectors latched by a program, the program itself, and
// two newer selectors. Without a program there are only the two selectors.
const BANK_EVENTS_PER_CHANNEL: usize = 5;

fn channel_slot(channel: Option<u8>) -> usize {
    channel.map_or(0, |ch| usize::from(ch.min(15)) + 1)
}

fn bank_kind(kind: MidiControlKind) -> Option<usize> {
    match kind {
        MidiControlKind::ControlChange(0) => Some(0),
        MidiControlKind::ControlChange(32) => Some(1),
        MidiControlKind::ProgramChange => Some(PROGRAM),
        _ => None,
    }
}

fn controller_kind(kind: MidiControlKind) -> Option<usize> {
    match kind {
        MidiControlKind::ControlChange(cc @ 0..=127) => Some(usize::from(cc)),
        MidiControlKind::PitchBend => Some(128),
        MidiControlKind::ChannelPressure => Some(129),
        // Per-key pressure is intentionally not chased; notes start fresh.
        _ => None,
    }
}

/// The value a controller falls back to when nothing sets it any more, as
/// MIDI's Reset All Controllers defines it. `None` for those it leaves alone,
/// such as volume and pan.
fn neutral_value(kind: MidiControlKind) -> Option<i16> {
    match kind {
        MidiControlKind::ControlChange(1 | 64..=69)
        | MidiControlKind::PitchBend
        | MidiControlKind::ChannelPressure => Some(0),
        MidiControlKind::ControlChange(11) => Some(127),
        _ => None,
    }
}

/// Data entry and parameter selection only mean something as an ordered
/// group, and channel mode messages are commands rather than values.
fn stands_alone(kind: MidiControlKind) -> bool {
    !matches!(
        kind,
        MidiControlKind::ControlChange(6 | 38 | 96..=101 | 120..)
    )
}

/// Positions in the original sequence (one-based; zero means absent).
#[derive(Debug, Default, Clone, Copy)]
struct BankState {
    selected: [u32; 2],
    pending: [u32; 2],
    program: u32,
    authored: [bool; 2],
    /// First selector/program at the cursor, i.e. normal playback will send it.
    boundary: [u32; 3],
}

impl BankState {
    fn observe_backwards(&mut self, kind: usize, position: u32, cursor: &Range<usize>) {
        let in_past = position as usize <= cursor.start;
        if !in_past && position as usize <= cursor.end {
            self.boundary[kind] = position;
        }
        if kind == PROGRAM {
            if in_past && self.program == 0 {
                self.program = position;
            }
        } else {
            self.authored[kind] = true;
            if in_past {
                if self.pending[kind] == 0 {
                    self.pending[kind] = position;
                }
                if self.program != 0 && self.selected[kind] == 0 {
                    self.selected[kind] = position;
                }
            }
        }
    }

    fn collect(
        self,
        out: &mut ChaseOutput,
        events: &[ControlEvent],
        before: usize,
        track_id: u64,
        channel: u8,
    ) {
        if self.program != 0 {
            let index = (self.program - 1) as usize;
            out.bank_event(index, events[index]);
        }
        for (i, controller) in BANK_CONTROLLERS.into_iter().enumerate() {
            if !self.authored[i] {
                // The song never touches this selector. Don't replace a
                // device/instrument's own bank setting with an invented one.
                continue;
            }
            let position = if self.program != 0 {
                self.selected[i]
            } else {
                self.pending[i]
            };
            if position == 0 {
                // Don't send a redundant zero when the selector at the cursor
                // will run naturally before any program on this channel.
                let at_edge = self.boundary[i];
                if self.program == 0
                    && at_edge != 0
                    && (self.boundary[PROGRAM] == 0 || at_edge < self.boundary[PROGRAM])
                {
                    continue;
                }
                // Going backward can leave a bank value from later in the
                // song in the receiver. An authored selector's initial MIDI
                // value is 0, even if its first point is after the cursor.
                let at = if self.program == 0 {
                    before
                } else {
                    (self.program - 1) as usize
                };
                out.bank_event(
                    at,
                    ControlEvent {
                        tick: events.get(at).map_or(0, |ev| ev.tick),
                        track_id,
                        channel: Some(channel),
                        kind: MidiControlKind::ControlChange(controller),
                        value: 0,
                    },
                );
            } else {
                out.bank_event((position - 1) as usize, events[(position - 1) as usize]);
            }
            if self.program != 0 && self.pending[i] != 0 && self.pending[i] != position {
                let index = (self.pending[i] - 1) as usize;
                out.bank_event(index, events[index]);
            }
        }
    }
}

#[derive(Debug, Default, Clone)]
struct BankLane {
    /// Raw channels have separate histories until the sink resolves the
    /// track's default. Changing MIDI Out doesn't rebuild the sequence.
    positions: [Vec<u32>; 3],
}

impl BankLane {
    fn latest(&self, kind: usize, before: usize) -> u32 {
        let history = &self.positions[kind];
        let end = history.partition_point(|&pos| pos as usize <= before);
        end.checked_sub(1).map_or(0, |i| history[i])
    }

    fn at_boundary(&self, kind: usize, cursor: &Range<usize>) -> Option<u32> {
        let history = &self.positions[kind];
        let next = history.partition_point(|&pos| pos as usize <= cursor.start);
        history
            .get(next)
            .copied()
            .filter(|&pos| pos as usize <= cursor.end)
    }
}

#[derive(Debug, Default)]
struct ChaseOutput {
    /// Zero-based positions of the latest non-bank controllers.
    indices: Vec<u32>,
    /// Bank events with their source positions, plus missing defaults with
    /// the position of the program they must immediately precede.
    bank: Vec<(usize, ControlEvent)>,
}

impl ChaseOutput {
    fn new(controllers: usize, banks: usize) -> Self {
        Self {
            indices: Vec::with_capacity(controllers),
            bank: Vec::with_capacity(banks),
        }
    }

    fn clear(&mut self) {
        self.indices.clear();
        self.bank.clear();
    }

    fn bank_event(&mut self, position: usize, event: ControlEvent) {
        // Capacity is proven per channel, and also guarded for unchecked
        // legacy sequences: never allocate on the realtime thread.
        if self.bank.len() < self.bank.capacity() {
            self.bank.push((position, event));
        }
    }

    fn sort_bank(&mut self) {
        self.bank.sort_unstable_by_key(|(pos, ev)| {
            // Only synthesized selectors can share an index with a program.
            (*pos, ev.track_id, ev.kind.order_key(), ev.channel)
        });
    }

    fn events<'a>(&'a self, events: &'a [ControlEvent]) -> impl Iterator<Item = ControlEvent> + 'a {
        let mut bank = self.bank.iter().copied().peekable();
        let mut other = self.indices.iter().copied().peekable();
        std::iter::from_fn(move || match (bank.peek(), other.peek()) {
            (Some(&(pos, _)), Some(&index)) if index as usize >= pos => {
                bank.next().map(|(_, ev)| ev)
            }
            (_, Some(_)) => other.next().map(|i| events[i as usize]),
            (Some(_), None) => bank.next().map(|(_, ev)| ev),
            (None, None) => None,
        })
    }
}

/// Checkpoint the latest ordinary controllers. Only a single checkpoint span
/// is walked for a seek. Bank/program histories have binary-searchable indices
/// because a program may need selectors older than that checkpoint.
#[derive(Debug, Default)]
pub struct ControlChaseIndex {
    /// Dense key for ordinary CCs, bend and channel pressure (or SKIP).
    event_keys: Vec<u32>,
    key_count: usize,
    /// `(track, controller, channel slot)` and dense key, sorted.
    lanes: Vec<((u64, usize, usize), u32)>,
    /// Hash of the indexed events, to tell cheaply that none changed.
    fingerprint: u64,
    checkpoints: Vec<u32>,
    latest: Vec<u32>,
    banks: HashMap<u64, [BankLane; RAW_CHANNELS]>,
    out: ChaseOutput,
}

const SKIP: u32 = u32::MAX;

impl Clone for ControlChaseIndex {
    fn clone(&self) -> Self {
        Self {
            event_keys: self.event_keys.clone(),
            key_count: self.key_count,
            lanes: self.lanes.clone(),
            fingerprint: self.fingerprint,
            checkpoints: self.checkpoints.clone(),
            latest: self.latest.clone(),
            banks: self.banks.clone(),
            // Vec::clone would drop the spare realtime scratch capacity.
            out: ChaseOutput::new(self.out.indices.capacity(), self.out.bank.capacity()),
        }
    }
}

impl ControlChaseIndex {
    /// Build from tick-ordered events off the audio thread.
    #[must_use]
    pub fn new(events: &[ControlEvent]) -> Self {
        let mut keys = HashMap::new();
        let mut banks: HashMap<u64, [BankLane; RAW_CHANNELS]> = HashMap::new();
        let event_keys: Vec<u32> = events
            .iter()
            .enumerate()
            .map(|(i, ev)| {
                let channel = channel_slot(ev.channel);
                if let Some(kind) = bank_kind(ev.kind) {
                    banks.entry(ev.track_id).or_default()[channel].positions[kind]
                        .push(i as u32 + 1);
                    return SKIP;
                }
                if let Some(kind) = controller_kind(ev.kind) {
                    let next = keys.len() as u32;
                    *keys.entry((ev.track_id, kind, channel)).or_insert(next)
                } else {
                    SKIP
                }
            })
            .collect();
        let key_count = keys.len();
        let mut lanes: Vec<_> = keys.into_iter().collect();
        lanes.sort_unstable();
        let mut hasher = std::hash::DefaultHasher::new();
        for ev in events {
            (
                ev.tick,
                ev.track_id,
                ev.kind.order_key(),
                ev.value,
                ev.channel,
            )
                .hash(&mut hasher);
        }
        let checkpoint_count = events.len() / CHASE_CHECKPOINT_EVENTS + 1;
        let mut checkpoints = vec![0_u32; checkpoint_count * key_count];
        let mut running = vec![0_u32; key_count];
        for (c, span) in event_keys
            .as_chunks::<CHASE_CHECKPOINT_EVENTS>()
            .0
            .iter()
            .enumerate()
        {
            for (i, &key) in span.iter().enumerate() {
                if key != SKIP {
                    running[key as usize] = (c * CHASE_CHECKPOINT_EVENTS + i) as u32 + 1;
                }
            }
            let start = (c + 1) * key_count;
            checkpoints[start..start + key_count].copy_from_slice(&running);
        }
        let bank_channels = banks
            .values()
            .flatten()
            .filter(|lane| lane.positions.iter().any(|p| !p.is_empty()))
            .count();
        Self {
            event_keys,
            key_count,
            lanes,
            fingerprint: hasher.finish(),
            checkpoints,
            latest: vec![0; key_count],
            banks,
            out: ChaseOutput::new(key_count, bank_channels * BANK_EVENTS_PER_CHANNEL),
        }
    }

    /// Whether the index was built for events of this length.
    #[must_use]
    pub fn covers(&self, events: &[ControlEvent]) -> bool {
        self.event_keys.len() == events.len()
    }

    /// Visits the controls needed before `events[before]`, in event order,
    /// with channel 1 as the default. Real-time safe.
    pub fn visit_latest_before(
        &mut self,
        events: &[ControlEvent],
        before: usize,
        track: Option<u64>,
        visit: impl FnMut(ControlEvent),
    ) {
        self.collect(events, before..before, track, |_| 0);
        self.events(events).for_each(visit);
    }

    /// Prepare the chase, resolving None and an explicit matching channel
    /// to the same receiver. Read the prepared events with [Self::events].
    /// `cursor` covers events at the current sample; normal playback dispatches
    /// them. They can suppress a redundant bank default but are not replayed.
    ///
    /// Allocates nothing: at most one ordinary checkpoint span plus a
    /// few binary searches per bank/program channel, never a prefix scan.
    pub fn collect(
        &mut self,
        events: &[ControlEvent],
        cursor: Range<usize>,
        track: Option<u64>,
        mut default_channel: impl FnMut(u64) -> u8,
    ) {
        self.out.clear();
        let before = cursor.start.min(self.event_keys.len()).min(events.len());
        if self.key_count > 0 {
            self.load_latest(before);
            for &slot in &self.latest {
                if slot != 0 && track.is_none_or(|t| events[slot as usize - 1].track_id == t) {
                    self.out.indices.push(slot - 1);
                }
            }
            self.out.indices.sort_unstable();
        }
        for (&track_id, lanes) in &self.banks {
            if track.is_some_and(|t| t != track_id) {
                continue;
            }
            let default = default_channel(track_id).min(15);
            for channel in 0..CHANNELS as u8 {
                let explicit = &lanes[channel_slot(Some(channel))];
                let implicit = (channel == default).then_some(&lanes[0]);
                let previous = |kind, before| {
                    explicit
                        .latest(kind, before)
                        .max(implicit.map_or(0, |lane| lane.latest(kind, before)))
                };
                let program = previous(PROGRAM, before);
                let pending = [0, 1].map(|i| previous(i, before));
                let selected = [0, 1].map(|i| previous(i, program.saturating_sub(1) as usize));
                let authored = [0, 1].map(|i| {
                    !explicit.positions[i].is_empty()
                        || implicit.is_some_and(|lane| !lane.positions[i].is_empty())
                });
                let boundary = if program == 0 {
                    [0, 1, PROGRAM].map(|i| {
                        explicit
                            .at_boundary(i, &cursor)
                            .into_iter()
                            .chain(implicit.and_then(|lane| lane.at_boundary(i, &cursor)))
                            .min()
                            .unwrap_or(0)
                    })
                } else {
                    [0; 3]
                };
                BankState {
                    program,
                    pending,
                    selected,
                    authored,
                    boundary,
                }
                .collect(&mut self.out, events, before, track_id, channel);
            }
        }
        self.out.sort_bank();
    }

    pub fn events<'a>(
        &'a self,
        events: &'a [ControlEvent],
    ) -> impl Iterator<Item = ControlEvent> + 'a {
        self.out.events(events)
    }

    /// Fills `latest` with each controller's last event before `events[before]`.
    fn load_latest(&mut self, before: usize) {
        let checkpoint = before / CHASE_CHECKPOINT_EVENTS;
        let base = checkpoint * self.key_count;
        self.latest
            .copy_from_slice(&self.checkpoints[base..base + self.key_count]);
        for i in checkpoint * CHASE_CHECKPOINT_EVENTS..before {
            let key = self.event_keys[i];
            if key != SKIP {
                self.latest[key as usize] = i as u32 + 1;
            }
        }
    }

    /// The value in effect on `channel`, where events without a channel play
    /// on `default`. Needs [`Self::load_latest`] first.
    fn heard(
        &self,
        events: &[ControlEvent],
        (track, kind, channel): (u64, usize, u8),
        default: u8,
    ) -> Option<i16> {
        let latest = |slot: usize| {
            self.lanes
                .binary_search_by_key(&(track, kind, slot), |lane| lane.0)
                .map_or(0, |i| self.latest[self.lanes[i].1 as usize])
        };
        let implicit = if channel == default { latest(0) } else { 0 };
        let position = latest(channel_slot(Some(channel))).max(implicit);
        (position != 0).then(|| events[position as usize - 1].value)
    }

    /// The controller of `lanes[index]` if it is set, as `(track, controller,
    /// channel)`, its event and its value. A channel that is addressed both
    /// ways is reported once.
    fn heard_lane(
        &self,
        events: &[ControlEvent],
        index: usize,
        default: u8,
    ) -> Option<((u64, usize, u8), ControlEvent, i16)> {
        let ((track, kind, slot), key) = self.lanes[index];
        let event = *events.get((self.latest[key as usize] as usize).checked_sub(1)?)?;
        let channel = if slot == 0 { default } else { slot as u8 - 1 };
        let explicit = (track, kind, channel_slot(Some(channel)));
        let twice = slot == 0
            && self
                .lanes
                .binary_search_by_key(&explicit, |lane| lane.0)
                .is_ok_and(|i| self.latest[self.lanes[i].1 as usize] != 0);
        if twice || !stands_alone(event.kind) {
            return None;
        }
        let lane = (track, kind, channel);
        Some((lane, event, self.heard(events, lane, default)?))
    }

    /// What a receiver that has followed `old_events[..old_before]` must be
    /// sent to sound like `events[..before]`: controllers that were edited,
    /// and the neutral value of those that are gone. Banks and programs are
    /// left for the next chase. Real-time safe, and free when no controller
    /// changed.
    pub fn visit_changes<S>(
        &mut self,
        (events, before): (&[ControlEvent], usize),
        old: &mut Self,
        (old_events, old_before): (&[ControlEvent], usize),
        sink: &mut S,
        default_channel: impl Fn(&S, u64) -> u8,
        mut visit: impl FnMut(&mut S, ControlEvent),
    ) {
        if self.fingerprint == old.fingerprint
            || !self.covers(events)
            || !old.covers(old_events)
            || before > events.len()
            || old_before > old_events.len()
        {
            return;
        }
        self.load_latest(before);
        old.load_latest(old_before);
        let (new, old) = (&*self, &*old);
        for (state, state_events, other, other_events, gone) in [
            (old, old_events, new, events, true),
            (new, events, old, old_events, false),
        ] {
            for index in 0..state.lanes.len() {
                let track = state.lanes[index].0.0;
                let default = default_channel(sink, track).min(15);
                let Some((lane, event, value)) = state.heard_lane(state_events, index, default)
                else {
                    continue;
                };
                let there = other.heard(other_events, lane, default);
                let send = if gone {
                    match there {
                        Some(_) => None,
                        None => neutral_value(event.kind).filter(|&neutral| neutral != value),
                    }
                } else {
                    (there != Some(value)).then_some(value)
                };
                if let Some(value) = send {
                    visit(sink, ControlEvent { value, ..event });
                }
            }
        }
    }
}

#[derive(Debug)]
struct LegacyTrack {
    id: u64,
    default_channel: u8,
    ordinary: [u64; MASK_WORDS],
    banks: [BankState; CHANNELS],
}

/// Scratch for the old raw sequence swap, which arrives without prebuilt
/// checkpoints. Uses one allocation-free reverse pass on bounded input.
pub struct LegacyControlChase {
    tracks: Vec<LegacyTrack>,
    out: ChaseOutput,
}

impl Default for LegacyControlChase {
    fn default() -> Self {
        Self {
            tracks: Vec::with_capacity(MAX_TRACKS),
            out: ChaseOutput::new(
                MAX_COMPILED_CONTROL_EVENTS.min(MAX_TRACKS * KINDS * RAW_CHANNELS),
                MAX_TRACKS * CHANNELS * BANK_EVENTS_PER_CHANNEL,
            ),
        }
    }
}

impl LegacyControlChase {
    pub fn collect(
        &mut self,
        events: &[ControlEvent],
        cursor: Range<usize>,
        track: Option<u64>,
        mut default_channel: impl FnMut(u64) -> u8,
    ) {
        self.tracks.clear();
        self.out.clear();
        let before = cursor.start.min(events.len());
        for (i, ev) in events.iter().enumerate().rev() {
            if track.is_some_and(|t| t != ev.track_id) {
                continue;
            }
            let bank = bank_kind(ev.kind);
            // Looking beyond the target is only for deciding whether a
            // selector belongs to this song. Never replay a future value.
            let relevant_future =
                matches!(bank, Some(0 | 1)) || bank == Some(PROGRAM) && i < cursor.end;
            if i >= before && !relevant_future {
                continue;
            }
            let Some(slot) = self
                .tracks
                .iter()
                .position(|t| t.id == ev.track_id)
                .or_else(|| {
                    if self.tracks.len() == MAX_TRACKS {
                        return None;
                    }
                    let slot = self.tracks.len();
                    self.tracks.push(LegacyTrack {
                        id: ev.track_id,
                        default_channel: default_channel(ev.track_id).min(15),
                        ordinary: [0; MASK_WORDS],
                        banks: [BankState::default(); CHANNELS],
                    });
                    Some(slot)
                })
            else {
                continue;
            };
            let state = &mut self.tracks[slot];
            if let Some(kind) = bank {
                let channel = ev.channel.unwrap_or(state.default_channel).min(15);
                state.banks[usize::from(channel)].observe_backwards(kind, i as u32 + 1, &cursor);
            } else if let Some(kind) = controller_kind(ev.kind) {
                let key = channel_slot(ev.channel) * KINDS + kind;
                let bit = 1 << (key % 64);
                let word = &mut state.ordinary[key / 64];
                if *word & bit == 0 {
                    *word |= bit;
                    if self.out.indices.len() < self.out.indices.capacity() {
                        self.out.indices.push(i as u32);
                    }
                }
            }
        }
        self.out.indices.reverse();
        for t in &self.tracks {
            for (channel, state) in t.banks.iter().enumerate() {
                state.collect(&mut self.out, events, before, t.id, channel as u8);
            }
        }
        self.out.sort_bank();
    }

    pub fn events<'a>(
        &'a self,
        events: &'a [ControlEvent],
    ) -> impl Iterator<Item = ControlEvent> + 'a {
        self.out.events(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloned_chase_index_keeps_scratch_capacity() {
        let events: Vec<ControlEvent> = (0..32_u64)
            .map(|i| ControlEvent {
                channel: None,
                tick: i,
                track_id: 1,
                kind: MidiControlKind::ControlChange((i % 4) as u8),
                value: i as i16,
            })
            .collect();
        let index = ControlChaseIndex::new(&events);
        let clone = index.clone();
        assert!(clone.out.indices.capacity() >= index.out.indices.capacity());
        assert!(clone.out.bank.capacity() >= index.out.bank.capacity());
    }
}

#[cfg(test)]
mod change_tests {
    use super::*;

    const PEDAL: MidiControlKind = MidiControlKind::ControlChange(64);

    fn at(tick: u64, channel: Option<u8>, value: i16) -> ControlEvent {
        ControlEvent {
            tick,
            track_id: 7,
            kind: PEDAL,
            value,
            channel,
        }
    }

    /// What an edit from `old` to `new` sends with every event in the past,
    /// for a track that plays on channel 3 (index 2).
    fn changes(old: &[ControlEvent], new: &[ControlEvent]) -> Vec<(Option<u8>, i16)> {
        let mut sent = Vec::new();
        ControlChaseIndex::new(new).visit_changes(
            (new, new.len()),
            &mut ControlChaseIndex::new(old),
            (old, old.len()),
            &mut sent,
            |_, _| 2,
            |sent, event| sent.push((event.channel, event.value)),
        );
        sent
    }

    #[test]
    fn an_implicit_and_an_explicit_channel_are_one_receiver() {
        let implicit = [at(0, None, 127)];
        let explicit = [at(0, Some(2), 127)];
        assert!(changes(&implicit, &explicit).is_empty());
        assert!(changes(&explicit, &implicit).is_empty());
        // Both addressings held the pedal: it is released once.
        let both = [at(0, None, 90), at(1, Some(2), 127)];
        assert_eq!(changes(&both, &[]), [(Some(2), 0)]);
        // The later of the two wins.
        assert_eq!(
            changes(&both, &[at(0, Some(2), 127), at(1, None, 0)]),
            [(Some(2), 0)]
        );
    }

    #[test]
    fn channels_are_released_separately() {
        let two = [at(0, Some(4), 127), at(0, Some(5), 127)];
        assert_eq!(changes(&two, &two[..1]), [(Some(5), 0)]);
    }
}
