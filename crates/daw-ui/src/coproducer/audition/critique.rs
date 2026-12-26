//! Offline, selection-local evidence. The contrast score measures difference,
//! not taste. The untouched backing must not drown out a changed lead.
use super::*;
use daw_mcp::tools::{MusicalGoal, MusicalIntent, PhraseNote as Hit, phrase_feedback};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone)]
pub(super) struct Brief {
    pub combination: bool,
    pub focus: Option<Value>,
    pub locked_parent: Option<(Project, [u64; 2])>,
    pub exact: bool,
    pub letter: char,
    pub goals: Vec<MusicalIntent>,
    pub proposal: Project,
}

#[derive(Default)]
pub(super) struct Phrase(BTreeMap<u64, Vec<Hit>>);

impl Phrase {
    pub fn read(project: &Project, [start, end]: [u64; 2]) -> Self {
        let mut phrase = Self::default();
        let solo = project.tracks.iter().any(|t| t.solo && !t.is_return());
        for t in &project.tracks {
            if t.muted
                || t.is_frozen()
                || (solo && !daw_core::Track::solo_audible(t, &project.tracks))
            {
                continue;
            }
            let mut hits = Vec::new();
            let mut has_active_clip = false;
            for c in &t.clips {
                if c.muted
                    || c.start_tick >= end
                    || c.start_tick.saturating_add(c.length_ticks) <= start
                {
                    continue;
                }
                has_active_clip = true;
                for (n, at, until) in
                    c.note_occurrences_in(start.saturating_sub(c.start_tick), end - c.start_tick)
                {
                    let from = at.saturating_add(c.start_tick).max(start);
                    hits.push(Hit {
                        at: from - start,
                        pitch: n.pitch,
                        length: until.saturating_add(c.start_tick).min(end) - from,
                        velocity: n.velocity,
                        channel: n.channel,
                    });
                }
            }
            // A rest in an enabled MIDI part is a real arrangement choice.
            // Keep it distinct from a missing, muted, frozen or solo-excluded track.
            if has_active_clip {
                hits.sort_unstable();
                phrase.0.insert(t.id, hits);
            }
        }
        phrase
    }

    fn hits(&self, id: u64) -> &[Hit] {
        self.0.get(&id).map_or(&[], Vec::as_slice)
    }
    fn meets_goal(&self, base: &Self, goal: &MusicalIntent) -> bool {
        let Some(hits) = self.0.get(&goal.track) else {
            return false;
        };
        goal_met(base.hits(goal.track), hits, goal.goal)
    }
    fn changed(&self, base: &Self) -> BTreeSet<u64> {
        self.0
            .keys()
            .chain(base.0.keys())
            .copied()
            .filter(|&id| self.hits(id) != base.hits(id))
            .collect()
    }
}

// Multiset overlap accounts for chords and repeated hits. IDs are never musical evidence.
fn overlap<T: Ord>(a: &[Hit], b: &[Hit], key: impl Fn(&Hit) -> T) -> usize {
    let mut counts = BTreeMap::new();
    for h in a {
        *counts.entry(key(h)).or_insert(0usize) += 1;
    }
    b.iter()
        .filter(|h| {
            if let Some(v) = counts.get_mut(&key(h))
                && *v > 0
            {
                *v -= 1;
                true
            } else {
                false
            }
        })
        .count()
}
fn mean(hits: &[Hit], f: impl Fn(&Hit) -> u8) -> f64 {
    hits.iter().map(|h| f(h) as f64).sum::<f64>() / hits.len().max(1) as f64
}
fn goal_met(a: &[Hit], b: &[Hit], goal: MusicalGoal) -> bool {
    use MusicalGoal::*;
    if b.is_empty() {
        return matches!(goal, Sparser) && !a.is_empty();
    }
    match goal {
        Rhythm => onset_slots(a) != onset_slots(b),
        Melody => a.iter().map(|n| n.pitch).ne(b.iter().map(|n| n.pitch)),
        Denser => b.len() > a.len(),
        Sparser => b.len() < a.len(),
        Higher | Lower | Stronger | Softer => {
            let f = |h: &Hit| {
                if matches!(goal, Higher | Lower) {
                    h.pitch
                } else {
                    h.velocity
                }
            };
            let delta = mean(b, f) - mean(a, f);
            !a.is_empty()
                && if matches!(goal, Higher | Stronger) {
                    delta >= 1.
                } else {
                    delta <= -1.
                }
        }
    }
}

// Compare the edits themselves. Simply reverting to the original is never
// evidence of retention, even if most of the song was already unchanged.
fn retained(a: &[Hit], wanted: &[Hit], actual: &[Hit]) -> usize {
    let distance = |x: &[Hit], y: &[Hit]| x.len() + y.len() - 2 * overlap(x, y, |h| *h);
    if wanted == actual {
        return 100;
    }
    // Deleting the old notes alone cannot stand in for the requested replacement.
    if overlap(a, wanted, |h| *h) < wanted.len()
        && !wanted
            .iter()
            .any(|h| a.binary_search(h).is_err() && actual.binary_search(h).is_ok())
    {
        return 0;
    }
    let edits = distance(a, wanted);
    if edits == 0 {
        return 100;
    }
    let common = (edits + distance(a, actual) - distance(wanted, actual)) / 2;
    common * 100 / edits
}

pub(super) struct Intent {
    reference: Phrase,
    goals: Vec<MusicalIntent>,
}

impl Intent {
    pub fn new(brief: &Brief, range: [u64; 2]) -> Self {
        Self {
            reference: Phrase::read(&brief.proposal, range),
            goals: brief.goals.clone(),
        }
    }
    pub fn check(&self, base: &Phrase, actual: &Phrase) -> Result<(), String> {
        for g in &self.goals {
            if !actual.meets_goal(base, g) {
                return Err(format!(
                    "Track {} needs {:?} in the selected bars. Revise this direction.",
                    g.track, g.goal
                ));
            }
        }
        for id in self.reference.changed(base) {
            let a = base.hits(id);
            let b = self.reference.hits(id);
            let c = actual.hits(id);
            if b != c && (retained(a, b, c) < 50 || (!b.is_empty() && c.is_empty())) {
                return Err(format!(
                    "Repair would lose the proposed MIDI changes on track {id}. Revise this direction."
                ));
            }
        }
        Ok(())
    }
    pub fn report(&self, base: &Phrase, actual: &Phrase) -> Value {
        let tracks = self.reference.changed(base);
        let checks: Vec<_> = self
            .goals
            .iter()
            .map(|g| json!({"track":g.track,"goal":g.goal,"met":actual.meets_goal(base,g)}))
            .collect();
        let retention:Vec<_>=tracks.iter().take(16).map(|&id|json!({"track":id,"retained_percent":retained(base.hits(id),self.reference.hits(id),actual.hits(id))})).collect();
        json!({"preserved":self.check(base,actual).is_ok(),"goals":checks,"midi_edits":retention,"changed_track_count":tracks.len()})
    }
}

// Quantize only for diversity. A few ticks of swing or louder playback
// should not buy a new melodic or rhythmic identity.
fn slot(tick: u64) -> u64 {
    let grid = u64::from(daw_core::PPQ) / 12;
    (tick + grid / 2) / grid
}
// A four-note chord has one entrance. Compare distinct attack slots, not
// their number of sounding voices, both for intent and for peer contrast.
fn onset_slots(hits: &[Hit]) -> BTreeSet<u64> {
    hits.iter().map(|hit| slot(hit.at)).collect()
}
fn rhythm_distance(a: &[Hit], b: &[Hit]) -> f64 {
    let (a, b) = (onset_slots(a), onset_slots(b));
    a.symmetric_difference(&b).count() as f64 / (a.len() + b.len()).max(1) as f64
}
fn distance<T: Ord>(a: &[Hit], b: &[Hit], key: impl Fn(&Hit) -> T) -> f64 {
    1. - 2. * overlap(a, b, key) as f64 / (a.len() + b.len()).max(1) as f64
}

#[derive(Clone, Copy, serde::Serialize)]
pub(super) struct Contrast {
    pub score: u8,
    rhythm: Option<u8>,
    melody: Option<u8>,
    articulation: Option<u8>,
    arrangement: Option<u8>,
    envelope: u8,
}

fn percent(x: f64) -> u8 {
    (100. * x.clamp(0., 1.)).round() as u8
}
fn envelope(audio: &DecodedAudio) -> Vec<f64> {
    let chunk = (audio.sample_rate as usize / 40).max(1);
    let mut v: Vec<_> = audio
        .left_slice()
        .chunks(chunk)
        .zip(audio.right_slice().chunks(chunk))
        .map(|(l, r)| {
            l.iter()
                .chain(r)
                .map(|&x| f64::from(x).powi(2))
                .sum::<f64>()
                .sqrt()
        })
        .collect();
    let sum = v.iter().sum::<f64>().max(1e-12);
    for x in &mut v {
        *x /= sum;
    }
    v
}

pub(super) fn contrast(base: &Phrase, a: &Phrase, b: &Phrase, x: &[f64], y: &[f64]) -> Contrast {
    let env = (0..x.len().max(y.len()))
        .map(|i| {
            (x.get(i).copied().unwrap_or_default() - y.get(i).copied().unwrap_or_default()).abs()
        })
        .sum::<f64>()
        / 2.;
    let left = a.changed(base);
    let right = b.changed(base);
    let tracks: Vec<_> = left.union(&right).copied().collect();
    if tracks.is_empty() {
        return Contrast {
            score: percent(env),
            rhythm: None,
            melody: None,
            articulation: None,
            arrangement: None,
            envelope: percent(env),
        };
    }
    let n = tracks.len() as f64;
    let (mut rhythm, mut melody, mut articulation) = (0., 0., 0.);
    for id in tracks {
        let (a, b) = (a.hits(id), b.hits(id));
        if a == b {
            continue;
        }
        rhythm += rhythm_distance(a, b) / n;
        melody += distance(a, b, |h| (slot(h.at), h.pitch)) / n;
        articulation += distance(a, b, |h| (slot(h.at), slot(h.length), h.velocity / 16)) / n;
    }
    let arrangement = 1. - left.intersection(&right).count() as f64 / n;
    Contrast {
        score: percent(
            0.3 * rhythm + 0.35 * melody + 0.1 * articulation + 0.15 * arrangement + 0.1 * env,
        ),
        rhythm: Some(percent(rhythm)),
        melody: Some(percent(melody)),
        articulation: Some(percent(articulation)),
        arrangement: Some(percent(arrangement)),
        envelope: percent(env),
    }
}

#[derive(Default)]
pub(super) struct Review {
    pub intent: Value,
    pub notes: Vec<String>,
    pub changes: Vec<Value>,
    pub combination: bool,
    pub combined_peers: Vec<char>,
    pub cues: BTreeMap<char, String>,
    pub peers: Vec<(char, Contrast)>,
    pub letter: char,
}

impl Review {
    pub fn feedback(&self) -> Vec<String> {
        let mut notes = self.notes.clone();
        for change in &self.changes {
            for field in ["summary", "listen"] {
                if let Some(s) = change[field].as_str() {
                    notes.push(s.to_owned());
                }
            }
        }
        // A combination intentionally borrows parts. Compare the original
        // alternatives to one another even when a blend is their closest mix.
        if !self.combination
            && let Some(&(letter, c)) = self
                .peers
                .iter()
                .filter(|(letter, _)| !self.combined_peers.contains(letter))
                .min_by_key(|(_, c)| c.score)
        {
            if let Some(cue) = self.cues.get(&letter) {
                notes.push(cue.clone());
            } else if c.score < 15 {
                notes.push(format!(
                    "Similar timing and energy to {letter}. Compare the tone and dynamics."
                ));
            }
        }
        notes
    }
    pub fn nearest(&self) -> Option<(char, Contrast)> {
        self.peers.iter().copied().min_by_key(|(_, c)| c.score)
    }
    pub fn diversity(&self) -> Value {
        let peers: Vec<_> = self
            .peers
            .iter()
            .map(|(letter, c)| json!({"direction":letter,"contrast":c,"listen":self.cues.get(letter)}))
            .collect();
        json!({"nearest":self.nearest().map(|x|x.0),"score":self.nearest().map(|x|x.1.score),"pairs":peers})
    }
}

// Compare simultaneous attacks as groups, so a shared chord tone does
// not hide the changed top note. Prefer a change in pitch or rhythm over level.
fn peer_cue(
    project: &Project,
    start: u64,
    a: (&Phrase, char),
    b: (&Phrase, char),
) -> Option<String> {
    let meter = project.signature_map();
    for id in a.0.changed(b.0) {
        let Some(t) = project.track(id) else { continue };
        let is_drum = daw_mcp::plugins::is_active_drum_track(t);
        let (mut x, mut y) = (a.0.hits(id), b.0.hits(id));
        while let Some(at) = x.first().into_iter().chain(y.first()).map(|h| h.at).min() {
            let (left, xs) = x.split_at(x.partition_point(|h| h.at == at));
            let (right, ys) = y.split_at(y.partition_point(|h| h.at == at));
            x = xs;
            y = ys;
            if left
                .iter()
                .map(|h| h.pitch)
                .eq(right.iter().map(|h| h.pitch))
            {
                continue;
            }
            let at = daw_mcp::music::format_bar_beat_sixteenth(start + at, &meter);
            let describe = |hits: &[Hit]| {
                if hits.is_empty() {
                    return "no attack".to_owned();
                }
                let mut pitches = hits
                    .iter()
                    .take(4)
                    .map(|h| {
                        if is_drum {
                            format!("trigger {}", h.pitch)
                        } else {
                            daw_mcp::music::format_pitch(h.pitch)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" + ");
                if hits.len() > 4 {
                    pitches.push_str(" …");
                }
                pitches
            };
            let (l, r) = (describe(left), describe(right));
            if l != r {
                return Some(format!(
                    "Compare {} at {at} · {} has {l} · {} has {r}.",
                    t.name, a.1, b.1
                ));
            }
        }
    }
    None
}

pub(super) fn review(
    versions: &mut [RenderedVersion],
    phrases: &[Phrase],
    briefs: Option<&[Brief]>,
    projects: &[Project],
    range: [u64; 2],
) {
    let base = &phrases[0];
    // MIDI evidence is scoped to the chosen bars. Neither a second proposal
    // nor a full-song lock check is needed to describe what changed here.
    for i in 1..versions.len() {
        let r = &mut versions[i].review;
        let brief = briefs.map(|group| &group[i - 1]);
        if let Some(focus) = brief.and_then(|b| b.focus.as_ref()) {
            r.changes.push(focus.clone());
        } else {
            let mut parts: Vec<_> = phrases[i].changed(base).into_iter().collect();
            parts.sort_by_key(|&id| {
                brief
                    .and_then(|b| b.goals.iter().position(|g| g.track == id))
                    .unwrap_or(usize::MAX)
            });
            for id in parts.into_iter().take(3) {
                let absolute = |phrase: &Phrase| {
                    phrase
                        .hits(id)
                        .iter()
                        .map(|h| Hit {
                            at: h.at + range[0],
                            ..*h
                        })
                        .collect::<Vec<_>>()
                };
                r.changes.push(phrase_feedback(
                    &projects[i],
                    id,
                    None,
                    range,
                    &absolute(base),
                    &absolute(&phrases[i]),
                ));
            }
        }
    }

    // Group critique, intent, repair and outside-range verification retain
    // their own semantics; an ordinary A/B does not claim lock protection.
    let Some(briefs) = briefs else { return };
    let env: Vec<_> = versions.iter().map(|v| envelope(&v.raw)).collect();
    for i in 1..versions.len() {
        let v = &mut versions[i];
        let r = &mut v.review;
        r.letter = briefs[i - 1].letter;
        if v.mix["clipped"] == true {
            r.notes.push(
                "Clipping detected. Reduce overlapping accents or lower their velocities.".into(),
            );
        }
        let brief = &briefs[i - 1];
        r.combination = brief.combination;
        r.combined_peers = briefs
            .iter()
            .filter(|b| b.combination)
            .map(|b| b.letter)
            .collect();
        let quiet = env[i]
            .iter()
            .filter(|&&v| v * (env[i].len() as f64) < 0.05)
            .count();
        if quiet * 2 > env[i].len() {
            r.notes
                .push("Over half the passage is very quiet. Check the entrances and rests.".into());
        }
        if let (Some(a), Some(b)) = (
            versions[0].mix["integrated_lufs"].as_f64(),
            versions[i].mix["integrated_lufs"].as_f64(),
        ) && (b - a).abs() >= 2.
        {
            versions[i].review.notes.push(format!(
                "{:+.1} LU vs original. Compare with loudness matched.",
                b - a
            ));
        }
        for j in 1..i {
            if versions[i].blocked.is_some() || versions[j].blocked.is_some() {
                continue;
            }
            let (a, b) = (&briefs[i - 1], &briefs[j - 1]);
            if !a.combination
                && !b.combination
                && let Some(cue) = peer_cue(
                    &projects[i],
                    range[0],
                    (&phrases[i], a.letter),
                    (&phrases[j], b.letter),
                )
            {
                versions[i].review.cues.insert(b.letter, cue.clone());
                versions[j].review.cues.insert(a.letter, cue);
            }
            let diff = contrast(base, &phrases[i], &phrases[j], &env[i], &env[j]);
            versions[i].review.peers.push((briefs[j - 1].letter, diff));
            versions[j].review.peers.push((briefs[i - 1].letter, diff));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hit(at: u64, pitch: u8) -> Hit {
        Hit {
            at,
            pitch,
            length: 240,
            velocity: 80,
            channel: None,
        }
    }
    fn phrase(notes: Vec<Hit>) -> Phrase {
        Phrase(BTreeMap::from([(1, notes)]))
    }
    #[test]
    fn a_voicing_at_the_same_entrances_is_not_a_new_rhythm() {
        let plain = phrase(vec![hit(0, 62), hit(960, 65)]);
        let chord = phrase(vec![hit(0, 62), hit(0, 71), hit(960, 65), hit(960, 74)]);
        let shifted = phrase(vec![hit(0, 62), hit(1200, 65)]);
        let rhythm = MusicalIntent {
            track: 1,
            goal: MusicalGoal::Rhythm,
        };
        assert!(!chord.meets_goal(&plain, &rhythm));
        assert_eq!(
            contrast(&Phrase::default(), &plain, &chord, &[], &[]).rhythm,
            Some(0)
        );
        assert!(shifted.meets_goal(&plain, &rhythm));
        assert_eq!(rhythm_distance(plain.hits(1), shifted.hits(1)), 0.5);
    }

    #[test]
    fn isolated_part_rest_is_sparser_but_disabling_the_track_is_not() {
        let mut song = Project::default();
        let track = song.add_track("Bass").unwrap();
        let clip = song.add_clip(track, "Break", 0, 3840).unwrap();
        song.add_note(track, clip, 38, 92, 0, 420).unwrap();
        let base = Phrase::read(&song, [0, 3840]);
        let goal = MusicalIntent {
            track,
            goal: MusicalGoal::Sparser,
        };
        song.track_mut(track).unwrap().clips[0].notes.clear();
        let rest = Phrase::read(&song, [0, 3840]);
        assert!(rest.meets_goal(&base, &goal));
        assert!(!rest.meets_goal(&rest, &goal));
        let melody = MusicalIntent {
            track,
            goal: MusicalGoal::Melody,
        };
        assert!(!rest.meets_goal(&base, &melody));
        song.track_mut(track).unwrap().muted = true;
        assert!(!Phrase::read(&song, [0, 3840]).meets_goal(&base, &goal));
        song.track_mut(track).unwrap().muted = false;
        song.track_mut(track).unwrap().clips[0].muted = true;
        assert!(!Phrase::read(&song, [0, 3840]).meets_goal(&base, &goal));
    }

    #[test]
    fn comparison_cue_skips_shared_notes_and_uses_absolute_bar_time() {
        let mut p = Project::default();
        let track = p.add_track("Piano").unwrap();
        let phrase = |pitch| {
            Phrase(BTreeMap::from([(
                track,
                vec![hit(0, 60), hit(960, 55), hit(960, pitch)],
            )]))
        };
        let cue = peer_cue(&p, 15360, (&phrase(64), 'A'), (&phrase(67), 'B')).unwrap();
        assert!(
            cue.contains("5.2.1") && cue.contains("E4") && cue.contains("G4"),
            "{cue}"
        );
        assert!(peer_cue(&p, 15360, (&phrase(64), 'A'), (&phrase(64), 'B')).is_none());
    }

    #[test]
    fn contrast_discounts_gain_and_ignores_the_shared_backing() {
        let mut base = Phrase::default();
        let mut a = phrase(vec![hit(0, 64), hit(480, 67)]);
        let mut b = phrase(vec![hit(240, 69), hit(720, 71)]);
        let mut loud = phrase(vec![hit(0, 64), hit(480, 67)]);
        for h in loud.0.get_mut(&1).unwrap() {
            h.velocity = 120;
        }
        assert!(contrast(&base, &a, &loud, &[], &[]).score < 15);
        let original = contrast(&base, &a, &b, &[], &[]).score;
        assert!(original >= 60);
        for p in [&mut a, &mut b, &mut base] {
            p.0.insert(2, vec![hit(0, 35); 1000]);
        }
        assert_eq!(contrast(&base, &a, &b, &[], &[]).score, original);
        assert_eq!(contrast(&base, &b, &a, &[], &[]).score, original);
    }

    #[test]
    fn goal_and_retention_checks_require_the_original_edits_on_each_track() {
        let base = phrase(vec![hit(0, 60), hit(480, 62)]);
        let intent = Intent {
            reference: phrase(vec![hit(120, 67), hit(600, 69), hit(960, 71)]),
            goals: vec![MusicalIntent {
                track: 1,
                goal: MusicalGoal::Denser,
            }],
        };
        assert!(intent.check(&base, &intent.reference).is_ok());
        assert!(intent.check(&base, &base).is_err());
        assert!(
            intent
                .check(
                    &base,
                    &phrase(vec![hit(200, 60), hit(500, 61), hit(900, 62)])
                )
                .is_err()
        );
        let thinned = phrase(vec![hit(120, 67), hit(600, 69)]);
        assert!(intent.check(&base, &thinned).is_err());
        let inferred = Intent {
            goals: vec![],
            ..intent
        };
        assert!(inferred.check(&base, &thinned).is_ok());
        assert!(inferred.check(&base, &base).is_err());
    }

    #[test]
    fn assessment_only_uses_the_requested_range_and_sounding_tracks() {
        let mut song = Project::default();
        let track = song.add_track("Lead").unwrap();
        let clip = song.add_clip(track, "Song", 0, 7680).unwrap();
        song.add_note(track, clip, 60, 90, 0, 480).unwrap();
        song.add_note(track, clip, 65, 80, 3840, 240).unwrap();
        assert_eq!(Phrase::read(&song, [3840, 7680]).hits(track), [hit(0, 65)]);
        song.track_mut(track).unwrap().muted = true;
        assert!(Phrase::read(&song, [3840, 7680]).hits(track).is_empty());
    }

    #[test]
    fn envelope_scales_with_sample_rate_and_articulation_tracks_onset_shifts() {
        let len = 44100;
        let audio = DecodedAudio::from_channels(44100, vec![0.1; len], vec![0.1; len], vec![]);
        // 25 ms per chunk at 44.1 kHz = 1102 samples -> 41 chunks (not 1200-sample fixed chunks -> 37).
        assert_eq!(envelope(&audio).len(), len.div_ceil(44100 / 40));
        let a = phrase(vec![hit(0, 60), hit(960, 64)]);
        let b = phrase(vec![hit(480, 60), hit(960, 64)]);
        let c = contrast(&Phrase::default(), &a, &b, &[], &[]);
        assert_eq!(c.articulation, Some(50));
    }

    #[test]
    fn peer_cue_describes_drum_trigger_changes() {
        let mut p = Project::default();
        let track = p.add_track("Kit").unwrap();
        p.track_mut(track).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
            uid: 0,
            bundle_path: "builtin:overdaw".into(),
            plugin_id: daw_plugins::DRUMS_ID.into(),
            plugin_name: "Drums".into(),
            bypassed: false,
            state_blob: Vec::new().into(),
            sidechain_track_id: None,
            isolated: false,
        });
        let a = Phrase(BTreeMap::from([(track, vec![hit(0, 36)])]));
        let b = Phrase(BTreeMap::from([(track, vec![hit(0, 38)])]));
        let cue = peer_cue(&p, 0, (&a, 'A'), (&b, 'B')).unwrap();
        assert!(
            cue.contains("trigger 36") && cue.contains("trigger 38"),
            "{cue}"
        );
    }
}
