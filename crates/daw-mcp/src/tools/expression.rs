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
        // An existing ordered bank message has an exact ID and position in
        // the protocol. A value-only update is unambiguous even when another
        // selector of the same kind/channel shares its tick.
        let exact_bank_value_edit =
            k.is_bank_program() && old.is_some_and(|point| point.tick == tick);
        if !exact_bank_value_edit
            && events.iter().any(|a| {
                Some(a.id) != id
                    && a.tick == tick
                    && a.kind == k
                    && (a.channel == ch || a.channel.is_none() || ch.is_none())
            })
        {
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Glide {
    track_id: u64,
    clip_id: u64,
    note_id: u64,
    semitones: f64,
    duration_ticks: u64,
    steps: Option<u32>,
    curve: Option<String>,
    bend_range_semitones: Option<f64>,
    #[serde(default)]
    edit_all_repeats: bool,
}

struct GlidePlan {
    start: u64,
    off: u64,
    range: f64,
    edits: Vec<Value>,
}

/// A musical gesture expands to native MIDI events; it never changes the
/// instrument's pitch range, tramples a bend, or rewrites a note.
pub(super) fn glide(
    p: &mut Project,
    args: &Map<String, Value>,
    focus: &mut Option<(u64, Option<u64>)>,
) -> Result<Value, String> {
    let q: Glide =
        serde_json::from_value(Value::Object(args.clone())).map_err(|e| e.to_string())?;
    let t = p
        .track(q.track_id)
        .filter(|t| t.accepts_clips())
        .ok_or("Choose an unfrozen instrument track")?;
    let c = p.clip(q.track_id, q.clip_id).ok_or("No such MIDI clip")?;
    let note_index = c
        .notes
        .iter()
        .position(|n| n.id == q.note_id)
        .ok_or("No such note in clip")?;
    let plan = glide_plan(t, c, &c.notes[note_index], &q)?;

    // Phrase links share controller data, not arrangement windows, neighboring
    // notes, or receiving instruments. A glide safe here can detune another
    // voice or lose its neutral reset at a linked placement.
    let linked = p.linked_copies(c.id);
    if !linked.is_empty() {
        let linked: std::collections::HashSet<_> = linked.iter().copied().collect();
        for row in p.tracks.iter().filter(|row| !row.is_frozen()) {
            for copy in row
                .clips
                .iter()
                .filter(|copy| copy.id != c.id && linked.contains(&copy.id))
            {
                if copy.editable_midi_ticks() <= plan.start {
                    continue; // No generated point plays in this copy's window.
                }
                let note = copy
                    .notes
                    .get(note_index)
                    .ok_or("Linked phrase note is missing")?;
                glide_plan(row, copy, note, &q).map_err(|reason| format!(
                    "Can't write this glide: linked clip “{}” (id {}) on “{}”: {reason} Make that copy independent to edit only this placement.",
                    copy.name, copy.id, row.name))?;
            }
        }
    }
    let mut result = edit(p,json!({"track_id":q.track_id,"clip_id":q.clip_id,"edits":plan.edits,"edit_all_repeats":q.edit_all_repeats}).as_object().unwrap(),focus)?;
    result["glide"] = json!({"note_id":q.note_id,"start_tick":plan.start,"reset_tick":plan.off,"semitones":q.semitones,"assumed_bend_range_semitones":plan.range});
    Ok(result)
}

fn glide_plan(
    t: &Track,
    c: &daw_core::Clip,
    n: &daw_core::MidiNote,
    q: &Glide,
) -> Result<GlidePlan, String> {
    if t.clap_instrument.as_ref().is_some_and(|c| {
        matches!(
            c.plugin_id.as_str(),
            daw_plugins::DRUM_RACK_ID | daw_plugins::DRUMS_ID
        )
    }) {
        return Err("This percussion instrument does not play pitch bend. Use a bend-capable synth or chromatic Sampler.".into());
    }
    let ch = n.channel;
    // OverDAW’s ordinary synths may combine input channels into one voice
    // bank. Never assume that a different channel safely isolates held notes.
    let span = c.editable_midi_ticks();
    let off = n
        .start_tick
        .checked_add(n.duration_ticks)
        .filter(|t| *t < span)
        .ok_or("Leave room in the source for a bend reset at note-off")?;
    if !(2..=n.duration_ticks).contains(&q.duration_ticks) {
        return Err("Choose a glide duration of at least two ticks within the held note.".into());
    }
    let start = off - q.duration_ticks;
    // Build track-wide CC64 state transitions up to `abs_off` (matching
    // `sequencer.rs`: same-tick controllers dispatch before NoteOff, and both
    // `synth.rs` and `framework.rs` treat CC64 >= 64 as track-wide damper).
    let abs_start = c.start_tick.saturating_add(start);
    let abs_off = c.start_tick.saturating_add(off);
    let mut sustain_events: Vec<(u64, bool)> = Vec::new();
    let mut push_sustain_from_clip = |clip: &daw_core::Clip, max_abs: u64| {
        if clip.muted || clip.length_ticks == 0 || clip.start_tick > max_abs {
            return;
        }
        let eff = clip.editable_midi_ticks();
        let cycle = if clip.looped {
            clip.loop_cycle_ticks().max(1)
        } else {
            eff.max(1)
        };
        let end_abs = clip
            .start_tick
            .saturating_add(clip.length_ticks)
            .min(max_abs.saturating_add(1));
        for e in &clip.control_events {
            if e.kind != K::ControlChange(64) || e.tick >= eff {
                continue;
            }
            let down = e.value >= 64;
            if clip.looped {
                // Only inspect the last two cycles reaching `max_abs` to avoid expanding long loops.
                let span = end_abs.saturating_sub(clip.start_tick);
                let max_k = span.saturating_sub(1).saturating_sub(e.tick) / cycle;
                let first_k = max_k.saturating_sub(1);
                for k in first_k..=max_k {
                    let abs = clip.start_tick.saturating_add(e.tick + k * cycle);
                    if abs <= max_abs {
                        sustain_events.push((abs, down));
                    }
                }
            } else {
                let abs = clip.start_tick.saturating_add(e.tick);
                if abs <= max_abs {
                    sustain_events.push((abs, down));
                }
            }
        }
    };
    for other in &t.clips {
        if other.id != c.id
            && !other.muted
            && other.length_ticks > 0
            && other.start_tick.saturating_add(other.length_ticks) <= c.start_tick
        {
            push_sustain_from_clip(other, abs_off);
        }
    }
    // Include target clip's sustain transitions (including previous loop cycle if looped).
    let horizon = if c.looped {
        abs_off
            .saturating_add(c.loop_cycle_ticks())
            .min(c.start_tick.saturating_add(c.length_ticks))
    } else {
        abs_off
    };
    push_sustain_from_clip(c, horizon);
    // Keep same-tick ordering deterministic: if multiple CC64 events share a
    // tick, the last one wins (so later entries overwrite earlier ones).
    sustain_events.sort_by_key(|(tick, _)| *tick);
    let sustain_down_at = |tick: u64| -> bool {
        let mut down = false;
        for &(ev_tick, ev_down) in &sustain_events {
            if ev_tick > tick {
                break;
            }
            down = ev_down;
        }
        down
    };
    let effective_end_tick = |note_end: u64| -> u64 {
        if !sustain_down_at(note_end) {
            return note_end;
        }
        // Damper stays latched until the first CC64 < 64 strictly after note-off.
        sustain_events
            .iter()
            .find(|&&(ev_tick, ev_down)| ev_tick > note_end && !ev_down)
            .map_or(u64::MAX, |&(ev_tick, _)| ev_tick)
    };
    let sustained_overlap = |other_start: u64, other_end: u64| -> (bool, bool) {
        // The neutral bend at note-off dispatches before same-tick note-ons.
        // An adjoining note attacks at center and never hears this gesture.
        let nominal = other_start < abs_off && other_end > abs_start;
        if nominal {
            return (true, false);
        }
        let eff_end = effective_end_tick(other_end);
        (other_start < abs_off && eff_end > abs_start, true)
    };
    for other in &c.notes {
        if other.id == n.id {
            continue;
        }
        let o_start = c.start_tick.saturating_add(other.start_tick);
        let o_end = o_start.saturating_add(other.duration_ticks);
        let (hits, via_sustain) = sustained_overlap(o_start, o_end);
        if hits {
            return Err(if via_sustain {
                "Pitch bend is channel-wide: another note is still sounding under the sustain pedal during this glide/reset. Isolate the note on a separate track."
            } else {
                "Pitch bend is channel-wide: another note overlaps this glide/reset. Isolate the note on a separate track."
            }.into());
        }
    }
    // Check looped previous cycle of target clip (including target note's prior repeat).
    if c.looped {
        let cycle = c.loop_cycle_ticks().max(1);
        if c.length_ticks > cycle {
            for other in &c.notes {
                if other.start_tick >= span {
                    continue;
                }
                let prev_start = c.start_tick.saturating_add(other.start_tick);
                let prev_end = prev_start
                    .saturating_add(other.duration_ticks)
                    .min(c.start_tick.saturating_add(cycle));
                // Check whether the previous repeat stays sounding across the
                // cycle seam into the next repeat's glide window.
                let next_abs_start = abs_start.saturating_add(cycle);
                let next_abs_off = abs_off.saturating_add(cycle);
                let prev_eff_end = effective_end_tick(prev_end);
                if prev_start <= next_abs_off && prev_eff_end > next_abs_start {
                    return Err("Pitch bend is channel-wide: a sustained note from the previous loop repeat overlaps this glide/reset. Isolate the note on a separate track.".into());
                }
            }
        }
    }
    // Check notes from preceding unmuted clips held into this glide via sustain.
    for other_clip in &t.clips {
        if other_clip.id == c.id
            || other_clip.muted
            || other_clip.length_ticks == 0
            || other_clip
                .start_tick
                .saturating_add(other_clip.length_ticks)
                > c.start_tick
        {
            continue;
        }
        let eff = other_clip.editable_midi_ticks();
        let cycle = if other_clip.looped {
            other_clip.loop_cycle_ticks().max(1)
        } else {
            eff.max(1)
        };
        let clip_end = other_clip
            .start_tick
            .saturating_add(other_clip.length_ticks);
        for other in &other_clip.notes {
            if other.start_tick >= eff {
                continue;
            }
            let last_start = if other_clip.looped {
                let span = other_clip.length_ticks;
                let k = span.saturating_sub(1).saturating_sub(other.start_tick) / cycle;
                other_clip
                    .start_tick
                    .saturating_add(other.start_tick + k * cycle)
            } else {
                other_clip.start_tick.saturating_add(other.start_tick)
            };
            let last_end = last_start
                .saturating_add(other.duration_ticks)
                .min(clip_end);
            if last_start <= abs_off && effective_end_tick(last_end) > abs_start {
                return Err("Pitch bend is channel-wide: a note from a preceding clip is still sounding under the sustain pedal during this glide/reset. Isolate the note on a separate track.".into());
            }
        }
    }
    if t.clips.iter().any(|other| {
        other.id != c.id
            && !other.muted
            && other.start_tick < c.start_tick.saturating_add(c.length_ticks)
            && other.start_tick.saturating_add(other.length_ticks) > c.start_tick
            && (!other.notes.is_empty() || !other.control_events.is_empty())
    }) {
        return Err("Another MIDI clip overlaps this source on the same track; isolate it before writing a channel-wide glide.".into());
    }
    // A bend not reset in a preceding clip can carry into this clip. Inspect
    // the last occurrence arithmetically rather than expanding loops.
    let previous = t
        .clips
        .iter()
        .filter(|other| {
            other.id != c.id
                && !other.muted
                && other.length_ticks > 0
                && other.start_tick.saturating_add(other.length_ticks) <= c.start_tick
        })
        .flat_map(|other| {
            let effective = other.editable_midi_ticks();
            other
                .control_events
                .iter()
                .filter(move |e| e.kind == K::PitchBend && e.tick < effective)
                .map(move |e| {
                    let last = if other.looped {
                        e.tick
                            + ((other.length_ticks - 1 - e.tick) / other.loop_cycle_ticks().max(1))
                                * other.loop_cycle_ticks().max(1)
                    } else {
                        e.tick
                    };
                    (other.start_tick.saturating_add(last), e.value)
                })
        })
        .max_by_key(|(tick, _)| *tick);
    let prefix_bend = c
        .control_events
        .iter()
        .filter(|e| e.kind == K::PitchBend && e.tick < start)
        .max_by_key(|e| e.tick)
        .map(|e| e.value);
    // In the first pass the clip inherits the preceding clip's bend. In a
    // later pass it may instead inherit its own unreleased end-of-cycle bend.
    let cycle = c.loop_cycle_ticks();
    let repeat_reaches_glide = c.looped && c.length_ticks.saturating_sub(cycle) > start;
    let later_bend = repeat_reaches_glide
        .then(|| {
            c.control_events
                .iter()
                .filter(|e| e.kind == K::PitchBend && e.tick < cycle)
                .max_by_key(|e| e.tick)
                .map(|e| e.value)
        })
        .flatten();
    if c.control_events
        .iter()
        .any(|e| e.kind == K::PitchBend && (start..=off).contains(&e.tick))
        || prefix_bend
            .or(previous.map(|(_, v)| v))
            .is_some_and(|v| v != 0)
        || prefix_bend.or(later_bend).is_some_and(|v| v != 0)
    {
        return Err("This channel already has an active or overlapping bend. Existing expression was left alone.".into());
    }
    let range = q.bend_range_semitones.unwrap_or(2.);
    if t.clap_instrument
        .as_ref()
        .is_some_and(|c| crate::plugins::find_builtin_info(&c.plugin_id).is_some())
        && range != 2.
    {
        return Err("Built-in instruments receive a fixed ±2-semitone pitch bend; choose a smaller interval or an external instrument configured for a wider range.".into());
    }
    if !range.is_finite()
        || !(0.0..=96.).contains(&range)
        || range == 0.
        || !q.semitones.is_finite()
        || q.semitones == 0.
        || q.semitones.abs() > range
    {
        return Err("Requested interval must fit the receiving instrument's bend range".into());
    }
    let smooth = match q.curve.as_deref().unwrap_or("smooth") {
        "smooth" => true,
        "linear" => false,
        _ => return Err("curve must be smooth or linear".into()),
    };
    let count = q
        .steps
        .unwrap_or(8)
        .min(u32::try_from(q.duration_ticks).unwrap_or(u32::MAX));
    if !(2..=32).contains(&count) || q.steps.is_some_and(|s| !(2..=32).contains(&s)) {
        return Err("Use 2..32 steps".into());
    }
    let channel = ch.map_or_else(|| json!("track"), |v| json!(v + 1));
    let point = |tick, v: i16| json!({"op":"add","lane":"pitch_bend","channel":channel,"tick":tick,"value":v});
    let mut edits = Vec::new();
    // A partial final iteration can cut a pitch gesture between its last
    // audible non-neutral point and the note-off reset. The receiver keeps
    // that bend even after this clip ends; never detune the next phrase.
    let tail = if c.looped { c.length_ticks % cycle } else { 0 };
    for i in 0..count {
        let t = f64::from(i) / f64::from(count - 1);
        let f = if smooth { t * t * (3. - 2. * t) } else { t };
        let bend = if q.semitones >= 0. { 8191. } else { 8192. };
        let offset =
            (u128::from(i) * u128::from(q.duration_ticks - 1) / u128::from(count - 1)) as u64;
        let tick = start + offset;
        let value = (bend * q.semitones * f / range).round() as i16;
        if tail <= off && tick < tail && value != 0 {
            return Err("The final partial repeat would cut off the pitch-bend reset and detune the following phrase. Extend that repeat past the reset, or split the final repetition before adding this glide.".into());
        }
        edits.push(point(tick, value));
    }
    edits.push(point(off, 0));
    if c.looped && c.length_ticks > span && !q.edit_all_repeats {
        return Err("This source repeats; inspect list_midi_expression and set edit_all_repeats:true to edit every repeat".into());
    }
    Ok(GlidePlan {
        edits,
        start,
        off,
        range,
    })
}
