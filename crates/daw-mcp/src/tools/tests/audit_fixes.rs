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
    assert!(err.contains("unsupported sample_rate 12345"), "{err}");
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
