//! Read-only sketches. Return regular batch arguments, never a second edit path.
use super::*;
// Spell successive scale degrees with successive letter names, including
// uncommon accidentals in altered minor and sharp/flat keys.
fn spell(key: &str, scale: &[u8; 7]) -> [String; 7] {
    let letters = b"CDEFGAB";
    let first = letters
        .iter()
        .position(|c| *c == key.as_bytes()[0].to_ascii_uppercase())
        .unwrap();
    std::array::from_fn(|i| {
        let index = (first + i) % 7;
        let delta = (scale[i] + 12 - [0, 2, 4, 5, 7, 9, 11][index]) % 12;
        let accidental = match delta {
            0 => "",
            1 => "#",
            2 => "##",
            11 => "b",
            10 => "bb",
            _ => "?",
        };
        format!("{}{accidental}", letters[index] as char)
    })
}

#[derive(serde::Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Request {
    key: Option<String>,
    mode: Option<String>,
    low: Option<Value>,
    high: Option<Value>,
    chord_degree: Option<u8>,
    role: Option<String>,
    pocket: Option<String>,
    density: Option<u8>,
    seed: Option<u64>,
    chromatic: bool,
    repeat: bool,
    track: Option<Value>,
    clip_id: Option<u64>,
    start: Option<Value>,
    bars: Option<u8>,
}

// Inspect sounding gates, not just attacks inside the selection. A chord held
// across the left edge is still a second voice. Resolve inherited channels the
// same way as playback, and never infer a melody from GM kit trigger numbers.
fn ending(t: &Track, clip_id: u64, start: u64, end: u64) -> Result<&daw_core::MidiNote, String> {
    let c = t
        .clips
        .iter()
        .find(|c| c.id == clip_id)
        .ok_or("Unknown phrase clip")?;
    if c.muted || c.looped || c.pattern.is_some() || !c.takes.is_empty() {
        return Err("Choose plain, unmuted, unlooped MIDI".into());
    }
    if c.notes.len() > 75_000 {
        return Err("Phrase clip exceeds the review budget; select a smaller source clip".into());
    }
    let from = start.saturating_sub(c.start_tick);
    let to = end.saturating_sub(c.start_tick).min(c.length_ticks);
    let mut line = c
        .notes
        .iter()
        .filter(|n| n.start_tick < to && n.end_tick().min(c.length_ticks) > from)
        .collect::<Vec<_>>();
    line.sort_unstable_by_key(|n| n.start_tick);
    let last = line
        .last()
        .copied()
        .filter(|n| n.start_tick >= from)
        .ok_or("No phrase attacks in this selection")?;
    let channel = |n: &daw_core::MidiNote| n.channel.unwrap_or(t.midi_output_channel);
    if line.iter().any(|n| crate::plugins::is_drum_note(n))
        || line.windows(2).any(|w| {
            channel(w[0]) != channel(w[1])
                || w[0].start_tick == w[1].start_tick
                || w[0].end_tick().saturating_sub(w[1].start_tick) > u64::from(daw_core::PPQ) / 8
        })
        || last.end_tick() > to
    {
        return Err("Select one pitched monophonic line ending inside the range".into());
    }
    Ok(last)
}

// Bound source work even for loops whose notes all fall outside their cycle.
// Older analyze_harmony implementations have no partial-result indicator.
fn estimate_budget(p: &Project, track: Option<u64>, start: u64, end: u64) -> bool {
    let mut remaining = 75_000u64;
    for t in p
        .tracks
        .iter()
        .filter(|t| track.is_none_or(|id| t.id == id) && !t.muted && !t.is_frozen())
    {
        for c in &t.clips {
            let Some(rest) = remaining.checked_sub(1) else {
                return false;
            };
            remaining = rest;
            if c.muted
                || c.notes.is_empty()
                || c.start_tick >= end
                || c.start_tick.saturating_add(c.length_ticks) <= start
            {
                continue;
            }
            let repeats = if c.looped {
                let cycle = c.loop_cycle_ticks();
                (end.saturating_sub(c.start_tick).min(c.length_ticks))
                    .div_ceil(cycle)
                    .saturating_sub(start.saturating_sub(c.start_tick) / cycle)
            } else {
                1
            };
            let Some(rest) = remaining.checked_sub(repeats.saturating_mul(c.notes.len() as u64))
            else {
                return false;
            };
            remaining = rest;
        }
    }
    true
}

/// Where a bar's attacks fall, in ticks from the barline.
///
/// Every attack starts on the coarsest grid that holds them all, counted in
/// the bar's own beats: three attacks in 4/4 land on beats, five on eighths.
/// An even split would put them between the lines. A counter melody answers
/// up to half a slot late, in whole sixteenths. Only the pocket leaves the grid.
fn onsets(len: u64, beat: u64, count: u64, answers: bool, pocket: i32) -> Vec<u64> {
    let mut grid = beat.max(1);
    while len / grid < count && grid.is_multiple_of(2) {
        grid /= 2;
    }
    let slots = len / grid;
    let base: Vec<u64> = (0..count)
        .map(|i| {
            if slots >= count && len.is_multiple_of(grid) {
                (2 * i * slots + count) / (2 * count) * grid
            } else {
                i * len / count
            }
        })
        .collect();
    let gap = base
        .iter()
        .skip(1)
        .chain([&len])
        .zip(&base)
        .map(|(next, tick)| next - tick)
        .min()
        .unwrap_or(len);
    let sixteenth = u64::from(daw_core::PPQ) / 4;
    let delay = if answers {
        gap / 2 / sixteenth * sixteenth
    } else {
        0
    };
    (0u64..)
        .zip(base)
        .map(|(i, tick)| {
            let tick = tick + delay;
            match pocket {
                1 => tick + gap / 14,
                -1 if i > 0 => tick - gap / 12,
                2 if i % 2 == 1 => tick + gap / 6,
                _ => tick,
            }
        })
        .collect()
}

pub(super) fn suggest(
    p: &Project,
    args: &Map<String, Value>,
    phrases: bool,
) -> Result<Value, String> {
    let r: Request =
        serde_json::from_value(Value::Object(args.clone())).map_err(|e| e.to_string())?;
    let meter = p.signature_map();
    let start = r
        .start
        .as_ref()
        .map(|v| parse_position(v, &meter))
        .transpose()?
        .unwrap_or(0);
    let bars = r.bars.unwrap_or(1);
    if !(1..=8).contains(&bars) || start != meter.bar_tick(meter.bar_index(start)) {
        return Err("Choose a bar boundary and 1 to 8 bars".into());
    }
    let end = meter.shift_bars(start, i64::from(bars));
    if end <= start {
        return Err("Invalid phrase bounds".into());
    }
    let track = r
        .track
        .as_ref()
        .map(|_| resolve_track_id(p, args, "track"))
        .transpose()?;
    let source = track.and_then(|id| p.track(id));
    let last = if phrases {
        if let Some(t) = source
            && (!t.accepts_clips() || t.muted || crate::plugins::is_drum_track(t))
        {
            return Err("Choose an editable, unmuted pitched track for the audition".into());
        }
        if let Some(clip) = r.clip_id {
            Some(ending(
                source.ok_or("Supply the track and clip_id for an existing phrase")?,
                clip,
                start,
                end,
            )?)
        } else {
            if let Some(t) = source
                && (t.clips.iter().any(|c| {
                    c.start_tick < end && c.start_tick.saturating_add(c.length_ticks) > start
                }) || t
                    .audio_clips
                    .iter()
                    .any(|c| c.start_tick < end && c.end_tick() > start))
            {
                return Err("Destination span is occupied. Give clip_id for an existing ending or choose a free span or track.".into());
            }
            None
        }
    } else {
        None
    };
    // A named track is real evidence, not just a destination label. For a new
    // empty sketch only, permit a clearly labeled arrangement-wide fallback.
    let mut estimate_scope = None;
    let estimate = if r.key.is_none() {
        let mut scan = json!({"start":{"ticks":start},"bars":bars});
        if let Some(id) = track {
            scan["track"] = json!(id);
        }
        let key = |a: &Value| -> Result<Option<String>, String> {
            if !estimate_budget(p, a.get("track").and_then(Value::as_u64), start, end) {
                return Err(
                    "Harmony review was work-limited; supply the intended key or narrow the range"
                        .into(),
                );
            }
            let h = context::harmony(p, a.as_object().unwrap())?;
            if h["partial"] == true {
                return Err(
                    "Harmony review was work-limited; supply the intended key or narrow the range"
                        .into(),
                );
            }
            Ok(h["key_estimate"].as_str().map(str::to_owned))
        };
        let mut found = key(&scan)?;
        estimate_scope = Some(if track.is_some() { "track" } else { "project" });
        if found.is_none() && phrases && last.is_none() && track.is_some() {
            scan.as_object_mut().unwrap().remove("track");
            found = key(&scan)?;
            estimate_scope = Some("project_fallback");
        }
        Some(found.ok_or("Supply key, e.g. Eb, when the selected MIDI does not establish a key")?)
    } else {
        None
    };
    let (fallback, mode) = estimate
        .as_deref()
        .and_then(|s| s.split_once(' '))
        .unwrap_or(("C", "major"));
    let key = r.key.as_deref().unwrap_or(fallback);
    if !matches!(key.as_bytes(),[b'A'..=b'G'|b'a'..=b'g']|[b'A'..=b'G'|b'a'..=b'g',b'#'|b'b']) {
        return Err("Use a tonic such as C#, F or Bb".into());
    }
    let root = parse_pitch(&json!(format!("{key}4")))? % 12;
    let mode = r.mode.as_deref().unwrap_or(mode);
    let intervals = match mode {
        "major" | "ionian" => [0, 2, 4, 5, 7, 9, 11],
        "minor" | "aeolian" => [0, 2, 3, 5, 7, 8, 10],
        "harmonic_minor" => [0, 2, 3, 5, 7, 8, 11],
        "dorian" => [0, 2, 3, 5, 7, 9, 10],
        "phrygian" => [0, 1, 3, 5, 7, 8, 10],
        "lydian" => [0, 2, 4, 6, 7, 9, 11],
        "mixolydian" => [0, 2, 4, 5, 7, 9, 10],
        "locrian" => [0, 1, 3, 5, 6, 8, 10],
        _ => return Err("Unknown mode".into()),
    };
    let scale = intervals.map(|s| (root + s) % 12);
    let degree = r.chord_degree.unwrap_or(1);
    if !(1..=7).contains(&degree) {
        return Err("chord_degree must be 1..7".into());
    }
    let chord = [0, 2, 4, 6].map(|i| scale[(usize::from(degree) - 1 + i) % 7]);
    let role = r.role.as_deref().unwrap_or("hook");
    let (bottom, top) = match role {
        "bass" => (28, 48),
        "hook" => (60, 79),
        "counter_melody" => (55, 74),
        _ => return Err("Unknown role".into()),
    };
    let (bottom, top) = if let Some(n) = last
        && r.role.is_none()
    {
        (
            n.pitch.saturating_sub(12),
            n.pitch.saturating_add(12).min(127),
        )
    } else {
        (bottom, top)
    };
    let low = r
        .low
        .as_ref()
        .map(parse_pitch)
        .transpose()?
        .unwrap_or(bottom);
    let high = r.high.as_ref().map(parse_pitch).transpose()?.unwrap_or(top);
    if low > high {
        return Err("low must not exceed high".into());
    }
    let pitches = (low..=high)
        .filter(|n| scale.contains(&(n % 12)))
        .collect::<Vec<_>>();
    let names = spell(key, &scale);
    let degrees=scale.iter().enumerate().map(|(i,&pc)|json!({"degree":i+1,"name":names[i],"pitch_class":pc,"chord_member":chord.iter().position(|x|*x==pc).map(|i|2*i+1),
        "pitches":pitches.iter().filter(|&&n|n%12==pc).collect::<Vec<_>>()})).collect::<Vec<_>>();
    let mut result = json!({"key":key,"mode":mode,"estimate":estimate,"estimate_scope":estimate_scope,"degrees":degrees,"chord_degree":degree,"chord_tones":([0,2,4,6].map(|i|&names[(usize::from(degree)-1+i)%7])),"available":pitches,"register":[low,high]});
    if !phrases {
        return Ok(result);
    }
    if pitches.is_empty() {
        return Err("No scale pitches in this register".into());
    }
    result["audition_preview"] = json!({"action":"prepare","compare_all":true,"matched":true,"start":{"ticks":start},"bars":bars});
    if let (Some(clip), Some(id), Some(last)) = (r.clip_id, track, last) {
        let mut ideas = Vec::new();
        let mut offer = |label: &str, change: Value| {
            let mut edit = json!({"track":id,"clip":clip,"note_ids":[last.id]});
            edit.as_object_mut()
                .unwrap()
                .extend(change.as_object().unwrap().clone());
            ideas.push(json!({"name":label,"batch":{"dry_run":true,"keep_previous":true,"label":label,"actions":[{"tool":"edit_midi_notes","args":edit}]}}));
        };
        if last.duration_ticks > 1 {
            offer(
                "Leave a breath",
                json!({"duration_ticks":last.duration_ticks.div_ceil(2),"velocity":last.velocity.saturating_sub(10).max(1)}),
            );
        }
        for (label, above) in [("Lift the ending", true), ("Settle lower", false)] {
            if let Some(pitch) = pitches
                .iter()
                .copied()
                .filter(|&n| n != last.pitch && (n > last.pitch) == above)
                .min_by_key(|n| (!chord[..3].contains(&(n % 12)), n.abs_diff(last.pitch)))
            {
                offer(label, json!({"pitch":pitch}));
            }
        }
        result["candidates"] = json!(ideas);
        result["next"] = json!(
            "Only the final note changes. Compare against keeping the original. Recheck the preview ID after any range repair."
        );
        return Ok(result);
    }
    let count = u64::from(r.density.unwrap_or(if role == "bass" { 3 } else { 4 }));
    if !(1..=16).contains(&count) {
        return Err("density must be 1..16 attacks per bar".into());
    }
    let pocket = match r.pocket.as_deref().unwrap_or("straight") {
        "straight" => 0,
        "behind" => 1,
        "push" => -1,
        "swing" => 2,
        _ => return Err("Unknown pocket".into()),
    };
    let anchor = pitches
        .iter()
        .enumerate()
        .min_by_key(|(i, p)| {
            let priority = chord.iter().position(|c| *c == **p % 12).unwrap_or(4);
            (priority, i.abs_diff(pitches.len() / 2))
        })
        .unwrap()
        .0;
    let seed = r.seed.unwrap_or(0);
    let mut ideas = vec![];
    for (idx, (label, shape)) in [
        ("Pedal and reply", [0, 0, 2, 0, 0, -1, 0, 0]),
        ("Rising question", [0, 1, 2, 4, 3, 2, 1, 2]),
        ("Falling answer", [4, 2, 1, 0, 2, 1, -1, 0]),
    ]
    .into_iter()
    .enumerate()
    {
        let mut notes = vec![];
        let mut state = seed.wrapping_add(idx as u64 * 7919);
        let mut random = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            state >> 32
        };
        let turn = (random() % 3) as i32 - 1;
        for bar in 0..bars {
            let at = meter.shift_bars(start, bar.into());
            let len = meter
                .shift_bars(at, 1)
                .checked_sub(at)
                .filter(|&l| l >= count * 8)
                .ok_or("Bar too short")?;
            let step = len / count;
            let beat = u64::from(daw_core::PPQ) * 4 / u64::from(meter.at(at).denominator.max(1));
            let onsets = onsets(len, beat, count, role == "counter_melody", pocket)
                .into_iter()
                .map(|tick| at - start + tick)
                .collect::<Vec<_>>();
            for (i, &onset) in (0..count).zip(&onsets) {
                let voice = if role == "bass" { "bass" } else { "melody" };
                let slot = if count == 1 {
                    0
                } else {
                    (i * 7 / (count - 1)) as usize
                };
                let mut offset = shape[slot];
                if i > 0 && i + 1 < count && !r.repeat && bar % 2 == 1 {
                    offset += turn;
                }
                if role == "bass" && i == 0 {
                    offset = 0;
                }
                if role == "counter_melody" {
                    offset = 2 - offset;
                }
                if idx == 1 && i == 0 && role != "bass" {
                    offset += 2;
                }
                let pos = (anchor as i32 + offset).clamp(0, pitches.len() as i32 - 1);
                let mut pitch = pitches[pos as usize];
                if r.chromatic && i + 2 == count {
                    pitch = (i16::from(pitches[anchor]) - 1).clamp(low.into(), high.into()) as u8;
                }
                let gate = if role == "bass" {
                    6
                } else if idx == 2 {
                    4
                } else {
                    5
                };
                let duration = (step * gate / 8)
                    .min(
                        onsets
                            .get(i as usize + 1)
                            .copied()
                            .unwrap_or(at - start + len)
                            - onset,
                    )
                    .max(1);
                let velocity = if i == 0 {
                    96
                } else if r.repeat {
                    80 + (i % 3) as u8 * 4
                } else {
                    76 + (random() % 14) as u8
                };
                notes.push(json!({"pitch":pitch,"start":{"ticks":onset},"duration":{"ticks":duration},"velocity":velocity,"role":voice}));
            }
        }
        let preview=track.map(|id|json!({"dry_run":true,"keep_previous":true,"label":label,"actions":[{"tool":"write_midi_notes","args":{"track":id,"clip_start":{"ticks":start},"clip_length":{"ticks":end-start},"auto_extend":false,"notes":notes}}]}));
        ideas.push(json!({"name":label,"notes":notes,"batch":preview}));
    }
    result["candidates"] = json!(ideas);
    result["next"] = json!(
        "Choose a free destination track. Stage preferred candidates with batch, add the resulting preview_id to audition_preview, poll status, check for new IDs after repairs, and ask before applying. Keep the original when preferred. Chromatic notes and repetition are welcome."
    );
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::onsets;

    #[test]
    fn attacks_stay_in_order_inside_the_bar_in_every_meter() {
        for denominator in [1u64, 2, 4, 8, 16, 32] {
            for numerator in 1..=16 {
                let beat = 3840 / denominator;
                let len = beat * numerator;
                for count in (1..=16).filter(|n| len >= n * 8) {
                    for answers in [false, true] {
                        for pocket in [0, 1, -1, 2] {
                            let ticks = onsets(len, beat, count, answers, pocket);
                            let what =
                                format!("{numerator}/{denominator} {count} {answers} {pocket}");
                            assert_eq!(ticks.len() as u64, count, "{what}");
                            assert!(ticks.windows(2).all(|w| w[0] < w[1]), "{what} {ticks:?}");
                            assert!(ticks.last().is_some_and(|&t| t < len), "{what} {ticks:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_straight_pocket_lands_on_the_grid() {
        let bar = |beats, beat, count, answers| onsets(beats * beat, beat, count, answers, 0);
        assert_eq!(bar(4, 960, 3, false), [0, 960, 2880]);
        assert_eq!(bar(4, 960, 4, false), [0, 960, 1920, 2880]);
        assert_eq!(bar(4, 960, 5, false), [0, 960, 1440, 2400, 2880]);
        assert_eq!(bar(3, 960, 4, false), [0, 960, 1440, 2400]);
        assert_eq!(bar(6, 480, 3, false), [0, 960, 1920]);
        assert_eq!(bar(4, 960, 4, true), [480, 1440, 2400, 3360]);
        for count in 1..=16 {
            for answers in [false, true] {
                assert!(bar(4, 960, count, answers).iter().all(|t| t % 240 == 0));
            }
        }
    }
}
