//! Musical evidence only. Nothing here can authorize or veto a preview.
use super::*;
use crate::music::{format_bar_beat_sixteenth, format_pitch};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PhraseNote {
    pub at: u64,
    pub pitch: u8,
    pub length: u64,
    pub velocity: u8,
    pub channel: Option<u8>,
}

// Cancel equal events one at a time, including duplicate unisons.
fn difference(a: &[PhraseNote], b: &[PhraseNote]) -> Vec<PhraseNote> {
    let mut other = b.iter().peekable();
    a.iter()
        .copied()
        .filter(|n| {
            while other.next_if(|x| *x < n).is_some() {}
            other.next_if(|x| *x == n).is_none()
        })
        .collect()
}

fn drum_triggers(t: &daw_core::Track) -> bool {
    t.clap_instrument.as_ref().is_some_and(|plugin| {
        !plugin.bypassed
            && matches!(
                plugin.plugin_id.as_str(),
                "org.overdaw.drums" | "org.overdaw.drum-rack"
            )
    })
}

fn crowding(project: &Project, track: u64, end: u64, changes: &[PhraseNote]) -> Option<String> {
    if project.track(track).is_some_and(drum_triggers) {
        return None;
    }
    let meter = project.signature_map();
    let solo = project.tracks.iter().any(|t| t.solo && !t.is_return());
    // Limit the search to the first few changed entrances. Include held notes
    // and other voices on this track, but skip the entrance itself once.
    for n in changes.iter().take(8) {
        let mut skipped = false;
        let until = end.min(n.at.saturating_add(n.length));
        for t in &project.tracks {
            if drum_triggers(t)
                || t.muted
                || t.is_frozen()
                || (solo && !daw_core::Track::solo_audible(t, &project.tracks))
            {
                continue;
            }
            for c in &t.clips {
                if c.muted
                    || c.start_tick >= until
                    || c.start_tick.saturating_add(c.length_ticks) <= n.at
                {
                    continue;
                }
                for (m, at, stop) in
                    c.note_occurrences_in(n.at.saturating_sub(c.start_tick), until - c.start_tick)
                {
                    let at = at + c.start_tick;
                    if !skipped
                        && t.id == track
                        && m.pitch == n.pitch
                        && at <= n.at
                        && (stop + c.start_tick).min(end) == until
                        && m.velocity == n.velocity
                    {
                        skipped = true;
                        continue;
                    }
                    if m.pitch.abs_diff(n.pitch) > 1
                        || (stop + c.start_tick)
                            .min(until)
                            .saturating_sub(at.max(n.at))
                            < u64::from(daw_core::PPQ) / 16
                    {
                        continue;
                    }
                    let pos = format_bar_beat_sixteenth(at.max(n.at), &meter);
                    let source = if t.id == track {
                        "the same track"
                    } else {
                        &t.name
                    };
                    return Some(format!(
                        "At {pos}, {} overlaps {} on {source}. Listen for masking or a crowded attack.",
                        format_pitch(n.pitch),
                        format_pitch(m.pitch)
                    ));
                }
            }
        }
    }
    None
}

/// Isolate a voicing change from a rhythm change: a newly stacked or
/// removed pitch at an existing entrance isn't a new beat. Pitch sets are
/// intentional here: a doubled unison alone isn't a new harmony.
fn voicing_cue(
    old: &[PhraseNote],
    new: &[PhraseNote],
    pos: impl Fn(u64) -> String,
) -> Option<String> {
    let pitches = |events: &[PhraseNote]| {
        let mut by_attack = BTreeMap::<u64, BTreeSet<u8>>::new();
        for event in events {
            by_attack.entry(event.at).or_default().insert(event.pitch);
        }
        by_attack
    };
    let (before, after) = (pitches(old), pitches(new));
    if before.is_empty() || before.keys().ne(after.keys()) {
        return None;
    }
    for (tick, a) in &before {
        let b = &after[tick];
        let anchor = a.intersection(b).next().copied();
        if let Some(anchor) = anchor {
            let extra = if a.is_subset(b) {
                b.difference(a).next().map(|p| (*p, true))
            } else if b.is_subset(a) {
                a.difference(b).next().map(|p| (*p, false))
            } else {
                None
            };
            if let Some((pitch, added)) = extra {
                let verb = if added { "joins" } else { "drops out beside" };
                return Some(format!(
                    "Same entrances. At {}, {} {verb} {}: compare the voicing, not the beat.",
                    pos(*tick),
                    format_pitch(pitch),
                    format_pitch(anchor)
                ));
            }
        }
    }
    None
}

/// Sorted, absolute MIDI events. The reference for a refinement is the
/// previous combination, restricted to the editable voice and interval.
pub fn phrase_feedback(
    project: &Project,
    track: u64,
    voice: Option<MidiVoice>,
    range: [u64; 2],
    old: &[PhraseNote],
    new: &[PhraseNote],
) -> Value {
    let meter = project.signature_map();
    let pos = |at| format_bar_beat_sixteenth(at, &meter);
    let removed = difference(old, new);
    let added = difference(new, old);
    let attacks = |notes: &[PhraseNote]| notes.iter().map(|h| h.at).collect::<BTreeSet<_>>();
    let a = attacks(old);
    let b = attacks(new);
    let lost: Vec<_> = a.difference(&b).copied().collect();
    let gained: Vec<_> = b.difference(&a).copied().collect();
    let score = |changed: usize, total: usize| (changed * 100 + total / 2) / total.max(1);
    let rhythm = score(lost.len() + gained.len(), a.len() + b.len());
    let changed = score(removed.len() + added.len(), old.len() + new.len());
    let name = project
        .track(track)
        .map(|t| t.name.clone())
        .unwrap_or_else(|| format!("Track {track}"));
    let title = voice.map_or(name.clone(), |v| format!("{name} · {v:?}"));
    let first = meter.bar_index(range[0]) + 1;
    let last = meter.bar_index(range[1].saturating_sub(1)) + 1;
    let bars = if first == last {
        format!("bar {first}")
    } else {
        format!("bars {first}–{last}")
    };
    let positions = |ticks: &[u64]| {
        ticks
            .iter()
            .take(3)
            .map(|&x| pos(x))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let label = |pitch| {
        if project.track(track).is_some_and(drum_triggers) {
            format!("trigger {pitch}")
        } else {
            format_pitch(pitch)
        }
    };
    let mut cues = Vec::new();
    let is_drum = project.track(track).is_some_and(drum_triggers);
    if !is_drum && !old.is_empty() && new.is_empty() {
        cues.push(format!(
            "This part rests throughout {bars}. Compare the space left for the other parts."
        ));
    } else if !is_drum
        && lost.is_empty()
        && gained.is_empty()
        && let Some(cue) = voicing_cue(old, new, pos)
    {
        cues.push(cue);
    }
    let shifts = removed.len() == added.len()
        && !removed.is_empty()
        && removed
            .iter()
            .zip(&added)
            .all(|(a, b)| a.at != b.at && PhraseNote { at: b.at, ..*a } == *b);
    if shifts {
        for (x, y) in removed.iter().zip(&added).take(3) {
            cues.push(format!(
                "{} moved from {} to {}.",
                label(x.pitch),
                pos(x.at),
                pos(y.at)
            ));
        }
    } else {
        if !lost.is_empty() {
            cues.push(format!("Removed attacks at {}.", positions(&lost)));
        }
        if !gained.is_empty() {
            cues.push(format!("Added attacks at {}.", positions(&gained)));
        }
    }
    if let (Some(x), Some(y)) = (removed.first(), added.first())
        && x.at == y.at
    {
        let detail = if x.pitch != y.pitch {
            format!("{} → {}", label(x.pitch), label(y.pitch))
        } else if x.length != y.length {
            format!(
                "{} length {} → {} ticks",
                label(x.pitch),
                x.length,
                y.length
            )
        } else if x.velocity != y.velocity {
            format!(
                "{} velocity {} → {}",
                label(x.pitch),
                x.velocity,
                y.velocity
            )
        } else {
            format!("{} changes MIDI channel", label(x.pitch))
        };
        cues.push(format!("At {}, {detail}.", pos(x.at)));
    }
    if cues.is_empty()
        && let Some(n) = removed.first().or(added.first())
    {
        let action = if removed.is_empty() {
            "Added"
        } else {
            "Removed"
        };
        cues.push(format!("{action} {} at {}.", label(n.pitch), pos(n.at)));
    }
    let summary = format!(
        "{title} · {bars} · {} → {} notes · {changed}% event change · {rhythm}% rhythm change. {}",
        old.len(),
        new.len(),
        cues.join(" ")
    );
    json!({"track":track,"voice":voice,"range":range,"reference":if voice.is_some(){"previous_combination"}else{"original"},
        "score":changed,"rhythm":rhythm,"removed_attacks":lost.iter().take(8).map(|&t|pos(t)).collect::<Vec<_>>(),
        "added_attacks":gained.iter().take(8).map(|&t|pos(t)).collect::<Vec<_>>(),
        "summary":summary,"listen":crowding(project,track,range[1],&added)})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listening_cue_calls_out_the_voicing_without_inventing_a_beat() {
        let n = |at, pitch| PhraseNote {
            at,
            pitch,
            length: 240,
            velocity: 80,
            channel: Some(0),
        };
        let prev = [n(0, 62), n(960, 65)];
        let now = [n(0, 62), n(0, 71), n(960, 65)];
        let pos = |at| format!("tick {at}");
        let cue = voicing_cue(&prev, &now, pos).unwrap();
        assert!(
            cue.contains("B4 joins D4") && cue.contains("tick 0"),
            "{cue}"
        );
        assert!(voicing_cue(&prev, &[n(0, 62), n(480, 71), n(960, 65)], pos).is_none());
        assert!(voicing_cue(&prev, &[n(0, 62), n(0, 62), n(960, 65)], pos).is_none());
        assert!(voicing_cue(&prev, &[n(0, 63), n(960, 65)], pos).is_none());
    }

    #[test]
    fn voice_change_counts_unisons_once_per_attack_and_uses_song_time() {
        let mut project = Project::default();
        let t = project.add_track("Keys").unwrap();
        let a = PhraseNote {
            at: 7680,
            length: 240,
            pitch: 60,
            velocity: 88,
            channel: None,
        };
        let b = PhraseNote { at: 7920, ..a };
        let change = phrase_feedback(
            &project,
            t,
            Some(MidiVoice::Bass),
            [7680, 11520],
            &[a, a],
            &[a, b],
        );
        assert_eq!(change["score"], 50);
        assert_eq!(change["rhythm"], 33);
        assert_eq!(change["removed_attacks"], json!([]));
        assert_eq!(change["added_attacks"], json!(["3.1.2"]));
        assert!(
            change["summary"]
                .as_str()
                .unwrap()
                .contains("C4 moved from 3.1.1 to 3.1.2")
        );
        let soft = PhraseNote { velocity: 76, ..a };
        let change = phrase_feedback(
            &project,
            t,
            Some(MidiVoice::Bass),
            [7680, 11520],
            &[a],
            &[soft],
        );
        assert_eq!(change["rhythm"], 0);
        assert!(
            change["summary"]
                .as_str()
                .unwrap()
                .contains("velocity 88 → 76")
        );
    }

    #[test]
    fn held_neighbor_is_a_listening_cue_but_drum_mapping_is_not_pitch() {
        let mut project = Project::default();
        let t = project.add_track("Keys").unwrap();
        let c = project.add_clip(t, "Lead", 0, 7680).unwrap();
        project.add_note(t, c, 60, 88, 3840, 240).unwrap();
        let u = project.add_track("Rim").unwrap();
        let d = project.add_clip(u, "Hit", 0, 7680).unwrap();
        project.add_note(u, d, 61, 90, 3600, 480).unwrap();
        let a = PhraseNote {
            at: 3840,
            length: 240,
            pitch: 60,
            velocity: 88,
            channel: None,
        };
        let cue = crowding(&project, t, 7680, &[a]).unwrap();
        assert!(cue.contains("2.1.1") && cue.contains("Rim"));
        project.track_mut(u).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
            plugin_id: "org.overdaw.drums".into(),
            ..Default::default()
        });
        assert_eq!(crowding(&project, t, 7680, &[a]), None);
    }
}
