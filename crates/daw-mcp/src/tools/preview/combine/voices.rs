//! Extract chord groups, then follow two lines in timeline order across clip boundaries. Voice identity
//! stays with a trajectory, even when the two lines exchange registers.
use super::*;
use std::collections::HashMap;

pub(super) type Assignment = HashMap<u64, MidiVoice>;
const WIDTH: usize = 8;

#[derive(Clone, Copy, Default)]
struct Path {
    // Two most recent attacks per line, indexed into the sorted events.
    history: [[Option<usize>; 2]; 2],
    cost: f64,
}

fn transition(events: &[MidiNote], history: [Option<usize>; 2], n: MidiNote) -> f64 {
    let [Some(last), prev] = history else {
        return 7.0;
    };
    let a = events[last];
    let step = f64::from(n.pitch) - f64::from(a.pitch);
    let dt = n.start_tick - a.start_tick;
    let gap = dt as f64 / f64::from(daw_core::PPQ);
    let overlap = a.duration_ticks.saturating_sub(dt) as f64 / f64::from(daw_core::PPQ);
    // Simultaneous attacks strongly prefer separate lines. Short legato
    // overlaps cost much less than stealing a voice with a held note.
    let mut cost = if dt == 0 {
        45.
    } else {
        (overlap * 32.).min(24.)
    };
    cost += step.abs() * 0.65 + (step.abs() - 7.).max(0.) * 0.7;
    cost += f64::from(a.velocity.abs_diff(n.velocity)) * 0.16;
    cost += (n.duration_ticks.max(1) as f64 / a.duration_ticks.max(1) as f64)
        .log2()
        .abs()
        .min(3.)
        * 3.;
    if a.channel != n.channel {
        cost += 16.;
    }
    if let Some(prev) = prev {
        let b = events[prev];
        let period = a.start_tick - b.start_tick;
        if period > 0 && dt > 0 && gap < 3. {
            let ratio = dt as f64 / period as f64;
            let trend = (f64::from(a.pitch) - f64::from(b.pitch)).clamp(-6., 6.);
            cost += (step - trend * ratio.clamp(0.5, 1.5)).abs().min(12.) * 0.85;
            cost += ratio.log2().abs().min(2.) * 2.;
        }
    }
    cost
}

#[cfg(test)]
fn assign(track: &Track, range: [u64; 2], split: Option<u8>) -> Result<Assignment, String> {
    follow(track, range, split, &Default::default())
}

pub(super) fn follow(
    track: &Track,
    range: [u64; 2],
    split: Option<u8>,
    shared: &std::collections::BTreeSet<u64>,
) -> Result<Assignment, String> {
    let mut events = Vec::new();
    for clip in track.clips.iter().filter(|c| intersects(c, range)) {
        check_clip(clip)?;
        for mut n in clip.notes.iter().copied().filter(|n| {
            !shared.contains(&n.id) && in_range(n, clip.start_tick, clip.length_ticks, range)
        }) {
            n.duration_ticks = n.duration_ticks.min(clip.length_ticks - n.start_tick);
            n.start_tick += clip.start_tick;
            events.push(n);
        }
    }
    if let Some(pitch) = split {
        return Ok(events
            .iter()
            .map(|n| {
                (
                    n.id,
                    if n.pitch >= pitch {
                        MidiVoice::Melody
                    } else {
                        MidiVoice::Bass
                    },
                )
            })
            .collect());
    }
    events.sort_unstable_by_key(|n| {
        (
            n.start_tick,
            n.pitch,
            n.channel,
            n.velocity,
            n.duration_ticks,
            n.id,
        )
    });
    // A single staccato line can look like two interleaved rhythms when
    // accents alternate. Keep a compact, unaccompanied line in one role.
    if let (Some(lo), Some(hi)) = (
        events.iter().map(|n| n.pitch).min(),
        events.iter().map(|n| n.pitch).max(),
    ) && hi - lo <= 12
        && (lo >= 60 || hi < 60)
        && events.windows(2).all(|pair| {
            let [a, b] = [pair[0], pair[1]];
            a.channel == b.channel && a.start_tick.saturating_add(a.duration_ticks) <= b.start_tick
        })
    {
        let role = if lo >= 60 {
            MidiVoice::Melody
        } else {
            MidiVoice::Bass
        };
        return Ok(events.iter().map(|n| (n.id, role)).collect());
    }
    let mut result = harmony::chords(&events);
    events.retain(|n| !result.contains_key(&n.id));
    let mut paths = vec![Path::default()];
    let mut candidates = Vec::with_capacity(WIDTH * 2);
    let mut back = Vec::with_capacity(events.len());
    for (i, &n) in events.iter().enumerate() {
        // A unison can last for several attacks. Retain the last
        // distinguishable point on each trajectory across that passage.
        let duplicate = (i > 0 && harmony::identical(&events[i - 1], &n))
            || events
                .get(i + 1)
                .is_some_and(|next| harmony::identical(&n, next));
        candidates.clear();
        for (parent, path) in paths.iter().enumerate() {
            for lane in 0..2 {
                // Break the symmetric tie once. Name the lines after tracing.
                if i == 0 && lane == 1 {
                    continue;
                }
                let mut next = *path;
                next.cost += transition(&events, path.history[lane], n);
                let [last, prev] = path.history[lane];
                let anchor = if duplicate && last.is_some_and(|j| events[j].pitch == n.pitch) {
                    prev.or(last)
                } else {
                    last
                };
                next.history[lane] = [Some(i), anchor];
                candidates.push((next, (parent * 2 + lane) as u8));
            }
        }
        candidates.sort_by(|a, b| a.0.cost.total_cmp(&b.0.cost));
        let mut links = [0u8; WIDTH];
        paths.clear();
        for &(path, link) in &candidates {
            if paths.iter().any(|old| old.history == path.history) {
                continue;
            }
            links[paths.len()] = link;
            paths.push(path);
            if paths.len() == WIDTH {
                break;
            }
        }
        back.push(links);
    }
    let mut parent = 0;
    let mut lanes = vec![0; events.len()];
    for (lane, links) in lanes.iter_mut().zip(back).rev() {
        let link = usize::from(links[parent]);
        *lane = link % 2;
        parent = link / 2;
    }
    // The opening register is more informative than the final pitch when
    // the bass climbs through the melody and stays above it.
    let mut first = [None; 2];
    let mut sums = [0.; 2];
    let mut counts = [0f64; 2];
    for (n, &lane) in events.iter().zip(&lanes) {
        first[lane].get_or_insert(f64::from(n.pitch));
        sums[lane] += f64::from(n.pitch);
        counts[lane] += 1.;
    }
    let register = |i: usize| first[i].unwrap_or(60.) * 2. + sums[i] / counts[i].max(1.);
    let upper = if first[1].is_none() {
        usize::from(register(0) < 180.)
    } else {
        usize::from(register(1) > register(0))
    };
    result.extend(events.iter().zip(lanes).map(|(n, lane)| {
        (
            n.id,
            if lane == upper {
                MidiVoice::Melody
            } else {
                MidiVoice::Bass
            },
        )
    }));
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unaccompanied_syncopated_line_stays_in_one_role_across_clips() {
        for (transpose, role) in [(0, MidiVoice::Melody), (31, MidiVoice::Bass)] {
            let mut project = Project::default();
            let track = project.add_track("Glass").unwrap();
            let mut expected = Assignment::new();
            for (start, phrase) in [
                (
                    0,
                    &[(240, 64), (720, 67), (1680, 69), (2400, 76), (3120, 72)][..],
                ),
                (
                    3840,
                    &[
                        (0, 74),
                        (480, 72),
                        (960, 69),
                        (1440, 65),
                        (1920, 67),
                        (2400, 69),
                        (2880, 74),
                        (3360, 69),
                    ][..],
                ),
            ] {
                let clip = project.add_clip(track, "Phrase", start, 3840).unwrap();
                for (i, &(at, pitch)) in phrase.iter().enumerate() {
                    let velocity = if i % 2 == 0 { 106 } else { 77 };
                    let id = project
                        .add_note(track, clip, pitch - transpose, velocity, at, 192)
                        .unwrap();
                    expected.insert(id, role);
                }
            }
            assert_eq!(
                assign(project.track(track).unwrap(), [0, 7680], None).unwrap(),
                expected
            );
        }
    }
    #[test]
    fn separates_rolled_harmony_from_crossing_lines() {
        let mut p = Project::default();
        let t = p.add_track("Piano").unwrap();
        let c = p.add_clip(t, "Three parts", 0, 7680).unwrap();
        let mut expected = Assignment::new();
        for i in 0..8u8 {
            let at = u64::from(i) * 960;
            for (pitch, voice, duration) in [
                (72 - 2 * i, MidiVoice::Melody, 420),
                (53 + 3 * i, MidiVoice::Bass, 720),
            ] {
                let id = p.add_note(t, c, pitch, 80, at, duration).unwrap();
                expected.insert(id, voice);
            }
            if i % 2 == 0 {
                for (delay, pitch) in [(0, 55), (18, 60), (36, 64)] {
                    let id = p.add_note(t, c, pitch, 62, at + delay, 1580).unwrap();
                    expected.insert(id, MidiVoice::Chords);
                }
            }
        }
        let track = p.track(t).unwrap();
        assert_eq!(assign(track, [0, 7680], None).unwrap(), expected);
        assert!(
            !assign(track, [0, 7680], Some(60))
                .unwrap()
                .values()
                .any(|v| *v == MidiVoice::Chords)
        );
    }

    #[test]
    fn follows_contrary_motion_through_crossing_with_identical_articulation() {
        let mut project = Project::default();
        let t = project.add_track("Two voices").unwrap();
        let c = project.add_clip(t, "Counterpoint", 0, 7680).unwrap();
        let mut expected = Assignment::new();
        for i in 0..8 {
            for (pitch, voice) in [
                (72 - 2 * i, MidiVoice::Melody),
                (53 + 3 * i, MidiVoice::Bass),
            ] {
                let id = project
                    .add_note(t, c, pitch, 80, u64::from(i) * 960, 720)
                    .unwrap();
                expected.insert(id, voice);
            }
        }
        let track = project.track(t).unwrap();
        assert_eq!(assign(track, [0, 7680], None).unwrap(), expected);
        assert_ne!(assign(track, [0, 7680], Some(60)).unwrap(), expected);
    }

    #[test]
    fn tracks_offset_lines_across_clip_boundaries() {
        let mut project = Project::default();
        let t = project.add_track("Two voices").unwrap();
        let mut expected = Assignment::new();
        for i in 0..2 {
            let clip = project.add_clip(t, "Phrase", i * 3840, 3840).unwrap();
            for j in 0..4 {
                let k = (4 * i + j) as u8;
                let a = project
                    .add_note(t, clip, 72 - 3 * k, 92, j * 960, 360)
                    .unwrap();
                let b = project
                    .add_note(t, clip, 48 + 4 * k, 71, j * 960 + 120, 780)
                    .unwrap();
                expected.insert(a, MidiVoice::Melody);
                expected.insert(b, MidiVoice::Bass);
            }
        }
        assert_eq!(
            assign(project.track(t).unwrap(), [0, 7680], None).unwrap(),
            expected
        );
    }

    #[test]
    fn unisons_have_independent_ids_in_broken_and_two_note_chords() {
        let mut p = Project::default();
        let t = p.add_track("Keys").unwrap();
        let c = p.add_clip(t, "Dense", 0, 7680).unwrap();
        let mut expected = Assignment::new();
        let mut note = |pitch, vel, at, len, voice| {
            expected.insert(p.add_note(t, c, pitch, vel, at, len).unwrap(), voice);
        };
        for (i, (high, low)) in [
            (72, 48),
            (67, 53),
            (64, 56),
            (62, 58),
            (60, 60),
            (57, 65),
            (60, 60),
            (64, 57),
        ]
        .into_iter()
        .enumerate()
        {
            let at = i as u64 * 960;
            note(high, 90, at, 450, MidiVoice::Melody);
            note(low, 70, at, 780, MidiVoice::Bass);
        }
        for at in [0, 1920] {
            note(52, 58, at, 1580, MidiVoice::Chords);
            note(60, 59, at + 16, 1580, MidiVoice::Chords);
        }
        for (i, pitch) in [60, 65, 69, 65, 60, 65, 69, 65].into_iter().enumerate() {
            note(pitch, 54, 3840 + i as u64 * 480, 340, MidiVoice::Chords);
        }
        assert_eq!(
            assign(p.track(t).unwrap(), [0, 7680], None).unwrap(),
            expected
        );
    }

    #[test]
    fn delayed_arpeggio_requires_polyphonic_context() {
        let mut p = Project::default();
        let t = p.add_track("Keys").unwrap();
        let c = p.add_clip(t, "Phrase", 0, 3840).unwrap();
        let mut arp = Vec::new();
        for (i, pitch) in [55, 59, 64, 59, 55, 59, 64, 59].into_iter().enumerate() {
            arp.push(
                p.add_note(t, c, pitch, 60, 120 + i as u64 * 480, 320)
                    .unwrap(),
            );
        }
        let solo = assign(p.track(t).unwrap(), [0, 3840], None).unwrap();
        assert!(solo.values().all(|v| *v != MidiVoice::Chords));
        let lead = p.add_note(t, c, 72, 94, 0, 3840).unwrap();
        let bass = p.add_note(t, c, 36, 76, 0, 3840).unwrap();
        let mix = assign(p.track(t).unwrap(), [0, 3840], None).unwrap();
        assert_eq!(mix[&lead], MidiVoice::Melody);
        assert_eq!(mix[&bass], MidiVoice::Bass);
        assert!(arp.iter().all(|id| mix[id] == MidiVoice::Chords));
    }

    #[test]
    fn indistinguishable_unisons_preserve_multiplicity_for_all_parts() {
        let mut p = Project::default();
        let t = p.add_track("Keys").unwrap();
        let c = p.add_clip(t, "Unisons", 0, 3840).unwrap();
        for copies in 1..=5 {
            p.add_note(t, c, 60, 80, 0, 720).unwrap();
            if copies < 3 {
                continue;
            }
            let mix = assign(p.track(t).unwrap(), [0, 3840], None).unwrap();
            let mut counts = [0; 3];
            for &v in mix.values() {
                counts[v as usize] += 1;
            }
            assert_eq!(counts, [1, 1, copies - 2]);
        }
    }

    #[test]
    fn syncopated_arpeggio_and_crossing_lines_share_identical_attacks() {
        let mut p = Project::default();
        let t = p.add_track("Keys").unwrap();
        let c = p.add_clip(t, "Swing", 0, 5760).unwrap();
        let mut expected = Assignment::new();
        let mut copies = Vec::new();
        for (at, upper, lower) in [(0, 65, 55), (1920, 57, 64), (3840, 64, 57), (4800, 67, 52)] {
            for (pitch, velocity, length, voice) in [
                (upper, 90, 450, MidiVoice::Melody),
                (lower, 70, 780, MidiVoice::Bass),
            ] {
                expected.insert(
                    p.add_note(t, c, pitch, velocity, at, length).unwrap(),
                    voice,
                );
            }
        }
        for (at, pitch) in [
            (0, 60),
            (310, 65),
            (880, 69),
            (1430, 65),
            (1920, 60),
            (2250, 65),
            (2940, 69),
            (3300, 65),
        ] {
            if pitch == 60 {
                copies.push([0; 3].map(|_| p.add_note(t, c, pitch, 54, 960 + at, 340).unwrap()));
            } else {
                expected.insert(
                    p.add_note(t, c, pitch, 54, 960 + at, 340).unwrap(),
                    MidiVoice::Chords,
                );
            }
        }
        let mut actual = assign(p.track(t).unwrap(), [0, 5760], None).unwrap();
        for group in copies {
            let mut roles = group.map(|id| actual.remove(&id).unwrap());
            roles.sort();
            assert_eq!(
                roles,
                [MidiVoice::Melody, MidiVoice::Bass, MidiVoice::Chords]
            );
        }
        assert_eq!(actual, expected);
    }

    #[test]
    fn repeated_identical_attacks_keep_the_incoming_trajectories() {
        let mut p = Project::default();
        let t = p.add_track("Keys").unwrap();
        let c = p.add_clip(t, "Held crossing", 0, 3840).unwrap();
        for (i, pitches) in [[64, 56], [60, 60], [60, 60], [56, 64]].iter().enumerate() {
            for &pitch in pitches {
                p.add_note(t, c, pitch, 80, i as u64 * 960, 500).unwrap();
            }
        }
        let roles = assign(p.track(t).unwrap(), [0, 3840], None).unwrap();
        for n in &p.clip(t, c).unwrap().notes {
            if n.start_tick == 2880 {
                assert_eq!(
                    roles[&n.id],
                    if n.pitch == 56 {
                        MidiVoice::Melody
                    } else {
                        MidiVoice::Bass
                    }
                );
            }
        }
    }

    #[test]
    fn identical_lines_survive_an_adjacent_roll_and_uneven_seventh() {
        let mut p = Project::default();
        let t = p.add_track("Keys").unwrap();
        let c = p.add_clip(t, "Turn", 0, 3840).unwrap();
        let copies = [0; 3].map(|_| p.add_note(t, c, 60, 70, 0, 360).unwrap());
        let mut harmony = Vec::new();
        for (at, pitch) in [
            (12, 64),
            (30, 67),
            (960, 55),
            (1240, 59),
            (1870, 62),
            (2380, 65),
        ] {
            harmony.push(p.add_note(t, c, pitch, 70, at, 360).unwrap());
        }
        for pitch in [43, 76] {
            p.add_note(t, c, pitch, 88, 960, 2400).unwrap();
        }
        let roles = assign(p.track(t).unwrap(), [0, 3840], None).unwrap();
        let mut voices = copies.map(|id| roles[&id]);
        voices.sort();
        assert_eq!(
            voices,
            [MidiVoice::Melody, MidiVoice::Bass, MidiVoice::Chords]
        );
        assert!(harmony.iter().all(|id| roles[id] == MidiVoice::Chords));
    }
}
