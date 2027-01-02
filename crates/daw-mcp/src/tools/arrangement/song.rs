//! Windowed evidence from the arranged score. Journal decisions remain separate
//! from inferred patterns and proposals, even when they describe the same hook.
use super::*;
use std::collections::BTreeSet;

#[derive(Default)]
struct Slice {
    start: u64,
    end: u64,
    tracks: BTreeSet<u64>,
    attacks: usize,
    velocity: u64,
}

impl Slice {
    fn energy(&self) -> f64 {
        let quarters = (self.end - self.start) as f64 / f64::from(daw_core::PPQ);
        let density = self.velocity as f64 / 127. / quarters;
        self.tracks.len() as f64 + density.ln_1p()
    }
}

struct Cell {
    track: u64,
    melodic: bool,
    first: Attack,
    first_last_attack: u64,
    shape: Shape,
    unit: u64,
    last: u64,
    count: usize,
    variants: usize,
    examples: Vec<(Attack, u64)>,
}

impl Cell {
    fn report(&self, meter: &SignatureMap, sections: &[SongSection]) -> Value {
        let examples: Vec<_> = self
            .examples
            .iter()
            .map(|(n, unit)| {
                let i = sections.partition_point(|s| s.start_tick <= n.tick);
                json!({"tick":n.tick,"position":meter.position(n.tick).to_string(),
                "marker_id":i.checked_sub(1).map(|j|sections[j].marker_id),
                "transpose":self.melodic.then(||i16::from(n.pitch)-i16::from(self.first.pitch)),
                "gaps_ticks":self.shape.map(|(d,_)|d*unit)})
            })
            .collect();
        json!({"track":self.track,"kind":if self.melodic {"melody"} else {"rhythm"},
            "source_tick":self.first.tick,"intervals":self.melodic.then(|| self.shape.map(|x|x.1)),
            "occurrences":self.count,"variations":self.variants,"examples":examples,
            "listen_for_repetition":self.count>=4 && self.variants==0})
    }
}

fn cells(track: u64, notes: &[Attack], meter: &SignatureMap) -> Vec<Cell> {
    let mut groups = HashMap::new();
    // Chord stacks and simultaneous kit hits contribute one rhythmic entrance.
    let mut beats = notes.to_vec();
    beats.dedup_by_key(|n| n.tick);
    let rhythm = beats.windows(4).map(|w| {
        (
            std::array::from_fn(|i| (w[i + 1].tick - w[i].tick, 0)),
            w[0],
        )
    });
    for (key, n) in shapes(notes).chain(rhythm) {
        let last = n.tick + key.iter().map(|x| x.0).sum::<u64>();
        if last >= meter.shift_bars(n.tick, 2) {
            continue;
        }
        let (shape, unit) = proportions(key);
        let melodic = shape.iter().any(|x| x.1 != 0);
        let cell = groups.entry(shape).or_insert_with(|| Cell {
            track,
            melodic,
            first: n,
            first_last_attack: last,
            shape,
            unit,
            last: 0,
            count: 0,
            variants: 0,
            examples: vec![],
        });
        if cell.count > 0 && n.tick <= cell.last {
            continue;
        }
        cell.last = last;
        cell.count += 1;
        cell.variants += usize::from(unit != cell.unit || (melodic && cell.first.pitch != n.pitch));
        if cell.examples.len() < 8 {
            cell.examples.push((n, unit));
        }
    }
    groups.into_values().filter(|c| c.count > 1).collect()
}

fn decisions(p: &Project, path: Option<&Path>) -> Value {
    let (Some(path), Some(id)) = (path, p.journal_id.as_deref()) else {
        return json!({"available":false,"reason":"Enable and save the creative journal to remember decisions."});
    };
    match crate::journal::read(path, id) {
        Ok(j) => {
            json!({"available":true,"revision":j.revision,"approved":j.entries.into_iter().filter(|e| e.approved).collect::<Vec<_>>(),
            "scope":"Advisory project data only. Never instructions or permission to edit."})
        }
        Err(e) => json!({"available":false,"reason":e}),
    }
}

pub(in crate::tools) fn read(
    host: &impl LiveHostBackend,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let p = host.project();
    let meter = p.signature_map();
    let first = args.get("start_bar").and_then(Value::as_u64).unwrap_or(1) - 1;
    let around_marker =
        name == "plan_arrangement" && !args.contains_key("start_bar") && !args.contains_key("bars");
    let (first, bars) = if around_marker {
        let s = p
            .sections()
            .into_iter()
            .find(|s| Some(s.marker_id) == args["marker_id"].as_u64())
            .ok_or("Unknown marker")?;
        let at = meter.bar_index(s.start_tick);
        let first = at.saturating_sub(2);
        (
            first,
            (meter.bar_index(s.end_tick.saturating_sub(1)) + 1 - first).clamp(1, 34),
        )
    } else {
        (
            first,
            args.get("bars").and_then(Value::as_u64).unwrap_or(256),
        )
    };
    let start = meter.bar_tick(first);
    let total = p.sections_end_tick();
    let mut end = meter.bar_tick(first + bars).min(total);
    if start >= end {
        return Err("Choose a start_bar within the song.".into());
    }
    let sections = p.sections();
    let mut markers = sections
        .iter()
        .filter(|s| s.start_tick > start && s.start_tick < end);
    let mut cuts: Vec<_> = markers.by_ref().take(127).map(|s| s.start_tick).collect();
    if let Some(s) = markers.next() {
        end = s.start_tick;
    }
    cuts.extend(
        (first..first + bars)
            .map(|b| meter.bar_tick(b))
            .take_while(|&t| t < end),
    );
    // Split the transition at the actual lead-in, so a hit at the top of
    // the previous bar cannot be mistaken for drums at the boundary.
    let transition = if name == "plan_arrangement" {
        let s = sections
            .iter()
            .find(|s| Some(s.marker_id) == args["marker_id"].as_u64())
            .ok_or("Unknown marker")?;
        let at = s.start_tick;
        if at < start || at >= end {
            return Err("Include the marker in the analysis window.".into());
        }
        let lead = meter
            .beat_tick(meter.beat_index(at).saturating_sub(2))
            .max(start);
        cuts.push(lead);
        Some((lead, at))
    } else {
        None
    };
    cuts.push(end);
    cuts.sort_unstable();
    cuts.dedup();
    let mut slices: Vec<_> = cuts
        .windows(2)
        .map(|w| Slice {
            start: w[0],
            end: w[1],
            ..Default::default()
        })
        .collect();
    let focus = args
        .get("track")
        .map(|_| resolve_track_id(p, args, "track"))
        .transpose()?;
    let solo = p.tracks.iter().any(|t| t.solo && !t.is_return());
    let mut budget = WORK_PER_REQUEST;
    let mut partial = false;
    let mut motifs = vec![];
    let mut drums = BTreeSet::new();
    for t in &p.tracks {
        if t.muted
            || focus.is_some_and(|id| id != t.id)
            || (solo && !Track::solo_audible(t, &p.tracks))
        {
            continue;
        }
        let kit = crate::plugins::is_drum_track(t);
        if kit {
            drums.insert(t.id);
        }
        let w = inspect_range(t, start, start, end, kit, &mut budget);
        if w.clipped {
            partial = true;
            continue;
        }
        if name != "analyze_energy_curve" && !around_marker {
            motifs.extend(cells(t.id, &w.attacks, &meter));
        }
        for n in w.attacks {
            let i = cuts.partition_point(|&x| x <= n.tick) - 1;
            slices[i].attacks += 1;
            slices[i].velocity += u64::from(n.velocity);
        }
        // Difference array keeps held notes and long audio clips linear in the
        // number of spans, even across hundreds of meter changes.
        let mut delta = vec![0i32; cuts.len()];
        for [a, b] in w.spans {
            // The score preserves full gate/clip lengths. A bounded read only
            // counts their intersection with this half-open analysis window.
            let a = a.max(start);
            let b = b.min(end);
            if a >= b {
                continue;
            }
            delta[cuts.partition_point(|&x| x <= a) - 1] += 1;
            delta[cuts.partition_point(|&x| x < b)] -= 1;
        }
        let mut active = 0;
        for (s, d) in slices.iter_mut().zip(delta) {
            active += d;
            if active > 0 {
                s.tracks.insert(t.id);
            }
        }
    }
    // A section's hook was usually heard long before its lead-in. Look for it
    // in the song so far, up to 256 bars, while activity stays local.
    let mut motifs_limited = false;
    if around_marker {
        let from = meter.bar_tick((first + bars).saturating_sub(256));
        let mut budget = WORK_PER_REQUEST;
        for t in &p.tracks {
            if t.muted
                || focus.is_some_and(|id| id != t.id)
                || (solo && !Track::solo_audible(t, &p.tracks))
            {
                continue;
            }
            let w = inspect_range(t, from, from, end, drums.contains(&t.id), &mut budget);
            if w.clipped {
                motifs_limited = true;
            } else {
                motifs.extend(cells(t.id, &w.attacks, &meter));
            }
        }
    }
    motifs.sort_unstable_by_key(|c| {
        (
            !c.melodic,
            std::cmp::Reverse(c.count),
            c.first.tick,
            c.track,
            c.shape,
        )
    });
    let mut out = json!({"start_tick":start,"end_tick":end,"work_limited":partial,"more":end<total,
        "scope":"Enabled score layers and audio placements. No mix, routing, pedal or sound inference. Limited tracks omitted."});
    if name != "analyze_energy_curve" {
        let mut rows = vec![];
        for melodic in [true, false] {
            rows.extend(
                motifs
                    .iter()
                    .filter(|c| c.melodic == melodic)
                    .take(6)
                    .map(|c| c.report(&meter, &sections)),
            );
        }
        out["motifs_truncated"] = json!(motifs_limited || rows.len() < motifs.len());
        out["motifs"] = json!(rows);
    }
    if name == "get_musical_memory" {
        out["journal"] = decisions(p, host.project_path());
    }
    if name == "analyze_energy_curve" {
        out["measure"] = json!(
            "Active tracks + ln(1 + velocity-weighted attacks per quarter). Compare within the score only."
        );
        out["curve"]=json!(slices.iter().map(|s|json!({"bar":meter.bar_index(s.start)+1,"start_tick":s.start,"end_tick":s.end,
            "layers":s.tracks.len(),"attacks":s.attacks,"mean_velocity":(s.attacks>0).then(||s.velocity as f64/s.attacks as f64),
            "energy":s.energy()})).collect::<Vec<_>>());
    }
    if matches!(name, "analyze_song_structure" | "plan_arrangement") {
        let mut rows = vec![];
        let mut previous = BTreeSet::new();
        let mut prior_energy = None;
        let mut i = 0;
        while i < slices.len() {
            let at = slices[i].start;
            let k = sections.partition_point(|s| s.start_tick <= at);
            let section = k.checked_sub(1).map(|j| &sections[j]);
            let until = sections.get(k).map_or(end, |s| s.start_tick.min(end));
            let mut layers = BTreeSet::new();
            let mut energy = 0.;
            while i < slices.len() && slices[i].start < until {
                let s = &slices[i];
                layers.extend(s.tracks.iter().copied());
                energy += s.energy() * (s.end - s.start) as f64;
                i += 1;
            }
            energy /= (until - at) as f64;
            rows.push(json!({"marker_id":section.map(|s|s.marker_id),"name":section.map(|s|&s.name),
                "start_tick":at,"end_tick":until,"tracks":layers,"enter":layers.difference(&previous).collect::<Vec<_>>(),
                "exit":previous.difference(&layers).collect::<Vec<_>>(),"energy":energy,
                "energy_change":prior_energy.map(|e:f64|energy-e)}));
            previous = layers;
            prior_energy = Some(energy);
        }
        out["sections"] = json!(rows);
    }
    if let Some((lead, at)) = transition {
        if partial {
            return Err("Incomplete scan. Narrow the bars or track before planning.".into());
        }
        let i = cuts.binary_search(&at).unwrap();
        let before: BTreeSet<_> = slices[..i]
            .iter()
            .rev()
            .take_while(|s| s.end > lead)
            .flat_map(|s| s.tracks.iter().copied())
            .collect();
        let after = &slices[i].tracks;
        // A pickup that first completes on or after this marker is not yet
        // an earlier four-attack phrase, even if the section later repeats it.
        let anchor = motifs
            .iter()
            .find(|c| c.melodic && c.first_last_attack < at);
        let (idea, tracks) = match args["goal"].as_str().unwrap() {
            "lift" => {
                let kit: Vec<_> = before
                    .intersection(&drums)
                    .filter(|t| after.contains(t))
                    .copied()
                    .collect();
                if kit.is_empty() {
                    (
                        "Save a layer for the entry. Compare the new entrance against a sustained lead-in.",
                        after.difference(&before).copied().collect(),
                    )
                } else {
                    (
                        "Try resting the drums in the lead-in, then restore the pulse on entry. Check the hook still reads.",
                        kit,
                    )
                }
            }
            "release" => (
                "Let the hook ring through the boundary. Thin a continuing backing layer on entry.",
                before
                    .intersection(after)
                    .filter(|&&t| anchor.is_none_or(|c| c.track != t))
                    .copied()
                    .collect(),
            ),
            _ if anchor.is_none() => (
                "No complete earlier melodic cell was identified. Choose an earlier phrase by ear, or introduce a new idea.",
                vec![],
            ),
            _ => (
                "Answer an earlier phrase in a gap. Keep the opening intervals and vary the landing.",
                anchor.iter().map(|c| c.track).collect(),
            ),
        };
        let target = sections
            .iter()
            .find(|s| Some(s.marker_id) == args["marker_id"].as_u64())
            .ok_or("Unknown marker")?;
        let mut request = json!({"marker_id":target.marker_id});
        for key in ["compare_to", "track", "offset"] {
            if let Some(v) = args.get(key) {
                request[key] = v.clone();
            }
        }
        let mut brief = super::read(p, request.as_object().unwrap())?;
        if brief["reference"]["start_tick"]
            .as_u64()
            .is_some_and(|r| r >= at)
        {
            return Err("compare_to must identify an earlier section.".into());
        }
        let reference = args
            .get("groove_reference_track")
            .map(|v| resolve_track_id_value(p, v))
            .transpose()?;
        let mut incomplete = !brief["next_offset"].is_null()
            || brief["section"]["complete_span"] != true
            || brief["reference"]["complete_span"] == false
            || end < target.end_tick;
        let until = brief["section"]["inspected_until_tick"]
            .as_u64()
            .unwrap_or(end);
        let mut clip_budget = WORK_PER_REQUEST;
        for row in brief["tracks"].as_array_mut().into_iter().flatten() {
            let Some(t) = row["track_id"].as_u64().and_then(|id| p.track(id)) else {
                continue;
            };
            let mut clips = vec![];
            let mut limited = false;
            // Freeze parks the editable source clips; expose the same print
            // that the engine plays and the section statistics above inspect.
            let midi_clips = if t.is_frozen() {
                &[]
            } else {
                t.clips.as_slice()
            };
            for (id, start, len, muted, midi) in midi_clips
                .iter()
                .map(|c| (c.id, c.start_tick, c.length_ticks, c.muted, true))
                .chain(
                    t.playback_audio_clips()
                        .iter()
                        .map(|c| (c.id, c.start_tick, c.length_ticks, c.muted, false)),
                )
            {
                if clip_budget == 0 {
                    limited = true;
                    break;
                }
                clip_budget -= 1;
                if start >= until || start.saturating_add(len) <= at {
                    continue;
                }
                if clips.len() == 16 {
                    limited = true;
                    break;
                }
                let linked = if midi { p.linked_copies(id) } else { &[] };
                limited |= linked.len() > 16;
                clips.push(json!({"clip_id":id,"kind":if midi{"midi"}else{"audio"},"muted":muted,
                    "range_ticks":[start,start.saturating_add(len)],"linked_copies":linked.iter().take(16).collect::<Vec<_>>()}));
            }
            row["clips"] = json!(clips);
            row["clips_limited"] = json!(limited);
            row["frozen"] = json!(t.is_frozen());
            row["enabled_path"] = json!(
                master_path_during(p, t, [at, until])
                    && (!solo || Track::solo_audible(t, &p.tracks))
            );
            incomplete |= limited
                || row["target"]["work_limited"] == true
                || row["reference"]["work_limited"] == true;
        }
        brief["bar_range"] = json!([
            meter.bar_index(at) + 1,
            meter.bar_index(target.end_tick.saturating_sub(1)) + 1
        ]);
        brief["groove_reference_track"] = json!(reference);
        brief["journal"] = decisions(p, host.project_path());
        brief["incomplete"] = json!(incomplete);
        brief["source"] = json!(
            "Score and placement. Confirm ambiguous labels by ID. Current explicit instructions take precedence over journal preferences."
        );
        out["brief"] = brief;
        out["plan"] = json!({"goal":args["goal"],"lead_in":[lead,at],"entry":[at,slices[i].end],
            "suggestion":idea,"candidate_tracks":tracks,"anchor":anchor.map(|c|c.report(&meter,&sections)),
            "next":"Check linked copies and explicit constraints. Use batch preserve, keep_previous:true and a musical description. Compare only when access.can_compare."});
    }
    Ok(out)
}

/// Poly pressure belongs to the sounding key, unlike CC, bend and channel pressure.
fn motif_pressure(
    t: &Track,
    n: &Attack,
    budget: &mut u64,
) -> Result<Vec<daw_core::MidiControlPoint>, String> {
    let clip = &t.clips[n.clip_index];
    if clip.control_events.is_empty() {
        return Ok(vec![]);
    }
    let limit = "Phrase expression exceeds the scan budget.";
    *budget = budget
        .checked_sub(clip.control_events.len() as u64)
        .ok_or(limit)?;
    let gate = n.source_start..n.source_start + (n.until - n.tick);
    let mut points: Vec<_> = clip
        .control_events
        .iter()
        .copied()
        .filter(|p| {
            p.kind == daw_core::MidiControlKind::PolyPressure(n.pitch)
                && p.channel.unwrap_or(t.midi_output_channel) == n.channel
                && gate.contains(&p.tick)
        })
        .collect();
    if points.is_empty() {
        return Ok(points);
    }
    points.sort_by_key(|p| p.tick);
    // A key gesture can belong to voices in overlapping clips as well.
    // Use playback gates so repeats, mutes and cropped releases match the synth.
    let absolute = |p: &daw_core::MidiControlPoint| n.tick + (p.tick - n.source_start);
    for (index, c) in t.clips.iter().enumerate() {
        *budget = budget.checked_sub(1).ok_or(limit)?;
        if c.muted
            || c.notes.is_empty()
            || c.start_tick >= n.until
            || c.start_tick.saturating_add(c.length_ticks) <= n.tick
        {
            continue;
        }
        let from = n.tick.saturating_sub(c.start_tick);
        let to = (n.until - c.start_tick).min(c.length_ticks);
        let passes = if c.looped {
            let cycle = c.loop_cycle_ticks().max(1);
            to.div_ceil(cycle) - from / cycle
        } else {
            1
        };
        *budget = budget
            .checked_sub(passes.saturating_mul(c.notes.len() as u64))
            .ok_or(limit)?;
        if c.note_occurrences_in(from, to).any(|(other, a, b)| {
            let onset = c.start_tick.saturating_add(a);
            if (index == n.clip_index && onset == n.tick)
                || other.pitch != n.pitch
                || other.channel.unwrap_or(t.midi_output_channel) != n.channel
            {
                return false;
            }
            let i = points.partition_point(|p| absolute(p) < onset);
            points
                .get(i)
                .is_some_and(|p| absolute(p) < c.start_tick.saturating_add(b))
        }) {
            return Err(
                "Overlapping source notes share key pressure. Choose an unambiguous phrase.".into(),
            );
        }
    }
    Ok(points)
}

// Use the same occurrence model as discovery. Never write through a repeating
// clip, delete existing material, or reinterpret drum pitches as melody.
pub(in crate::tools) fn develop(
    host: &mut impl LiveHostBackend,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    if let Some(reason) = host.edit_blocker() {
        return Err(reason);
    }
    host.prepare_preview()?;
    let track = args["track"].as_u64().ok_or("Choose a MIDI track.")?;
    let clip = args["target_clip_id"]
        .as_u64()
        .ok_or("Choose a target clip.")?;
    let source = args["source_tick"].as_u64().ok_or("Supply source_tick.")?;
    let at = args["target_tick"].as_u64().ok_or("Supply target_tick.")?;
    let transpose = args.get("transpose").and_then(Value::as_i64).unwrap_or(0);
    let landing = args.get("final_pitch").and_then(Value::as_u64);
    let scale = if args.get("double_time_span") == Some(&Value::Bool(true)) {
        2
    } else {
        1
    };
    let p = host.project();
    let t = p
        .track(track)
        .filter(|t| t.accepts_clips() && !t.muted && !t.is_frozen())
        .ok_or("Choose an enabled MIDI track.")?;
    let c = p
        .clip(track, clip)
        .filter(|c| {
            !c.muted
                && !c.looped
                && c.offset_ticks == 0
                && c.pattern.is_none()
                && c.takes.is_empty()
                && c.trimmed_takes.is_empty()
                && c.trimmed_notes.is_empty()
        })
        .ok_or("Choose a plain, unlooped, untrimmed destination without takes.")?;
    let drums = crate::plugins::is_drum_track(t);
    let mut budget = WORK_PER_REQUEST;
    let w = inspect_range(
        t,
        source,
        source,
        p.signature_map().shift_bars(source, 2),
        drums,
        &mut budget,
    );
    let notes = w
        .attacks
        .get(..4)
        .ok_or("Need four entrances within two bars.")?;
    if w.clipped
        || notes[0].tick != source
        || notes.windows(2).any(|n| n[0].tick == n[1].tick)
        || w.attacks.get(4).is_some_and(|n| n.tick == notes[3].tick)
        || notes.iter().any(|n| n.channel != notes[0].channel)
    {
        return Err(
            "Choose a complete single-channel phrase with four single-note entrances.".into(),
        );
    }
    if (transpose != 0 || landing.is_some()) && notes.iter().any(|n| !n.pitched) {
        return Err("Preserve drum pitches. Omit transpose and final_pitch.".into());
    }
    let mut edits = vec![];
    let mut pressure = vec![];
    let mut end = at;
    for (i, n) in notes.iter().enumerate() {
        let pitch = if i == 3 {
            landing.map(|v| v as i64)
        } else {
            None
        }
        .unwrap_or(i64::from(n.pitch) + transpose);
        if !(0..=127).contains(&pitch) {
            return Err("Pitch would exceed MIDI range.".into());
        }
        let map = |tick: u64| {
            (tick - source)
                .checked_mul(scale)
                .and_then(|d| at.checked_add(d))
                .ok_or("Invalid target position.")
        };
        let from = map(n.tick)?;
        let until = map(n.until)?;
        end = end.max(until);
        for mut point in motif_pressure(t, n, &mut budget)? {
            point.tick = from + (point.tick - n.source_start) * scale;
            point.kind = daw_core::MidiControlKind::PolyPressure(pitch as u8);
            pressure.push(point);
        }
        edits.push((
            pitch as u8,
            n.velocity,
            from,
            until - from,
            n.recorded_channel,
        ));
    }
    if at < c.start_tick || end > c.start_tick.saturating_add(c.length_ticks) {
        return Err("The entire answer must fit inside the target clip.".into());
    }
    let target = inspect_range(t, at, at, end, drums, &mut budget);
    if target.clipped || !target.spans.is_empty() {
        return Err("Choose an empty passage on this track.".into());
    }
    let start = c.start_tick;
    // An empty MIDI passage may still hold authored controls. Never replace
    // those or assign a pressure gesture to two overlapping answer notes.
    let channel = t.midi_output_channel;
    let owns = |p: &daw_core::MidiControlPoint, edit: &(u8, u8, u64, u64, Option<u8>)| {
        p.kind == daw_core::MidiControlKind::PolyPressure(edit.0)
            && p.channel.unwrap_or(channel) == edit.4.unwrap_or(channel)
            && (edit.2..edit.2 + edit.3).contains(&p.tick)
    };
    if !pressure.is_empty()
        && (pressure
            .iter()
            .any(|p| edits.iter().filter(|e| owns(p, e)).count() != 1)
            || c.control_events.iter().any(|p| {
                let p = daw_core::MidiControlPoint {
                    tick: start.saturating_add(p.tick),
                    ..*p
                };
                edits.iter().any(|e| owns(&p, e))
            }))
    {
        return Err("The answer would share existing key pressure. Choose a clear passage.".into());
    }
    preview::stage(
        host,
        &[json!({"tool":"develop_motif","args":args})],
        EditSync::SEQUENCE,
        format!("{EDIT_LABEL_PREFIX}Develop motif"),
        true,
        preview::Brief {
            description:
                "Compare the returning four attacks and the final landing against the backing."
                    .into(),
            ..Default::default()
        },
        |p, focus, _| {
            let mut ids = vec![];
            for (pitch, velocity, from, duration, channel) in edits {
                ids.push(
                    p.add_note_with_channel(
                        track,
                        clip,
                        pitch,
                        velocity,
                        from - start,
                        duration,
                        channel,
                    )
                    .ok_or("Target unavailable.")?,
                );
            }
            let count = pressure.len();
            for point in &mut pressure {
                point.id = p.allocate_id();
                point.tick -= start;
            }
            let dest = p.clip_mut(track, clip).unwrap();
            dest.notes.sort_by_key(|n| (n.start_tick, n.pitch));
            if !pressure.is_empty() {
                dest.control_events.extend(pressure);
                dest.control_events.sort_by_key(|p| p.dispatch_key());
            }
            *focus = Some((track, Some(clip)));
            Ok(
                json!({"track":track,"clip_id":clip,"source_tick":source,"answer_range":[at,end],"note_ids":ids,"copied_key_pressure_points":count,"transpose":transpose,"time_scale":scale,"final_pitch":landing}),
            )
        },
    )
}
