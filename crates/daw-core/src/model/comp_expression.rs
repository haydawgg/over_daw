//! Stateful performance controls at a MIDI take splice. Do not replay
//! arbitrary CCs: RPN/NRPN and trigger controls are messages, not
//! safe-to-repeat expression settings. Explicit, differing bank/program
//! states in takes are handled as ordered setup, not expression curves.

use super::clip::bank_prefix;
use super::*;
use std::collections::{BTreeMap, BTreeSet};

type Key = (u8, u16);
type State = BTreeMap<Key, (u64, MidiControlPoint)>;

pub(super) fn neutral(kind: MidiControlKind) -> Option<i16> {
    match kind {
        MidiControlKind::PitchBend
        | MidiControlKind::ChannelPressure
        | MidiControlKind::PolyPressure(_)
        | MidiControlKind::ControlChange(1 | 64) => Some(0),
        MidiControlKind::ControlChange(11) => Some(127),
        MidiControlKind::ControlChange(74) => Some(64), // MPE slide centre
        _ => None,
    }
}

fn key(p: &MidiControlPoint, default_channel: u8) -> Key {
    (p.channel.unwrap_or(default_channel), p.kind.order_key())
}

fn carry(state: &mut State, at: u64, p: MidiControlPoint, default_channel: u8) {
    if neutral(p.kind).is_some() {
        let entry = state.entry(key(&p, default_channel)).or_insert((at, p));
        if at >= entry.0 {
            *entry = (at, p);
        }
    }
}

/// At a comp seam, a chosen take may need a different explicitly authored
/// instrument patch. Chase only channels for which every take contains a
/// known prior Program Change and all bank selectors used by any take were
/// specified before its PC. Do not guess a receiver's missing initial bank
/// or override a competing bank/program message or another clip's notes
/// sharing the same receiver.
fn carry_bank_at_splice(
    original: &Clip,
    track: &Track,
    from: u64,
    slices: &mut [MidiTake],
    allocate: &mut impl FnMut() -> u64,
) {
    let chan = track.midi_output_channel;
    let channel = |p: &MidiControlPoint| p.channel.unwrap_or(chan);
    let boundary = original.start_tick.saturating_add(from);
    let mut competing = BTreeSet::new();
    for c in track
        .clips
        .iter()
        .filter(|c| c.id != original.id && !c.muted)
    {
        let length = c.loop_materialized_length();
        if length == 0 {
            continue;
        }
        // Program selection is channel-wide. Do not introduce a patch
        // change on a receiver used by another overlapping clip, even if
        // that clip has no explicit bank messages of its own.
        if c.start_tick < original.start_tick.saturating_add(original.length_ticks)
            && c.start_tick.saturating_add(length) > original.start_tick
        {
            let overlap_from = original.start_tick.saturating_sub(c.start_tick);
            let overlap_to = original
                .start_tick
                .saturating_add(original.length_ticks)
                .saturating_sub(c.start_tick)
                .min(length);
            competing.extend(
                c.note_occurrences_in(overlap_from, overlap_to)
                    .map(|(n, _, _)| n.channel.unwrap_or(chan)),
            );
        }
        if c.start_tick > boundary {
            continue;
        }
        let limit = (boundary - c.start_tick).min(length - 1);
        let cycle = if c.looped {
            c.loop_cycle_ticks()
        } else {
            length
        };
        for p in c.control_events.iter().filter(|p| p.kind.is_bank_program()) {
            if p.tick >= cycle || p.tick > limit {
                continue;
            }
            let last = p.tick + ((limit - p.tick) / cycle) * cycle;
            if c.start_tick.saturating_add(last) >= original.start_tick {
                competing.insert(channel(p));
            }
        }
    }
    let histories: Vec<Vec<_>> = original
        .takes
        .iter()
        .map(|take| {
            let mut history = take
                .control_events
                .iter()
                .copied()
                .filter(|p| p.tick < from && p.kind.is_bank_program())
                .collect::<Vec<_>>();
            history.sort_by_key(|p| p.dispatch_key());
            history
        })
        .collect();
    let states: Vec<_> = histories
        .iter()
        .map(|h| bank_prefix(h, &[], chan))
        .collect();
    let Some(first) = states.first() else { return };
    // bool = selected patch differs, requiring the full bank/PC/pending
    // sequence. For a pending-only change, don't unnecessarily replay a PC.
    let mut needed = BTreeMap::new();
    for candidate in first
        .iter()
        .filter(|p| p.kind == MidiControlKind::ProgramChange)
        .map(channel)
        .filter(|ch| !competing.contains(ch))
    {
        let signatures: Vec<Vec<_>> = states
            .iter()
            .map(|state| {
                state
                    .iter()
                    .filter(|p| channel(p) == candidate)
                    .map(|p| (p.kind, p.value))
                    .collect()
            })
            .collect();
        let Some(programs): Option<Vec<usize>> = signatures
            .iter()
            .map(|s| {
                s.iter()
                    .position(|(kind, _)| *kind == MidiControlKind::ProgramChange)
            })
            .collect()
        else {
            continue;
        };
        let required: BTreeSet<_> = signatures
            .iter()
            .flatten()
            .filter_map(|(kind, _)| match kind {
                MidiControlKind::ControlChange(cc @ (0 | 32)) => Some(*cc),
                _ => None,
            })
            .collect();
        if signatures.iter().zip(&programs).any(|(s, &pc)| {
            required.iter().any(|cc| {
                !s[..pc]
                    .iter()
                    .any(|(kind, _)| *kind == MidiControlKind::ControlChange(*cc))
            })
        }) {
            continue;
        }
        if signatures.iter().all(|s| s == &signatures[0]) {
            continue;
        }
        let selected_differs = signatures
            .iter()
            .zip(&programs)
            .any(|(s, &pc)| s[..=pc] != signatures[0][..=programs[0]]);
        needed.insert(candidate, selected_differs);
    }
    for ((history, state), slice) in histories.iter().zip(&states).zip(slices) {
        let mut prefix: Vec<_> = bank_prefix(history, &slice.control_events, chan)
            .into_iter()
            .filter(|p| needed.get(&channel(p)) == Some(&true))
            .collect();
        for (&ch, &selected_differs) in &needed {
            if !selected_differs {
                for kind in [
                    MidiControlKind::ControlChange(0),
                    MidiControlKind::ControlChange(32),
                ] {
                    if let Some(p) = state
                        .iter()
                        .rev()
                        .find(|p| channel(p) == ch && p.kind == kind)
                    {
                        prefix.push(*p);
                    }
                }
            }
        }
        if !prefix.is_empty() {
            for p in &mut prefix {
                p.id = allocate();
                p.tick = 0;
            }
            // Stable bank-family order: selected bank, PC, pending bank,
            // then any authored messages at this very boundary.
            prefix.append(&mut slice.control_events);
            prefix.sort_by_key(|p| p.dispatch_key());
            slice.control_events = prefix;
        }
    }
}

/// For each sliced take at an internal boundary, materialize only the
/// changes needed to hear its performance instead of the outgoing take.
/// Also consider other (including earlier, overlapping or looped) clips
/// on the track, so an unbent take need not mean a *centred* instrument.
pub(super) fn carry_at_splice(
    original: &Clip,
    track: &Track,
    _outgoing: usize,
    from: u64,
    slices: &mut [MidiTake],
    allocate: &mut impl FnMut() -> u64,
) {
    if from == 0 {
        return;
    }
    carry_bank_at_splice(original, track, from, slices, allocate);
    let chan = track.midi_output_channel;
    let boundary = original.start_tick.saturating_add(from);
    let mut common = State::new();
    for c in track
        .clips
        .iter()
        .filter(|c| c.id != original.id && !c.muted && c.start_tick <= boundary)
    {
        // Find the last repeat by division; scanning a long loop one
        // repetition at a time would make an unrelated comp expensive.
        let length = c.loop_materialized_length();
        if length == 0 {
            continue;
        }
        let limit = (boundary - c.start_tick).min(length - 1);
        let cycle = if c.looped {
            c.loop_cycle_ticks()
        } else {
            length
        };
        for &p in &c.control_events {
            if p.tick >= cycle || p.tick > limit {
                continue;
            }
            let last = p.tick + ((limit - p.tick) / cycle) * cycle;
            carry(&mut common, c.start_tick.saturating_add(last), p, chan);
        }
    }
    let state_of = |take: &MidiTake| {
        let mut state = common.clone();
        for &p in take.control_events.iter().filter(|p| p.tick < from) {
            carry(
                &mut state,
                original.start_tick.saturating_add(p.tick),
                p,
                chan,
            );
        }
        state
    };
    // A later take switch can change either side of this seam. Each
    // slice needs a self-contained starting state for every affected key.
    let states: Vec<_> = original.takes.iter().map(state_of).collect();
    let mut defaults = State::new();
    for state in &states {
        defaults.extend(state);
    }
    for (index, slice) in slices.iter_mut().enumerate() {
        let wanted = &states[index];
        let authored = slice
            .control_events
            .iter()
            .filter(|p| p.tick == 0)
            .map(|p| key(p, chan))
            .collect::<std::collections::BTreeSet<_>>();
        for (&k, &(_, fallback)) in &defaults {
            if authored.contains(&k) {
                continue;
            }

            let next = wanted.get(&k).map(|(_, p)| *p);
            let p = next.unwrap_or(fallback);
            let default_value = neutral(p.kind).expect("expression state");
            let value = next.map_or(default_value, |p| p.value);
            if states
                .iter()
                .all(|s| s.get(&k).map_or(default_value, |(_, p)| p.value) == value)
                && value == default_value
            {
                continue;
            }
            // Key pressure belongs to a sounding voice, not a future
            // note that happens to use the same pitch.
            if let MidiControlKind::PolyPressure(pitch) = p.kind
                && !slice.notes.iter().any(|n| {
                    n.start_tick == 0 && n.pitch == pitch && n.channel.unwrap_or(chan) == k.0
                })
            {
                continue;
            }
            slice.control_events.push(MidiControlPoint {
                id: allocate(),
                tick: 0,
                value,
                ..p
            });
        }
        slice.control_events.sort_by_key(|p| p.dispatch_key());
    }
}

/// Materializes active non-neutral stateful controls from before `cut` at
/// tick 0 of a split right-hand clip (or take), so copying/reusing that clip
/// elsewhere preserves sustain, pitch bend, and expression without relying on
/// the original left clip still sitting immediately before it.
pub(super) fn carry_at_split(
    prior_track_clips: Option<&Track>,
    original: &Clip,
    full_controls: &[MidiControlPoint],
    cut: u64,
    notes: &[MidiNote],
    dest_controls: &mut Vec<MidiControlPoint>,
    allocate: &mut impl FnMut() -> u64,
) {
    if cut == 0 {
        return;
    }
    let chan = prior_track_clips.map_or(0, |t| t.midi_output_channel);
    let boundary = original.start_tick.saturating_add(cut);
    let mut state = State::new();
    if let Some(track) = prior_track_clips {
        for c in track
            .clips
            .iter()
            .filter(|c| c.id != original.id && !c.muted && c.start_tick <= boundary)
        {
            let length = c.loop_materialized_length();
            if length == 0 {
                continue;
            }
            let limit = (boundary - c.start_tick).min(length - 1);
            let cycle = if c.looped {
                c.loop_cycle_ticks()
            } else {
                length
            };
            for &p in &c.control_events {
                if p.tick >= cycle || p.tick > limit {
                    continue;
                }
                let last = p.tick + ((limit - p.tick) / cycle) * cycle;
                carry(&mut state, c.start_tick.saturating_add(last), p, chan);
            }
        }
    }
    for &p in full_controls.iter().filter(|p| p.tick < cut) {
        carry(
            &mut state,
            original.start_tick.saturating_add(p.tick),
            p,
            chan,
        );
    }
    if state.is_empty() {
        return;
    }
    let authored = dest_controls
        .iter()
        .filter(|p| p.tick == 0)
        .map(|p| key(p, chan))
        .collect::<std::collections::BTreeSet<_>>();
    let mut added = false;
    for (k, (_, p)) in state {
        if authored.contains(&k) {
            continue;
        }
        let Some(default_value) = neutral(p.kind) else {
            continue;
        };
        if p.value == default_value {
            continue;
        }
        if let MidiControlKind::PolyPressure(pitch) = p.kind
            && !notes
                .iter()
                .any(|n| n.start_tick == 0 && n.pitch == pitch && n.channel.unwrap_or(chan) == k.0)
        {
            continue;
        }
        dest_controls.push(MidiControlPoint {
            id: allocate(),
            tick: 0,
            ..p
        });
        added = true;
    }
    if added {
        dest_controls.sort_by_key(|p| p.dispatch_key());
    }
}
