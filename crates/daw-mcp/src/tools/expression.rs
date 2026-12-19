//! Edits the active MIDI take's existing, native controller buffer.
use super::*;
use daw_core::{MidiControlKind as K, MidiControlPoint};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    track_id: u64,
    clip_id: u64,
    #[serde(default)]
    offset: usize,
    #[serde(default = "default_limit")]
    limit: usize,
}
fn default_limit() -> usize {
    32
}

#[derive(Deserialize, Serialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Lane {
    Cc(u8),
    PitchBend,
    ChannelPressure,
    PolyPressure(u8),
    ProgramChange,
}
impl Lane {
    fn core(self) -> Result<K, String> {
        let k = match self {
            Self::Cc(cc) => K::ControlChange(cc),
            Self::PitchBend => K::PitchBend,
            Self::ChannelPressure => K::ChannelPressure,
            Self::PolyPressure(note) => K::PolyPressure(note),
            Self::ProgramChange => K::ProgramChange,
        };
        k.is_persistable()
            .then_some(k)
            .ok_or_else(|| "CC must be 0..119, poly-pressure note 0..127".into())
    }
}
impl From<K> for Lane {
    fn from(k: K) -> Self {
        match k {
            K::ControlChange(n) => Self::Cc(n),
            K::PitchBend => Self::PitchBend,
            K::ChannelPressure => Self::ChannelPressure,
            K::PolyPressure(n) => Self::PolyPressure(n),
            K::ProgramChange => Self::ProgramChange,
        }
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum TrackChannel {
    Track,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Channel {
    OneBased(u8),
    Follow(TrackChannel),
}
impl Channel {
    fn core(&self) -> Result<Option<u8>, String> {
        match self {
            Self::OneBased(n @ 1..=16) => Ok(Some(n - 1)),
            Self::Follow(_) => Ok(None),
            _ => Err("channel must be 1..16 or \"track\"".into()),
        }
    }
}
fn detail(p: &MidiControlPoint) -> Value {
    json!({"point_id":p.id,"tick":p.tick,"lane":Lane::from(p.kind),"value":p.value,
           "channel":p.channel.map_or_else(||json!("track"),|n|json!(n+1))})
}
pub(super) fn list(p: &Project, args: &Map<String, Value>) -> Result<Value, String> {
    let q: Read = serde_json::from_value(Value::Object(args.clone())).map_err(|e| e.to_string())?;
    if !(1..=128).contains(&q.limit) {
        return Err("limit must be 1..128".into());
    }
    let c = p
        .clip(q.track_id, q.clip_id)
        .ok_or("No MIDI clip at that track_id and clip_id")?;
    let end = q.offset.saturating_add(q.limit).min(c.control_events.len());
    Ok(
        json!({"track_id":q.track_id,"clip_id":q.clip_id,"clip_start_tick":c.start_tick,"editable_ticks":c.editable_midi_ticks(),
        "looped":c.looped,"length_ticks":c.length_ticks,"active_take":c.takes.get(c.active_take).map(|_|c.active_take+1),
        "frozen":p.track(q.track_id).unwrap().is_frozen(),"point_count":c.control_events.len(),
        "points":c.control_events.iter().skip(q.offset).take(q.limit).map(detail).collect::<Vec<_>>(),
        "next_offset":(end<c.control_events.len()).then_some(end)}),
    )
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Edit {
    Add {
        tick: u64,
        lane: Lane,
        value: i16,
        channel: Channel,
    },
    Update {
        point_id: u64,
        tick: Option<u64>,
        value: Option<i16>,
    },
    Remove {
        point_id: u64,
    },
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    track_id: u64,
    clip_id: u64,
    edits: Vec<Edit>,
    #[serde(default)]
    edit_all_repeats: bool,
}

pub(super) fn edit(
    p: &mut Project,
    args: &Map<String, Value>,
    focus: &mut Option<(u64, Option<u64>)>,
) -> Result<Value, String> {
    let q: Request =
        serde_json::from_value(Value::Object(args.clone())).map_err(|e| e.to_string())?;
    let (t, c) = (q.track_id, q.clip_id);
    if !(1..=64).contains(&q.edits.len()) {
        return Err("Supply 1..64 edits".into());
    }
    if !p.track(t).is_some_and(Track::accepts_clips) {
        return Err("Source track is missing, frozen or cannot accept clips".into());
    }
    let clip = p
        .clip(t, c)
        .ok_or("No MIDI clip at that track_id and clip_id")?;
    let span = clip.editable_midi_ticks();
    let repeats = clip.looped && clip.length_ticks > span;
    if repeats && !q.edit_all_repeats {
        return Err("This source repeats; inspect list_midi_expression and set edit_all_repeats:true to edit every repeat".into());
    }
    let mut seen = std::collections::HashSet::new();
    let mut result = Vec::with_capacity(q.edits.len());
    for e in q.edits {
        let events = &p.clip(t, c).unwrap().control_events;
        let id = match &e {
            Edit::Add { .. } => None,
            Edit::Update { point_id, .. } | Edit::Remove { point_id } => Some(*point_id),
        };
        let old = match id {
            Some(id) => {
                if !seen.insert(id) {
                    return Err(format!(
                        "Repeated edit of point {id}; combine it into one operation"
                    ));
                }
                let mut hits = events.iter().filter(|x| x.id == id);
                let found = *hits
                    .next()
                    .ok_or_else(|| format!("No point {id} on this clip"))?;
                if hits.next().is_some() || found.tick >= span {
                    return Err("Point is ambiguous or outside the audible source window".into());
                }
                Some(found)
            }
            None => None,
        };
        let (tick, k, v, ch) = match e {
            Edit::Add {
                tick,
                lane,
                value,
                channel,
            } => (tick, lane.core()?, value, channel.core()?),
            Edit::Update { tick, value, .. } => {
                let a = old.unwrap();
                if tick.is_none() && value.is_none() {
                    return Err("Update requires tick or value".into());
                }
                (
                    tick.unwrap_or(a.tick),
                    a.kind,
                    value.unwrap_or(a.value),
                    a.channel,
                )
            }
            Edit::Remove { point_id } => {
                let n = p.delete_control_points(t, c, &[point_id]);
                if n != 1 {
                    return Err("Point disappeared".into());
                }
                result.push(json!({"before":old.as_ref().map(detail),"after":null}));
                continue;
            }
        };
        if tick >= span {
            return Err(format!("Source-local tick must be below {span}"));
        }
        if k.clamp_value(v) != v {
            return Err(
                "Value outside MIDI lane range (pitch bend -8192..8191; all other values 0..127)"
                    .into(),
            );
        }
        // An inherited channel can resolve differently in live routing and SMF export.
        // Refuse an ambiguous simultaneous write rather than hiding another musician's event.
        if events.iter().any(|a| {
            Some(a.id) != id
                && a.tick == tick
                && a.kind == k
                && (a.channel == ch || a.channel.is_none() || ch.is_none())
        }) {
            return Err(
                "A point already occupies this lane, tick and channel; use its exact ID instead"
                    .into(),
            );
        }
        let id = if let Some(id) = id {
            p.move_control_point(t, c, id, tick, v);
            id
        } else {
            p.add_control_point_with_channel(t, c, k, tick, v, ch)
                .ok_or("Could not add controller")?
        };
        let new = MidiControlPoint {
            id,
            tick,
            kind: k,
            value: v,
            channel: ch,
        };
        result.push(json!({"before":old.as_ref().map(detail),"after":detail(&new)}));
    }
    *focus = Some((t, Some(c)));
    Ok(json!({"track_id":t,"clip_id":c,"affected_all_repeats":repeats,"points":result}))
}
