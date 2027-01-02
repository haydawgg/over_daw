//! Arrangement and performance edits operate on the same draft as other batch actions.
use super::*;
type Args = Map<String, Value>;
type Focus = Option<(u64, Option<u64>)>;

fn op(args: &Args) -> Result<&str, String> {
    args.get("operation")
        .and_then(Value::as_str)
        .ok_or("operation required".into())
}
fn position(p: &Project, args: &Args, key: &str) -> Result<u64, String> {
    parse_position(
        args.get(key).ok_or_else(|| format!("{key} is required"))?,
        &p.signature_map(),
    )
}
pub(super) fn arrange(p: &mut Project, args: &Args, duplicate: bool) -> Result<Value, String> {
    let action = if duplicate { "duplicate" } else { op(args)? };
    let id = if action == "add" {
        let name = args
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("Provide a section name")?;
        let at = position(p, args, "position")?;
        if p.markers.iter().any(|m| m.tick == at) {
            return Err("A section already starts here".into());
        }
        p.add_section(at, name)
    } else {
        let id = args
            .get("marker_id")
            .and_then(Value::as_u64)
            .ok_or("Pass marker_id from list_sections")?;
        let section = p.section(id).ok_or("Unknown section")?;
        match action {
            "duplicate" => p.copy_section_to(id, section.end_tick)?,
            "copy" => p.copy_section_to(id, position(p, args, "position")?)?,
            "move" => {
                p.move_section_to(id, position(p, args, "position")?)?;
                id
            }
            "delete" => {
                if !p.delete_section(id) {
                    return Err("Cannot delete section".into());
                }
                return Ok(json!({"deleted":id}));
            }
            "rename" => {
                p.rename_marker(
                    id,
                    args.get("name")
                        .and_then(Value::as_str)
                        .filter(|n| !n.trim().is_empty())
                        .ok_or("name required")?,
                );
                id
            }
            _ => return Err("Unknown arrangement operation".into()),
        }
    };
    let s = p.section(id).ok_or("Could not resolve resulting section")?;
    let mut clips = Vec::new();
    for track in &p.tracks {
        for (id, start) in track
            .clips
            .iter()
            .map(|c| (c.id, c.start_tick))
            .chain(track.audio_clips.iter().map(|c| (c.id, c.start_tick)))
        {
            if (s.start_tick..s.end_tick).contains(&start) {
                clips.push(json!({"track_id":track.id,"clip_id":id,"start_tick":start}));
            }
        }
    }
    Ok(
        json!({"marker_id":id,"name":s.name,"start_tick":s.start_tick,"end_tick":s.end_tick,"clips":clips}),
    )
}

pub(super) fn clips(
    p: &mut Project,
    a: &Args,
    audio: bool,
    focus: &mut Focus,
) -> Result<Value, String> {
    let t = resolve_track_id(p, a, "track")?;
    let track = p.track(t).unwrap();
    if !track.accepts_clips() {
        return Err("Cannot edit clips on a frozen or bus track".into());
    }
    if a.contains_key("clip") {
        return Err("Use clip_id for a clip operation".into());
    }
    let id = a
        .get("clip_id")
        .and_then(Value::as_u64)
        .ok_or("clip_id required")?;
    let (start, len) = if audio {
        let c = p.audio_clip(t, id).ok_or("Unknown audio clip on track")?;
        (c.start_tick, c.length_ticks)
    } else {
        let c = p.clip(t, id).ok_or("Unknown MIDI clip on track")?;
        (c.start_tick, c.length_ticks)
    };
    // The desktop resolves grouped audio clips by unique matching bounds.
    // Do not let an MCP operation silently break a linked mic performance.
    let linked = if audio && track.edit_group != 0 {
        let members = p
            .linked_audio_members(t, id)
            .ok_or("Linked audio needs one matching, unfrozen clip on every group track")?;
        if members.len() > 1 {
            use daw_core::model::LinkedAudioEdit;
            let edge = match op(a)? {
                "split" => Some(LinkedAudioEdit::Split { at: position(p, a, "position")? }),
                "trim_start" => Some(LinkedAudioEdit::TrimStart { at: position(p, a, "position")? }),
                "resize" => Some(LinkedAudioEdit::Resize {
                    length: parse_duration(a.get("length").ok_or("length required")?, &p.signature_map(), start)?,
                }),
                "move" | "mute" | "unmute" => None,
                _ => return Err("Use the timeline for this linked audio edit; Co-Producer supports linked moves, mutes, splits, trims and resizes".into()),
            };
            if let Some(edge) = edge {
                let rows = p.edit_linked_audio(t, id, edge)?;
                let pieces = &rows[0].1;
                let out = match edge {
                    LinkedAudioEdit::Split { at } | LinkedAudioEdit::TrimStart { at } => pieces
                        .iter()
                        .copied()
                        .find(|&piece| p.audio_clip(t, piece).is_some_and(|c| c.start_tick == at))
                        .ok_or("Missing resulting edge piece")?,
                    LinkedAudioEdit::Resize { .. } => id,
                };
                let affected = rows
                    .iter()
                    .map(|(track, clips)| {
                        json!({
                            "track_id":track,"pieces":clips
                        })
                    })
                    .collect::<Vec<_>>();
                *focus = Some((t, Some(out)));
                return Ok(json!({"track_id":t,"clip_id":out,"pieces":pieces,"affected":affected}));
            }
        }
        Some(members)
    } else {
        None
    };
    let mut out = id;
    let mut pieces = Vec::new();
    match op(a)? {
        "move" | "duplicate" => {
            let at = position(p, a, "position")?;
            at.checked_add(len).ok_or("Clip end out of range")?;
            if op(a)? == "duplicate" {
                out = p.allocate_id();
                if audio {
                    let mut c = p.audio_clip(t, id).unwrap().clone();
                    c.id = out;
                    p.track_mut(t).unwrap().audio_clips.push(c);
                } else {
                    let mut c = p.clip(t, id).unwrap().clone();
                    c.id = out;
                    c.reassign_note_ids(|| p.allocate_id());
                    p.track_mut(t).unwrap().clips.push(c);
                    p.link_copy(id, out);
                }
            }
            if audio {
                if let Some(members) = &linked
                    && op(a)? == "move"
                {
                    for &(member_track, member_clip) in members {
                        p.move_audio_clip(member_track, member_clip, at);
                    }
                    // Different follow-tempo modes can yield different new
                    // lengths, or a move can overlap an existing linked take.
                    // Both preview and direct calls roll back the full mutation.
                    if p.linked_audio_members(t, id).as_ref() != Some(members) {
                        return Err(
                            "Move would make linked audio ambiguous at the destination".into()
                        );
                    }
                } else {
                    p.move_audio_clip(t, out, at);
                }
            } else {
                p.move_clip(t, out, at);
            }
        }
        "split" => {
            let cut = position(p, a, "position")?;
            if audio {
                pieces = p
                    .split_audio_clip(t, id, cut)
                    .ok_or("Invalid audio split")?;
                out = *pieces
                    .iter()
                    .find(|&&cid| p.audio_clip(t, cid).is_some_and(|c| c.start_tick == cut))
                    .ok_or("Missing right piece")?;
            } else {
                out = p.split_midi_clip(t, id, cut).ok_or("Invalid MIDI split")?;
                pieces = vec![id, out];
            }
        }
        "resize" | "stretch" => {
            let length = parse_duration(
                a.get("length").ok_or("length required")?,
                &p.signature_map(),
                start,
            )?;
            start.checked_add(length).ok_or("Clip end out of range")?;
            if length == 0 {
                return Err("Length must be positive".into());
            }
            if op(a)? == "stretch" {
                let tempo = p.tempo_map();
                let c = p
                    .audio_clip_mut(t, id)
                    .ok_or("Stretch requires an audio clip")?;
                if c.looped || !c.warp_markers.is_empty() {
                    return Err("Stretch requires an unlooped clip without warp pins".into());
                }
                let window = c.source_duration_secs(&tempo);
                c.set_follow_tempo(true, &tempo);
                c.set_length_ticks(length);
                c.source_window_secs = Some(window);
            } else if audio {
                p.resize_audio_clip(t, id, length);
            } else {
                p.resize_clip(t, id, length);
            }
            if if audio {
                p.audio_clip(t, id).unwrap().length_ticks
            } else {
                p.clip(t, id).unwrap().length_ticks
            } != length
            {
                return Err("Resize exceeds clip limits".into());
            }
        }
        "trim_start" => {
            let at = position(p, a, "position")?;
            if audio {
                out = p.trim_audio_clip_start(t, id, at).ok_or(if at < start {
                    "Cannot extend this clip: check the loop limit and that every take has enough earlier source audio"
                } else {
                    "Invalid trim"
                })?;
            } else if !p.trim_clip_left(t, id, at) {
                return Err("Invalid trim".into());
            }
        }
        "fade" if audio => {
            let meter = p.signature_map();
            let c = p.audio_clip_mut(t, id).unwrap();
            if !a.contains_key("fade_in") && !a.contains_key("fade_out") {
                return Err("Specify fade_in or fade_out".into());
            }
            for (key, dest, off, sliced) in [
                (
                    "fade_in",
                    &mut c.fade_in_ticks,
                    &mut c.fade_in_offset_ticks,
                    &mut c.fade_in_sliced,
                ),
                (
                    "fade_out",
                    &mut c.fade_out_ticks,
                    &mut c.fade_out_offset_ticks,
                    &mut c.fade_out_sliced,
                ),
            ] {
                if let Some(v) = a.get(key) {
                    *dest = if v == 0 {
                        0
                    } else if key == "fade_out" {
                        crate::music::parse_duration_ending_at(
                            v,
                            &meter,
                            start.saturating_add(len),
                        )?
                    } else {
                        parse_duration(v, &meter, start)?
                    };
                    *off = 0;
                    *sliced = false;
                }
            }
            let vis_in = c.fade_in_ticks.saturating_sub(c.fade_in_offset_ticks);
            let vis_out = c.fade_out_ticks.saturating_sub(c.fade_out_offset_ticks);
            if vis_in.saturating_add(vis_out) > len {
                return Err("Fades exceed clip length".into());
            }
            c.clamp_fades();
        }
        "gain" if audio => {
            let gain = a
                .get("gain")
                .and_then(Value::as_f64)
                .filter(|g| (0.0..=2.0).contains(g))
                .ok_or("gain must be 0..2")?;
            p.set_audio_clip_gain(t, id, gain as f32);
        }
        // Silences the clip in place. Its notes, audio and position stay.
        kind @ ("mute" | "unmute") => {
            let muted = kind == "mute";
            if audio {
                for (member_track, member_clip) in linked.unwrap_or_else(|| vec![(t, id)]) {
                    p.audio_clip_mut(member_track, member_clip)
                        .ok_or("Unknown audio clip on track")?
                        .muted = muted;
                }
            } else {
                p.clip_mut(t, id).ok_or("Unknown MIDI clip on track")?.muted = muted;
            }
            *focus = Some((t, Some(id)));
            return Ok(json!({"track_id":t,"clip_id":id,"muted":muted}));
        }
        "make_independent" if !audio => {
            if !p.make_independent(id) {
                return Err("This clip is not linked".into());
            }
        }
        "delete" => {
            if audio {
                p.delete_audio_clip(t, id);
            } else {
                p.delete_clip(t, id);
            }
            *focus = Some((t, None));
            return Ok(json!({"track_id":t,"deleted":id}));
        }
        _ => return Err("Unsupported clip operation".into()),
    }
    *focus = Some((t, Some(out)));
    Ok(json!({"track_id":t,"clip_id":out,"pieces":pieces}))
}

pub(super) fn mix(p: &mut Project, a: &Args) -> Result<Value, String> {
    let i = match a.get("slot").and_then(Value::as_str) {
        Some("A") => 0,
        Some("B") => 1,
        _ => return Err("slot must be A or B".into()),
    };
    match op(a)? {
        "capture" => p.capture_mix(i),
        "recall" if p.mixes[i].is_some() => {
            let mut trial = p.clone();
            let skipped = trial.restore_mix(i);
            if skipped > 0 {
                return Err(format!(
                    "Cannot restore {skipped} saved sends under the current routing. No mix settings changed."
                ));
            }
            *p = trial;
        }
        _ => return Err("Capture a mix before recalling it".into()),
    }
    Ok(json!({"slot":a["slot"],"operation":a["operation"]}))
}

pub(super) fn automation(p: &mut Project, a: &Args, focus: &mut Focus) -> Result<Value, String> {
    let (id, role) = resolve_target_slot(p, a)?;
    // All lanes offered by this tool (volume, pan and device parameters)
    // drive the underlying source, not its frozen playback.
    if p.track(id).is_some_and(|t| t.is_frozen()) {
        return Err("Unfreeze this track before editing its volume, pan or plug-in automation; these lanes are baked into its rendered audio.".into());
    }
    let meter = p.signature_map();
    let key = a
        .get("lane")
        .and_then(Value::as_str)
        .ok_or("lane required")?;
    let requested = a
        .get("value_unit")
        .map(|v| v.as_str().ok_or("value_unit must be a string"))
        .transpose()?;
    if requested.is_some() && key != "parameter" {
        return Err("value_unit only applies to plug-in parameter lanes".into());
    }
    let mut bounds = None;
    let (lane, min, max) = match key {
        "volume" if id == MASTER_BUS_ID => (&mut p.master_volume_automation, 0., 1.5),
        "volume" => (
            &mut p.track_mut(id).ok_or("Missing track")?.volume_automation,
            0.,
            1.5,
        ),
        "pan" => (
            &mut p
                .track_mut(id)
                .ok_or("Pan requires a track")?
                .pan_automation,
            -1.,
            1.,
        ),
        "parameter" => {
            let param = a
                .get("param_id")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .ok_or("Provide param_id")?;
            let cfg = project_slot_mut(p, id, role).ok_or("Empty plug-in slot")?;
            let uid = cfg.uid;
            let spec = inspect_builtin_params(&cfg.plugin_id, &cfg.state_blob)
                .and_then(|params| params.into_iter().find(|v| v.id == param && !v.readonly));
            if let Some(unit) = requested.filter(|u| *u != "normalized") {
                let v = spec
                    .as_ref()
                    .ok_or("The physical unit is unknown; use normalized for this parameter.")?;
                if !matches!(unit, "Hz" | "dB" | "ms" | "s" | "cents")
                    || v.unit != unit
                    || !v.min.is_finite()
                    || !v.max.is_finite()
                    || v.min >= v.max
                {
                    return Err(format!(
                        "Requested {unit} does not match the writable parameter {} ({})",
                        v.name, v.unit
                    ));
                }
                bounds = Some(daw_core::ParamBounds {
                    min: v.min,
                    max: v.max,
                    stepped: v.stepped,
                });
            }
            let lanes = if id == MASTER_BUS_ID {
                &mut p.master_param_automation
            } else {
                &mut p.track_mut(id).unwrap().param_automation
            };
            let slot = automation_slot(role);
            let idx = if let Some(i) = lanes
                .iter()
                .position(|l| l.slot == slot && l.param_id == param)
            {
                i
            } else {
                let v=spec.ok_or("Create this third-party automation lane in the desktop first, or choose a writable built-in parameter")?;
                lanes.push(daw_core::ParamLane {
                    slot,
                    plugin_uid: uid,
                    param_id: param,
                    name: v.name,
                    min: v.min,
                    max: v.max,
                    stepped: v.stepped,
                    lane: Default::default(),
                });
                lanes.len() - 1
            };
            if let Some(b) = bounds
                && (lanes[idx].min != b.min
                    || lanes[idx].max != b.max
                    || lanes[idx].stepped != b.stepped)
            {
                return Err("Stored automation range disagrees with current parameter metadata; re-create the lane in the desktop.".into());
            }
            (&mut lanes[idx].lane, 0., 1.)
        }
        _ => return Err("Unknown automation lane".into()),
    };
    // A lane that already holds points keeps its on/off state unless
    // `enabled` says otherwise. Adding points used to switch a lane the user
    // (or `set_track_mix` with disable_automation) had turned off back on.
    let mut accepted = Vec::new();
    let new_lane = lane.points.is_empty();
    if let Some(points) = a.get("points") {
        let points = points
            .as_array()
            .filter(|p| !p.is_empty() && p.len() <= 2048)
            .ok_or("Expected 1..2048 points")?;
        if a.get("replace") == Some(&Value::Bool(true)) {
            lane.points.clear()
        }
        for point in points {
            let tick = parse_position(&point["position"], &meter)?;
            let value = point["value"]
                .as_f64()
                .filter(|v| v.is_finite())
                .ok_or("Expected a finite automation value")?;
            let value = if let Some(b) = bounds {
                if !(b.min..=b.max).contains(&value) || (b.stepped && value.fract() != 0.) {
                    return Err(format!(
                        "Physical value must be in {}..{} in the parameter's unit",
                        b.min, b.max
                    ));
                }
                let normalized = b.normalize(value);
                if accepted.len() < 32 {
                    accepted.push(json!({"tick":tick,"value":value,"normalized":normalized}));
                }
                normalized
            } else {
                if !(min..=max).contains(&value) {
                    return Err("Automation value outside lane range".into());
                }
                value as f32
            };
            let idx = lane.insert_point(tick, value);
            if let Some(curve) = point.get("curve") {
                lane.points[idx].curve = curve
                    .as_f64()
                    .filter(|x| (-1.0..=1.0).contains(x))
                    .ok_or("curve must be -1..1")? as f32;
            }
        }
    } else if !a.contains_key("enabled") {
        return Err("Provide points or enabled".into());
    }
    lane.enabled = a
        .get("enabled")
        .map(|v| v.as_bool().ok_or("enabled must be boolean"))
        .transpose()?
        .unwrap_or(lane.enabled || new_lane);
    if id != MASTER_BUS_ID {
        *focus = Some((id, None))
    }
    let mut report =
        json!({"track_id":id,"lane":key,"points":lane.points.len(),"enabled":lane.enabled});
    if key == "parameter" {
        report["input_unit"] = json!(requested.unwrap_or("normalized"));
        if let Some(b) = bounds {
            report["physical_range"] = json!([b.min, b.max]);
            report["first_32_input_points"] = json!(accepted);
        }
    }
    Ok(report)
}

pub(super) fn drum(p: &mut Project, a: &Args, focus: &mut Focus) -> Result<Value, String> {
    let t = resolve_track_id(p, a, "track")?;
    let tr = p.track(t).unwrap();
    let id = resolve_clip_id(tr, a)?;
    let c = p.clip(t, id).unwrap();
    if !tr.accepts_clips() || !c.pattern_in_sync() || !c.trimmed_takes.is_empty() {
        return Err("Requires an editable, synchronized pattern".into());
    }
    let mut pattern = c.pattern.as_deref().ok_or("Not a drum pattern")?.clone();
    let bank = a
        .get("variation")
        .map(parse_variation_index)
        .transpose()?
        .unwrap_or(pattern.solo);
    let hits = a
        .get("hits")
        .and_then(Value::as_array)
        .filter(|x| !x.is_empty() && x.len() <= 1024)
        .ok_or("Provide 1..1024 hit edits")?;
    for item in hits {
        let lane = resolve_drum_lane(&item["lane"])?;
        let step = item["step"]
            .as_u64()
            .filter(|&v| v < u64::from(pattern.lane_steps(lane)))
            .ok_or("step outside the lane's grid")? as u8;
        if item.get("delete").is_some_and(|v| !v.is_boolean()) {
            return Err("delete must be boolean".into());
        }
        if item["delete"] == true {
            pattern.set(bank, lane, step, None);
            continue;
        }
        let mut h = pattern.hit(bank, lane, step).unwrap_or_default();
        for (key, dest, min, max) in [
            ("velocity", &mut h.velocity, 1, 127),
            ("chance", &mut h.chance, 0, 100),
            ("repeats", &mut h.repeats, 1, 4),
        ] {
            if let Some(v) = item.get(key) {
                *dest = v
                    .as_u64()
                    .filter(|n| (min..=max).contains(n))
                    .ok_or_else(|| format!("Invalid {key}"))? as u8;
            }
        }
        if let Some(v) = item.get("accent") {
            h.accent = v.as_bool().ok_or("Invalid accent")?;
        }
        if let Some(v) = item.get("nudge") {
            h.nudge = parse_nudge(&pattern, lane, v, step)?;
        }
        pattern.set(bank, lane, step, Some(h));
    }
    if c.pattern.as_deref() != Some(&pattern) && !p.update_pattern(t, id, pattern) {
        return Err("Cannot update pattern".into());
    }
    *focus = Some((t, Some(id)));
    Ok(json!({"track_id":t,"clip_id":id,"variation":bank,"edits":hits.len()}))
}

pub(super) fn groove(p: &mut Project, a: &Args, focus: &mut Focus) -> Result<Value, String> {
    let t = resolve_track_id(p, a, "track")?;
    let src = resolve_track_id(p, a, "source_track")?;
    let tr = p.track(t).unwrap();
    if !tr.accepts_clips() {
        return Err("Cannot edit frozen tracks".into());
    }
    let id = resolve_clip_id(tr, a)?;
    let sel = note_selection(tr, id, a)?;
    let from = a
        .get("source_clip")
        .and_then(Value::as_u64)
        .ok_or("Pass source_clip ID")?;
    let source = p.clip(src, from).ok_or("Missing source clip")?;
    let filter = a.get("source_pitch").map(parse_pitch).transpose()?;
    let strength = a
        .get("strength")
        .map(|v| {
            v.as_f64()
                .filter(|s| (0.0..=1.).contains(s))
                .ok_or("strength must be 0..1")
        })
        .transpose()?
        .unwrap_or(1.);
    let radius = a
        .get("window_ticks")
        .map(|v| {
            v.as_u64()
                .filter(|&n| n <= 3840)
                .ok_or("Invalid window_ticks")
        })
        .transpose()?
        .unwrap_or(120);
    let target = p.clip(t, id).unwrap();
    // Moving a step pattern's notes by hand detaches them from its grid, and
    // every later grid edit is then refused. Say so instead of doing it quietly.
    let detach = a
        .get("detach_pattern")
        .map(|v| v.as_bool().ok_or("detach_pattern must be boolean"))
        .transpose()?
        .unwrap_or(false);
    if target.pattern_in_sync() && !detach {
        return Err("This clip is a step pattern. Grooving its notes would turn it into plain MIDI and stop grid edits; nudge hits with edit_drum_hits, or pass detach_pattern: true".into());
    }
    let from_tick = target
        .start_tick
        .saturating_sub(radius)
        .saturating_sub(source.start_tick);
    let until_tick = target
        .start_tick
        .saturating_add(target.editable_midi_ticks())
        .saturating_add(radius)
        .saturating_sub(source.start_tick);
    let mut anchors = source
        .note_occurrences_in(from_tick, until_tick)
        .filter(|(n, _, _)| filter.is_none_or(|f| n.pitch == f))
        .map(|(_, x, _)| source.start_tick.saturating_add(x))
        .collect::<Vec<_>>();
    if anchors.is_empty() {
        return Err("No source notes matched".into());
    }
    anchors.sort_unstable();
    let c = p.clip(t, id).unwrap();
    let end = c.editable_midi_ticks();
    let mut targets = Vec::new();
    let mut held_at_clip_end = 0;
    for n in &c.notes {
        if !sel.is_empty() && sel.binary_search(&n.id).is_err() {
            continue;
        }
        let at = c.start_tick.saturating_add(n.start_tick);
        let i = anchors.partition_point(|&x| x < at);
        let &nearest = anchors[i.saturating_sub(1)..(i + 1).min(anchors.len())]
            .iter()
            .min_by_key(|x| x.abs_diff(at))
            .unwrap();
        if nearest.abs_diff(at) > radius {
            continue;
        }
        let shift = ((nearest as i128 - at as i128) as f64 * strength).round() as i64;
        let next = n.start_tick.saturating_add_signed(shift);
        if next == n.start_tick {
            continue;
        }
        if next.saturating_add(n.duration_ticks) <= end {
            targets.push((n.id, next));
        } else {
            held_at_clip_end += 1;
        }
    }
    // Groove is an implicit timing correction like quantization. Preserve
    // each audible repeat's gate and the selected note's exclusive pressure
    // expression rather than modifying raw note starts behind the model.
    let moved = p.quantize_notes_to(t, id, &targets);
    held_at_clip_end += targets.len() - moved;
    if moved > 0 {
        p.clip_mut(t, id)
            .unwrap()
            .notes
            .sort_by_key(|n| (n.start_tick, n.pitch));
    }
    *focus = Some((t, Some(id)));
    Ok(json!({"track_id":t,"clip_id":id,"moved":moved,"held_at_clip_end":held_at_clip_end}))
}
