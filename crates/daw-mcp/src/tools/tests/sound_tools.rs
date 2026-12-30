//! Sample descriptors, key-aware pad tuning and the beat check on previews,
//! exercised through the public tools.
use super::*;

fn decaying_tone(hz: f32, secs: f32, sr: u32) -> Vec<f32> {
    (0..(secs * sr as f32) as usize)
        .map(|i| {
            let t = i as f32 / sr as f32;
            (2.0 * std::f32::consts::PI * hz * t).sin() * 0.8 * (-t * 2.5).exp()
        })
        .collect()
}

fn noise_burst(n: usize) -> Vec<f32> {
    let mut seed = 7u32;
    (0..n)
        .map(|i| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * (-(i as f32) / 2000.0).exp()
        })
        .collect()
}

fn sample_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let g1 = decaying_tone(49.0, 1.5, 48_000);
    write_test_stereo_wav(&dir.path().join("808 G1.wav"), 48_000, &g1, &g1);
    let hat = noise_burst(6000);
    write_test_stereo_wav(&dir.path().join("808 hat.wav"), 48_000, &hat, &hat);
    let pad = decaying_tone(220.0, 6.0, 22_050);
    write_test_stereo_wav(
        &dir.path().join("808 pad loop 90bpm Am.wav"),
        22_050,
        &pad,
        &pad,
    );
    dir
}

#[test]
fn search_describes_pitch_shape_tone_and_filename_hints() {
    let dir = sample_dir();
    let mut h = TestHost::default();
    let r = call_tool(
        &mut h,
        "search_samples",
        &json!({"folder":dir.path(),"query":"808"}),
    )
    .unwrap();
    assert_eq!(r["count"], 3);
    assert_eq!(r["described"], 3);
    let by_name = |name: &str| {
        r["samples"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == name)
            .unwrap()["audio"]
            .clone()
    };
    let sub = by_name("808 G1.wav");
    assert_eq!(sub["kind"], "one_shot");
    assert_eq!(sub["pitch"]["note"], "G1", "{sub}");
    assert_eq!(sub["tone"], "sub-heavy");
    assert!(sub["body_ms"].as_u64().unwrap() > 500, "{sub}");
    let hat = by_name("808 hat.wav");
    assert!(hat.get("pitch").is_none(), "{hat}");
    assert_eq!(hat["tone"], "bright");
    assert!(hat["body_ms"].as_u64().unwrap() < 200, "{hat}");
    let pad = by_name("808 pad loop 90bpm Am.wav");
    assert_eq!(pad["kind"], "loop");
    assert_eq!(pad["name_bpm"], 90.0);
    assert_eq!(pad["name_key"], "A minor");
    assert_eq!(pad["bars_at_name_bpm"], 2.25);

    let names_only = call_tool(
        &mut h,
        "search_samples",
        &json!({"folder":dir.path(),"describe":false}),
    )
    .unwrap();
    assert_eq!(names_only["described"], 0);
    assert!(names_only["samples"][0].get("audio").is_none());
    let one = call_tool(
        &mut h,
        "search_samples",
        &json!({"folder":dir.path(),"describe_limit":1}),
    )
    .unwrap();
    assert_eq!(one["described"], 1);
    assert!(
        call_tool(
            &mut h,
            "search_samples",
            &json!({"folder":dir.path(),"describe_limit":25})
        )
        .is_err()
    );
}

#[test]
fn drum_pad_tunes_a_pitched_sample_to_the_key() {
    let dir = sample_dir();
    let g1 = dir.path().join("808 G1.wav").display().to_string();
    let hat = dir.path().join("808 hat.wav").display().to_string();
    let mut h = TestHost::default();
    call_tool(
        &mut h,
        "create_track",
        &json!({"name":"Rack","plugin":"drum-rack"}),
    )
    .unwrap();
    let pad = |key: &str, extra: Value| {
        let mut args = json!({"track":"Rack","pad":key,"sample_path":g1});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        args
    };
    let r = call_tool(
        &mut h,
        "load_drum_rack_pad",
        &pad("kick", json!({"tune_to":"F"})),
    )
    .unwrap();
    assert_eq!(r["tuning"]["detected"], "G1", "{r}");
    assert!(
        (r["pitch_semitones"].as_f64().unwrap() + 2.0).abs() < 0.2,
        "{r}"
    );
    let r = call_tool(
        &mut h,
        "load_drum_rack_pad",
        &pad("kick", json!({"tune_to":"A#1"})),
    )
    .unwrap();
    assert!(
        (r["pitch_semitones"].as_f64().unwrap() - 3.0).abs() < 0.2,
        "{r}"
    );

    let before = h.project.clone();
    for bad in [
        pad("kick", json!({"tune_to":"F","pitch_semitones":1.0})),
        json!({"track":"Rack","pad":"kick","tune_to":"F"}),
        json!({"track":"Rack","pad":"closed_hat","sample_path":hat,"tune_to":"F"}),
        pad("kick", json!({"tune_to":"G9"})),
        pad("kick", json!({"tune_to":""})),
    ] {
        assert!(
            call_tool(&mut h, "load_drum_rack_pad", &bad).is_err(),
            "{bad}"
        );
    }
    assert_eq!(h.project, before);
}

#[test]
fn drum_pad_gain_and_decay_accept_audible_bounds_and_reject_edits_atomically() {
    let mut h = TestHost::default();
    call_tool(
        &mut h,
        "create_track",
        &json!({"name":"Rack","plugin":"drum-rack"}),
    )
    .unwrap();
    let dir = sample_dir();
    let sample = dir.path().join("808 G1.wav");
    for (gain, decay) in [(-24.0, 0.0), (6.0, 10.0), (-6.0, 1.5)] {
        let r = call_tool(
            &mut h,
            "load_drum_rack_pad",
            &json!({"track":"Rack","pad":0,"sample_path":sample,"gain_db":gain,"decay_secs":decay}),
        )
        .unwrap();
        assert_eq!(r["gain_db"], gain);
        assert_eq!(r["decay_secs"], decay);
    }
    let before = h.project.clone();
    for (field, value) in [
        ("gain_db", -60.0),
        ("gain_db", 24.0),
        ("decay_secs", 30.0),
        ("decay_secs", -0.1),
    ] {
        let bad = json!({"track":"Rack","pad":0, (field):value});
        let err = call_tool(&mut h, "load_drum_rack_pad", &bad).unwrap_err();
        assert!(err.contains(field), "{err}");
        let batched = json!({"dry_run":true,"actions":[
            {"tool":"load_drum_rack_pad","args":{"track":"Rack","pad":0,"gain_db":3}},
            {"tool":"load_drum_rack_pad","args":bad}
        ]});
        let err = call_tool(&mut h, "batch", &batched).unwrap_err();
        assert!(err.contains(field), "{err}");
        assert_eq!(h.project, before);
    }
}

#[test]
fn previews_report_which_beat_warnings_they_add_and_fix() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    call_tool(
        &mut h,
        "create_track",
        &json!({"name":"Drums","plugin":"drums"}),
    )
    .unwrap();
    let flat = json!({"dry_run":true,"actions":[{"tool":"upsert_drum_pattern","args":{"track":"Drums","bars":1,
        "lanes":{"kick":"x...x...x...x...","closed_hat":"x.x.x.x.x.x.x.x."}}}]});
    let staged = call_tool(&mut h, "batch", &flat).unwrap();
    let check = &staged["beat_check"];
    assert_eq!(check["warnings_before"], 0, "{staged:#}");
    let introduced = check["introduced"].as_array().unwrap();
    assert!(
        introduced
            .iter()
            .any(|f| f["code"] == "flat_velocity" && f["track"] == "Drums"),
        "{check}"
    );
    let id = staged["preview_id"].as_str().unwrap().to_owned();
    call_tool(&mut h, "apply_preview", &json!({"preview_id":id})).unwrap();

    let clip = h.project.tracks[0].clips[0].id;
    let fixed = json!({"dry_run":true,"actions":[{"tool":"upsert_drum_pattern","args":{"track":"Drums","clip_id":clip,"clear":true,
        "lanes":{"kick":"X...x...X...x...","closed_hat":"X.x.x.o.X.x.x.o."}}}]});
    let staged = call_tool(&mut h, "batch", &fixed).unwrap();
    let check = &staged["beat_check"];
    assert!(
        check["resolved"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["code"] == "flat_velocity"),
        "{check}"
    );
    assert_eq!(check["warnings_after"], 0, "{check}");
    assert_eq!(check["next"], "No beat_report warnings after this change.");
    call_tool(
        &mut h,
        "discard_preview",
        &json!({"preview_id":staged["preview_id"]}),
    )
    .unwrap();

    // A mix-only change does not re-lint the beat.
    let mix = json!({"dry_run":true,"actions":[{"tool":"set_track_mix","args":{"track":"Drums","volume":0.5}}]});
    let staged = call_tool(&mut h, "batch", &mix).unwrap();
    assert!(staged.get("beat_check").is_none(), "{staged:#}");
}

#[test]
fn pad_tuning_measures_the_selected_and_inherited_source_window() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("Two original tones.wav");
    let first = decaying_tone(98., 0.8, 48_000);
    let second: Vec<f32> = decaying_tone(116.54094, 0.8, 48_000)
        .into_iter()
        .map(|x| x * 0.55)
        .collect();
    let joined = [first, second].concat();
    write_test_stereo_wav(&source, 48_000, &joined, &joined);
    let mut h = TestHost::default();
    call_tool(
        &mut h,
        "create_track",
        &json!({"name":"Rack","plugin":"drum-rack"}),
    )
    .unwrap();
    call_tool(
        &mut h,
        "load_drum_rack_pad",
        &json!({"track":"Rack","pad":"kick","sample_path":source,"start_frac":0.5,"end_frac":1.0}),
    )
    .unwrap();
    let r = call_tool(
        &mut h,
        "load_drum_rack_pad",
        &json!({"track":"Rack","pad":"kick","sample_path":source,"tune_to":"F2"}),
    )
    .unwrap();
    assert_eq!(r["tuning"]["detected"], "A#2", "{r}");
    assert_eq!(r["tuning"]["source_frame_range"], json!([38400, 76800]));
    assert!(
        (r["pitch_semitones"].as_f64().unwrap() + 5.).abs() < 0.2,
        "{r}"
    );
}

#[test]
fn side_only_stereo_sample_is_not_silent_and_can_be_tuned() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("Original side tone.wav");
    let left = decaying_tone(164.81378, 1.0, 48_000);
    let right: Vec<f32> = left.iter().map(|&x| -x).collect();
    write_test_stereo_wav(&source, 48_000, &left, &right);
    let mut h = TestHost::default();
    let search = call_tool(&mut h, "search_samples", &json!({"folder":dir.path()})).unwrap();
    let a = &search["samples"][0]["audio"];
    assert_ne!(a["silent"], true, "{a}");
    assert!(a["peak_dbfs"].as_f64().unwrap() > -10., "{a}");
    assert_eq!(a["pitch"]["note"], "E3", "{a}");
    assert_eq!(a["mono_cancellation"], true);
    assert_eq!(a["mono_fold_down_rms_dbfs"], -120.0);
    call_tool(
        &mut h,
        "create_track",
        &json!({"name":"Rack","plugin":"drum-rack"}),
    )
    .unwrap();
    let r = call_tool(
        &mut h,
        "load_drum_rack_pad",
        &json!({"track":"Rack","pad":"kick","sample_path":source,"tune_to":"G3"}),
    )
    .unwrap();
    assert_eq!(r["tuning"]["detected"], "E3", "{r}");
    assert!(
        (r["pitch_semitones"].as_f64().unwrap() - 3.).abs() < 0.2,
        "{r}"
    );
}

#[test]
fn pad_tuning_refuses_an_unpitched_selected_window_without_changing_the_pad() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("Tone then silence.wav");
    let x = [decaying_tone(98., 0.8, 48_000), vec![0.0; 38_400]].concat();
    write_test_stereo_wav(&source, 48_000, &x, &x);
    let mut h = TestHost::default();
    call_tool(
        &mut h,
        "create_track",
        &json!({"name":"Rack","plugin":"drum-rack"}),
    )
    .unwrap();
    call_tool(
        &mut h,
        "load_drum_rack_pad",
        &json!({"track":"Rack","pad":"kick","sample_path":source}),
    )
    .unwrap();
    let before = h.project.clone();
    let r = call_tool(
        &mut h,
        "load_drum_rack_pad",
        &json!({"track":"Rack","pad":"kick","sample_path":source,"start_frac":0.5,"end_frac":1.0,"tune_to":"F2"}),
    );
    assert!(r.is_err(), "{r:?}");
    assert_eq!(h.project, before);
}

#[test]
fn pattern_timing_upsert_preserves_an_existing_cropped_loop() {
    let mut h = TestHost::default();
    let track = call_tool(
        &mut h,
        "create_track",
        &json!({"name":"Kit","plugin":"drums"}),
    )
    .unwrap()["track_id"]
        .as_u64()
        .unwrap();
    let created = call_tool(&mut h, "upsert_drum_pattern", &json!({"track":"Kit","looped":true,"clip_length":{"ticks":1920},"lanes":{"kick":"x.......x.......","snare":"....x.......x..."}})).unwrap();
    let clip = created["clip_id"].as_u64().unwrap();
    let q = h.project.clone();
    let preview = call_tool(&mut h, "batch", &json!({"dry_run":true,"actions":[{"tool":"upsert_drum_pattern","args":{"track":"Kit","clip_id":clip,"timing":{"snare":{"4":45}}}}]})).unwrap();
    assert_eq!(h.project, q);
    call_tool(
        &mut h,
        "apply_preview",
        &json!({"preview_id":preview["preview_id"]}),
    )
    .unwrap();
    let actual = h.project.clip(track, clip).unwrap().clone();
    assert_eq!(actual.length_ticks, 1920);
    assert_eq!(actual.loop_cycle_ticks(), 3840);
    assert_eq!(
        actual.pattern.as_ref().unwrap().hit(0, 1, 4).unwrap().nudge,
        45
    );
    // A surgical timing operation must have exactly the same visible result.
    call_tool(&mut h, "undo", &json!({})).unwrap();
    assert_eq!(h.project, q);
    let detail=call_tool(&mut h,"batch",&json!({"dry_run":true,"actions":[{"tool":"edit_drum_hits","args":{"track":"Kit","clip_id":clip,"hits":[{"lane":"snare","step":4,"nudge":45}]}}]})).unwrap();
    call_tool(
        &mut h,
        "apply_preview",
        &json!({"preview_id":detail["preview_id"]}),
    )
    .unwrap();
    assert_eq!(h.project.clip(track, clip).unwrap(), &actual);
}

#[test]
fn pattern_upsert_hidden_chained_hit_does_not_lengthen_the_visible_arrangement() {
    let mut h = TestHost::default();
    let track = call_tool(
        &mut h,
        "create_track",
        &json!({"name":"Kit","plugin":"drums"}),
    )
    .unwrap()["track_id"]
        .as_u64()
        .unwrap();
    let created=call_tool(&mut h,"upsert_drum_pattern",&json!({"track":"Kit","chain":["A","B"],"looped":true,"clip_length":{"ticks":4800},"variations":{"A":{"kick":"x.......x......."},"B":{"snare":"....x.......x..."}}})).unwrap();
    let clip = created["clip_id"].as_u64().unwrap();
    let before = h.project.compile_sequence();
    call_tool(
        &mut h,
        "upsert_drum_pattern",
        &json!({"track":"Kit","clip_id":clip,"variation":"B","timing":{"snare":{"12":-60}}}),
    )
    .unwrap();
    let after = h.project.clip(track, clip).unwrap();
    assert_eq!(after.length_ticks, 4800);
    assert_eq!(after.loop_cycle_ticks(), 7680);
    assert_eq!(
        after.pattern.as_ref().unwrap().hit(1, 1, 12).unwrap().nudge,
        -60
    );
    // Hidden pattern data can change without manufacturing an audible hit.
    assert_eq!(h.project.compile_sequence().events, before.events);
}

#[test]
fn pattern_upsert_keeps_deliberate_crops_but_allows_explicit_and_full_cycle_growth() {
    let mut h = TestHost::default();
    let track = call_tool(
        &mut h,
        "create_track",
        &json!({"name":"Kit","plugin":"drums"}),
    )
    .unwrap()["track_id"]
        .as_u64()
        .unwrap();
    let clip = call_tool(&mut h, "upsert_drum_pattern", &json!({"track":"Kit","looped":true,"clip_length":{"ticks":1920},"lanes":{"kick":"x.......x......."}})).unwrap()["clip_id"].as_u64().unwrap();
    // Even a new two-variation source must respect the existing short placement.
    call_tool(
        &mut h,
        "upsert_drum_pattern",
        &json!({"track":"Kit","clip_id":clip,"chain":["A","A"]}),
    )
    .unwrap();
    let c = h.project.clip(track, clip).unwrap();
    assert_eq!(c.length_ticks, 1920);
    assert_eq!(c.loop_cycle_ticks(), 7680);
    assert!(c.pattern_in_sync());
    // A deliberately requested timeline length is authoritative.
    call_tool(
        &mut h,
        "upsert_drum_pattern",
        &json!({"track":"Kit","clip_id":clip,"clip_length":{"ticks":7680}}),
    )
    .unwrap();
    assert_eq!(h.project.clip(track, clip).unwrap().length_ticks, 7680);
    // Preserve the previous convenience for extending an uncropped full cycle.
    call_tool(
        &mut h,
        "upsert_drum_pattern",
        &json!({"track":"Kit","clip_id":clip,"chain":["A","A","A"]}),
    )
    .unwrap();
    let c = h.project.clip(track, clip).unwrap();
    assert_eq!(c.length_ticks, 11520);
    assert_eq!(c.loop_cycle_ticks(), 11520);
    assert!(c.pattern_in_sync());
}

#[test]
fn pattern_upsert_keeps_non_integer_multi_cycle_crop() {
    let mut h = TestHost::default();
    let track = call_tool(
        &mut h,
        "create_track",
        &json!({"name":"Kit","plugin":"drums"}),
    )
    .unwrap()["track_id"]
        .as_u64()
        .unwrap();
    // 1-bar cycle (3840 ticks) cropped to 1.5 bars (5760 ticks).
    let clip = call_tool(
        &mut h,
        "upsert_drum_pattern",
        &json!({"track":"Kit","looped":true,"clip_length":{"ticks":5760},"lanes":{"kick":"x.......x......."}}),
    )
    .unwrap()["clip_id"]
        .as_u64()
        .unwrap();
    call_tool(
        &mut h,
        "upsert_drum_pattern",
        &json!({"track":"Kit","clip_id":clip,"chain":["A","A"]}),
    )
    .unwrap();
    let c = h.project.clip(track, clip).unwrap();
    assert_eq!(c.length_ticks, 5760);
    assert_eq!(c.loop_cycle_ticks(), 7680);
    assert!(c.pattern_in_sync());
}
