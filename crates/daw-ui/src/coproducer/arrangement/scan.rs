//! Compare musical events rather than names, clip IDs or serialized projects.
//! Index occupied bars only, so a distant clip never creates a huge timeline.
use super::*;
pub(super) mod energy;
mod transitions;
use daw_core::{MidiNote, SignatureMap, Track};
use std::collections::{BTreeMap, HashMap};

pub(super) struct Report {
    pub energy: energy::Flow,
    pub snapshot: Project,
    pub rows: Vec<Repeat>,
    pub transitions: Vec<Transition>,
    pub limited: bool,
}

pub(super) struct Transition {
    pub name: String,
    pub bar: u64,
    pub start: u64,
    pub choices: [Option<Value>; 3],
}

pub(super) struct Repeat {
    pub track: u64,
    pub name: String,
    pub color: egui::Color32,
    pub source: String,
    pub returns: Vec<Return>,
    pub selected: usize,
    pub bars: u64,
    pub batches: Vec<Value>,
}

pub(super) struct Return {
    pub label: String,
    pub start: u64,
    edit: Bar,
}

impl Repeat {
    pub fn select(&mut self, index: usize, meter: &SignatureMap) {
        self.selected = index;
        self.batches = variations(self.track, &self.returns[index].edit, meter);
    }
}

#[derive(Clone)]
struct Bar {
    number: u64,
    clip: u64,
    local_start: u64,
    notes: Vec<MidiNote>,
    pattern: usize,
}

pub(super) fn scan(project: &Project) -> Report {
    let meter = project.signature_map();
    let (transitions, limited) = transitions::boundaries(project, &meter);
    let mut report = Report {
        energy: energy::Flow::new(project, &meter),
        snapshot: project.clone(),
        rows: Vec::new(),
        transitions,
        limited,
    };
    let mut fill_budget = 400_000;
    let mut budget = 200_000;
    let solo_active = project.tracks.iter().any(|t| t.solo && !t.is_return());
    for track in &project.tracks {
        if track.clips.is_empty() && track.playback_audio_clips().is_empty() {
            continue;
        }
        if !daw_mcp::tools::master_path(project, track)
            || (solo_active && !Track::solo_audible(track, &project.tracks))
        {
            continue;
        }
        let work = if track.is_frozen() {
            0
        } else {
            track.clips.iter().fold(track.clips.len(), |n, c| {
                if c.muted {
                    n
                } else {
                    n.saturating_add(c.notes.len())
                }
            })
        };
        if work > 50_000 || work > budget {
            report.limited = true;
            report.energy.incomplete = true;
            continue;
        }
        budget -= work;
        report.energy.count(track, &meter);
        if !track.accepts_clips() || track.clips.is_empty() {
            continue;
        }
        let bars = index(track, &meter);
        report.energy.offer(track, &bars, &meter);
        for boundary in &mut report.transitions {
            if !transitions::suggest(boundary, track, &bars, &meter, &mut fill_budget) {
                report.limited = true;
            }
        }
        if let Some(row) = find(project, track, &meter, &bars) {
            report.rows.push(row);
        }
    }
    report.energy.finish();
    report
}

fn find(project: &Project, track: &Track, meter: &SignatureMap, bars: &[Bar]) -> Option<Repeat> {
    let (source, length) = best_phrase(bars)?;
    let first = bars[source].number;
    let location = |bar: u64| {
        let tick = meter.bar_tick(bar);
        let mut label = if length == 1 {
            format!("Bar {}", bar + 1)
        } else {
            format!("Bars {}–{}", bar + 1, bar + length as u64)
        };
        let section = project.markers.partition_point(|m| m.tick <= tick);
        if section > 0 {
            let name = &project.markers[section - 1].name;
            label.push_str(" · ");
            label.extend(name.chars().take(48));
        }
        label
    };
    // Keep the first occurrence as a reference. A return only needs its
    // editable bar. Leave a bar for releases when the phrase permits.
    let mut returns = Vec::new();
    let mut next = source + length;
    let pattern = &bars[source..next];
    for (i, window) in bars.windows(length).enumerate().skip(next) {
        if i < next
            || window[length - 1].number - window[0].number != length as u64 - 1
            || !window
                .iter()
                .zip(pattern)
                .all(|(a, b)| a.pattern == b.pattern)
        {
            continue;
        }
        let number = window[0].number;
        returns.push(Return {
            label: location(number),
            start: meter.bar_tick(number),
            edit: window[length.saturating_sub(2)].clone(),
        });
        next = i + length;
    }
    let mut row = Repeat {
        track: track.id,
        name: track.name.clone(),
        color: crate::track_accent_color(track),
        source: location(first),
        bars: length as u64,
        returns,
        selected: 0,
        batches: Vec::new(),
    };
    row.select(row.returns.len() - 1, meter);
    Some(row)
}

fn index(track: &Track, meter: &SignatureMap) -> Vec<Bar> {
    let mut clips: Vec<_> = track.clips.iter().filter(|c| !c.muted).collect();
    clips.sort_unstable_by_key(|c| c.start_tick);
    let mut previous_end = 0;
    let mut bars = Vec::new();
    let mut patterns = HashMap::new();
    for (i, clip) in clips.iter().enumerate() {
        let end = clip.start_tick.saturating_add(clip.length_ticks);
        let overlap =
            previous_end > clip.start_tick || clips.get(i + 1).is_some_and(|c| c.start_tick < end);
        previous_end = previous_end.max(end);
        if overlap
            || clip.looped
            || clip.pattern.is_some()
            || !clip.takes.is_empty()
            || !clip.control_events.is_empty()
            || clip.offset_ticks != 0
            || !clip.trimmed_notes.is_empty()
        {
            continue;
        }
        let mut groups = BTreeMap::<u64, Vec<MidiNote>>::new();
        for &note in &clip.notes {
            if note.start_tick < clip.length_ticks {
                groups
                    .entry(meter.bar_index(clip.start_tick.saturating_add(note.start_tick)))
                    .or_default()
                    .push(note);
            }
        }
        let mut held_until = 0;
        for (number, mut notes) in groups {
            let start = meter.bar_tick(number);
            let stop = meter.bar_tick(number + 1);
            let sig = meter.at(start);
            let held = held_until > start;
            for n in &notes {
                held_until = held_until.max(clip.start_tick.saturating_add(n.end_tick()));
            }
            if held
                || held_until > stop
                || start < clip.start_tick
                || stop > end
                || stop - start != sig.ticks_per_bar()
            {
                continue;
            }
            let key = |n: &MidiNote| {
                (
                    n.start_tick - (start - clip.start_tick),
                    n.pitch,
                    n.channel.unwrap_or(track.midi_output_channel),
                    n.duration_ticks,
                    n.velocity,
                )
            };
            notes.sort_unstable_by_key(key);
            let signature = (
                sig.numerator,
                sig.denominator,
                notes.iter().map(key).collect::<Vec<_>>(),
            );
            let id = patterns.len();
            let pattern = *patterns.entry(signature).or_insert(id);
            bars.push(Bar {
                number,
                clip: clip.id,
                local_start: start - clip.start_tick,
                notes,
                pattern,
            });
        }
    }
    bars
}

// Rank by total coverage, then length and most recent return. Count only
// disjoint occurrences. A repeated one-bar groove stays a one-bar groove.
fn best_phrase(bars: &[Bar]) -> Option<(usize, usize)> {
    let patterns: Vec<_> = bars.iter().map(|b| b.pattern).collect();
    let mut best = None;
    for length in 1..=8.min(bars.len() / 2) {
        let mut seen = HashMap::new();
        for (i, seq) in patterns.windows(length).enumerate() {
            if bars[i + length - 1].number - bars[i].number != length as u64 - 1
                || (1..=length / 2).any(|step| seq[step..] == seq[..length - step])
            {
                continue;
            }
            let (first, last, count) = seen.entry(seq).or_insert((i, i, 1));
            if i < *last + length {
                continue;
            }
            *last = i;
            *count += 1;
            let score = (length * *count, length, i);
            if best.is_none_or(|(old, _)| score > old) {
                best = Some((score, (*first, length)));
            }
        }
    }
    best.map(|(_, result)| result)
}

fn variations(track: u64, bar: &Bar, meter: &SignatureMap) -> Vec<Value> {
    let last = bar.notes.last().expect("indexed bars are occupied");
    let split = bar
        .notes
        .partition_point(|n| n.start_tick < last.start_tick);
    let (earlier, attack) = bar.notes.split_at(split);
    let at = meter.bar_tick(bar.number);
    let half = meter.at(at).ticks_per_beat() / 2;
    let ids: Vec<_> = attack.iter().map(|n| n.id).collect();
    let edit = |ids: &[u64], field: &str, value: i64| {
        json!({"tool":"edit_midi_notes","args":{
            "track":track,"clip_id":bar.clip,"note_ids":ids,(field):value
        }})
    };
    let mut batches = Vec::new();
    let mut propose = |label: &str, description: String, actions: Vec<Value>| {
        batches.push(json!({"label":label,"description":description,"actions":actions}));
    };
    let number = bar.number + 1;
    let voice = if attack.len() > 1 { "chord" } else { "note" };
    let shortest = attack.iter().map(|n| n.duration_ticks).min().unwrap();
    if !earlier.is_empty()
        && earlier
            .iter()
            .all(|n| n.end_tick().saturating_add(half) <= last.start_tick)
    {
        propose(
            "Early pickup",
            format!("Bar {number} · Play the last {voice} half a beat earlier."),
            vec![edit(&ids, "start_delta_ticks", -(half as i64))],
        );
    } else if shortest >= half && attack.iter().all(|n| n.duration_ticks == shortest) {
        let cut = half.min(shortest / 2);
        let gap = if cut == half {
            "half a beat".into()
        } else {
            crate::coproducer::ideas::beat_text(cut, half * 2)
        };
        propose(
            "Leave space",
            format!("Bar {number} · Release the last {voice} {gap} sooner."),
            vec![edit(&ids, "duration_ticks", (shortest - cut) as i64)],
        );
    }
    // One change per distinct velocity preserves the balance inside chords.
    let mut levels = BTreeMap::<u8, Vec<u64>>::new();
    for n in attack {
        levels.entry(n.velocity).or_default().push(n.id);
    }
    let soft = attack.iter().all(|n| n.velocity > 20);
    let delta = if soft { -20 } else { 16 };
    let shaped = levels
        .iter()
        .filter_map(|(&v, ids)| {
            let to = (i64::from(v) + delta).clamp(1, 127);
            (to != i64::from(v)).then(|| edit(ids, "velocity", to))
        })
        .collect();
    let title = if soft {
        "Soft answer"
    } else {
        "Lift the accent"
    };
    let detail = if levels.len() == 1 {
        let v = i64::from(last.velocity);
        format!("Last {voice} velocity · {v} → {}", v + delta)
    } else if soft {
        "Lower each voice of the last chord by 20 velocity units.".into()
    } else {
        "Raise the last chord by up to 16 velocity units per voice.".into()
    };
    propose(title, format!("Bar {number} · {detail}"), shaped);
    batches
}
