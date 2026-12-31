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
    p.link_placement(track, id, copy)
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
        || !target.can_link_phrase()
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
    let mut edits = Vec::new();
    for &n in &target.notes {
        let local = n.start_tick % cycle;
        let pos = hits.partition_point(|&tick| tick < local);
        let nearest = hits[pos.saturating_sub(1)..(pos + 1).min(hits.len())]
            .iter()
            .min_by_key(|&&tick| tick.abs_diff(local))
            .copied()
            .unwrap_or(local);
        let distance = nearest.abs_diff(local);
        // Preserve pickups farther than a sixteenth from the guide.
        if distance > u64::from(PPQ) / 4 {
            continue;
        }
        let amount = (distance * u64::from(g.strength) + 50) / 100;
        let start_tick = if local < nearest {
            n.start_tick.saturating_add(amount)
        } else {
            n.start_tick - amount
        };
        if start_tick != n.start_tick
            && start_tick.saturating_add(n.duration_ticks) <= target.editable_midi_ticks()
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
                    || !c.can_link_phrase()
                    || c.notes.iter().any(|n| n.channel.is_some())
                    || actual != score(prev.chords[i], part == 0, len)
                    || p.phrase_group(track, id).is_some()
                {
                    return Err(
                        "A player bar has custom edits. Lock that bar or detach the parts first.",
                    );
                }
                p.clip_mut(track, id).ok_or("Missing clip.")?.notes.clear();
                id
            } else {
                p.add_clip(track, "Player", at, len)
                    .ok_or("Cannot add a player clip.")?
            };
            next.parts[part].1[i] = id;
            let chord = next.chords[i];
            p.clip_mut(track, id).ok_or("Missing clip.")?.name = chord_name(chord);
            for (pitch, start, duration, velocity) in score(chord, part == 0, len) {
                p.add_note(track, id, pitch, velocity, start, duration)
                    .ok_or("Unable to add notes.")?;
            }
        }
    }
    p.song_lab.harmony = Some(next);
    Ok(())
}
