//! Project-local take selection. No capture, file picker or microphone access.
use super::*;
use daw_core::{AudioClip, Clip};
use serde::Deserialize;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Midi,
    Audio,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    track_id: u64,
    clip_id: u64,
    kind: Kind,
    #[serde(default)]
    offset: usize,
    #[serde(default = "default_limit")]
    limit: usize,
}

fn default_limit() -> usize {
    16
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choose {
    track_id: u64,
    clip_id: u64,
    kind: Kind,
    take: usize,
    start_tick: Option<u64>,
    end_tick: Option<u64>,
}

enum Takes<'a> {
    Midi(&'a Clip),
    Audio(&'a AudioClip),
}

impl<'a> Takes<'a> {
    fn get(project: &'a Project, kind: Kind, track: u64, clip: u64) -> Result<Self, String> {
        match kind {
            Kind::Midi => project.clip(track, clip).map(Self::Midi),
            Kind::Audio => project.audio_clip(track, clip).map(Self::Audio),
        }.ok_or_else(|| format!("No clip of that kind with ID {clip} on track {track}; refresh get_session_overview."))
    }

    fn summary(&self) -> (u64, u64, usize, usize) {
        match self {
            Self::Midi(c) => (
                c.start_tick,
                c.start_tick.saturating_add(c.length_ticks),
                c.active_take,
                c.takes.len(),
            ),
            Self::Audio(c) => (c.start_tick, c.end_tick(), c.active_take, c.takes.len()),
        }
    }

    fn entry(&self, i: usize) -> Value {
        match self {
            Self::Midi(c) => {
                let t = &c.takes[i];
                // The visible editor buffer, not the saved snapshot, owns in-progress changes.
                let (notes, controllers) = if i == c.active_take {
                    (c.notes.len(), c.control_events.len())
                } else {
                    (t.notes.len(), t.control_events.len())
                };
                json!({"number":i+1,"name":t.name,"active":i==c.active_take,"note_count":notes,"controller_count":controllers})
            }
            Self::Audio(c) => {
                let t = &c.takes[i];
                let (offset, errors, gaps) = if i == c.active_take {
                    (c.offset_secs, c.recording_errors, &c.recording_gaps)
                } else {
                    (t.offset_secs, t.recording_errors, &t.recording_gaps)
                };
                // These are file-wide recording diagnostics, not a claim
                // that every gap is audible within this take's window.
                json!({"number":i+1,"name":t.name,"active":i==c.active_take,
                    "source_offset_seconds":offset,"recording_errors":errors,
                    "source_recording_gap_count":gaps.len(),
                    "source_recording_gaps_secs":gaps.iter().take(16).collect::<Vec<_>>(),
                    "source_recording_gaps_more":gaps.len()>16})
            }
        }
    }
}

pub(super) fn recording_status(
    host: &impl LiveHostBackend,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Page {
        #[serde(default)]
        offset: usize,
        #[serde(default = "default_limit")]
        limit: usize,
    }
    let q: Page = serde_json::from_value(Value::Object(args.clone())).map_err(|e| e.to_string())?;
    if !(1..=64).contains(&q.limit) {
        return Err("limit must be 1 through 64".into());
    }
    host.recording_status(q.offset, q.limit)
}

pub(super) fn list(project: &Project, args: &Map<String, Value>) -> Result<Value, String> {
    let q: List = serde_json::from_value(Value::Object(args.clone())).map_err(|e| e.to_string())?;
    if !(1..=64).contains(&q.limit) {
        return Err("limit must be 1 through 64".into());
    }
    let c = Takes::get(project, q.kind, q.track_id, q.clip_id)?;
    let (start, end, active, count) = c.summary();
    let until = q.offset.saturating_add(q.limit).min(count);
    let t = project.track(q.track_id).unwrap();
    Ok(
        json!({"track_id":q.track_id,"clip_id":q.clip_id,"start_tick":start,"end_tick":end,
        "take_count":count,"active_take":(active<count).then_some(active.saturating_add(1)),
        "frozen":t.is_frozen(),"audio_edit_group": if matches!(q.kind,Kind::Audio) {t.edit_group} else {0},
        "takes":(q.offset..until).map(|i| c.entry(i)).collect::<Vec<_>>(),
        "next_offset":(until<count).then_some(until)}),
    )
}

// Tell a reviewer exactly which pieces and linked tracks the comp will touch.
// Source indices, rather than a time-only search, exclude unrelated overlapping clips.
#[derive(Serialize, Clone, Copy)]
struct Piece {
    clip_id: u64,
    start_tick: u64,
    end_tick: u64,
    active_take: usize,
}

pub(super) fn choose(
    project: &mut Project,
    args: &Map<String, Value>,
    focus: &mut Option<(u64, Option<u64>)>,
) -> Result<Value, String> {
    let q: Choose =
        serde_json::from_value(Value::Object(args.clone())).map_err(|e| e.to_string())?;
    let index = q
        .take
        .checked_sub(1)
        .ok_or("take is one-based; list_clip_takes gives the exact numbers")?;
    let source = Takes::get(project, q.kind, q.track_id, q.clip_id)?;
    let (first, last, source_active, _) = source.summary();
    let range = match (q.start_tick, q.end_tick) {
        (None, None) if !args.contains_key("start_tick") && !args.contains_key("end_tick") => None,
        (Some(a), Some(b)) if first <= a && a < b && b <= last => {
            if a == first && b == last {
                None
            } else {
                Some((a, b))
            }
        }
        _ => {
            return Err(format!(
                "Supply both start_tick and end_tick as integers within [{first},{last}), with start_tick < end_tick, or omit both for the whole clip."
            ));
        }
    };
    let members = match q.kind {
        Kind::Midi => vec![(q.track_id, q.clip_id)],
        Kind::Audio => project
            .linked_audio_members(q.track_id, q.clip_id)
            .ok_or("Linked take targets are missing, stacked, or frozen; no takes were changed.")?,
    };
    // Preflight all linked microphones before making even the first edit.
    for &(track, id) in &members {
        let t = project.track(track).ok_or("track disappeared")?;
        if t.is_frozen() || !t.accepts_clips() {
            return Err(format!("Track {track} is frozen or does not accept clips."));
        }
        let (_, _, active, n) = Takes::get(project, q.kind, track, id)?.summary();
        if index >= n {
            return Err(format!(
                "Take {} does not exist on track {track} clip {id} ({n} recorded passes).",
                q.take
            ));
        }
        if range.is_some() && active != source_active {
            return Err("Linked tracks have different active takes. Align them with a whole-clip take selection first.".into());
        }
    }
    let mut affected = Vec::new();
    let mut geometry = None;
    let mut selected_id = q.clip_id;
    let mut primary_pieces = Vec::new();
    let mut changed = false;
    for &(track, id) in &members {
        let t = project.track(track).unwrap();
        let (_, _, active, _) = Takes::get(project, q.kind, track, id)?.summary();
        let (pos, old_len) = match q.kind {
            Kind::Midi => (
                t.clips.iter().position(|c| c.id == id).unwrap(),
                t.clips.len(),
            ),
            Kind::Audio => (
                t.audio_clips.iter().position(|c| c.id == id).unwrap(),
                t.audio_clips.len(),
            ),
        };
        if active != index {
            let ok = match (q.kind, range) {
                (Kind::Midi, None) => project.set_midi_clip_take(track, id, index),
                (Kind::Audio, None) => project.set_audio_clip_take(track, id, index),
                (Kind::Midi, Some((a, b))) => project.comp_midi_take_range(track, id, index, a, b),
                (Kind::Audio, Some((a, b))) => {
                    project.comp_audio_take_range(track, id, index, a, b)
                }
            };
            if !ok {
                return Err(format!(
                    "Cannot comp clip {id} without losing material; no takes were changed."
                ));
            }
            changed = true;
        }
        let t = project.track(track).unwrap();
        let pieces: Vec<_> = match q.kind {
            Kind::Midi => t.clips[pos..pos + 1 + (t.clips.len() - old_len)]
                .iter()
                .map(|c| Piece {
                    clip_id: c.id,
                    start_tick: c.start_tick,
                    end_tick: c.start_tick.saturating_add(c.length_ticks),
                    active_take: c.active_take + 1,
                })
                .collect(),
            Kind::Audio => t.audio_clips[pos..pos + 1 + (t.audio_clips.len() - old_len)]
                .iter()
                .map(|c| Piece {
                    clip_id: c.id,
                    start_tick: c.start_tick,
                    end_tick: c.end_tick(),
                    active_take: c.active_take + 1,
                })
                .collect(),
        };
        if members.len() > 1 && range.is_some() {
            let bounds = pieces
                .iter()
                .map(|p| (p.start_tick, p.end_tick))
                .collect::<Vec<_>>();
            if geometry.as_ref().is_some_and(|first| first != &bounds) {
                return Err("Loop boundaries differ across linked tracks; a partial comp would separate the microphones.".into());
            }
            geometry = Some(bounds);
        }
        if track == q.track_id {
            primary_pieces.extend(pieces.iter().map(|p| p.clip_id));
            let at = range.map_or(first, |(a, _)| a);
            selected_id = pieces
                .iter()
                .find(|p| p.start_tick <= at && at < p.end_tick)
                .ok_or("Unable to identify comped clip")?
                .clip_id;
        }
        affected.push(json!({"track_id":track,"original_clip_id":id,"pieces":pieces}));
    }
    // Splits can collide with preexisting shorter clips in an edit group.
    // A failed proposal is discarded by the staging host, never partially published.
    if changed
        && members.len() > 1
        && range.is_some()
        && primary_pieces
            .into_iter()
            .any(|id| project.linked_audio_members(q.track_id, id).is_none())
    {
        return Err(
            "The split would leave ambiguous linked clip boundaries; no takes were changed.".into(),
        );
    }
    if changed {
        *focus = Some((q.track_id, Some(selected_id)));
    }
    Ok(
        json!({"changed":changed,"track_id":q.track_id,"clip_id":selected_id,"take":q.take,
        "start_tick":range.map_or(first,|(a,_)|a),"end_tick":range.map_or(last,|(_,b)|b),"affected":affected}),
    )
}
