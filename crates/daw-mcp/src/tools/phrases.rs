//! Read-only sketches. Return regular batch arguments, never a second edit path.
use super::*;
const NAMES: [&str; 12] = [
    "C", "C#", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B",
];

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
    start: Option<Value>,
    bars: Option<u8>,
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
    let estimate = if r.key.is_none() {
        let scan = json!({"start":{"ticks":start},"bars":bars});
        let h = context::harmony(p, scan.as_object().unwrap())?;
        Some(
            h["key_estimate"]
                .as_str()
                .ok_or("Supply key, e.g. Eb, when the MIDI does not establish a key")?
                .to_owned(),
        )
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
    let degrees=scale.iter().enumerate().map(|(i,&pc)|json!({"degree":i+1,"name":NAMES[pc as usize],"pitch_class":pc,"chord_member":chord.iter().position(|x|*x==pc).map(|i|2*i+1),
        "pitches":pitches.iter().filter(|&&n|n%12==pc).collect::<Vec<_>>()})).collect::<Vec<_>>();
    let mut result = json!({"key":key,"mode":mode,"estimate":estimate,"degrees":degrees,"chord_degree":degree,"chord_tones":chord.map(|pc|NAMES[pc as usize]),"available":pitches,"register":[low,high]});
    if !phrases {
        return Ok(result);
    }
    if pitches.is_empty() {
        return Err("No scale pitches in this register".into());
    }
    let track = r
        .track
        .as_ref()
        .map(|_| resolve_track_id(p, args, "track"))
        .transpose()?;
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
            for i in 0..count {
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
                let delay = if role == "counter_melody" {
                    step / 3
                } else if idx == 1 && i % 2 == 1 {
                    step / 5
                } else {
                    0
                };
                let shift = match pocket {
                    1 => step / 14,
                    2 if i % 2 == 1 => step / 6,
                    _ => 0,
                };
                let push = if pocket == -1 && i > 0 { step / 12 } else { 0 };
                let onset = at - start + i * len / count + delay + shift - push;
                let gate = if role == "bass" {
                    6
                } else if idx == 2 {
                    4
                } else {
                    5
                };
                let duration = (step * gate / 8)
                    .min(at - start + (i + 1) * len / count - onset)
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
    result["audition_preview"] = json!({"action":"prepare","compare_all":true,"matched":true,"start":{"ticks":start},"bars":bars});
    result["next"] = json!(
        "Choose a free destination track. Stage preferred candidates with batch, add the resulting preview_id to audition_preview, compare with the original and ask before applying. Chromatic notes and repetition are welcome."
    );
    Ok(result)
}
