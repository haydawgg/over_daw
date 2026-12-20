//! Regression tests for the Co-Producer review fixes: tempo and meter in
//! the overview, drum MIDI kept out of key estimates, automation lanes that
//! stay off, and the background-bounce read.
use super::*;

fn call(h: &mut TestHost, name: &str, args: Value) -> Value {
    call_tool_with_discovery(h, name, &args).unwrap_or_else(|e| panic!("{name}: {e}"))
}

#[test]
fn overview_lists_every_tempo_and_meter_change() {
    let mut h = TestHost::default();
    h.project.tempo_points = vec![daw_core::TempoPoint {
        tick: 7680,
        bpm: 140.0,
    }];
    h.project.signature_points = vec![daw_core::SignaturePoint {
        tick: 3840,
        signature: TimeSignature {
            numerator: 7,
            denominator: 8,
        },
    }];
    let overview = call(&mut h, "get_session_overview", json!({}));
    assert_eq!(overview["tempo_changes"][0]["tick"], 7680);
    assert_eq!(overview["tempo_changes"][0]["bpm"], 140.0);
    assert_eq!(overview["time_signature_changes"][0]["tick"], 3840);
    assert_eq!(
        overview["time_signature_changes"][0]["time_signature"],
        "7/8"
    );
    assert_eq!(overview["time_signature_changes"][0]["pos"], "02:1:000");
    h.project.tempo_points.clear();
    h.project.signature_points.clear();
    let overview = call(&mut h, "get_session_overview", json!({}));
    assert_eq!(overview["tempo_changes"], json!([]));
    assert_eq!(overview["time_signature_changes"], json!([]));
}

#[test]
fn drum_midi_is_left_out_of_key_estimates() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let keys = call(&mut h, "create_track", json!({"name":"Keys"}))["track_id"]
        .as_u64()
        .unwrap();
    // A plain A minor phrase.
    call(
        &mut h,
        "write_midi_notes",
        json!({"track":keys,"clip_start":"1.1.1","notes":[
            {"pitches":["A3","C4","E4"],"start":"1.1.1","duration":"1/2"},
            {"pitches":["D4","F4","A4"],"start":"1.3.1","duration":"1/2"},
            {"pitches":["E3","G#3","B3"],"start":"2.1.1","duration":"1/2"},
            {"pitches":["A3","C4","E4"],"start":"2.3.1","duration":"1/2"}
        ]}),
    );
    let before = call(&mut h, "analyze_harmony", json!({}))["key_estimate"].clone();
    assert_eq!(before, "A minor");
    // Loud, long drum notes that would read as F#, G# and A# if counted.
    for plugin in ["drums", "drum-rack"] {
        let drums = call(
            &mut h,
            "create_track",
            json!({"name":format!("Kit {plugin}"),"plugin":plugin}),
        )["track_id"]
            .as_u64()
            .unwrap();
        call(
            &mut h,
            "write_midi_notes",
            json!({"track":drums,"clip_start":"1.1.1","notes":[
                {"pitches":[42,44,46],"start":"1.1.1","duration":"2 bars"}
            ]}),
        );
        assert_eq!(
            call(&mut h, "analyze_harmony", json!({}))["key_estimate"],
            before,
            "{plugin}"
        );
        let only_drums = call(&mut h, "analyze_harmony", json!({"track":drums}));
        assert_eq!(only_drums["key_estimate"], Value::Null, "{plugin}");
        let context = call(
            &mut h,
            "get_musical_context",
            json!({"track":drums,"start":"1.1.1","bars":2}),
        );
        assert_eq!(context["key_estimate"], Value::Null, "{plugin}");
        // The drum notes are still listed; they just don't count as pitches.
        assert!(!context["notes"].as_array().unwrap().is_empty());
    }
    // Notes recorded on GM percussion channel 10 are drums on any track.
    let clip = h.project.track(keys).unwrap().clips[0].id;
    for pitch in [42, 44, 46] {
        let id = h.project.add_note(keys, clip, pitch, 120, 0, 7680).unwrap();
        let track = h.project.track_mut(keys).unwrap();
        let clip = track.clips.iter_mut().find(|c| c.id == clip).unwrap();
        clip.notes.iter_mut().find(|n| n.id == id).unwrap().channel = Some(9);
    }
    assert_eq!(
        call(&mut h, "analyze_harmony", json!({}))["key_estimate"],
        before
    );
}

#[test]
fn adding_points_keeps_a_disabled_lane_off() {
    let mut h = TestHost::default();
    let t = h.project.tracks[0].id;
    let first = call(
        &mut h,
        "edit_automation",
        json!({"track":t,"lane":"volume","points":[{"position":0,"value":0.5}]}),
    );
    // A brand-new lane switches on, as drawing one in the desktop does.
    assert_eq!(first["enabled"], true);
    call(
        &mut h,
        "edit_automation",
        json!({"track":t,"lane":"volume","enabled":false}),
    );
    let more = call(
        &mut h,
        "edit_automation",
        json!({"track":t,"lane":"volume","points":[{"position":"2.1.1","value":1.0}]}),
    );
    assert_eq!(more["enabled"], false, "{more}");
    let lane = &h.project.track(t).unwrap().volume_automation;
    assert!(!lane.enabled);
    assert_eq!(lane.points.len(), 2);
    // Replacing the points of a lane that has some still keeps it off.
    call(
        &mut h,
        "edit_automation",
        json!({"track":t,"lane":"volume","replace":true,"points":[{"position":0,"value":0.8}]}),
    );
    assert!(!h.project.track(t).unwrap().volume_automation.enabled);
    // Asking for it turns it back on.
    let on = call(
        &mut h,
        "edit_automation",
        json!({"track":t,"lane":"volume","enabled":true,"points":[{"position":"3.1.1","value":0.6}]}),
    );
    assert_eq!(on["enabled"], true);
    assert!(h.project.track(t).unwrap().volume_automation.is_active());
}

#[test]
fn last_bounce_is_a_read_only_tool_hosts_can_answer() {
    let tool = crate::protocol::tool_definitions()
        .into_iter()
        .find(|t| t["name"] == "get_last_bounce")
        .unwrap();
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    let mut h = TestHost::default();
    // In-process hosts return the report on the request itself.
    let err = call_tool(&mut h, "get_last_bounce", &json!({})).unwrap_err();
    assert!(err.contains("directly"), "{err}");
    let err = call_tool(&mut h, "get_last_bounce", &json!({"wait":true})).unwrap_err();
    assert!(err.contains("takes no arguments"), "{err}");
}

#[test]
fn batch_actions_are_checked_against_their_own_schema() {
    let mut h = TestHost::default();
    let t = h.project.tracks[0].id;
    let before = h.project.clone();
    let err = call_tool(
        &mut h,
        "batch",
        &json!({"dry_run":true,"actions":[
            {"tool":"create_track","args":{"name":"Pad"}},
            {"tool":"write_midi_notes","args":{"track":{"from_action":"1/track_id"},"notes":[{"pitch":60,"start":0,"vel":20}]}}
        ]}),
    )
    .unwrap_err();
    let err: Value = serde_json::from_str(&err).unwrap();
    assert_eq!(err["action"], 2);
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("unknown argument `notes[0].vel`"),
        "{err}"
    );
    assert_eq!(h.project, before);
    // A reference under a misspelling must not disappear even when the
    // real, required argument is also present. No action should be applied.
    let err = call_tool(&mut h, "batch", &json!({"actions":[
        {"tool":"create_track","args":{"name":"Pad"}},
        {"tool":"write_midi_notes","args":{"track":t,"trck":{"from_action":"1/track_id"},"notes":[{"pitch":60,"start":0}]}}
    ]})).unwrap_err();
    let err: Value = serde_json::from_str(&err).unwrap();
    assert_eq!(err["action"], 2);
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("unknown argument `trck`"),
        "{err}"
    );
    assert_eq!(h.project, before);
    // References to earlier results still pass the check.
    call(
        &mut h,
        "batch",
        json!({"actions":[
            {"tool":"create_track","args":{"name":"Pad"}},
            {"tool":"write_midi_notes","args":{"track":{"from_action":"1/track_id"},"notes":[{"pitch":60,"start":0}]}}
        ]}),
    );
    assert!(h.project.tracks.iter().any(|tr| tr.name == "Pad"));
}

#[test]
fn harmony_changes_with_bass_and_range_across_meters() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let t = h.project.add_track("Changes").unwrap();
    h.project.signature_points = vec![daw_core::SignaturePoint {
        tick: 3840,
        signature: TimeSignature {
            numerator: 7,
            denominator: 8,
        },
    }];
    let c = h.project.add_clip(t, "Changes", 0, 7200).unwrap();
    for (i, pitches) in [
        vec![52, 55, 60, 71],
        vec![60, 63, 66],
        vec![60, 64, 68],
        vec![60, 65, 67],
        vec![60, 63, 67, 70],
        vec![60, 64, 67, 70, 74],
        vec![60, 67],
    ]
    .iter()
    .enumerate()
    {
        for &pitch in pitches {
            h.project
                .add_note(t, c, pitch, 100, i as u64 * 960, 960)
                .unwrap();
        }
    }
    let analysis = call(
        &mut h,
        "analyze_harmony",
        json!({"bars":2,"start":{"ticks":50},"end":{"ticks":6600}}),
    );
    let slices = &analysis["segments"];
    assert_eq!(slices[0]["start_tick"], 50);
    assert_eq!(slices[0]["bass_pitch"], 52);
    assert_eq!(slices[0]["inversion"], 1);
    assert_eq!(slices[2]["confidence"], "ambiguous");
    assert_eq!(slices[6]["confidence"], "low");
    assert_eq!(slices[6]["end_tick"], 6600);
    for (i, expected) in [
        "C major 7",
        "C diminished",
        "C augmented",
        "C sus4",
        "C minor 7",
        "C 9",
    ]
    .iter()
    .enumerate()
    {
        assert_eq!(&slices[i]["chord"], expected);
    }
    assert_eq!(analysis["bars"][1]["bar"], 2);
    let other = h.project.add_track("Solo").unwrap();
    h.project.track_mut(other).unwrap().solo = true;
    assert_eq!(
        call(&mut h, "analyze_harmony", json!({}))["segments"],
        json!([])
    );
}

#[test]
fn warning_override_bound_to_staged_preview() {
    let mut h = TestHost::default();
    call(
        &mut h,
        "create_track",
        json!({"name":"Kit","plugin":"drums"}),
    );
    let actions = json!([{"tool":"upsert_drum_pattern","args":{"track":"Kit","bars":1,"lanes":{"kick":"x...x...x...x...","closed_hat":"x.x.x.x.x.x.x.x."}}}]);
    let before = h.project.clone();
    let p = call(
        &mut h,
        "batch",
        json!({"actions":actions,"dry_run":true,"block_new_codes":["flat_velocity"]}),
    );
    let id = json!({"preview_id":p["preview_id"]});
    let status = call(&mut h, "get_preview_status", id.clone());
    assert_eq!(
        status["musical_review_policy"]["requires_override"],
        json!(["flat_velocity"])
    );
    assert_eq!(status["beat_check"], p["beat_check"]);
    assert!(call_tool(&mut h, "apply_preview", &id).is_err());
    assert!(
        call_tool(
            &mut h,
            "batch",
            &json!({"actions":actions,"preview_id":p["preview_id"]})
        )
        .is_err()
    );
    assert_eq!(h.project, before);
    let accepted = json!({"preview_id":p["preview_id"],"override_codes":["flat_velocity"]});
    call(&mut h, "apply_preview", accepted.clone());
    h.undo().unwrap();
    assert_eq!(h.project, before);
    assert!(call_tool(&mut h, "apply_preview", &accepted).is_err());
}

#[test]
fn named_rack_tones_and_passing_motion_are_evidence() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    call(
        &mut h,
        "create_track",
        json!({"name":"Pads","plugin":"drum-rack"}),
    );
    call(
        &mut h,
        "write_midi_notes",
        json!({"track":"Pads","notes":[{"start":0,"pitches":[36,37,38,39,40],"duration":"1/1"}]}),
    );
    let cfg = h.project.tracks[0].clap_instrument.as_mut().unwrap();
    let mut state = vec![];
    for (i, name) in ["C3", "E3", "G3", "B3", "Kick"].into_iter().enumerate() {
        let meta = daw_plugins::DrumPadMeta {
            name: name.into(),
            muted: i == 3,
            ..Default::default()
        };
        state = daw_plugins::update_pad_in_state(&state, i, &meta, None);
    }
    cfg.state_blob = state.into();
    let t = h.project.add_track("Line").unwrap();
    let c = h.project.add_clip(t, "Ornament", 0, 3840).unwrap();
    for (pitch, at, len) in [
        (72, 0, 240),
        (74, 240, 240),
        (76, 480, 240),
        (73, 960, 1920),
    ] {
        h.project.add_note(t, c, pitch, 95, at, len).unwrap();
    }
    let x = call(&mut h, "analyze_harmony", json!({}));
    assert_eq!(x["segments"][1]["chord"], "C major");
    assert_eq!(x["segments"][1]["notes_total"], 4);
    assert_eq!(x["segments"][1]["notes"][3]["role"], "passing_candidate");
    assert!(x.to_string().contains("sustained_tension"));
}

#[test]
fn partial_checks_are_labelled_and_policy_requires_review() {
    let mut h = TestHost::default();
    let t = h.project.tracks[0].id;
    let x = call(
        &mut h,
        "batch",
        json!({"dry_run":true,"block_new_codes":["flat_velocity"],"actions":[{"tool":"write_midi_notes","args":{"track":t,"clip_start":"270.1.1","notes":[{"start":0,"pitch":54,"duration":1}]}}]}),
    );
    assert_eq!(x["beat_check"]["coverage"], "partial");
    assert!(
        x["musical_review_policy"]["requires_override"]
            .as_array()
            .unwrap()
            .contains(&json!("partial_coverage"))
    );
}
