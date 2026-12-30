//! Half-open sounding intervals. Chord labels describe pitch sets, never correctness.
use super::*;
use crate::tools::arrangement::{level_may_open, send_may_open};
use std::collections::{BTreeSet, HashSet};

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

fn segment(notes: &[&Note], notes_total: usize, weight: &[f64; 12], from: u64, to: u64) -> Value {
    let bass = notes[0].pitch;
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
        "notes":evidence,"notes_total":notes_total})
}

/// Apply the static mute/VCA-mute/solo gates once, regardless of how many
/// automation intervals the musical evidence has to inspect.
fn eligible_tracks(p: &Project) -> Vec<&Track> {
    let any_solo = p.tracks.iter().any(|t| t.solo && !t.is_return());
    p.tracks
        .iter()
        .filter_map(|t| {
            let vca = t.vca.and_then(|id| p.track(id)).filter(|bus| bus.is_vca());
            (!t.muted
                && !t.is_vca()
                && !vca.is_some_and(|v| v.muted)
                && (!any_solo || t.is_return() || Track::solo_audible(t, &p.tracks)))
            .then_some(&**t)
        })
        .collect()
}

/// Find tracks with a possible path to a destination within one interval.
/// Walk backwards so shared group/return paths are visited once. The result
/// is MIDI-gate route evidence, not sample or plug-in playback analysis.
fn audible_tracks(
    p: &Project,
    eligible: &[&Track],
    during: [u64; 2],
    include_external: bool,
    delayed_sinks: &[u64],
    delayed_master: bool,
) -> HashSet<u64> {
    let mut sources = HashMap::<u64, Vec<u64>>::new();
    let mut sinks = delayed_sinks.to_vec();
    let mut external_midi = Vec::new();
    let master_open = delayed_master
        || level_may_open(&p.master_volume_automation, p.master_volume, Some(during));
    for &t in eligible {
        // Hardware MIDI uses mute/VCA-mute/solo gates, not the audio fader.
        if include_external && t.midi_output_port.is_some() {
            external_midi.push(t.id);
        }
        let post = crate::tools::fader_may_open_during(p, t, during);
        if post {
            if t.hardware_output.is_some() {
                if include_external {
                    sinks.push(t.id);
                }
            } else if let Some(bus) = t.output_bus {
                sources.entry(bus).or_default().push(t.id);
            } else if master_open {
                sinks.push(t.id);
            }
        }
        // Engine routing also exposes automation-only sends whose static
        // post-fader level is zero and hence has no TrackSend entry.
        for (ret, level, pre) in t.routing().3 {
            if ret != 0 && (pre || post) && send_may_open(t, ret, level, Some(during)) {
                sources.entry(ret).or_default().push(t.id);
            }
        }
    }
    let mut audible = HashSet::new();
    while let Some(id) = sinks.pop() {
        if audible.insert(id) {
            sinks.extend(sources.remove(&id).unwrap_or_default());
        }
    }
    audible.extend(external_midi);
    audible
}

pub(crate) type RouteSpans = HashMap<u64, Vec<(u64, u64)>>;

/// Possible simultaneous gain routes to native Master only, excluding
/// hardware-only monitors and MIDI outputs. Downstream DSP tails are not
/// modeled; callers must use conservative coverage if those matter.
pub(crate) fn master_route_spans(p: &Project, start: u64, end: u64) -> (RouteSpans, bool) {
    route_spans(p, start, end, false)
}

/// Partition only at positive/zero gain transitions: nonzero gain changes
/// do not change whether there is a potential route. A monotonic ramp from
/// zero first admits a positive integer tick after its zero endpoint; a
/// ramp to zero closes at its zero endpoint. Held zero spans stay closed.
/// Evaluate every gain gate in the same interval (including VCA, return,
/// send and master), rather than connecting individually open disjoint times.
fn route_cuts(p: &Project, start: u64, end: u64) -> (Vec<u64>, bool) {
    const MAX_ROUTE_CUTS: usize = 256;
    const MAX_ROUTE_WORK: usize = 2_000_000;
    let mut cuts = BTreeSet::from([start, end]);
    let mut point_count = 0usize;
    let lanes = std::iter::once(&p.master_volume_automation).chain(p.tracks.iter().flat_map(|t| {
        std::iter::once(&t.volume_automation).chain(t.send_automation.iter().map(|send| &send.lane))
    }));
    for lane in lanes.filter(|lane| lane.is_active()) {
        point_count = point_count.saturating_add(lane.points.len());
        for pair in lane.points.windows(2) {
            let [a, b] = pair else { unreachable!() };
            let cut = match (a.value > 0., b.value > 0.) {
                (false, true) => a.tick.saturating_add(1),
                (true, false) => b.tick,
                _ => continue,
            };
            if start < cut && cut < end {
                cuts.insert(cut);
                if cuts.len() > MAX_ROUTE_CUTS {
                    break;
                }
            }
        }
        if cuts.len() > MAX_ROUTE_CUTS {
            break;
        }
    }
    // Avoid multiplying a very dense arrangement's graph/automation scan by
    // hundreds of intervals. Preserve conservative window evidence and mark
    // it partial; automatic phrases already refuse partial key estimates.
    let graph_work = point_count.saturating_add(p.tracks.len().saturating_mul(p.tracks.len()));
    let count = cuts.len() - 1;
    let partial = count > 1
        && (cuts.len() > MAX_ROUTE_CUTS || graph_work.saturating_mul(count) > MAX_ROUTE_WORK);
    let cuts: Vec<_> = if partial {
        vec![start, end]
    } else {
        cuts.into_iter().collect()
    };
    (cuts, partial)
}

fn route_spans(p: &Project, start: u64, end: u64, include_external: bool) -> (RouteSpans, bool) {
    let (cuts, partial) = route_cuts(p, start, end);
    let eligible = eligible_tracks(p);
    let mut routes = RouteSpans::new();
    for pair in cuts.windows(2) {
        let (from, to) = (pair[0], pair[1]);
        for id in audible_tracks(p, &eligible, [from, to - 1], include_external, &[], false) {
            let spans = routes.entry(id).or_default();
            if let Some(last) = spans.last_mut().filter(|last| last.1 == from) {
                last.1 = to;
            } else {
                spans.push((from, to));
            }
        }
    }
    (routes, partial)
}

/// Score evidence needs only a set of possible sources, not a schedule of when
/// a listener hears them. Walk the bounded gain intervals backwards. An active
/// bus insert can store input from an earlier interval if that bus could reach
/// Master later. Only its *input* becomes a possible sink; upstream fader/send
/// gates must still make a path to it at the same time. Master inserts precede
/// the Master fader. No assumption is made about a device's actual tail length.
pub(in crate::tools) fn score_route_ids(p: &Project, start: u64, end: u64) -> Option<HashSet<u64>> {
    let (cuts, partial) = route_cuts(p, start, end);
    if partial {
        return None;
    }
    let eligible = eligible_tracks(p);
    let holders: Vec<_> = eligible
        .iter()
        .filter(|t| (t.is_group() || t.is_return()) && t.clap_effects.iter().any(|fx| !fx.bypassed))
        .map(|t| t.id)
        .collect();
    let master_fx = p.master_effects.iter().any(|fx| !fx.bypassed);
    let mut ids = HashSet::new();
    let mut delayed_sinks = Vec::new();
    let mut delayed_master = false;
    for pair in cuts.windows(2).rev() {
        let during = [pair[0], pair[1] - 1];
        let reachable = audible_tracks(p, &eligible, during, false, &delayed_sinks, delayed_master);
        delayed_sinks = holders
            .iter()
            .copied()
            .filter(|id| reachable.contains(id))
            .collect();
        delayed_master |=
            master_fx && level_may_open(&p.master_volume_automation, p.master_volume, Some(during));
        ids.extend(reachable);
    }
    Some(ids)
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
    let mut remaining = 50_000_u64;
    // A note's written gate contributes evidence only where its route may
    // open. Tails, fractional ticks and rendered loudness are not inferred.
    let (routes, mut partial) = route_spans(p, start, end, true);
    'tracks: for t in p
        .tracks
        .iter()
        .filter(|t| !t.is_frozen() && tid.is_none_or(|id| id == t.id))
    {
        let Some(spans) = routes.get(&t.id) else {
            continue;
        };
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
                    let Some(pitch) = rack.mapped[i].filter(|_| !rack.muted[i] && !rack.empty[i])
                    else {
                        continue;
                    };
                    pitch
                } else if crate::plugins::is_drum_note(n) {
                    continue;
                } else {
                    n.pitch
                };
                let from = c.start_tick.saturating_add(x).max(start);
                let to = c.start_tick.saturating_add(y).min(end);
                let i = spans.partition_point(|&(_, end)| end <= from);
                for &(a, b) in spans[i..].iter().take_while(|&&(a, _)| a < to) {
                    if notes.len() >= 50_000 {
                        partial = true;
                        break 'tracks;
                    }
                    let (from, to) = (from.max(a), to.min(b));
                    if from < to {
                        notes.push(Note {
                            track: t.id,
                            clip: c.id,
                            id: n.id,
                            pitch,
                            start: from,
                            end: to,
                            passing: false,
                        });
                    }
                }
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
    // Maintain pitch-class support across the sweep. Presentation may show
    // only 32 note records; harmony and total voices must still use all notes.
    let mut counts = [[0usize; 2]; 12]; // [structural, passing]
    let mut last = start;
    let mut segments = vec![];
    let mut budget = 1024usize;
    for (at, changes) in events {
        if at > last && !active.is_empty() {
            if segments.len() >= 256 || active.len().min(32) > budget {
                partial = true;
                break;
            }
            let sounding = active.values().copied().take(32).collect::<Vec<_>>();
            partial |= active.len() > 32;
            budget -= active.len().min(32);
            let weights = counts.map(|[structural, passing]| {
                if structural > 0 {
                    1.
                } else if passing > 0 {
                    0.2
                } else {
                    0.
                }
            });
            segments.push(segment(&sounding, active.len(), &weights, last, at));
        }
        for (on, i) in changes {
            let key = (notes[i].pitch, i);
            let count =
                &mut counts[usize::from(notes[i].pitch % 12)][usize::from(notes[i].passing)];
            if on {
                *count += 1;
                active.insert(key, &notes[i]);
            } else {
                *count -= 1;
                active.remove(&key);
            }
        }
        last = at;
    }
    Ok(
        json!({"key_estimate":estimate(&weights,false),"bars":bars.iter().map(|(bar,w)|json!({"bar":bar,"triad":estimate(w,true)})).collect::<Vec<_>>(),
    "segments":segments,"partial":partial,"start_tick":start,"end_tick":end,
    "basis":"MIDI gates and named rack pitches (confirmed empty pads excluded, unmeasured references remain possible). Mute, solo and possible audio/MIDI routes in this window, including active fader, VCA, send and master gain automation during written note gates. Possible gain routes describe integer-tick intervals, not loudness or exact audibility; partial results can fall back to whole-window routes. Hardware availability, effect and instrument tails, rendered audio, plug-in parameters, pedal and tuning are not measured. Inversion 0 means root, null means unknown or non-chord bass. Tension and passing motion are possibilities, not errors."}),
    )
}
