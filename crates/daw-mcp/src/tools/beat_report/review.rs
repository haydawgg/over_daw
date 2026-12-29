//! Timecoded questions for a producer, not a quality score or an instruction to quantize.
use super::*;

fn cue(
    p: &Project,
    code: &str,
    a: u64,
    b: u64,
    ids: &[u64],
    evidence: Value,
    listen: &str,
) -> Value {
    let tempo = p.tempo_map();
    json!({"code":code,"source":"project_events","range_ticks":[a,b],"song_seconds":[tempo.tick_to_seconds(a),tempo.tick_to_seconds(b)],"track_ids":ids,"evidence":evidence,"listen_for":listen})
}

/// Evidence must belong to the bounce (including a loop that starts mid-bar), not the whole project.
pub(crate) fn score_cues(p: &Project, start: u64, end: u64) -> (Vec<Value>, bool) {
    if start >= end {
        return (vec![], false);
    }
    let meter = p.signature_map();
    let first = meter.bar_index(start);
    let last = meter.bar_index(end - 1) + 1;
    let lim = last.min(first.saturating_add(MAX_BARS));
    let mut starts: Vec<_> = (first..=lim).map(|i| meter.bar_tick(i)).collect();
    starts[0] = start;
    let last_i = starts.len() - 1;
    starts[last_i] = starts[last_i].min(end);
    let g = Grid { first, starts };
    let tempo = p.tempo_map();
    let solo = p.tracks.iter().any(|t| t.solo && !t.is_return());
    let mut budget = EventBudget::default();
    let parts: Vec<_> = p
        .tracks
        .iter()
        .filter(|t| {
            !t.muted
                && !t.is_frozen()
                && crate::tools::master_path(p, t)
                && (!solo || Track::solo_audible(t, &p.tracks))
        })
        .take(128)
        .flat_map(|t| collect(t, &g, &mut budget))
        .collect();
    let mut out = vec![];
    let (section_cues, section_limit) = crate::tools::arrangement::review(p, start, end);
    let mut kicks: Vec<_> = parts
        .iter()
        .filter(|t| t.role == Role::Drums)
        .flat_map(|t| {
            t.events
                .iter()
                .filter(|e| e.attack && e.drum() == "kick")
                .map(|e| (e.start, t.track.id))
        })
        .collect();
    kicks.sort_unstable();
    for part in parts.iter().filter(|t| t.role == Role::Bass).take(8) {
        let mut offsets = vec![];
        let mut examples = vec![];
        let mut ids = BTreeSet::new();
        for e in part.events.iter().filter(|e| e.attack) {
            let k = kicks.partition_point(|x| x.0 < e.start);
            let at = tempo.tick_to_seconds(e.start);
            let delta = |v: &(u64, u64)| (at - tempo.tick_to_seconds(v.0)) * 1000.;
            if let Some(nearest) = [k.checked_sub(1).and_then(|i| kicks.get(i)), kicks.get(k)]
                .into_iter()
                .flatten()
                .min_by(|a, b| delta(a).abs().total_cmp(&delta(b).abs()))
                && delta(nearest).abs() <= 25.
            {
                offsets.push(delta(nearest));
                ids.insert(nearest.1);
                if examples.len() < 4 {
                    examples.push((nearest.0, e.start));
                }
            }
        }
        let attacks = part.events.iter().filter(|e| e.attack).count();
        if offsets.len() >= 8 && offsets.len() as f64 >= 0.85 * attacks as f64 {
            offsets.sort_unstable_by(f64::total_cmp);
            ids.insert(part.track.id);
            let center = offsets[offsets.len() / 2];
            let (k, b) = examples[0];
            out.push(cue(p,"kick_bass_pocket",k.min(b),k.max(b).saturating_add(STEP*4).min(g.end()),&ids.into_iter().collect::<Vec<_>>(),
                json!({"bass_attacks":attacks,"paired_within_25_ms":offsets.len(),"median_bass_minus_kick_ms":center,"example_tick_pairs_kick_bass":examples}),
                "Does the bass breathe between kicks? Keep the first downbeat. If the lock feels mechanical, audition one offbeat bass answer, not global quantization."));
        }
    }
    for part in parts
        .iter()
        .filter(|part| part.role == Role::Drums)
        .take(16)
    {
        // Only actual configured groups choke. An unrelated neighboring hit is not evidence.
        let mut next = [None::<(u64, u8)>; 256];
        let mut examples = vec![];
        let mut n = 0;
        for e in part.events.iter().rev().filter(|e| e.choke != 0) {
            let slot = &mut next[e.choke as usize];
            if e.open_hat
                && let Some((t, pitch)) = *slot
                && pitch != e.pitch
            {
                let ms = (tempo.tick_to_seconds(t) - tempo.tick_to_seconds(e.start)) * 1000.;
                if ms > 0. && ms <= 30. {
                    n += 1;
                    examples.push((e.start, t, ms));
                }
            }
            *slot = Some((e.start, e.pitch));
        }
        if n > 0 {
            examples.reverse();
            examples.truncate(4);
            let (a, b, _) = examples[0];
            out.push(cue(p,"short_hat_choke",a,b,&[part.track.id],
            json!({"accents":n,"examples_open_choke_ticks_ms":examples}),"Is the open accent an intentional tick or a missing tail? Try leaving room after one accent and compare. This is trigger spacing, not measured sample decay."));
        }
    }
    // Compare repeated beginnings of complete named sections, not consecutive identical bars.
    // Material after the shorter section and velocity/timbre changes are deliberately not called identical.
    let all = p.sections();
    let bounded: Vec<_> = all
        .iter()
        .filter(|s| s.start_tick >= g.begin() && s.start_tick < g.end())
        .take(16)
        .collect();
    for part in parts
        .iter()
        .filter(|x| x.role == Role::Melodic && !x.events.is_empty())
        .take(8)
    {
        let mut best: Option<(usize, Value)> = None;
        for (aidx, a) in bounded.iter().enumerate() {
            for b in bounded.iter().skip(aidx + 1) {
                if meter.bar_index(a.start_tick) + 4 > meter.bar_index(b.start_tick) {
                    continue;
                }
                let len = a
                    .length_ticks()
                    .min(b.length_ticks())
                    .min(g.end() - b.start_tick)
                    .min(
                        meter
                            .bar_tick(meter.bar_index(a.start_tick) + 12)
                            .saturating_sub(a.start_tick),
                    );
                if meter.bar_index(a.start_tick + len) < meter.bar_index(a.start_tick) + 4 {
                    continue;
                }
                let signature = |s: u64| {
                    let begin = part.events.partition_point(|e| e.start < s);
                    let end = part.events.partition_point(|e| e.start < s + len);
                    if end - begin > 2048 {
                        return None;
                    }
                    Some(
                        part.events[begin..end]
                            .iter()
                            .map(|e| (e.start - s, e.pitch))
                            .collect::<BTreeSet<_>>(),
                    )
                };
                let (Some(x), Some(y)) = (signature(a.start_tick), signature(b.start_tick)) else {
                    continue;
                };
                let common = x.intersection(&y).count();
                if common >= 8
                    && 10 * common >= 9 * (x.len() + y.len() - common)
                    && best.as_ref().is_none_or(|v| v.0 < common)
                {
                    best = Some((
                        common,
                        cue(
                            p,
                            "return_phrase",
                            b.start_tick,
                            b.start_tick + len,
                            &[part.track.id],
                            json!({"first_range_ticks":[a.start_tick,a.start_tick+len],"first_section":a.name,"return_section":b.name,"matched_onset_pitch_pairs":common,"first_attacks":x.len(),"return_attacks":y.len()}),
                            "A recognizable hook can be right. Compare the end of its return: keep the opening intact; try a response or rest only if a lift is missing.",
                        ),
                    ));
                }
            }
        }
        if let Some((_, v)) = best {
            out.push(v)
        }
    }
    out.extend(section_cues);
    (
        out,
        section_limit
            || lim != last
            || budget.truncated
            || p.tracks.len() > 128
            || all.len() > 16
            || [(Role::Drums, 16), (Role::Bass, 8), (Role::Melodic, 8)]
                .iter()
                .any(|(r, n)| parts.iter().filter(|p| p.role == *r).count() > *n),
    )
}
