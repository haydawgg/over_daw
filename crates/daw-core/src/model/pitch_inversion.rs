//! Polyphonic aftertouch names a key/channel, not a persistent note ID. Assign
//! it from the original voicing, never from a partially inverted chord.

use super::{Clip, MidiControlKind};
use std::collections::HashMap;

/// A count of starts minus releases gives the number of voices owning a key at a
/// tick. Independent sorted lists avoid scanning every note for every event.
#[derive(Default)]
struct Gates {
    starts: Vec<u64>,
    ends: Vec<u64>,
}

impl Gates {
    fn contains(&self, tick: u64) -> bool {
        self.starts.partition_point(|&s| s <= tick) > self.ends.partition_point(|&e| e <= tick)
    }
}

pub(super) fn remap_pressure(
    clip: &mut Clip,
    selected: &[usize],
    track_channel: u8,
    mirror: impl Fn(u8) -> u8,
) {
    if !clip
        .control_events
        .iter()
        .any(|p| matches!(p.kind, MidiControlKind::PolyPressure(_)))
    {
        return;
    }
    let mut selected_indices = vec![false; clip.notes.len()];
    for &i in selected {
        selected_indices[i] = true;
    }
    let mut gates = HashMap::<(u8, u8, bool), Gates>::new();
    for (i, n) in clip.notes.iter().enumerate() {
        let key = (
            n.pitch,
            n.channel.unwrap_or(track_channel),
            selected_indices[i],
        );
        let g = gates.entry(key).or_default();
        g.starts.push(n.start_tick);
        g.ends.push(n.end_tick());
    }
    for g in gates.values_mut() {
        g.starts.sort_unstable();
        g.ends.sort_unstable();
    }
    let mut changed = false;
    for p in &mut clip.control_events {
        let MidiControlKind::PolyPressure(old) = p.kind else {
            continue;
        };
        let ch = p.channel.unwrap_or(track_channel);
        let sounds = |key, selected| {
            gates
                .get(&(key, ch, selected))
                .is_some_and(|g| g.contains(p.tick))
        };
        if !sounds(old, true) || sounds(old, false) {
            continue; // orphan event, or a stationary voice still uses this key
        }
        let new = mirror(old);
        if new != old && !sounds(new, false) {
            p.kind = MidiControlKind::PolyPressure(new);
            changed = true;
        }
    }
    if changed {
        clip.control_events
            .sort_by_key(|p| (p.tick, p.kind.dispatch_order(), p.channel));
    }
}
