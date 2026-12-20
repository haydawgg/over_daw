//! Detect accompaniment before tracking the two moving lines. Always label
//! individual events by ID, including multiple attacks at the same pitch.
use super::{MidiNote, MidiVoice, voices::Assignment};

const BEAT: u64 = daw_core::PPQ as u64;
const ROLL: u64 = BEAT / 8;

pub(super) fn identical(a: &MidiNote, b: &MidiNote) -> bool {
    a.start_tick == b.start_tick
        && a.pitch == b.pitch
        && a.velocity == b.velocity
        && a.duration_ticks == b.duration_ticks
        && a.channel == b.channel
}

fn similar(a: &MidiNote, b: &MidiNote) -> bool {
    a.channel == b.channel
        && a.velocity.abs_diff(b.velocity) <= 10
        && a.duration_ticks.abs_diff(b.duration_ticks)
            <= (a.duration_ticks.min(b.duration_ticks) / 10).max(ROLL / 2)
}

#[derive(Clone, Copy)]
struct Attack<'a> {
    note: &'a MidiNote,
    // Count other sounding notes, including sustained lines.
    others: usize,
}

fn arpeggio(run: &[Attack<'_>]) -> bool {
    let [a, b, c, d] = run else { return false };
    let step = b.note.start_tick - a.note.start_tick;
    let regular = step <= BEAT / 2 + ROLL / 2
        && run.windows(2).all(|pair| {
            (pair[1].note.start_tick - pair[0].note.start_tick).abs_diff(step) <= step / 6
        });
    // Swing, rests and syncopation can obscure the pulse. Accept an
    // compact figure with a returning pitch class or stacked thirds.
    let pitches = [a, b, c, d].map(|x| x.note.pitch);
    let recurring = pitches
        .iter()
        .enumerate()
        .any(|(i, p)| pitches[..i].iter().any(|q| p % 12 == q % 12));
    let mut sorted = pitches;
    sorted.sort_unstable();
    let stacked_thirds = sorted
        .windows(2)
        .all(|pair| matches!(pair[1] - pair[0], 3 | 4));
    let syncopated = (recurring || stacked_thirds)
        && d.note.start_tick - a.note.start_tick <= 2 * BEAT
        && run
            .windows(2)
            .all(|pair| pair[1].note.start_tick - pair[0].note.start_tick <= BEAT);
    // Look for three distinct pitches and repeated chordal movement in
    // a polyphonic passage. Don't steal a solo run or two-part counterpoint.
    (regular || syncopated)
        && run.iter().any(|x| x.others >= 2)
        && pitches
            .windows(2)
            .filter(|pair| (3..=12).contains(&pair[0].abs_diff(pair[1])))
            .count()
            >= 2
        && pitches
            .windows(3)
            .any(|p| p[0] != p[1] && p[1] != p[2] && p[0] != p[2])
}

fn sustain(held: &mut [u64; 2], n: &MidiNote) {
    let end = n.start_tick.saturating_add(n.duration_ticks);
    if end > held[0] {
        *held = [end.min(held[1]), end.max(held[1])];
    }
}

// Follow broken chords through downbeats where the other hands
// attack too. Keep a short history per articulation, bounded for dense MIDI.
fn broken_chords(
    mut events: &[MidiNote],
    result: &mut Assignment,
    reserved: &mut std::collections::HashSet<u64>,
) {
    let mut runs: Vec<Vec<Attack<'_>>> = Vec::new();
    let mut held = [0; 2];
    while let Some(first) = events.first() {
        let size = events.partition_point(|n| n.start_tick == first.start_tick);
        let (group, rest) = events.split_at(size);
        events = rest;
        let others = size - 1
            + held
                .iter()
                .filter(|&&end| end > first.start_tick.saturating_add(ROLL))
                .count();
        // Identical attacks are interchangeable. Let only one copy
        // continue a broken chord, leaving the others for line tracking.
        for copies in group.chunk_by(identical) {
            let n = &copies[0];
            for copy in copies.iter().take(2) {
                sustain(&mut held, copy);
            }
            if copies.len() >= 3 {
                let (backing, lines) = copies.split_at(copies.len() - 2);
                result.extend(backing.iter().map(|x| (x.id, MidiVoice::Chords)));
                // A nearby roll must not absorb the two remaining copies.
                reserved.extend(lines.iter().map(|x| x.id));
            }
            let last = runs.iter().position(|run| {
                let prev = run.last().unwrap().note;
                similar(prev, n) && n.start_tick - prev.start_tick > ROLL
            });
            let mut run = if let Some(idx) = last {
                runs.remove(idx)
            } else {
                runs.truncate(15);
                Vec::with_capacity(4)
            };
            run.push(Attack { note: n, others });
            if run.len() == 4 {
                if arpeggio(&run) {
                    result.extend(run.iter().map(|x| (x.note.id, MidiVoice::Chords)));
                }
                run.remove(0);
            }
            runs.insert(0, run);
        }
    }
}

pub(super) fn chords(events: &[MidiNote]) -> Assignment {
    let mut result = Assignment::new();
    let mut reserved = std::collections::HashSet::new();
    broken_chords(events, &mut result, &mut reserved);
    let remaining: Vec<_> = events
        .iter()
        .filter(|n| !result.contains_key(&n.id))
        .collect();
    let mut events = remaining.as_slice();
    let mut held = [0; 2];
    while let Some(first) = events.first() {
        let size = events.partition_point(|n| n.start_tick - first.start_tick <= ROLL);
        let (group, rest) = events.split_at(size);
        events = rest;
        if (2..=64).contains(&size) {
            let anchor = group
                .iter()
                .max_by_key(|a| {
                    (
                        group.iter().filter(|b| similar(a, b)).count(),
                        std::cmp::Reverse(a.velocity),
                    )
                })
                .unwrap();
            let mut stack: Vec<_> = group
                .iter()
                .copied()
                .filter(|n| similar(anchor, n))
                .collect();
            stack.sort_by_key(|n| n.pitch);
            // In a uniform block reserve the outer lines. A rolled seventh
            // chord in isolation can keep all four notes.
            let uniform = stack.len() == size;
            // When even the pitches coincide, keep one event per moving
            // line and attribute the remaining copies to accompaniment.
            let unison = size >= 3 && group.iter().all(|n| n.pitch == first.pitch);
            let reserve_outer = uniform
                && !group.iter().any(|n| reserved.contains(&n.id))
                && (unison || size >= 5 || size == 4 && group[3].start_tick == first.start_tick);
            let harmony = if reserve_outer {
                &stack[1..size - 1]
            } else {
                &stack[..]
            };
            // Two similar attacks on their own could be counterpoint. Look
            // for additional voices sounding underneath or striking with them.
            let other = size - harmony.len()
                + held
                    .iter()
                    .filter(|&&end| end > first.start_tick.saturating_add(ROLL))
                    .count();
            if reserve_outer
                || harmony.len() >= 3
                || harmony.len() == 2 && other >= 1 && harmony[0].pitch != harmony[1].pitch
            {
                result.extend(
                    harmony
                        .iter()
                        .filter(|n| !reserved.contains(&n.id))
                        .map(|n| (n.id, MidiVoice::Chords)),
                );
            }
        }
        for n in group.iter().filter(|n| !result.contains_key(&n.id)) {
            sustain(&mut held, n);
        }
    }
    result
}
