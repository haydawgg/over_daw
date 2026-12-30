//! Focused timeline reads, revision deltas and MIDI-only harmony estimates.
use super::*;

pub(super) fn sections(p: &Project) -> Value {
    let meter = p.signature_map();
    json!(p.sections().iter().map(|s|json!({"marker_id":s.marker_id,"name":s.name,"start_tick":s.start_tick,"end_tick":s.end_tick,"position":meter.position(s.start_tick).to_string()})).collect::<Vec<_>>())
}

/// The song as one `cursor` saw it.
pub(super) struct Snapshot {
    cursor: String,
    project: Project,
    /// What a first page asked for, so its later pages find it again.
    query: Option<Value>,
    scope: (Option<u64>, Option<u64>, u64),
    /// The version a paged change list started from this cursor runs up to.
    /// Every page reads the same list even if the song changes meanwhile.
    pages_to: Option<Box<(String, Project)>>,
}

/// Snapshots kept per session. The oldest cursor expires first.
const SNAPSHOTS: usize = 4;

fn window(p: &Project, a: &Map<String, Value>, at: u64) -> Result<(u64, u64), String> {
    let meter = p.signature_map();
    let start = a
        .get("start")
        .map(|v| parse_position(v, &meter))
        .transpose()?
        .unwrap_or_else(|| meter.bar_tick(meter.bar_index(at)));
    let bars = a
        .get("bars")
        .map(|v| {
            v.as_i64()
                .filter(|n| (1..=64).contains(n))
                .ok_or("bars must be 1..64")
        })
        .transpose()?
        .unwrap_or(1);
    let end = meter.shift_bars(start, bars);
    if end <= start {
        return Err("Invalid bar range".into());
    }
    Ok((start, end))
}

pub(super) fn read(
    host: &mut impl LiveHostBackend,
    a: &Map<String, Value>,
) -> Result<Value, String> {
    let runtime = host.runtime_status();
    let revision = host.edit_revision();
    let pending = host.batch_preview().as_ref().map(|p| p.id().to_owned());
    let blocker = host.edit_blocker();
    let access = host.session_access();
    let (selected, clip) = host.selection();
    let mut query = Value::Object(a.clone());
    let q = query.as_object_mut().unwrap();
    q.remove("offset");
    q.remove("note_offset");
    let continuation = !a.contains_key("since")
        && ["offset", "note_offset"]
            .iter()
            .any(|k| a.get(*k).and_then(Value::as_u64).unwrap_or(0) > 0);
    let prior = if continuation {
        host.memory()
            .context
            .iter()
            .find(|s| s.query.as_ref() == Some(&query))
            .map(|s| (s.project.clone(), s.scope))
    } else {
        None
    };
    let (p, (selected, clip, playhead)) = prior.unwrap_or_else(|| {
        (
            host.project().clone(),
            (selected, clip, runtime.playhead_tick),
        )
    });
    let tid = if a.contains_key("track") {
        Some(resolve_track_id(&p, a, "track")?)
    } else {
        selected.or_else(|| p.tracks.first().map(|t| t.id))
    };
    let at = tid
        .filter(|t| Some(*t) == selected)
        .and_then(|t| {
            clip.and_then(|id| {
                p.clip(t, id)
                    .map(|c| c.start_tick)
                    .or_else(|| p.audio_clip(t, id).map(|c| c.start_tick))
            })
        })
        .unwrap_or(playhead);
    let (start, end) = window(&p, a, at)?;
    let meter = p.signature_map();
    let sig = meter.at(start);
    let region = p.transport.loop_region;
    let fresh = crate::generate_session_token().map_err(|e| e.to_string())?;
    let m = &mut host.memory().context;
    let cursor;
    let mut result = if let Some(since) = a.get("since") {
        let i = m
            .iter()
            .position(|s| *since == s.cursor)
            .ok_or("Context expired. Omit since to refresh.")?;
        let mut old = m.remove(i).ok_or("Context expired.")?;
        let (offset, limit) = page_args(a, 16, 128);
        if offset == 0 {
            old.pages_to = Some(Box::new((fresh, p.clone())));
        }
        let Some(target) = old.pages_to.take() else {
            m.insert(i, old);
            return Err("offset continues a change list that has more pages. Omit offset to start from the first page.".into());
        };
        let changes = preview::summary::changes(&old.project, &target.1);
        let next = offset.saturating_add(limit);
        let more = next < changes.len();
        let page = json!({"changes":changes.iter().skip(offset).take(limit).collect::<Vec<_>>(),"total":changes.len(),"next_offset":more.then_some(next)});
        // A cursor stands for everything read so far. Hand out the new one
        // only with the last page: before that it would skip the rest.
        cursor = if more {
            old.cursor.clone()
        } else {
            target.0.clone()
        };
        let reached = (!more).then(|| Snapshot {
            cursor: target.0.clone(),
            project: target.1.clone(),
            query: None,
            scope: (selected, clip, playhead),
            pages_to: None,
        });
        // Keep the list open after its last page too, so a page can be reread.
        old.pages_to = Some(target);
        m.push_front(old);
        if let Some(s) = reached
            && !m.iter().any(|kept| kept.cursor == s.cursor)
        {
            m.push_front(s);
        }
        page
    } else {
        let (offset, limit) = page_args(a, 8, 64);
        let mut tracks = Vec::new();
        let mut ordered = p.tracks.iter().collect::<Vec<_>>();
        ordered.sort_by_key(|t| Some(t.id) != tid);
        for t in ordered.iter().skip(offset).take(limit) {
            let mut clips = t
                .clips
                .iter()
                .map(|c| {
                    (
                        c.id,
                        c.start_tick,
                        c.length_ticks,
                        if c.pattern.is_some() { "drums" } else { "midi" },
                        c.muted,
                    )
                })
                .chain(
                    t.audio_clips
                        .iter()
                        .map(|c| (c.id, c.start_tick, c.length_ticks, "audio", c.muted)),
                )
                .filter(|(_, s, len, _, _)| *s < end && s.saturating_add(*len) > start);
            let spans = clips.by_ref().take(3).collect::<Vec<_>>();
            tracks.push(json!({"id":t.id,"name":t.name,"muted":t.muted,"solo":t.solo,"clips":spans,"more":clips.next().is_some()}));
        }
        let mut pitches = [0f64; 12];
        let mut notes = Vec::new();
        let mut total = 0;
        let note_offset = a.get("note_offset").and_then(Value::as_u64).unwrap_or(0) as usize;
        for tr in p.tracks.iter().filter(|t| Some(t.id) == tid) {
            // Drum note numbers name sounds, not pitches; counting a kick on 36
            // as a C used to pull the key estimate toward C.
            let drums = crate::plugins::is_drum_track(tr);
            // A muted clip is not part of the music around the playhead.
            for c in tr.clips.iter().filter(|c| {
                !c.muted
                    && c.start_tick < end
                    && c.start_tick.saturating_add(c.length_ticks) > start
            }) {
                for (n, x, y) in c.note_occurrences_in(
                    start.saturating_sub(c.start_tick),
                    end.saturating_sub(c.start_tick),
                ) {
                    let x = c.start_tick.saturating_add(x);
                    let y = c.start_tick.saturating_add(y);
                    if x >= end || y <= start {
                        continue;
                    }
                    if c.pattern.is_none() && !drums && !crate::plugins::is_drum_note(n) {
                        pitches[usize::from(n.pitch % 12)] += (y.min(end) - x.max(start)) as f64;
                    }
                    if total >= note_offset && notes.len() < 16 {
                        notes.push((c.id, n.id, n.pitch, n.velocity, x, y));
                    }
                    total += 1;
                }
            }
        }
        // Later pages keep the cursor of the first one. A new cursor would
        // hide an edit made between two pages from the pages already read.
        let first = (offset > 0 || note_offset > 0)
            .then(|| m.iter().position(|s| s.query.as_ref() == Some(&query)))
            .flatten()
            .and_then(|i| m.remove(i));
        let snapshot = first.unwrap_or_else(|| Snapshot {
            cursor: fresh,
            project: p.clone(),
            query: Some(query),
            scope: (selected, clip, playhead),
            pages_to: None,
        });
        cursor = snapshot.cursor.clone();
        m.push_front(snapshot);
        let sections = p.sections();
        let index = sections
            .partition_point(|s| s.start_tick <= start)
            .saturating_sub(1);
        json!({"tracks":tracks,"track_count":p.tracks.len(),"next_offset":(offset.saturating_add(limit)<p.tracks.len()).then_some(offset.saturating_add(limit)),
            "clip_columns":["id","start_tick","length_ticks","kind","muted"],"note_track":tid,
            "note_columns":["clip_id","note_id","pitch","velocity","start_tick","end_tick"],"notes":notes,"next_note_offset":(note_offset.saturating_add(notes.len())<total).then_some(note_offset.saturating_add(notes.len())),
            "key_estimate":estimate(&pitches,false),"nearby_sections":sections.iter().skip(index.saturating_sub(1)).take(3).map(|s|(s.marker_id,&s.name,s.start_tick,s.end_tick)).collect::<Vec<_>>(),
            "mix_slots":p.mixes.each_ref().map(Option::is_some)})
    };
    result.as_object_mut().unwrap().extend(json!({"cursor":cursor,"revision":revision,"project":p.name,"bpm":p.tempo_map().bpm_at_tick(start),"meter":format!("{}/{}",sig.numerator,sig.denominator),"window_ticks":[start,end],"loop":[region.enabled,region.start_tick,region.end_tick],"selection":{"track_id":selected,"clip_id":clip},"playhead":runtime.playhead_pos,"playing":runtime.playing,"audio_online":runtime.audio_online,"audio_configured":runtime.audio_configured,"stream_state":runtime.stream_state,"stream_errors":runtime.stream_errors,"last_stream_error":runtime.last_stream_error,"last_callback_age_ms":runtime.last_callback_age_ms,"access":access,"write_blocker":blocker,"pending_preview":pending}).as_object().unwrap().clone());
    m.truncate(SNAPSHOTS);
    Ok(result)
}

// Weighted pitch-class profiles for keys, triad coverage for individual bars.
pub(super) fn estimate(weights: &[f64; 12], chord: bool) -> Option<String> {
    if weights.iter().filter(|&&v| v > 0.).count() < 3 {
        return None;
    }
    let mut best = None;
    let mut score = f64::NEG_INFINITY;
    for (root, name) in [
        "C", "C#", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B",
    ]
    .iter()
    .enumerate()
    {
        for (mode, third, profile) in [
            (
                "major",
                4,
                [
                    6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88,
                ],
            ),
            (
                "minor",
                3,
                [
                    6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17,
                ],
            ),
        ] {
            let fit = if chord {
                let tones = [
                    weights[root],
                    weights[(root + third) % 12],
                    weights[(root + 7) % 12],
                ];
                if tones.contains(&0.) {
                    continue;
                }
                tones.iter().sum()
            } else {
                let mean = profile.iter().sum::<f64>() / 12.;
                let norm = profile
                    .iter()
                    .map(|x| (x - mean).powi(2))
                    .sum::<f64>()
                    .sqrt();
                profile
                    .iter()
                    .enumerate()
                    .map(|(i, x)| weights[(i + root) % 12] * (x - mean) / norm)
                    .sum::<f64>()
            };
            if fit > score {
                score = fit;
                best = Some(format!("{name} {mode}"))
            }
        }
    }
    best
}

mod chords;
pub(super) use chords::harmony;
pub(super) use chords::score_route_ids;
pub(crate) use chords::{RouteSpans, master_route_spans};
