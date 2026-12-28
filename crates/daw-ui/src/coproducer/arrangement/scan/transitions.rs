//! Edits stop at the marker. Audition one extra bar to hear the arrival.
use super::*;

pub(super) fn boundaries(project: &Project, meter: &SignatureMap) -> (Vec<Transition>, bool) {
    let mut result = Vec::new();
    let sections = project.sections();
    let mut previous = ("Start", 0);
    let content_end = project.content_end_tick();
    for section in &sections {
        let cut = section.start_tick;
        let entrance = meter.bar_index(cut);
        let start = meter.bar_tick(entrance.saturating_sub(1));
        if entrance > 0
            && meter.bar_tick(entrance) == cut
            && start >= previous.1
            && cut - start == meter.at(start).ticks_per_bar()
            && cut < content_end
        {
            if result.len() == 128 {
                return (result, true);
            }
            result.push(Transition {
                name: format!("{} → {}", previous.0, section.name),
                bar: entrance - 1,
                start,
                choices: Default::default(),
            });
        }
        previous = (section.name.as_str(), cut);
    }
    (result, false)
}

pub(super) fn suggest(
    t: &mut Transition,
    track: &Track,
    bars: &[Bar],
    meter: &SignatureMap,
    budget: &mut u64,
) -> bool {
    let end = meter.bar_tick(t.bar + 1);
    let beat = meter.at(t.start).ticks_per_beat();
    if let Ok(index) = bars.binary_search_by_key(&t.bar, |b| b.number) {
        let bar = &bars[index];
        let local_end = bar.local_start + (end - t.start);
        if bar.notes.len() <= 64 {
            if t.choices[1].is_none() {
                t.choices[1] = build(track, bar, local_end, beat);
            }
            if t.choices[2].is_none() {
                t.choices[2] = breakdown(track, bar, local_end - beat);
            }
        }
    }
    if t.choices[0].is_some() {
        return true;
    }
    match fill(track, t.start, end, beat, budget) {
        Ok(choice) => {
            t.choices[0] = choice;
            true
        }
        Err(()) => false,
    }
}

pub(super) fn batch(label: &str, track: &Track, detail: &str, actions: Vec<Value>) -> Value {
    json!({"label":label,"description":format!("{} · {detail}",track.name),"actions":actions})
}

// Use a separate clip, even for loops. Never change the shared pattern or
// infer kit mapping from the track name. Bound both source scans and cycles.
fn fill(
    track: &Track,
    start: u64,
    end: u64,
    beat: u64,
    budget: &mut u64,
) -> Result<Option<Value>, ()> {
    let drum_track = daw_mcp::plugins::is_drum_track(track);
    let mut events = Vec::new();
    for clip in &track.clips {
        *budget = budget.checked_sub(1).ok_or(())?;
        if clip.muted
            || clip.notes.is_empty()
            || clip.start_tick >= end
            || clip.start_tick.saturating_add(clip.length_ticks) <= start
        {
            continue;
        }
        let from = start.saturating_sub(clip.start_tick);
        let to = (end - clip.start_tick).min(clip.length_ticks);
        let cycles = if clip.looped {
            let cycle = clip.loop_cycle_ticks().max(1);
            to.div_ceil(cycle).saturating_sub(from / cycle)
        } else {
            1
        };
        *budget = budget
            .checked_sub(cycles.saturating_mul(clip.notes.len() as u64))
            .ok_or(())?;
        for (note, a, b) in clip.note_occurrences_in(from, to) {
            events.push((
                note,
                clip.start_tick.saturating_add(a),
                clip.start_tick.saturating_add(b),
                drum_track || clip.pattern.is_some() || daw_mcp::plugins::is_drum_note(note),
            ));
        }
    }
    let Some(&(hit, _, _, _)) = events
        .iter()
        .filter(|(n, at, _, drum)| *drum && *at >= start && matches!(n.pitch, 37..=50))
        .min_by_key(|(n, _, _, _)| match n.pitch {
            38 | 40 => 0,
            37 | 39 => 1,
            41 | 43 | 45 | 47 | 48 | 50 => 2,
            _ => 3,
        })
    else {
        return Ok(None);
    };
    if hit.velocity < 8 {
        return Ok(None);
    }
    let step = beat / 4;
    let mut notes = Vec::new();
    for i in 1..=3 {
        let at = end - beat + i * step;
        if events
            .iter()
            .any(|(n, a, b, _)| n.pitch == hit.pitch && *a < at + step && *b > at)
        {
            continue;
        }
        let velocity = (u64::from(hit.velocity) * (55 + 15 * i) / 100).clamp(1, 127);
        notes.push(json!({"start":{"ticks":i*step},"duration":{"ticks":step/2},
            "pitch":hit.pitch,"channel":hit.channel,"velocity":velocity}));
    }
    if notes.len() < 2 {
        return Ok(None);
    }
    let detail = format!(
        "Add {} rising hits on the last beat in a separate clip.",
        notes.len()
    );
    Ok(Some(batch(
        "Drum fill",
        track,
        &detail,
        vec![json!({"tool":"write_midi_notes","args":{
            "track":track.id,"clip_start":{"ticks":end-beat},"clip_length":{"ticks":beat},
            "mode":"append","auto_extend":false,"notes":notes
        }})],
    )))
}

pub(super) fn edit(track: &Track, bar: &Bar, ids: Vec<u64>, key: &str, value: Value) -> Value {
    json!({"tool":"edit_midi_notes","args":{"track":track.id,"clip_id":bar.clip,"note_ids":ids,(key):value}})
}

pub(super) fn build(track: &Track, bar: &Bar, end: u64, beat: u64) -> Option<Value> {
    if bar.notes.iter().all(|n| n.end_tick() <= end - beat) {
        return None;
    }
    let mut attacks: Vec<_> = bar.notes.iter().map(|n| n.start_tick).collect();
    attacks.dedup();
    if attacks.len() >= 2 {
        let start = attacks.len().saturating_sub(4);
        let attacks = &attacks[start..];
        // Ramp the peak of each onset. A fixed offset per attack could
        // leave an existing decrescendo falling away from the boundary.
        let peaks: Vec<_> = attacks
            .iter()
            .map(|tick| {
                bar.notes
                    .iter()
                    .filter(|n| n.start_tick == *tick)
                    .map(|n| i16::from(n.velocity))
                    .max()
                    .unwrap()
            })
            .collect();
        let center = (peaks.iter().sum::<i16>() / peaks.len() as i16).clamp(18, 111);
        let mut actions = Vec::new();
        for (i, &tick) in attacks.iter().enumerate() {
            let target = center - 16 + 32 * i as i16 / (attacks.len() - 1) as i16;
            for n in bar.notes.iter().filter(|n| n.start_tick == tick) {
                let velocity = (i16::from(n.velocity) + target - peaks[i]).clamp(1, 127);
                if velocity != i16::from(n.velocity) {
                    actions.push(edit(track, bar, vec![n.id], "velocity", json!(velocity)));
                }
            }
        }
        return (!actions.is_empty()).then(|| {
            batch(
                "Build",
                track,
                &format!(
                    "Raise the peak velocity from {} to {} over the last {} attacks.",
                    center - 16,
                    center + 16,
                    attacks.len()
                ),
                actions,
            )
        });
    }
    // Rearticulate a held chord on its original pitches and channels.
    let cut = end - beat;
    if attacks[0] >= cut
        || bar.notes.iter().any(|n| n.end_tick() != end)
        || daw_mcp::plugins::is_drum_track(track)
        || bar.notes.iter().any(daw_mcp::plugins::is_drum_note)
    {
        return None;
    }
    let shorten = edit(
        track,
        bar,
        bar.notes.iter().map(|n| n.id).collect(),
        "duration_ticks",
        json!(cut - attacks[0]),
    );
    let mut notes = Vec::new();
    for (offset, step, delta) in [
        (0, beat / 2, -16),
        (beat / 2, beat / 4, 0),
        (beat * 3 / 4, beat / 4, 16),
    ] {
        for n in &bar.notes {
            notes.push(json!({"start":{"ticks":cut+offset},"duration":{"ticks":step*3/4},
                "pitch":n.pitch,"channel":n.channel,"velocity":(i16::from(n.velocity)+delta).clamp(1,127)}));
        }
    }
    let pulse = json!({"tool":"write_midi_notes","args":{"track":track.id,"clip_id":bar.clip,
        "auto_extend":false,"mode":"append","notes":notes}});
    Some(batch(
        "Build",
        track,
        "Pulse the held notes three times, getting faster and louder.",
        vec![shorten, pulse],
    ))
}

fn breakdown(track: &Track, bar: &Bar, cut: u64) -> Option<Value> {
    if bar.notes[0].start_tick >= cut {
        return None;
    }
    let mut actions = Vec::new();
    let mut omit = Vec::new();
    for note in &bar.notes {
        if note.start_tick >= cut {
            omit.push(note.id);
        } else if note.end_tick() > cut {
            actions.push(edit(
                track,
                bar,
                vec![note.id],
                "duration_ticks",
                json!(cut - note.start_tick),
            ));
        }
    }
    if !omit.is_empty() {
        actions.push(edit(track, bar, omit, "delete", json!(true)));
    }
    (!actions.is_empty()).then(|| {
        batch(
            "Breakdown",
            track,
            "Leave the final beat empty before the new section.",
            actions,
        )
    })
}
