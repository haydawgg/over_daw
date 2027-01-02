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
#[cfg(test)]
pub(crate) fn score_cues(p: &Project, start: u64, end: u64) -> (Vec<Value>, bool) {
    review_events(p, start, end, &Value::Null, None, &mut Value::Null)
}
pub(crate) fn review_events(
    p: &Project,
    start: u64,
    end: u64,
    intent: &Value,
    reference: Option<u64>,
    details: &mut Value,
) -> (Vec<Value>, bool) {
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
    let audience = score_audience(p, &g);
    let mut budget = EventBudget::default();
    let parts: Vec<_> = p
        .tracks
        .iter()
        // collect() uses the rendered audio placement for frozen tracks and
        // omits their parked MIDI, just as it does in the main beat report.
        .filter(|t| audience.contains(&t.id))
        .take(128)
        .flat_map(|t| collect(t, &g, &mut budget))
        .collect();
    *details = musicianship(p, &g, &parts, intent, reference);
    // Notes that were never read, as opposed to the sampling below, which
    // compares one pair of sections and a few instruments on every song.
    details["events_skipped"] = json!(lim != last || budget.truncated || p.tracks.len() > 128);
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

/// Compare *paired* attacks within each bar. A late offstep alone could
/// equally be a pickup, and a chord should contribute only one observation.
fn subdivision(bars: &BTreeMap<u64, Vec<u64>>) -> Value {
    let mut pairs = Vec::new();
    let mut triples = 0;
    for times in bars.values() {
        let mut groups = BTreeMap::<u64, [Option<u64>; 3]>::new();
        for &t in times {
            let index = (t + 24) / 480;
            let base = index * 480;
            let slot = match t.saturating_sub(base) {
                0..=24 => 0,
                136..=184 => 1,
                192..=352 => 2,
                _ => continue,
            };
            let group = groups.entry(index).or_default();
            group[slot].get_or_insert(t);
        }
        for [start, middle, end] in groups.into_values() {
            if let (Some(a), Some(b)) = (start, end) {
                if middle.is_some() && b - a >= 288 {
                    triples += 1;
                } else if middle.is_none() {
                    pairs.push(b - a);
                }
            }
        }
    }
    pairs.sort_unstable();
    let median = pairs.get(pairs.len() / 2).copied();
    let evidence = if triples >= 2 && triples >= pairs.len() {
        "triplets"
    } else if pairs.len() < 3 {
        "insufficient"
    } else if pairs[pairs.len() * 3 / 4] - pairs[pairs.len() / 4] > 36 {
        "mixed"
    } else if median.is_some_and(|m| m > 258) {
        "delayed_offsteps"
    } else if median.is_some_and(|m| m < 222) {
        "early_offsteps"
    } else {
        "straight"
    };
    json!({"evidence":evidence,"sixteenth_pairs":pairs.len(),"complete_triplets":triples,
           "median_pair_share":median.map(|m|(m as f64/480.*1000.).round()/1000.)})
}

fn musicianship(
    p: &Project,
    g: &Grid,
    parts: &[Part<'_>],
    intent: &Value,
    reference: Option<u64>,
) -> Value {
    let tempo = p.tempo_map();
    let meter = p.signature_map();
    let offset = |t: u64| {
        let begin = meter.bar_tick(meter.bar_index(t));
        let step = (t - begin + STEP / 2) / STEP;
        let snapped = begin + step * STEP;
        ((tempo.tick_to_seconds(t) - tempo.tick_to_seconds(snapped)) * 10000.).round() / 10.
    };
    let mean = |values: &[f64]| {
        (!values.is_empty())
            .then(|| (values.iter().sum::<f64>() * 10. / values.len() as f64).round() / 10.)
    };
    let baseline = mean(
        &parts
            .iter()
            .filter(|t| Some(t.track.id) == reference)
            .flat_map(|t| t.events.iter())
            .filter(|e| e.attack)
            .map(|e| offset(e.start))
            .collect::<Vec<_>>(),
    );
    let mut groove = vec![];
    let mut textures = vec![];
    let mut drumming = BTreeMap::new();
    let mut bars = vec![BTreeSet::new(); g.count()];
    let section_bounds: Vec<_> = p
        .sections()
        .into_iter()
        .filter(|s| s.start_tick < g.end() && s.end_tick > g.begin())
        .take(64)
        .collect();
    let mut section_timing = vec![(0usize, 0.0_f64); section_bounds.len()];
    let mut focus = vec![];
    for t in parts {
        let mut by_instrument: BTreeMap<&str, Vec<&Ev>> = BTreeMap::new();
        let mut repeats = 0;
        let mut longest = 0;
        let mut previous = 0;
        for (i, &code) in t.bars.iter().enumerate() {
            if code != 0 {
                bars[i].insert(t.track.id);
                repeats = if code == previous { repeats + 1 } else { 1 };
                longest = longest.max(repeats);
            }
            previous = code;
        }
        let mut hits = BTreeMap::<(u8, u8), usize>::new();
        for e in t.events.iter().filter(|e| e.attack) {
            let class = if t.role == Role::Drums {
                e.drum()
            } else {
                t.role.label()
            };
            by_instrument.entry(class).or_default().push(e);
            *hits.entry((e.pitch, e.velocity)).or_default() += 1;
            if t.role == Role::Drums {
                drumming.entry(class).or_insert_with(Vec::new).push(e.start);
            }
            // Markers can split a bar. Index the actual attack, rather than
            // counting that bar's attacks in every intersecting section.
            let si = section_bounds.partition_point(|s| s.end_tick <= e.start);
            if section_bounds
                .get(si)
                .is_some_and(|s| s.start_tick <= e.start)
            {
                section_timing[si].0 += 1;
                section_timing[si].1 += offset(e.start);
            }
        }
        textures.push(json!({"track_id":t.track.id,"role":t.role.label(),"longest_identical_active_bars":longest,
            "unique_active_bars":t.bars.iter().filter(|&&b|b!=0).collect::<BTreeSet<_>>().len(),
            "most_repeated_key_velocity_count":hits.values().max(),
            "interpretation":"Repeated MIDI triggers can still use different samples, automation or processing."}));
        for (class, events) in by_instrument {
            let mut offsets = events.iter().map(|e| offset(e.start)).collect::<Vec<_>>();
            let offbeats = events
                .iter()
                .filter(|e| {
                    ((e.start - meter.bar_tick(meter.bar_index(e.start)) + STEP / 2) / STEP) % 2
                        == 1
                })
                .map(|e| offset(e.start))
                .collect::<Vec<_>>();
            let mut bar_times = BTreeMap::<u64, Vec<u64>>::new();
            for ev in &events {
                let bar = meter.bar_index(ev.start);
                bar_times
                    .entry(bar)
                    .or_default()
                    .push(ev.start - meter.bar_tick(bar));
            }
            let grid_evidence = subdivision(&bar_times);
            let mut patterns = BTreeMap::new();
            for times in bar_times.values_mut() {
                times.sort_unstable();
                *patterns.entry(times.as_slice()).or_insert(0usize) += 1;
            }
            let mut velocities = events.iter().map(|e| e.velocity).collect::<Vec<_>>();
            velocities.sort_unstable();
            offsets.sort_by(f64::total_cmp);
            let quantized = offsets.iter().filter(|&&o| o == 0.).count();
            if events.len() >= 8
                && quantized == events.len()
                && intent["groove"]
                    .as_str()
                    .is_some_and(|s| s.to_lowercase().contains("loose"))
            {
                focus.push(json!({"category":"groove","track_id":t.track.id,"instrument":class,"on_grid":quantized,"listen_for":"Compare the exact grid against the requested loose pocket. Preserve intentional anchors."}));
            }
            let center = mean(&offsets);
            groove.push(json!({"subdivision":grid_evidence,"track_id":t.track.id,"instrument":class,"attacks":events.len(),"grid_hits":quantized,
                "offset_ms_p10_median_p90":[offsets[offsets.len()/10],offsets[offsets.len()/2],offsets[offsets.len()*9/10]],
                "unique_active_bar_rhythms":patterns.len(),"most_repeated_bar_rhythm_count":patterns.values().max(),
                "mean_offset_ms":center,"off_sixteenth_mean_ms":mean(&offbeats),"reference_difference_ms":center.zip(baseline).map(|(a,b)|a-b),
                "velocity_min_median_max":[velocities[0],velocities[velocities.len()/2],velocities.last()],
                "quiet_attack_examples_ticks":events.iter().filter(|e|u16::from(e.velocity)*2<u16::from(velocities[velocities.len()/2])).take(8).map(|e|e.start).collect::<Vec<_>>()}));
        }
    }
    for times in drumming.values_mut() {
        times.sort_unstable();
    }
    let mut gaps = vec![];
    if let (Some(k), Some(s)) = (drumming.get("kick"), drumming.get("snare")) {
        for &snare in s {
            if let Some(i) = k.partition_point(|&t| t <= snare).checked_sub(1) {
                gaps.push((tempo.tick_to_seconds(snare) - tempo.tick_to_seconds(k[i])) * 1000.);
            }
        }
    }
    let mut transitions = vec![];
    let mut prev = BTreeSet::new();
    for (i, active) in bars.iter().enumerate() {
        if *active != prev {
            transitions.push(json!({"tick":g.starts[i],"active":active.len(),"enter":active.difference(&prev).collect::<Vec<_>>(),"exit":prev.difference(active).collect::<Vec<_>>()}));
            prev = active.clone();
        }
    }
    let mut sections = vec![];
    let mut entries = vec![];
    for (s, (attacks, sum_ms)) in section_bounds.into_iter().zip(section_timing) {
        let x = s.start_tick.max(g.begin());
        let y = s.end_tick.min(g.end());
        let i = g.index(x);
        let j = g.index(y - 1) + 1;
        let mean_offset_ms = (attacks != 0).then(|| (sum_ms * 10. / attacks as f64).round() / 10.);
        let density = bars[i..j].iter().map(BTreeSet::len).sum::<usize>() as f64 / (j - i) as f64;
        let peak = bars[i..j].iter().map(BTreeSet::len).max();
        let melodic = parts
            .iter()
            .filter(|t| t.role == Role::Melodic && t.bars[i..j].iter().any(|&b| b != 0))
            .map(|t| t.track.id)
            .collect::<BTreeSet<_>>();
        sections.push(json!({"name":s.name,"range_ticks":[x,y],"mean_active_tracks":density,"peak_tracks":peak,"mean_offset_ms":mean_offset_ms,"attacks":attacks,
            "melodic_track_ids":melodic,"empty_bars":bars[i..j].iter().filter(|v|v.is_empty()).count()}));
        if s.name.to_lowercase().contains("verse") || intent["vocal_style"].is_string() {
            entries.push(json!({"section":s.name,"tick":x,"active_at_entry_bar":bars[i],"melodic_parts":melodic.len()}));
        }
    }
    if intent["desired_density"] == "sparse"
        && let Some(top) = sections.iter().max_by(|a, b| {
            a["mean_active_tracks"]
                .as_f64()
                .partial_cmp(&b["mean_active_tracks"].as_f64())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    {
        focus.push(json!({"category":"arrangement","section":top["name"],"mean_active_tracks":top["mean_active_tracks"],"listen_for":"Check breathing room in the busiest section against the sparse brief."}));
    }
    json!({"intent":intent,"priorities":focus,"groove":{"instruments":groove,"reference_track":reference,"reference_mean_ms":baseline,"mean_snare_after_kick_ms":mean(&gaps)},
    "arrangement":{"sections":sections,"activity_changes":transitions},"sound_design":textures,
    "vocal_readiness":{"entry_windows":entries,"scope":"Section entries are proxies. Check center-band profiles with the intended voice."},
    "limits":"Written offsets use straight sixteenths. Subdivision compares within-bar sixteenth pairs and complete triplets. Delayed offsteps can be swing or incomplete triplets. Section attack timings use exact marker bounds; density and activity use intersecting bars and include audio placements. Roles and quiet accents are inferred. Repetition and syncopation are descriptive."})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn subdivision_separates_triplets_delayed_pairs_and_sparse_chords() {
        let check = |times| subdivision(&BTreeMap::from([(0, times)]));
        assert_eq!(
            check(vec![0, 160, 320, 480, 640, 800])["evidence"],
            "triplets"
        );
        let late = check(vec![0, 288, 480, 768, 960, 1248]);
        assert_eq!(late["evidence"], "delayed_offsteps");
        assert_eq!(late["median_pair_share"], 0.6);
        assert_eq!(
            check(vec![0, 0, 0, 240, 240, 240])["evidence"],
            "insufficient"
        );
        assert_eq!(
            check(vec![10, 250, 490, 730, 970, 1210])["evidence"],
            "straight"
        );
    }

    #[test]
    fn frozen_audio_keeps_its_section_without_rescoring_parked_notes() {
        let mut p = Project::demo_4bar();
        p.tracks.clear();
        p.markers.clear();
        let t = p.add_track("Reed").unwrap();
        p.add_section(0, "Interlude");
        p.add_audio_clip(t, "Print", "reed.wav", 0, 2 * 3840)
            .unwrap();

        let section = |p: &Project| {
            let mut details = Value::Null;
            review_events(p, 0, 2 * 3840, &Value::Null, None, &mut details);
            details["arrangement"]["sections"][0].clone()
        };
        let audio = section(&p);
        assert_eq!(audio["mean_active_tracks"], 1.);
        assert_eq!(audio["empty_bars"], 0);

        let c = p.add_clip(t, "Parked performance", 0, 3840).unwrap();
        p.add_note(t, c, 64, 82, 120, 480).unwrap();
        let track = p.track_mut(t).unwrap();
        track.frozen = track.audio_clips.pop();
        assert_eq!(section(&p), audio);

        p.track_mut(t).unwrap().muted = true;
        assert_eq!(section(&p)["empty_bars"], 2);
    }

    #[test]
    fn midbar_sections_only_count_their_own_attacks_and_timing() {
        let mut p = Project::demo_4bar();
        p.tracks.clear();
        p.markers.clear();
        let t = p.add_track("Paper hinge").unwrap();
        let c = p.add_clip(t, "Fold", 0, 3840).unwrap();
        for (at, pitch) in [(240, 62), (480, 67), (1980, 70), (2460, 71)] {
            p.add_note(t, c, pitch, 80, at, 120).unwrap();
        }
        // The off-grid attack at the first boundary belongs to the second
        // section; the last named segment has no attacks, even in the same bar.
        for at in [0, 1980, 2900] {
            p.add_marker(at);
        }
        let mut details = Value::Null;
        review_events(&p, 0, 3840, &Value::Null, None, &mut details);
        let rows = details["arrangement"]["sections"].as_array().unwrap();
        assert_eq!(
            rows.iter()
                .map(|r| r["attacks"].clone())
                .collect::<Vec<_>>(),
            vec![json!(2), json!(2), json!(0)]
        );
        assert_eq!(rows[0]["mean_offset_ms"], 0.);
        assert!(rows[1]["mean_offset_ms"].as_f64().unwrap() > 0.);
        assert!(rows[2]["mean_offset_ms"].is_null());
    }

    #[test]
    fn intent_and_reference_change_focus_without_grading() {
        let p = Project::demo_4bar();
        let mut details = Value::Null;
        review_events(
            &p,
            0,
            p.content_end_tick(),
            &json!({"groove":"loose","vocal_style":"rap","desired_density":"sparse"}),
            Some(p.tracks[0].id),
            &mut details,
        );
        assert_eq!(details["groove"]["reference_mean_ms"], 0.);
        assert!(!details["priorities"].as_array().unwrap().is_empty());
        assert!(details.get("score").is_none());
    }
}
