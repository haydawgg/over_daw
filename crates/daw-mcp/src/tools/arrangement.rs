//! Read-only arrangement evidence. Do not infer a section's purpose from its
//! title, mistake a clip placement for audible sound, or grade repetition.
use super::*;
use daw_core::{SignatureMap, SongSection};

pub(super) mod song;

const TRACKS: usize = 8;
const BARS: i64 = 32;
const WORK_PER_TRACK: u64 = 75_000;
const WORK_PER_REQUEST: u64 = 200_000;

#[derive(Clone, Copy)]
struct Attack {
    tick: u64,
    pitch: u8,
    channel: u8,
    pitched: bool,
    velocity: u8,
    until: u64,
    recorded_channel: Option<u8>,
    clip_index: usize,
    source_start: u64,
}

#[derive(Default)]
struct Window {
    attacks: Vec<Attack>,
    before: Option<u64>,
    held: usize,
    release: Option<u64>,
    spans: Vec<[u64; 2]>,
    audio: usize,
    audio_across: usize,
    audio_end: Option<u64>,
    clipped: bool,
}

fn section_info(s: &SongSection, meter: &SignatureMap) -> Value {
    let until = s.end_tick.min(meter.shift_bars(s.start_tick, BARS));
    json!({"marker_id":s.marker_id,"name":s.name,"start_tick":s.start_tick,"end_tick":s.end_tick,
        "position":meter.position(s.start_tick).to_string(),"inspected_until_tick":until,
        "complete_span":until == s.end_tick})
}

fn inspect(
    t: &Track,
    s: &SongSection,
    meter: &SignatureMap,
    drums: bool,
    request_budget: &mut u64,
) -> Window {
    let boundary = s.start_tick;
    let start = meter.shift_bars(boundary, -1);
    let end = s.end_tick.min(meter.shift_bars(boundary, BARS));
    inspect_range(t, start, boundary, end, drums, request_budget)
}

fn inspect_range(
    t: &Track,
    start: u64,
    boundary: u64,
    end: u64,
    drums: bool,
    request_budget: &mut u64,
) -> Window {
    let mut w = Window::default();
    let allowance = (*request_budget).min(WORK_PER_TRACK);
    let mut budget = allowance;
    if !t.is_frozen() {
        for (clip_index, c) in t.clips.iter().enumerate() {
            if budget == 0 {
                w.clipped = true;
                break;
            }
            budget -= 1;
            if c.muted
                || c.notes.is_empty()
                || c.start_tick >= end
                || c.start_tick.saturating_add(c.length_ticks) <= start
            {
                continue;
            }
            let from = start.saturating_sub(c.start_tick);
            let to = (end - c.start_tick).min(c.length_ticks);
            let repeats = if c.looped {
                let cycle = c.loop_cycle_ticks().max(1);
                to.div_ceil(cycle).saturating_sub(from / cycle)
            } else {
                1
            };
            // Bound source-note scans as well as returned events: a loop with
            // notes outside its playable cycle can consume work without output.
            let cost = repeats.saturating_mul(c.notes.len() as u64);
            if cost > budget {
                w.clipped = true;
                break;
            }
            budget -= cost;
            for (n, a, b) in c.note_occurrences_in(from, to) {
                let at = c.start_tick.saturating_add(a);
                let stop = c.start_tick.saturating_add(b);
                if stop > boundary {
                    w.spans.push([at, stop]);
                    w.release = Some(w.release.unwrap_or_default().max(stop));
                }
                if at < boundary {
                    if at >= start {
                        w.before = Some(w.before.map_or(at, |v| v.max(at)));
                    }
                    if stop > boundary {
                        w.held += 1;
                    }
                } else {
                    w.attacks.push(Attack {
                        tick: at,
                        clip_index,
                        source_start: n.start_tick,
                        velocity: n.velocity,
                        until: stop,
                        recorded_channel: n.channel,
                        pitch: n.pitch,
                        channel: n.channel.unwrap_or(t.midi_output_channel),
                        pitched: !drums && c.pattern.is_none() && !crate::plugins::is_drum_note(n),
                    });
                }
            }
        }
    }
    for c in t.playback_audio_clips() {
        if budget == 0 {
            w.clipped = true;
            break;
        }
        budget -= 1;
        if !c.muted && c.start_tick < end && c.end_tick() > boundary {
            w.audio_end = Some(w.audio_end.unwrap_or_default().max(c.end_tick()));
            w.spans.push([c.start_tick, c.end_tick()]);
            w.audio += 1;
            w.audio_across += usize::from(c.start_tick < boundary);
        }
    }
    *request_budget -= allowance - budget;
    w.attacks
        .sort_unstable_by_key(|n| (n.tick, n.pitch, n.channel));
    w
}

fn facts(w: &Window, start: u64, end: u64, meter: &SignatureMap, complete: bool) -> Value {
    let at = |tick: u64| json!({"tick":tick,"position":meter.position(tick).to_string()});
    let quarters = end.saturating_sub(start) as f64 / f64::from(daw_core::PPQ);
    let last = w.release.filter(|_| !w.clipped && complete);
    json!({"last_attack":w.attacks.last().filter(|_|!w.clipped && complete).map(|n|at(n.tick)),
        "last_gate_end":last.map(at),"midi_trailing_rest_ticks":last.map(|t|end.saturating_sub(t)),
        "trailing_rest_ticks":last.filter(|t|w.audio_end.is_none_or(|a|a<=*t)).map(|t|end.saturating_sub(t)),
        "gate_crosses_end":last.map(|t|t>end),"work_limited":w.clipped,"note_attacks":w.attacks.len(),"attacks_per_quarter":(!w.clipped && quarters>0.).then(|| (100.*w.attacks.len() as f64/quarters).round()/100.),
        "last_attack_preceding_bar":w.before.filter(|_|!w.clipped).map(at),"notes_held_across_entry":w.held,
        "first_attack":w.attacks.first().filter(|_|!w.clipped).map(|n|at(n.tick)),"audio_clip_spans":w.audio,"audio_spans_across_entry":w.audio_across})
}

type Shape = [(u64, i16); 3];

/// Consecutive single-pitch *entrances*, not voice extraction from chords.
/// A tied/held note is not a new attack. Ignore constant-note ostinatos;
/// changing velocity/length is allowed because they aren't part of the claim.
fn shapes(notes: &[Attack]) -> impl Iterator<Item = (Shape, Attack)> + '_ {
    notes.windows(4).enumerate().filter_map(move |(index, w)| {
        let first = w[0];
        let last = w[3];
        if !w.iter().all(|n| n.pitched && n.channel == first.channel)
            || index > 0 && notes[index - 1].tick == first.tick
            || notes.get(index + 4).is_some_and(|n| n.tick == last.tick)
            || w.windows(2).any(|p| p[0].tick == p[1].tick)
            || w.iter().all(|n| n.pitch == first.pitch)
        {
            return None;
        }
        Some((
            std::array::from_fn(|i| {
                (
                    w[i + 1].tick - w[i].tick,
                    i16::from(w[i + 1].pitch) - i16::from(w[i].pitch),
                )
            }),
            first,
        ))
    })
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Separate the rhythmic proportions from their absolute tick scale. This
/// recognizes a held-back / double-time answer without float tolerances.
fn proportions(key: Shape) -> (Shape, u64) {
    let unit = gcd(gcd(key[0].0, key[1].0), key[2].0);
    (key.map(|(gap, interval)| (gap / unit, interval)), unit)
}

fn motif(source: &Window, target: &Window, meter: &SignatureMap) -> Option<Value> {
    if source.clipped || target.clipped {
        return None;
    }
    let mut index = HashMap::new();
    for (key, at) in shapes(&source.attacks) {
        let (shape, unit) = proportions(key);
        index.entry(shape).or_insert((at, unit));
    }
    let mut phrases = shapes(&target.attacks);
    let (shape, source_at, source_unit, first, first_unit) = phrases.find_map(|(key, at)| {
        let (shape, unit) = proportions(key);
        let &(from, source_unit) = index.get(&shape)?;
        Some((shape, from, source_unit, at, unit))
    })?;
    let example = |at: Attack, unit: u64| {
        let divisor = gcd(unit, source_unit);
        json!({
            "target_tick":at.tick,"target_position":meter.position(at.tick).to_string(),
            "transpose_semitones":i16::from(at.pitch)-i16::from(source_at.pitch),
            "target_gaps_ticks":shape.map(|x|x.0*unit),
            "target_to_source_timing":{"numerator":unit/divisor,"denominator":source_unit/divisor}
        })
    };
    let mut result = example(first, first_unit);
    result["source_tick"] = json!(source_at.tick);
    result["source_position"] = json!(meter.position(source_at.tick).to_string());
    result["first_source_pitch"] = json!(source_at.pitch);
    result["intervals_semitones"] = json!(shape.map(|x| x.1));
    result["source_gaps_ticks"] = json!(shape.map(|x| x.0 * source_unit));
    // One early literal repeat should not hide a later octave lift or rhythmic
    // expansion in the same section. Only report variants of this very cell.
    let mut seen = vec![(first.pitch, first_unit)];
    result["later_variations"] = json!(
        phrases
            .filter_map(|(key, at)| {
                let (next, unit) = proportions(key);
                if next != shape || seen.contains(&(at.pitch, unit)) {
                    return None;
                }
                seen.push((at.pitch, unit));
                Some(example(at, unit))
            })
            .take(3)
            .collect::<Vec<_>>()
    );
    Some(result)
}

/// A question about the master bounce needs a *possible* route to Master.
/// This is not signal analysis: automation is a possible path, a live direct
/// hardware output is not in the bounce, and a pre-fader send survives a zero
/// source fader. Traverse each bus at most once (including malformed cycles).
pub fn master_path(p: &Project, source: &Track) -> bool {
    master_path_span(p, source, None)
}

/// The same possible-route calculation restricted to a render's musical
/// range. An enabled fader/send lane takes precedence over its static knob;
/// monotonic segment interpolation cannot open a level between two zero
/// endpoints. Include the endpoint held by the stopped transport's tail.
pub(super) fn level_may_open(
    lane: &daw_core::AutomationLane,
    fallback: f32,
    during: Option<[u64; 2]>,
) -> bool {
    if !lane.is_active() {
        return fallback > 0.;
    }
    let Some([start, end]) = during else {
        return true;
    };
    lane.value_at(start).is_some_and(|v| v > 0.)
        || lane.value_at(end).is_some_and(|v| v > 0.)
        || lane
            .points
            .iter()
            .any(|v| (start..=end).contains(&v.tick) && v.value > 0.)
}

fn fader_may_open(p: &Project, t: &Track, during: Option<[u64; 2]>) -> bool {
    level_may_open(&t.volume_automation, t.volume, during)
        && t.vca
            .and_then(|id| p.track(id))
            .filter(|v| v.is_vca())
            .is_none_or(|v| !v.muted && level_may_open(&v.volume_automation, v.volume, during))
}

pub(super) fn send_may_open(t: &Track, ret: u64, level: f32, during: Option<[u64; 2]>) -> bool {
    t.send_automation
        .iter()
        .find(|a| a.return_id == ret && a.lane.is_active())
        .map_or(level > 0., |a| level_may_open(&a.lane, level, during))
}

pub(crate) fn master_path_during(p: &Project, source: &Track, during: [u64; 2]) -> bool {
    master_path_span(p, source, Some(during))
}

pub(crate) fn fader_may_open_during(p: &Project, source: &Track, during: [u64; 2]) -> bool {
    fader_may_open(p, source, Some(during))
}

pub(crate) fn pre_fader_master_path_during(p: &Project, source: &Track, during: [u64; 2]) -> bool {
    source.routing().3.into_iter().any(|(ret, level, pre)| {
        ret != 0
            && pre
            && send_may_open(source, ret, level, Some(during))
            && p.track(ret)
                .is_some_and(|t| master_path_during(p, t, during))
    })
}

fn master_path_span(p: &Project, source: &Track, during: Option<[u64; 2]>) -> bool {
    if !level_may_open(&p.master_volume_automation, p.master_volume, during) {
        return false;
    }
    let mut pending = vec![source.id];
    let mut seen = std::collections::HashSet::new();
    while let Some(id) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        let Some(t) = p.track(id) else {
            continue;
        };
        if t.muted
            || t.vca
                .and_then(|v| p.track(v))
                .is_some_and(|v| v.is_vca() && v.muted)
        {
            continue;
        }
        let post = fader_may_open(p, t, during);
        if post && t.hardware_output.is_none() {
            if let Some(bus) = t.output_bus {
                pending.push(bus);
            } else {
                return true;
            }
        }
        for (ret, level, pre) in t.routing().3 {
            if ret != 0 && (pre || post) && send_may_open(t, ret, level, during) {
                pending.push(ret);
            }
        }
    }
    false
}

pub(super) fn read(p: &Project, args: &Map<String, Value>) -> Result<Value, String> {
    if args.is_empty() {
        return Ok(context::sections(p));
    }
    let id = args
        .get("marker_id")
        .and_then(Value::as_u64)
        .ok_or("Pass marker_id from list_sections to inspect an entry.")?;
    let sections = p.sections();
    let find = |id| {
        sections
            .iter()
            .find(|s| s.marker_id == id)
            .ok_or_else(|| format!("Unknown section marker {id}"))
    };
    let target = find(id)?;
    let reference = args
        .get("compare_to")
        .and_then(Value::as_u64)
        .map(find)
        .transpose()?;
    if reference.is_some_and(|s| s.marker_id == id) {
        return Err("Compare two different section markers.".into());
    }
    let focus = args
        .get("track")
        .map(|_| resolve_track_id(p, args, "track"))
        .transpose()?;
    let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0);
    let source_tracks = || {
        p.tracks
            .iter()
            .filter(|t| (t.accepts_clips() || t.is_frozen()) && focus.is_none_or(|id| id == t.id))
    };
    let total = source_tracks().count();
    let offset = usize::try_from(offset).unwrap_or(usize::MAX);
    let meter = p.signature_map();
    let limit = |s: &SongSection| s.end_tick.min(meter.shift_bars(s.start_tick, BARS));
    let mut tracks = Vec::new();
    let mut cues = vec![];
    let tempo = p.tempo_map();
    let intent = args.get("intent").and_then(Value::as_str).unwrap_or("open");
    let solo = p.tracks.iter().any(|t| t.solo && !t.is_return());

    let mut request_budget = WORK_PER_REQUEST;
    for t in source_tracks().skip(offset).take(TRACKS) {
        let drums = crate::plugins::is_drum_track(t);
        let w = inspect(t, target, &meter, drums, &mut request_budget);
        let mut row = json!({"track_id":t.id,"name":t.name,"muted":t.muted,"solo":t.solo,
            "target":facts(&w,target.start_tick,limit(target),&meter,limit(target)==target.end_tick)});
        row["instrument"] = json!(
            t.clap_instrument
                .as_ref()
                .map(|plugin| plugin.plugin_id.as_str())
                .unwrap_or("internal")
        );
        let active =
            |window: &Window| !window.attacks.is_empty() || window.held > 0 || window.audio > 0;
        row["present"] = json!(if active(&w) {
            Some(true)
        } else {
            (!w.clipped && limit(target) == target.end_tick).then_some(false)
        });
        let mut question = "Does the last release leave the next entrance room? Compare shortening the last gate with keeping the overlap.";
        if let Some(s) = reference {
            let r = inspect(t, s, &meter, drums, &mut request_budget);
            row["reference"] = facts(&r, s.start_tick, limit(s), &meter, limit(s) == s.end_tick);
            row["returning_phrase"] = json!(motif(&r, &w, &meter));
            if !w.clipped
                && !r.clipped
                && limit(s) == s.end_tick
                && limit(target) == target.end_tick
            {
                let same_rhythm = w
                    .attacks
                    .iter()
                    .map(|a| a.tick - target.start_tick)
                    .eq(r.attacks.iter().map(|a| a.tick - s.start_tick));
                let same_pitch = w
                    .attacks
                    .iter()
                    .map(|a| a.pitch)
                    .eq(r.attacks.iter().map(|a| a.pitch));
                let contrast = match (active(&r), active(&w)) {
                    (true, false) => "drops_out",
                    (false, true) => "enters",
                    (false, false) => "absent",
                    _ if w.attacks.is_empty() && r.attacks.is_empty() => "held_or_audio",
                    _ if !same_rhythm => "rhythm_changed",
                    _ if !same_pitch => "pitch_changed",
                    _ => "same_attacks_and_pitches",
                };
                row["contrast"] = json!(contrast);
                question = match contrast {
                    "enters" => {
                        "Does this entrance mark the change clearly? Try delaying it by a beat and compare."
                    }
                    "drops_out" => {
                        "Does the space carry the transition? Compare with a short pickup from the previous section."
                    }
                    "same_attacks_and_pitches" if intent == "repeat" => {
                        "Does the repeated anchor still sit well under the other parts? Keep the motif and compare only the accompaniment."
                    }
                    "same_attacks_and_pitches" if intent == "develop" => {
                        "Does the return need an answer? Compare a changed final note or rest with the unchanged hook."
                    }
                    "same_attacks_and_pitches" => {
                        "Is the repetition the point? Keep the original as a reference and try a rest on the last attack only if contrast is wanted."
                    }
                    "rhythm_changed" => {
                        "Does the new placement answer the earlier rhythm? Try restoring only the final entrance."
                    }
                    "pitch_changed" => {
                        "Can you hear the earlier pulse through the pitch change? Compare holding its final pitch."
                    }
                    _ => {
                        "Does the sustain carry through? Compare a short fade with the uninterrupted tail."
                    }
                };
            }
        }
        if master_path(p, t)
            && (!solo || Track::solo_audible(t, &p.tracks))
            && !w.clipped
            && limit(target) == target.end_tick
            && (active(&w) || row["contrast"] == "drops_out")
            && target.end_tick > target.start_tick
        {
            let at = if matches!(row["contrast"].as_str(), Some("enters" | "drops_out")) {
                target.start_tick
            } else {
                meter
                    .bar_tick(
                        meter.bar_index(w.attacks.last().map_or(target.end_tick - 1, |n| n.tick)),
                    )
                    .max(target.start_tick)
            };
            let until = target.end_tick.min(meter.shift_bars(at, 1));
            if w.attacks.is_empty() && row.get("contrast").is_none() {
                question = "Does the tail bridge the change? Compare a shorter release with the continuous texture.";
            }
            cues.push(json!({"code":"section_return","source":"project_events","range_ticks":[at,until],"song_seconds":[tempo.tick_to_seconds(at),tempo.tick_to_seconds(until)],"track_ids":[t.id],"listen_for":question,
            "evidence":{"track":t.name,"contrast":row["contrast"],"target":row["target"],"reference":row["reference"]},"audition":(until == meter.shift_bars(at, 1)).then(||json!({"action":"prepare","start":{"ticks":at},"bars":1,"matched":true}))}));
        }
        tracks.push(row);
    }
    Ok(
        json!({"listening_cues":cues,"intent":intent,"section":section_info(target,&meter),"reference":reference.map(|s|section_info(s,&meter)),"tracks":tracks,
        "next_offset":(offset.saturating_add(TRACKS)<total).then(||offset+TRACKS),
        "scope":"Arrangement data, not rendered sound: includes muted tracks (flagged), skips muted clips, and reports only audio placement on frozen tracks. Held notes are note lengths, not sustain pedal. A returning phrase is four consecutive single-pitch entrances with proportional spacing and identical pitch intervals on one track; null is not proof of no motif. Counts are lower bounds when work_limited; narrow to a track to give it the full request budget."}),
    )
}

// Only compare complete sections inside the actual bounce. Use one adjacent
// pair and the same bounded first page as list_sections.
pub(super) fn review(p: &Project, start: u64, end: u64) -> (Vec<Value>, bool) {
    let sections = p.sections();
    let mut pairs = sections
        .windows(2)
        .filter(|w| w[0].start_tick >= start && w[1].end_tick <= end);
    let Some(pair) = pairs.next() else {
        return (vec![], false);
    };
    let args = json!({"marker_id":pair[1].marker_id,"compare_to":pair[0].marker_id});
    let Ok(report) = read(p, args.as_object().unwrap()) else {
        return (vec![], true);
    };
    let limited =
        pairs.next().is_some()
            || !report["next_offset"].is_null()
            || report["reference"]["complete_span"] != true
            || report["section"]["complete_span"] != true
            || report["tracks"].as_array().into_iter().flatten().any(|r| {
                r["reference"]["work_limited"] == true || r["target"]["work_limited"] == true
            });
    let cues = report["listening_cues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["evidence"]["contrast"].is_string())
        .take(2)
        .cloned()
        .collect();
    (cues, limited)
}
