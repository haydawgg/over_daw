//! Regression tests for the Co-Producer audit fixes: groove on step
//! patterns, sidechain targets, no-op reporting on live edits, and bounce
//! settings that used to fall back silently.
use super::*;

fn call(h: &mut TestHost, name: &str, args: Value) -> Value {
    call_tool_with_discovery(h, name, &args).unwrap_or_else(|e| panic!("{name}: {e}"))
}

#[test]
fn groove_refuses_to_detach_a_step_pattern_unless_asked() {
    let mut h = TestHost::default();
    let kit = h.project.add_track("Kit").unwrap();
    let pattern = call(
        &mut h,
        "upsert_drum_pattern",
        json!({"track":kit,"lanes":{"kick":"x...x...x...x...","closed_hat":"..x...x...x...x."}}),
    );
    let clip = pattern["clip_id"].as_u64().unwrap();
    let src_track = h.project.add_track("Feel").unwrap();
    let src = h.project.add_clip(src_track, "Feel", 0, 3840).unwrap();
    for start in [30, 510, 990, 1470] {
        h.project
            .add_note(src_track, src, 36, 100, start, 60)
            .unwrap();
    }
    let groove = json!({"track":kit,"clip_id":clip,"source_track":src_track,"source_clip":src});
    let before = h.project.clone();
    let err = call_tool(&mut h, "apply_groove", &groove).unwrap_err();
    assert!(err.contains("step pattern"), "{err}");
    assert_eq!(h.project, before);
    assert!(h.project.clip(kit, clip).unwrap().pattern_in_sync());

    let mut detach = groove.clone();
    detach["detach_pattern"] = json!(true);
    let moved = call(&mut h, "apply_groove", detach);
    assert!(moved["moved"].as_u64().unwrap() > 0, "{moved}");
    assert!(!h.project.clip(kit, clip).unwrap().pattern_in_sync());
}

#[test]
fn groove_counts_notes_it_could_not_move_past_the_clip_end() {
    let mut h = TestHost::default();
    let t = h.project.add_track("Keys").unwrap();
    let c = h.project.add_clip(t, "Keys", 0, 960).unwrap();
    // The last note ends right at the clip end; a later anchor cannot pull it.
    h.project.add_note(t, c, 60, 100, 720, 240).unwrap();
    let src_track = h.project.add_track("Feel").unwrap();
    let src = h.project.add_clip(src_track, "Feel", 0, 1920).unwrap();
    h.project
        .add_note(src_track, src, 36, 100, 780, 60)
        .unwrap();
    let result = call(
        &mut h,
        "apply_groove",
        json!({"track":t,"clip_id":c,"source_track":src_track,"source_clip":src}),
    );
    assert_eq!(result["moved"], 0);
    assert_eq!(result["held_at_clip_end"], 1);
    assert_eq!(
        result["skipped"],
        "No change to the current settings or content"
    );
}

#[test]
fn sidechain_only_reaches_an_insert_that_takes_one() {
    let mut h = TestHost::default();
    let bass = h.project.add_track("Bass").unwrap();
    let kick = h.project.add_track("Kick").unwrap();
    call(
        &mut h,
        "mount_plugin",
        json!({"track":bass,"slot":"effect","plugin":"eq"}),
    );
    // Slot 0 is an EQ: it used to be wired silently.
    let err = call_tool_with_discovery(
        &mut h,
        "set_sidechain",
        &json!({"track":bass,"source_track":kick}),
    )
    .unwrap_err();
    assert!(err.contains("accepts a sidechain"), "{err}");
    let err = call_tool_with_discovery(
        &mut h,
        "set_sidechain",
        &json!({"track":bass,"effect_index":0,"source_track":kick}),
    )
    .unwrap_err();
    assert!(err.contains("no sidechain input"), "{err}");
    let err = call_tool_with_discovery(
        &mut h,
        "mount_plugin",
        &json!({"track":bass,"slot":"effect","plugin":"eq","sidechain_source":kick}),
    )
    .unwrap_err();
    assert!(err.contains("no sidechain input"), "{err}");

    call(
        &mut h,
        "mount_plugin",
        json!({"track":bass,"slot":"effect","plugin":"compressor"}),
    );
    // Without an index, the one insert that can take it is chosen.
    let wired = call(
        &mut h,
        "set_sidechain",
        json!({"track":bass,"source_track":kick}),
    );
    assert_eq!(wired["effect_index"], 1);
    assert_eq!(wired["sidechain_track_id"], kick);
    let effects = &h.project.track(bass).unwrap().clap_effects;
    assert_eq!(effects[0].sidechain_track_id, None);
    assert_eq!(effects[1].sidechain_track_id, Some(kick));
    // Disconnecting without an index finds the wired insert.
    let cleared = call(
        &mut h,
        "set_sidechain",
        json!({"track":bass,"source_track":null}),
    );
    assert_eq!(cleared["effect_index"], 1);
    assert_eq!(
        h.project.track(bass).unwrap().clap_effects[1].sidechain_track_id,
        None
    );
}

#[test]
fn live_batches_report_actions_that_changed_nothing() {
    let mut h = TestHost::default();
    let t = h.project.tracks[0].id;
    let volume = h.project.track(t).unwrap().volume;
    let result = call(
        &mut h,
        "batch",
        json!({"actions":[
            {"tool":"set_track_mix","args":{"track":t,"volume":volume}},
            {"tool":"set_track_mix","args":{"track":t,"volume":0.42}}
        ]}),
    );
    assert_eq!(
        result["results"][0]["skipped"],
        "No change to the current settings or content"
    );
    assert!(result["results"][1].get("skipped").is_none(), "{result}");
}

#[test]
fn bounce_rejects_unsupported_rates_and_reports_a_capped_tail() {
    let mut h = TestHost::default();
    let err = call_tool(
        &mut h,
        "bounce_and_analyze",
        &json!({"range":"loop","sample_rate":12345}),
    )
    .unwrap_err();
    assert!(err.contains("sample_rate"), "{err}");
    let err = call_tool(&mut h, "bounce_and_analyze", &json!({"tail_secs":-1})).unwrap_err();
    assert!(err.contains("tail_secs"), "{err}");

    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("tail.wav");
    let report = call(
        &mut h,
        "bounce_and_analyze",
        json!({"range":"song","tail_secs":25.0,"analyze_tracks":false,"output_path":wav}),
    );
    assert_eq!(report["render"]["tail_secs"], 10.0);
    assert_eq!(report["render"]["tail_secs_requested"], 25.0);
    let wav = dir.path().join("plain.wav");
    let report = call(
        &mut h,
        "bounce_and_analyze",
        json!({"range":"song","tail_secs":0.5,"analyze_tracks":false,"output_path":wav}),
    );
    assert!(report["render"]["tail_secs_requested"].is_null());
}

#[test]
fn groove_transfers_note_owned_pressure_and_leaves_stationary_expression() {
    let mut h = TestHost::default();
    let t = h.project.add_track("Performed keys").unwrap();
    let c = h.project.add_clip(t, "Reed", 0, 3840).unwrap();
    let selected = h.project.add_note(t, c, 62, 96, 480, 480).unwrap();
    h.project.add_note(t, c, 67, 91, 1500, 540).unwrap();
    use daw_core::model::MidiControlKind;
    h.project
        .add_control_point(t, c, MidiControlKind::PolyPressure(62), 510, 120)
        .unwrap();
    h.project
        .add_control_point(t, c, MidiControlKind::PolyPressure(62), 780, 45)
        .unwrap();
    h.project
        .add_control_point(t, c, MidiControlKind::PolyPressure(67), 1620, 110)
        .unwrap();
    let source = h.project.add_track("Groove").unwrap();
    let sc = h
        .project
        .add_clip(source, "Recorded kick", 0, 3840)
        .unwrap();
    h.project.add_note(source, sc, 36, 103, 600, 90).unwrap();
    let before = h.project.clone();
    let r = call(
        &mut h,
        "apply_groove",
        json!({"track":t,"clip_id":c,"source_track":source,"source_clip":sc,"source_pitch":36,"window_ticks":150,"note_ids":[selected]}),
    );
    assert_eq!(r["moved"], 1);
    let clip = h.project.clip(t, c).unwrap();
    assert_eq!(
        clip.notes.iter().map(|n| n.start_tick).collect::<Vec<_>>(),
        [600, 1500]
    );
    assert_eq!(
        clip.control_events
            .iter()
            .map(|p| (p.tick, p.kind, p.value))
            .collect::<Vec<_>>(),
        [
            (630, MidiControlKind::PolyPressure(62), 120),
            (900, MidiControlKind::PolyPressure(62), 45),
            (1620, MidiControlKind::PolyPressure(67), 110),
        ]
    );
    call(&mut h, "undo", json!({}));
    assert_eq!(h.project, before);
}

#[test]
fn groove_holds_a_cropped_repeat_pickup_and_does_not_expose_hidden_attack() {
    let mut h = TestHost::default();
    let t = h.project.add_track("Looped keys").unwrap();
    let c = h.project.add_clip(t, "Cropped pickup", 0, 3840).unwrap();
    for (pitch, start, duration) in [(73, 420, 240), (76, 1800, 120), (69, 2000, 90)] {
        h.project
            .add_note(t, c, pitch, 100, start, duration)
            .unwrap();
    }
    h.project.set_clip_looped(t, c, true);
    h.project.resize_clip(t, c, 5730);
    let source = h.project.add_track("Groove").unwrap();
    let sc = h
        .project
        .add_clip(source, "Recorded kick", 0, 3840)
        .unwrap();
    for tick in [480, 1880] {
        h.project.add_note(source, sc, 36, 103, tick, 90).unwrap();
    }
    let before = h.project.clone();
    let r = call(
        &mut h,
        "apply_groove",
        json!({"track":t,"clip_id":c,"source_track":source,"source_clip":sc,"source_pitch":36,"window_ticks":150}),
    );
    assert_eq!(r["moved"], 1);
    assert_eq!(r["held_at_clip_end"], 2);
    let clip = h.project.clip(t, c).unwrap();
    assert_eq!(
        clip.notes.iter().map(|n| n.start_tick).collect::<Vec<_>>(),
        [480, 1800, 2000]
    );
    assert!(
        clip.effective_note_occurrences()
            .iter()
            .any(|(n, t, d)| n.pitch == 76 && *t == 5640 && *d == 5730)
    );
    assert!(
        !clip
            .effective_note_occurrences()
            .iter()
            .any(|(n, t, _)| n.pitch == 69 && *t >= 3840)
    );
    call(&mut h, "undo", json!({}));
    assert_eq!(h.project, before);
}

#[test]
fn groove_preserves_partial_loop_occurrences_and_audible_gates() {
    for (start, gate, anchor, held) in [
        (400, 70, 515, true),  // Would lose the final attack.
        (515, 70, 400, true),  // Would gain a final attack.
        (420, 70, 440, true),  // Both attack; final 50-tick gate shrinks to 30.
        (300, 70, 350, false), // Fits in every repeat.
        (610, 70, 660, false), // Only the full repeat plays either way.
    ] {
        let mut h = TestHost::default();
        let t = h.project.add_track("Answer").unwrap();
        let id = h.project.add_clip(t, "Short last pass", 0, 960).unwrap();
        h.project.add_note(t, id, 78, 100, start, gate).unwrap();
        assert!(h.project.set_clip_looped(t, id, true));
        assert!(h.project.resize_clip(t, id, 1430));
        let source = h.project.add_track("Pocket").unwrap();
        let feel = h.project.add_clip(source, "Anchor", 0, 960).unwrap();
        h.project
            .add_note(source, feel, 36, 100, anchor, 40)
            .unwrap();
        let gates = |p: &Project| {
            p.clip(t, id)
                .unwrap()
                .effective_note_occurrences()
                .into_iter()
                .map(|(_, a, b)| b - a)
                .collect::<Vec<_>>()
        };
        let before = gates(&h.project);
        let r = call(
            &mut h,
            "apply_groove",
            json!({"track":t,"clip_id":id,"source_track":source,"source_clip":feel}),
        );
        assert_eq!(r["moved"], u64::from(!held));
        assert_eq!(r["held_at_clip_end"], u64::from(held));
        assert_eq!(
            h.project.clip(t, id).unwrap().notes[0].start_tick,
            if held { start } else { anchor }
        );
        assert_eq!(gates(&h.project), before);
    }
}

#[test]
fn groove_retimes_unique_key_pressure_from_original_note_positions() {
    use daw_core::model::MidiControlKind::{ControlChange, PolyPressure};
    let mut h = TestHost::default();
    let t = h.project.add_track("Reed").unwrap();
    let id = h.project.add_clip(t, "Emphasis", 0, 3360).unwrap();
    let lead = h.project.add_note(t, id, 73, 96, 1560, 235).unwrap();
    h.project.add_note(t, id, 73, 54, 1660, 40).unwrap();
    let src = h.project.add_track("Pocket").unwrap();
    let feel = h.project.add_clip(src, "Lilt", 0, 3360).unwrap();
    h.project.add_note(src, feel, 70, 70, 1620, 90).unwrap();
    for (kind, at, channel) in [
        (PolyPressure(73), 1584, None),
        (PolyPressure(73), 1670, None),
        (PolyPressure(73), 1584, Some(2)),
        (ControlChange(11), 1584, None),
        (PolyPressure(72), 1584, None),
        (PolyPressure(73), 1795, None),
    ] {
        h.project
            .add_control_point_with_channel(t, id, kind, at, 90, channel)
            .unwrap();
    }
    let before = h.project.clone();
    let r = call(
        &mut h,
        "apply_groove",
        json!({"track":t,"clip_id":id,"source_track":src,"source_clip":feel,"note_ids":[lead]}),
    );
    assert_eq!(r["moved"], 1);
    assert_eq!(r["held_at_clip_end"], 0);
    let points = &h.project.clip(t, id).unwrap().control_events;
    let lookup = |kind, at, ch| {
        points
            .iter()
            .any(|p| p.kind == kind && p.tick == at && p.channel == ch)
    };
    assert!(lookup(PolyPressure(73), 1644, None)); // Owns this note; stays 24 ticks after attack.
    assert!(!lookup(PolyPressure(73), 1584, None));
    assert!(lookup(PolyPressure(73), 1670, None)); // Ambiguous same-key overlap.
    assert!(lookup(PolyPressure(73), 1584, Some(2)));
    assert!(lookup(ControlChange(11), 1584, None));
    assert!(lookup(PolyPressure(72), 1584, None));
    assert!(lookup(PolyPressure(73), 1795, None)); // The original note-off is exclusive.
    call(&mut h, "undo", json!({}));
    assert_eq!(h.project, before);
}

#[test]
fn humanize_keeps_owned_pressure_with_each_jittered_note() {
    use daw_core::model::MidiControlKind::{ControlChange, PolyPressure};
    let mut h = TestHost::default();
    let t = h.project.add_track("Paper reed").unwrap();
    let id = h
        .project
        .add_clip(t, "Two articulated notes", 0, 3360)
        .unwrap();
    h.project.track_mut(t).unwrap().midi_output_channel = 5;
    let a = h.project.add_note(t, id, 73, 92, 1560, 235).unwrap();
    let b = h.project.add_note(t, id, 73, 96, 2100, 290).unwrap();
    h.project.add_note(t, id, 73, 70, 1680, 60).unwrap();
    for (kind, tick, channel) in [
        (PolyPressure(73), 1584, None),
        (PolyPressure(73), 1690, None), // two original same-key owners
        (PolyPressure(73), 2116, Some(5)),
        (PolyPressure(73), 1585, Some(2)),
        (ControlChange(1), 2240, None),
    ] {
        h.project
            .add_control_point_with_channel(t, id, kind, tick, 88, channel)
            .unwrap();
    }
    let before = h.project.clone();
    for seed in 1..=4 {
        let r = call(
            &mut h,
            "transform_notes",
            json!({"track":t,"clip":id,"operation":"humanize","note_ids":[a,b],"timing_ticks":160,"velocity_range":0,"seed":seed}),
        );
        let c = h.project.clip(t, id).unwrap();
        let at = |id| c.notes.iter().find(|n| n.id == id).unwrap().start_tick;
        let has = |kind, tick, ch| {
            c.control_events
                .iter()
                .any(|p| p.kind == kind && p.tick == tick && p.channel == ch)
        };
        assert!(at(a) != 1560 || at(b) != 2100, "{r}");
        assert!(has(PolyPressure(73), at(a) + 24, None));
        assert!(has(PolyPressure(73), at(b) + 16, Some(5)));
        assert!(has(PolyPressure(73), 1690, None));
        assert!(has(PolyPressure(73), 1585, Some(2)));
        assert!(has(ControlChange(1), 2240, None));
        call(&mut h, "undo", json!({}));
        assert_eq!(h.project, before);
    }
}

#[test]
fn grouped_nudge_pairs_pressure_before_any_neighbor_moves() {
    use daw_core::MidiControlKind::{ControlChange, PolyPressure};
    let mut h = TestHost::default();
    let t = h.project.add_track("Lattice reed").unwrap();
    let c = h.project.add_clip(t, "Accented answer", 0, 3360).unwrap();
    let mut ids = Vec::new();
    for (i, tick) in [120, 840, 1560].into_iter().enumerate() {
        let ch = if i == 1 { Some(0) } else { None };
        ids.push(
            h.project
                .add_note_with_channel(t, c, 65, 83, tick, 534, ch)
                .unwrap(),
        );
        for (dt, value) in [(66, 29 + i as i16 * 33), (310, 109 - i as i16 * 25)] {
            h.project
                .add_control_point_with_channel(t, c, PolyPressure(65), tick + dt, value, ch)
                .unwrap();
        }
    }
    // Channel 2 uses the same pitch and ticks; its own performance must not follow.
    h.project
        .add_note_with_channel(t, c, 65, 65, 104, 2700, Some(1))
        .unwrap();
    h.project
        .add_control_point_with_channel(t, c, PolyPressure(65), 906, 17, Some(1))
        .unwrap();
    h.project
        .add_control_point(t, c, ControlChange(11), 906, 83)
        .unwrap();
    // One pressure point is genuinely shared between selected and stationary notes.
    h.project.add_note(t, c, 65, 61, 220, 86).unwrap();
    h.project
        .add_control_point(t, c, PolyPressure(65), 247, 36)
        .unwrap();
    let original = h.project.clone();
    let record = |project: &Project| {
        let mut curve: Vec<_> = project
            .clip(t, c)
            .unwrap()
            .control_events
            .iter()
            .map(|p| (p.id, p.tick, p.kind, p.channel, p.value))
            .collect();
        curve.sort_by_key(|p| p.0);
        curve
    };
    for delta in [720i64, 1440] {
        let expected: Vec<_> = record(&original)
            .into_iter()
            .map(|(id, tick, kind, ch, v)| {
                let attached =
                    matches!(kind, PolyPressure(65)) && ch.unwrap_or(0) == 0 && tick != 247;
                (
                    id,
                    if attached { tick + delta as u64 } else { tick },
                    kind,
                    ch,
                    v,
                )
            })
            .collect();
        let r = call(
            &mut h,
            "edit_midi_notes",
            json!({"track":t,"clip":c,"note_ids":ids,"start_delta_ticks":delta}),
        );
        assert_eq!(r["updated_count"], 3);
        assert_eq!(record(&h.project), expected);
        call(&mut h, "undo", json!({}));
        assert_eq!(h.project, original);
    }
}

#[test]
fn quantizing_a_pair_keeps_pressure_with_the_later_note() {
    use daw_core::MidiControlKind::{ControlChange, PolyPressure};
    let mut h = TestHost::default();
    let t = h.project.add_track("Soft brass").unwrap();
    let c = h.project.add_clip(t, "Delayed response", 0, 3840).unwrap();
    let a = h.project.add_note(t, c, 70, 98, 750, 700).unwrap();
    let b = h
        .project
        .add_note_with_channel(t, c, 70, 89, 1510, 280, Some(0))
        .unwrap();
    for (tick, value) in [(810, 90), (1080, 29), (1570, 116), (1710, 20)] {
        h.project
            .add_control_point(t, c, PolyPressure(70), tick, value)
            .unwrap();
    }
    h.project
        .add_control_point(t, c, ControlChange(11), 1570, 76)
        .unwrap();
    let initial = h.project.clone();
    let r = call(
        &mut h,
        "quantize_notes",
        json!({"track":t,"clip":c,"note_ids":[a,b],"grid":"1/4","strength":1.0}),
    );
    assert_eq!(r["moved"], 2);
    let clip = h.project.clip(t, c).unwrap();
    assert_eq!(
        clip.notes.iter().map(|n| n.start_tick).collect::<Vec<_>>(),
        [960, 1920]
    );
    assert_eq!(
        clip.control_events
            .iter()
            .map(|p| (p.tick, p.value))
            .collect::<Vec<_>>(),
        [(1020, 90), (1290, 29), (1570, 76), (1980, 116), (2120, 20)]
    );
    call(&mut h, "undo", json!({}));
    assert_eq!(h.project, initial);
}
