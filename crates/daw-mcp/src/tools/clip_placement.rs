//! Explicit source/destination pairs. Group edits never infer a vertical track offset.
use super::*;
use daw_core::model::{ClipPlacement, TimelineClip};
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Midi,
    Audio,
}
impl Kind {
    fn item(self, id: u64) -> TimelineClip {
        match self {
            Self::Midi => TimelineClip::Midi(id),
            Self::Audio => TimelineClip::Audio(id),
        }
    }
    fn bounds(self, p: &Project, t: u64, c: u64) -> Option<(u64, u64)> {
        match self {
            Self::Midi => p.clip(t, c).map(|x| (x.start_tick, x.length_ticks)),
            Self::Audio => p.audio_clip(t, c).map(|x| (x.start_tick, x.length_ticks)),
        }
    }
    fn members(self, p: &Project, t: u64, c: u64) -> Result<Vec<(u64, u64)>, String> {
        self.bounds(p, t, c)
            .ok_or("No clip of this kind with these track and clip IDs")?;
        match self {
            Self::Midi => Ok(vec![(t, c)]),
            Self::Audio => p.linked_audio_members(t, c).ok_or_else(|| {
                "Linked microphones are missing, stacked or frozen; no target was guessed".into()
            }),
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    kind: Kind,
    track_id: u64,
    clip_id: u64,
}
pub(super) fn scope(p: &Project, args: &Map<String, Value>) -> Result<Value, String> {
    let q: Target =
        serde_json::from_value(Value::Object(args.clone())).map_err(|e| e.to_string())?;
    let members = q.kind.members(p, q.track_id, q.clip_id)?;
    let (at, len) = q.kind.bounds(p, q.track_id, q.clip_id).unwrap();
    Ok(
        json!({"start_tick":at,"length_ticks":len,"audio_edit_group":if q.kind==Kind::Audio{p.track(q.track_id).unwrap().edit_group}else{0},
        "members":members.iter().map(|&(t,c)|json!({"track_id":t,"clip_id":c,"frozen":p.track(t).unwrap().is_frozen()})).collect::<Vec<_>>()}),
    )
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Route {
    track_id: u64,
    clip_id: u64,
    to_track_id: u64,
}
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Op {
    Move,
    Copy,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Automation {
    LeaveOnTracks,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Place {
    kind: Kind,
    operation: Op,
    start_tick: u64,
    members: Vec<Route>,
    automation: Automation,
}

// Audio processing and automation are owned by tracks, not by clips. Surface that
// distinction even when no points lie in the span (an earlier point may be latched).
fn track_context(t: &Track) -> Value {
    json!({"track_id":t.id,"instrument":t.clap_instrument.as_ref().map(|i|&i.plugin_name),
    "insert_count":t.clap_effects.len(),"inserts":t.clap_effects.iter().enumerate().map(|(i,fx)|json!({"index":i,"name":fx.plugin_name,"bypassed":fx.bypassed})).collect::<Vec<_>>(),
    "track_kind":t.kind.label(),"volume_automated":t.volume_automation.is_active(),
    "pan_automated":t.pan_automation.is_active(),"active_parameter_lanes":t.param_automation.iter().filter(|a|a.lane.is_active()).count(),
    "active_send_lanes":t.send_automation.iter().filter(|a|a.lane.is_active()).count(),"midi_output_channel":t.midi_output_channel.saturating_add(1)})
}
pub(super) fn place(
    p: &mut Project,
    args: &Map<String, Value>,
    focus: &mut Option<(u64, Option<u64>)>,
) -> Result<Value, String> {
    let q: Place =
        serde_json::from_value(Value::Object(args.clone())).map_err(|e| e.to_string())?;
    let Automation::LeaveOnTracks = q.automation;
    let op = match q.operation {
        Op::Copy => ClipPlacement::Copy,
        Op::Move => ClipPlacement::Move,
    };
    if q.members.is_empty() || q.members.len() > daw_core::MAX_TRACKS {
        return Err(
            "Supply the complete nonempty member list returned by get_clip_edit_scope".into(),
        );
    }
    let first = &q.members[0];
    let expected = q
        .kind
        .members(p, first.track_id, first.clip_id)?
        .into_iter()
        .collect::<BTreeSet<_>>();
    let supplied = q
        .members
        .iter()
        .map(|m| (m.track_id, m.clip_id))
        .collect::<BTreeSet<_>>();
    let targets = q
        .members
        .iter()
        .map(|m| m.to_track_id)
        .collect::<BTreeSet<_>>();
    if expected != supplied || expected.len() != q.members.len() || targets.len() != q.members.len()
    {
        return Err("Supply every linked source exactly once and a distinct destination for each; inspect get_clip_edit_scope".into());
    }
    let grouped = q.kind == Kind::Audio && p.track(first.track_id).unwrap().edit_group != 0;
    let mut group = None;
    let old = q.kind.bounds(p, first.track_id, first.clip_id).unwrap().0;
    let tempo = p.tempo_map();
    let mut affected = Vec::with_capacity(q.members.len());
    for e in &q.members {
        let source = p.track(e.track_id).unwrap();
        let dest = p
            .track(e.to_track_id)
            .filter(|t| t.accepts_clips())
            .ok_or("Destination does not exist, is frozen or does not accept clips")?;
        if !source.accepts_clips() {
            return Err("Source is frozen or does not accept clips".into());
        }
        if q.kind == Kind::Audio {
            if grouped {
                if dest.edit_group == 0
                    || group.is_some_and(|g| g != dest.edit_group)
                    || (dest.edit_group == source.edit_group && dest.id != source.id)
                {
                    return Err("Keep each original microphone row, or map every microphone to a different complete edit group".into());
                }
                group = Some(dest.edit_group);
            } else if dest.edit_group != 0 {
                return Err("Cannot add an unlinked microphone to an existing edit group".into());
            }
        }
        if old == q.start_tick && e.track_id == e.to_track_id {
            return Err(
                "Choose a different position or destination; identical drops are ambiguous".into(),
            );
        }
        let len = match q.kind {
            Kind::Midi => p.clip(e.track_id, e.clip_id).unwrap().length_ticks,
            Kind::Audio => p
                .audio_clip(e.track_id, e.clip_id)
                .unwrap()
                .moved_length_ticks(&tempo, q.start_tick),
        };
        let end = q
            .start_tick
            .checked_add(len)
            .filter(|at| tempo.tick_to_seconds(*at) <= 86_400.0)
            .ok_or("Placement must end within the first 24 hours")?;
        let conflict = |id: u64, s: u64, l: u64| {
            !(op == ClipPlacement::Move && e.track_id == e.to_track_id && id == e.clip_id)
                && s < end
                && q.start_tick < s.saturating_add(l)
        };
        let occupied = dest
            .audio_clips
            .iter()
            .any(|c| conflict(c.id, c.start_tick, c.length_ticks))
            || dest
                .clips
                .iter()
                .any(|c| conflict(c.id, c.start_tick, c.length_ticks));
        if occupied {
            return Err(format!(
                "Destination track {} is occupied in the proposed time range; no clips were changed",
                dest.id
            ));
        }
        affected.push(json!({"source_track_id":e.track_id,"source_clip_id":e.clip_id,"destination_track_id":e.to_track_id,
            "before_tick":old,"after_tick":q.start_tick,"after_end_tick":end,
            "source_mix":track_context(source),"destination_mix":track_context(dest)}));
    }
    if let Some(g) = group
        && p.tracks
            .iter()
            .filter(|t| t.edit_group == g)
            .map(|t| t.id)
            .collect::<BTreeSet<_>>()
            != targets
    {
        return Err("Destination edit group is incomplete; match all of its tracks".into());
    }
    let mut landed = BTreeSet::new();
    for (e, row) in q.members.iter().zip(&mut affected) {
        let id = p
            .place_timeline_clip(
                e.track_id,
                q.kind.item(e.clip_id),
                e.to_track_id,
                q.start_tick,
                op,
            )
            .ok_or("Placement failed; no changes published")?;
        row["destination_clip_id"] = json!(id);
        landed.insert((e.to_track_id, id));
    }
    if grouped {
        let &(to, id) = landed.first().unwrap();
        if p.linked_audio_members(to, id)
            .map(|m| m.into_iter().collect::<BTreeSet<_>>())
            != Some(landed)
        {
            return Err("Tempo retiming would break the alignment of linked microphones; no changes published".into());
        }
    }
    *focus = Some((
        first.to_track_id,
        affected[0]["destination_clip_id"].as_u64(),
    ));
    Ok(
        json!({"operation":if op==ClipPlacement::Move{"move"}else{"copy"},"automation":"leave_on_tracks","affected":affected}),
    )
}
