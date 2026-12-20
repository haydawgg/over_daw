//! Half-open sounding intervals. Chord labels describe pitch sets, never correctness.
use super::*;

const SHAPES: &[(&str, &[u8])] = &[
    ("major", &[0, 4, 7]),
    ("minor", &[0, 3, 7]),
    ("diminished", &[0, 3, 6]),
    ("augmented", &[0, 4, 8]),
    ("sus2", &[0, 2, 7]),
    ("sus4", &[0, 5, 7]),
    ("7", &[0, 4, 7, 10]),
    ("major 7", &[0, 4, 7, 11]),
    ("minor 7", &[0, 3, 7, 10]),
    ("minor major 7", &[0, 3, 7, 11]),
    ("half-diminished 7", &[0, 3, 6, 10]),
    ("diminished 7", &[0, 3, 6, 9]),
    ("9", &[0, 4, 7, 10, 2]),
    ("major 9", &[0, 4, 7, 11, 2]),
    ("minor 9", &[0, 3, 7, 10, 2]),
    ("add9", &[0, 4, 7, 2]),
    ("6", &[0, 4, 7, 9]),
];
const NAMES: [&str; 12] = [
    "C", "C#", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B",
];
const BEAT: u64 = daw_core::PPQ as u64;

struct Note {
    track: u64,
    clip: u64,
    id: u64,
    pitch: u8,
    start: u64,
    end: u64,
    passing: bool,
}
struct Reading {
    root: u8,
    quality: &'static str,
    tones: &'static [u8],
    score: f64,
}
impl Reading {
    fn label(&self) -> String {
        format!("{} {}", NAMES[self.root as usize], self.quality)
    }
    fn degree(&self, pitch: u8) -> Option<usize> {
        self.tones
            .iter()
            .position(|&x| (x + self.root) % 12 == pitch % 12)
    }
}

fn segment(notes: &[&Note], from: u64, to: u64) -> Value {
    let bass = notes[0].pitch;
    let mut weight = [0f64; 12];
    for n in notes {
        let w = &mut weight[usize::from(n.pitch % 12)];
        *w = w.max(if n.passing { 0.2 } else { 1. });
    }
    let total = weight.iter().sum::<f64>();
    let mut matches = Vec::new();
    for root in 0..12u8 {
        if weight[root as usize] == 0. {
            continue;
        }
        for &(quality, tones) in SHAPES {
            let hit = tones
                .iter()
                .map(|&x| weight[usize::from((x + root) % 12)])
                .sum::<f64>();
            if hit < 2. {
                continue;
            }
            // Symmetric pitch-set overlap, plus weak bass evidence to break ties.
            let score = 2. * hit / (total + tones.len() as f64)
                + if root == bass % 12 { 0.025 } else { 0. };
            matches.push(Reading {
                root,
                quality,
                tones,
                score,
            });
        }
    }
    matches.sort_by(|a, b| b.score.total_cmp(&a.score));
    let best = matches.first();
    let gap = matches.get(1).map_or(1., |m| matches[0].score - m.score);
    let confidence = match best {
        None => "insufficient",
        Some(b) if total < 3. || b.score < 0.85 => "low",
        Some(_) if gap < 0.05 => "ambiguous",
        Some(b) if b.score >= 1. => "high",
        _ => "moderate",
    };
    let evidence=notes.iter().take(32).map(|n|{
        let role=if n.passing {"passing_candidate"} else if best.is_none() {"undetermined"}
          else if best.and_then(|b|b.degree(n.pitch)).is_some() {"chord_tone"}
          else if n.end-n.start>=BEAT/2 {"sustained_tension"} else {"non_chord_tone"};
        json!({"track":n.track,"clip_id":n.clip,"note_id":n.id,"pitch":n.pitch,"name":format_pitch(n.pitch),"role":role})
    }).collect::<Vec<_>>();
    json!({"start_tick":from,"end_tick":to,"chord":best.map(Reading::label),
        "confidence":confidence,"bass":format_pitch(bass),"bass_pitch":bass,
        "inversion":best.and_then(|b|b.degree(bass)),
        "alternates":matches.iter().skip(1).take(3).map(Reading::label).collect::<Vec<_>>(),
        "notes":evidence,"notes_total":notes.len()})
}

fn visible<'a>(p: &'a Project, mut t: &'a Track) -> bool {
    if t.is_frozen()
        || (p.tracks.iter().any(|v| v.solo && !v.is_return()) && !Track::solo_audible(t, &p.tracks))
    {
        return false;
    }
    for _ in 0..=p.tracks.len() {
        if t.muted || t.volume == 0. {
            return false;
        }
        let Some(bus) = t.output_bus.and_then(|id| p.track(id)) else {
            return true;
        };
        t = bus;
    }
    false
}

pub(in crate::tools) fn harmony(p: &Project, a: &Map<String, Value>) -> Result<Value, String> {
    let tid = a
        .get("track")
        .map(|_| resolve_track_id(p, a, "track"))
        .transpose()?;
    let (start, limit) = window(p, a, 0)?;
    let meter = p.signature_map();
    let end = a
        .get("end")
        .map(|v| parse_position(v, &meter))
        .transpose()?
        .unwrap_or(limit);
    if end <= start || end > limit {
        return Err("end must fall inside the requested bar window after start".into());
    }
    let mut notes = Vec::new();
    let mut partial = false;
    let mut remaining = 50_000_u64;
    'tracks: for t in p
        .tracks
        .iter()
        .filter(|t| tid.is_none_or(|id| id == t.id) && visible(p, t))
    {
        let rack = beat_report::rack_pitches(t);
        let drums = crate::plugins::is_drum_track(t);
        for c in t.clips.iter().filter(|c| {
            !c.muted && c.start_tick < end && c.start_tick.saturating_add(c.length_ticks) > start
        }) {
            // Bound scans even for loop cycles with no playable attacks.
            if c.notes.is_empty() {
                continue;
            }
            let cycle = c.loop_cycle_ticks().max(1);
            let repeats = if c.looped {
                (end - c.start_tick)
                    .min(c.length_ticks)
                    .div_ceil(cycle)
                    .saturating_sub(start.saturating_sub(c.start_tick) / cycle)
            } else {
                1
            };
            let cost = repeats.saturating_mul(c.notes.len() as u64);
            if cost > remaining {
                partial = true;
                break 'tracks;
            }
            remaining -= cost;
            let first = notes.len();
            for (n, x, y) in
                c.note_occurrences_in(start.saturating_sub(c.start_tick), end - c.start_tick)
            {
                let pitch = if drums || c.pattern.is_some() {
                    let Some(i) = n
                        .pitch
                        .checked_sub(RACK_BASE_KEY)
                        .map(usize::from)
                        .filter(|&i| i < rack.mapped.len())
                    else {
                        continue;
                    };
                    let Some(pitch) = rack.mapped[i].filter(|_| !rack.muted[i]) else {
                        continue;
                    };
                    pitch
                } else if crate::plugins::is_drum_note(n) {
                    continue;
                } else {
                    n.pitch
                };
                notes.push(Note {
                    track: t.id,
                    clip: c.id,
                    id: n.id,
                    pitch,
                    start: c.start_tick.saturating_add(x).max(start),
                    end: c.start_tick.saturating_add(y).min(end),
                    passing: false,
                });
            }
            let line = &mut notes[first..];
            line.sort_by_key(|n| n.start);
            for i in 1..line.len().saturating_sub(1) {
                let (a, b, c) = (&line[i - 1], &line[i], &line[i + 1]);
                line[i].passing = b.end - b.start <= BEAT / 2
                    && a.end <= b.start
                    && b.end <= c.start
                    && b.start - a.end <= BEAT / 4
                    && c.start - b.end <= BEAT / 4
                    && a.pitch.abs_diff(b.pitch) <= 2
                    && b.pitch.abs_diff(c.pitch) <= 2
                    && (a.pitch < b.pitch && b.pitch < c.pitch
                        || a.pitch > b.pitch && b.pitch > c.pitch);
            }
        }
    }
    let mut weights = [0.; 12];
    let mut bars = BTreeMap::new();
    let mut events = BTreeMap::<u64, Vec<(bool, usize)>>::new();
    for (i, n) in notes.iter().enumerate() {
        events.entry(n.start).or_default().push((true, i));
        events.entry(n.end).or_default().push((false, i));
        let mut pos = n.start;
        while pos < n.end {
            let bar = meter.bar_index(pos);
            let next = meter.bar_tick(bar + 1).min(n.end);
            if next <= pos {
                break;
            }
            let pc = usize::from(n.pitch % 12);
            let len = (next - pos) as f64;
            bars.entry(bar + 1).or_insert([0.; 12])[pc] += len;
            weights[pc] += len;
            pos = next;
        }
    }
    let mut active = BTreeMap::new();
    let mut last = start;
    let mut segments = vec![];
    let mut budget = 1024usize;
    for (at, changes) in events {
        if at > last && !active.is_empty() {
            if segments.len() >= 256 || active.len().min(32) > budget {
                partial = true;
                break;
            }
            let sounding = active.values().copied().take(128).collect::<Vec<_>>();
            partial |= active.len() > 32;
            budget -= active.len().min(32);
            segments.push(segment(&sounding, last, at));
        }
        for (on, i) in changes {
            let key = (notes[i].pitch, i);
            if on {
                active.insert(key, &notes[i]);
            } else {
                active.remove(&key);
            }
        }
        last = at;
    }
    Ok(
        json!({"key_estimate":estimate(&weights,false),"bars":bars.iter().map(|(bar,w)|json!({"bar":bar,"triad":estimate(w,true)})).collect::<Vec<_>>(),
    "segments":segments,"partial":partial,"start_tick":start,"end_tick":end,
    "basis":"MIDI gates and named rack pitches. Static mute, volume, bus and solo state. No audio, pedal, tuning or automation analysis. Inversion 0 means root, null means unknown or non-chord bass. Tension and passing motion are possibilities, not errors."}),
    )
}
