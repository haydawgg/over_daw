//! Stateful performance controls at a MIDI take splice. Do not replay
//! arbitrary CCs: bank/program changes, RPN/NRPN and trigger controls are
//! messages, not safe-to-repeat expression settings.

use super::*;
use std::collections::BTreeMap;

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
        slice
            .control_events
            .sort_by_key(|p| (p.tick, p.kind.dispatch_order(), p.channel));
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
        dest_controls.sort_by_key(|p| (p.tick, p.kind.dispatch_order(), p.channel));
    }
}
