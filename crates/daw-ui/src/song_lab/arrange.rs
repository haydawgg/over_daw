//! Operations on the trial project. The caller publishes the whole edit or
//! discards it, including IDs allocated before a failed precondition.
use super::*;
use daw_core::{MidiNote, PPQ};
use daw_transcribe::{StemProfile, configure_track_for_role};

pub(super) fn link(p: &mut Project, (track, id): Pair, bar: u64) -> Result<(), &'static str> {
    let src = p.clip(track, id).ok_or("Select a MIDI phrase.")?;
    let at = p.signature_map().bar_tick(bar);
    let len = src.length_ticks;
    let end = at.checked_add(len).ok_or("Outside the timeline.")?;
    let t = p
        .track(track)
        .filter(|t| t.accepts_clips())
        .ok_or("Select an unfrozen instrument.")?;
    if t.clips
        .iter()
        .any(|c| c.start_tick < end && c.start_tick.saturating_add(c.length_ticks) > at)
        || t.audio_clips
            .iter()
            .any(|c| c.start_tick < end && c.end_tick() > at)
    {
        return Err("Choose an empty bar on this track.");
    }
    let copies =
        crate::clipboard::repeat_clips(p, &[(track, SelectedClip::Midi(id))], at, len, 1, false)?;
    let Some(&(row, SelectedClip::Midi(copy))) = copies.first() else {
        return Err("Could not place the clip.");
    };
    if row != track {
        return Err("The source track changed.");
    }
    p.link_phrases(&[id, copy]).map(|_| ())
}

pub(super) fn new_sound(p: &mut Project, role: Role) -> Result<u64, &'static str> {
    let id = p.add_track(role.label()).ok_or("No free track slots.")?;
    let track = p.track_mut(id).ok_or("Missing track.")?;
    configure_track_for_role(track, role, &StemProfile::default(), -18., false);
    Ok(id)
}

pub(super) fn replace_sound(p: &mut Project, id: u64, role: Role) -> Result<(), &'static str> {
    let track = p
        .track_mut(id)
        .filter(|t| t.accepts_clips())
        .ok_or("Select a playable track.")?;
    if track.clap_instrument.is_some() {
        return Err("This track hosts a plug-in. Add a new patch track to preserve its state.");
    }
    let mut preset = track.clone();
    configure_track_for_role(&mut preset, role, &StemProfile::default(), -18., false);
    track.patch = preset.patch;
    track.filter = preset.filter;
    track.clap_instrument = preset.clap_instrument;
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) struct Groove {
    pub guide: Pair,
    pub target: Pair,
    pub kick: bool,
    pub strength: u8,
}

pub(super) fn rhythm(p: &Project, g: Groove) -> Result<Vec<MidiNote>, &'static str> {
    let (t, c) = g.target;
    if g.target == g.guide {
        return Err("Choose a different guide clip.");
    }
    let guide = p.clip(g.guide.0, g.guide.1).ok_or("Choose a MIDI guide.")?;
    let target = p.clip(t, c).ok_or("Select a MIDI part to move.")?;
    if target.pattern.is_some()
        || !p.track(t).is_some_and(|t| t.accepts_clips())
        || !target.is_plain_midi()
    {
        return Err("Select plain, editable MIDI without controllers or takes as the follower.");
    }
    let cycle = guide.editable_midi_ticks();
    if cycle == 0 {
        return Err("Empty guide.");
    }
    let mut hits: Vec<_> = guide
        .notes
        .iter()
        .filter(|n| !g.kick || matches!(n.pitch, 35 | 36))
        .map(|n| n.start_tick)
        .filter(|&s| s < cycle)
        .collect();
    if hits.is_empty() {
        return Err("No matching attacks. Try all notes.");
    }
    hits.sort_unstable();
    let end = target.editable_midi_ticks();
    let tail = if target.looped {
        target.length_ticks % target.loop_cycle_ticks()
    } else {
        0
    };
    let mut edits = Vec::new();
    for &n in &target.notes {
        if n.start_tick >= end {
            continue;
        }
        let local = n.start_tick % cycle;
        let base = n.start_tick - local;
        let pos = hits.partition_point(|&tick| tick < local);
        // Search the repeated guide on the follower's timeline. At either
        // edge of a cycle the nearest kick can be in the adjacent repetition.
        let before = if pos > 0 {
            base.checked_add(hits[pos - 1])
        } else {
            base.checked_sub(cycle)
                .and_then(|b| b.checked_add(hits[hits.len() - 1]))
        };
        let after = if pos < hits.len() {
            base.checked_add(hits[pos])
        } else {
            base.checked_add(cycle).and_then(|b| b.checked_add(hits[0]))
        };
        let Some(nearest) = before
            .into_iter()
            .chain(after)
            .filter(|&t| t < end)
            .min_by_key(|&t| t.abs_diff(n.start_tick))
        else {
            continue;
        };
        let distance = nearest.abs_diff(n.start_tick);
        // Preserve pickups farther than a sixteenth from the guide.
        if distance > u64::from(PPQ) / 4 {
            continue;
        }
        let amount = (distance * u64::from(g.strength) + 50) / 100;
        let start_tick = if n.start_tick < nearest {
            n.start_tick + amount
        } else {
            n.start_tick - amount
        };
        // Do not lose, reveal or shorten a gate in a partial final repeat.
        let heard_tail = |t| tail.saturating_sub(t).min(n.duration_ticks);
        if start_tick != n.start_tick
            && start_tick.saturating_add(n.duration_ticks) <= end
            && heard_tail(start_tick) == heard_tail(n.start_tick)
        {
            edits.push(MidiNote { start_tick, ..n });
        }
    }
    Ok(edits)
}

fn score(chord: (u8, bool), bass: bool, len: u64) -> Vec<(u8, u64, u64, u8)> {
    let (root, minor) = chord;
    if bass {
        vec![
            (36 + root, 0, len * 3 / 8, 94),
            (36 + root, len / 2, len * 3 / 8, 80),
        ]
    } else {
        [0, if minor { 3 } else { 4 }, 7]
            .into_iter()
            .map(|i| (60 + root + i, 0, len * 7 / 8, 70))
            .collect()
    }
}

pub(super) fn print_parts(p: &mut Project, mut next: Harmony) -> Result<(), &'static str> {
    let old = p.song_lab.harmony;
    let meter = p.signature_map();
    for (part, role) in [Role::WarmElectricBass, Role::ElectricPiano]
        .into_iter()
        .enumerate()
    {
        let track = if let Some(h) = old {
            h.parts[part].0
        } else {
            new_sound(p, role)?
        };
        if !p.track(track).is_some_and(|t| t.accepts_clips()) {
            return Err("A player track is missing or frozen. Detach the parts to start again.");
        }
        next.parts[part].0 = track;
        for i in 0..4 {
            let bar = next.first_bar + i as u64;
            let at = meter.bar_tick(bar);
            let len = meter.bar_tick(bar + 1).saturating_sub(at);
            if !(8..=1_000_000).contains(&len) {
                return Err("Unsupported bar length.");
            }
            let chord = next.chords[i];
            let id = if let Some(prev) = old {
                let id = prev.parts[part].1[i];
                next.parts[part].1[i] = id;
                if next.locked[i] || prev.chords[i] == next.chords[i] {
                    continue;
                }
                let c = p
                    .clip(track, id)
                    .ok_or("A player clip was removed. Detach to start again.")?;
                let mut actual: Vec<_> = c
                    .notes
                    .iter()
                    .map(|n| (n.pitch, n.start_tick, n.duration_ticks, n.velocity))
                    .collect();
                actual.sort_unstable();
                if c.start_tick != at
                    || c.length_ticks != len
                    || c.looped
                    || c.pattern.is_some()
                    || !c.is_plain_midi()
                    || c.notes.iter().any(|n| n.channel.is_some())
                    || actual != score(prev.chords[i], part == 0, len)
                    || !p.linked_copies(id).is_empty()
                {
                    return Err(
                        "A player bar has custom edits. Lock that bar or detach the parts first.",
                    );
                }
                let clip = p.clip_mut(track, id).ok_or("Missing clip.")?;
                // A musician may rename either player independently. Only
                // carry the generated chord label forward if it still owns it.
                if clip.name == chord_name(prev.chords[i]) {
                    clip.name = chord_name(chord);
                }
                clip.notes.clear();
                id
            } else {
                p.add_clip(track, chord_name(chord), at, len)
                    .ok_or("Cannot add a player clip.")?
            };
            next.parts[part].1[i] = id;
            for (pitch, start, duration, velocity) in score(chord, part == 0, len) {
                p.add_note(track, id, pitch, velocity, start, duration)
                    .ok_or("Unable to add notes.")?;
            }
        }
    }
    p.song_lab.harmony = Some(next);
    Ok(())
}
