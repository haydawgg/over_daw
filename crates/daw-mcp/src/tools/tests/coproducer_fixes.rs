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

#[test]
fn harmony_follows_vca_and_all_static_signal_paths() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let t = h.project.add_track("Chord").unwrap();
    let c = h.project.add_clip(t, "Notes", 0, 3840).unwrap();
    for pitch in [60, 64, 67] {
        h.project.add_note(t, c, pitch, 90, 0, 960).unwrap();
    }
    let group = h.project.add_group_track("Group").unwrap();
    let cue = h.project.add_return_track("Cue").unwrap();
    let vca = h.project.add_vca_track("Control").unwrap();
    assert!(h.project.set_output_bus(t, Some(group)));
    assert!(h.project.set_track_vca(t, Some(vca)));
    let heard = |h: &mut TestHost| {
        call(h, "analyze_harmony", json!({"track":"Chord"}))["segments"][0]["chord"] == "C major"
    };
    assert!(heard(&mut h));
    h.project.track_mut(vca).unwrap().muted = true;
    assert!(!heard(&mut h), "muted VCA must silence its member");
    h.project.track_mut(vca).unwrap().muted = false;
    h.project.track_mut(group).unwrap().muted = true;
    assert!(!heard(&mut h));
    assert!(h.project.set_send_level_and_tap(t, cue, 0.5, Some(false)));
    assert!(
        heard(&mut h),
        "the parallel return bypasses the muted group"
    );
    h.project.track_mut(t).unwrap().volume = 0.0;
    assert!(!heard(&mut h));
    assert!(h.project.set_send_pre_fader(t, cue, true));
    assert!(heard(&mut h), "a pre-fader send survives the source fader");
    h.project.track_mut(vca).unwrap().muted = true;
    assert!(!heard(&mut h), "VCA mute gates even the pre-fader tap");
    h.project.track_mut(vca).unwrap().muted = false;
    h.project.track_mut(cue).unwrap().muted = true;
    assert!(!heard(&mut h));
    h.project.track_mut(t).unwrap().midi_output_port = Some("Stage synth".into());
    assert!(
        heard(&mut h),
        "hardware MIDI gates do not follow the audio fader or bus"
    );
}

#[test]
fn misnamed_warning_policy_must_not_silently_disable_review() {
    let mut h = TestHost::default();
    let before = h.project.clone();
    let args = json!({"dry_run":true,"block_new_codes":["flat_velocty"],"actions":[{"tool":"create_track","args":{"name":"New"}}]});
    let e = call_tool(&mut h, "batch", &args)
        .expect_err("unknown warning code must not stage a preview");
    assert!(
        e.contains("block_new_codes") && e.contains("flat_velocity"),
        "{e}"
    );
    assert_eq!(h.project, before);
    assert!(h.batch_preview().is_none());
}

#[test]
fn gm_percussion_mode_changes_are_checked_before_apply() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    call(
        &mut h,
        "create_track",
        json!({"name":"GM","plugin":"gm-player"}),
    );
    let notes = (0..8)
        .map(|i| json!({"start":i as f64/2.,"pitch":42,"velocity":88,"duration":"1/16"}))
        .collect::<Vec<_>>();
    call(
        &mut h,
        "write_midi_notes",
        json!({"track":"GM","notes":notes}),
    );
    let actions = json!([{"tool":"set_plugin_params","args":{"track":"GM","slot":"instrument","params":{"Drum Kit":1.0}}}]);
    let x = call(
        &mut h,
        "batch",
        json!({"dry_run":true,"actions":actions,"block_new_codes":["flat_velocity"]}),
    );
    assert_eq!(x["beat_check"]["coverage"], "complete");
    assert_eq!(
        x["musical_review_policy"]["requires_override"],
        json!(["flat_velocity"])
    );
    assert!(
        call_tool(
            &mut h,
            "apply_preview",
            &json!({"preview_id":x["preview_id"]})
        )
        .is_err()
    );
}

#[test]
fn dense_harmony_counts_and_classifies_every_active_voice() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    // Realistic layered unisons: only note evidence is capped. A pitch above
    // 128 simultaneous lower notes must still count toward the chord reading.
    let t = h.project.add_track("Pads").unwrap();
    let c = h.project.add_clip(t, "Layers", 0, 3840).unwrap();
    for i in 0..128 {
        h.project
            .add_note(t, c, if i % 2 == 0 { 48 } else { 52 }, 90, 0, 960)
            .unwrap();
    }
    h.project.add_note(t, c, 67, 90, 0, 960).unwrap();
    let x = call(&mut h, "analyze_harmony", json!({}));
    let seg = &x["segments"][0];
    assert_eq!(seg["notes_total"], 129);
    assert_eq!(seg["chord"], "C major");
    assert_eq!(seg["confidence"], "high");
    assert_eq!(seg["notes"].as_array().unwrap().len(), 32);
    assert_eq!(x["partial"], true);
}

#[test]
fn export_midi_clip_keeps_pending_token_on_mismatch() {
    let mut h = TestHost::default();
    let t = h.project.tracks[0].id;
    let c = h.project.add_clip(t, "Lead", 0, 1920).unwrap();
    h.project.add_note(t, c, 60, 100, 0, 480).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lead.mid");
    let preview = call(
        &mut h,
        "export_midi_clip",
        json!({"track":t,"clip_id":c,"path":path}),
    );
    let export_id = preview["export_id"].as_str().unwrap().to_owned();
    let err = call_tool(
        &mut h,
        "export_midi_clip",
        &json!({"track":t,"clip_id":c,"path":path,"export_id":"wrong"}),
    )
    .unwrap_err();
    assert!(err.contains("mismatched"), "{err}");
    assert!(h.memory.midi_export.is_some());
    let done = call(
        &mut h,
        "export_midi_clip",
        json!({"track":t,"clip_id":c,"path":path,"export_id":export_id}),
    );
    assert_eq!(done["written"], path.to_string_lossy().as_ref());
    assert!(path.is_file());
}

#[test]
fn is_active_drum_track_respects_bypass_and_channel_10() {
    let mut p = Project::default();
    let t = p.add_track("Kit").unwrap();
    let tr = p.track_mut(t).unwrap();
    tr.clap_instrument = Some(ClapPluginConfig {
        uid: 0,
        bundle_path: "builtin:overdaw".into(),
        plugin_id: daw_plugins::DRUMS_ID.into(),
        plugin_name: "Drums".into(),
        bypassed: false,
        state_blob: Vec::new().into(),
        sidechain_track_id: None,
        isolated: false,
    });
    assert!(crate::plugins::is_active_drum_track(tr));
    tr.clap_instrument.as_mut().unwrap().bypassed = true;
    assert!(!crate::plugins::is_active_drum_track(tr));
    tr.midi_output_channel = 9;
    assert!(crate::plugins::is_active_drum_track(tr));
}

#[test]
fn dorian_and_mixolydian_scales_pass_beat_report_without_out_of_key() {
    for (root, root_pc, mode) in [("D", 2u8, "dorian"), ("G", 7u8, "mixolydian")] {
        let intervals = crate::music::scale_intervals(mode).unwrap();
        let mask = crate::music::scale_mask(root_pc, mode, true).unwrap();
        for &iv in intervals {
            assert!(
                mask[usize::from(root_pc + iv) % 12],
                "{root} {mode} missing interval {iv}"
            );
        }
        let mut h = TestHost::default();
        h.project.tracks.clear();
        let t = h.project.add_track("Lead").unwrap();
        let c = h.project.add_clip(t, "Phrase", 0, 3840).unwrap();
        for (i, &iv) in intervals.iter().enumerate() {
            h.project
                .add_note(t, c, 60 + root_pc + iv, 90, i as u64 * 480, 400)
                .unwrap();
        }
        let report = call(&mut h, "beat_report", json!({"bars":1}));
        let out_of_key = report["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["code"] == "out_of_key");
        assert!(!out_of_key, "{root} {mode} flagged out_of_key: {report}");
    }
}

#[test]
fn triplet_and_meter_change_hats_align_bar_relatively() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let drums = call(
        &mut h,
        "create_track",
        json!({"name":"Kit","plugin":"drums"}),
    )["track_id"]
        .as_u64()
        .unwrap();
    let c = h.project.add_clip(drums, "Triplets", 0, 3840).unwrap();
    // 1/8t = 320 ticks at 960 PPQ
    for i in 0..12 {
        h.project
            .add_note(drums, c, 42, 85 + (i % 3) as u8 * 10, i * 320, 160)
            .unwrap();
    }
    let triplet = call(&mut h, "beat_report", json!({"bars":1}));
    let part = &triplet["parts"][0];
    assert_eq!(part["off_grid_pct"], 0, "{part}");
    assert_eq!(part["detected_grid"], "1/8t", "{part}");

    // Meter change at bar 2: 7/8 bar = 3360 ticks, then straight 16th hats inside bar 3.
    let mut h2 = TestHost::default();
    h2.project.tracks.clear();
    let drums2 = call(
        &mut h2,
        "create_track",
        json!({"name":"Kit","plugin":"drums"}),
    )["track_id"]
        .as_u64()
        .unwrap();
    h2.project.signature_points = vec![daw_core::SignaturePoint {
        tick: 0,
        signature: TimeSignature {
            numerator: 7,
            denominator: 8,
        },
    }];
    let bar2 = h2.project.signature_map().bar_tick(1);
    let c2 = h2
        .project
        .add_clip(drums2, "Mixed", 0, bar2 + 3360)
        .unwrap();
    for i in 0..14 {
        h2.project
            .add_note(drums2, c2, 42, 90, i * 240, 120)
            .unwrap();
        h2.project
            .add_note(drums2, c2, 42, 90, bar2 + i * 240, 120)
            .unwrap();
    }
    let mixed = call(&mut h2, "beat_report", json!({"bars":2}));
    assert_eq!(mixed["parts"][0]["off_grid_pct"], 0, "{mixed}");
    assert!(
        mixed["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["code"] == "rigid_hats"),
        "Straight bar-relative hats in 7/8 should still trigger rigid_hats: {mixed}"
    );
}

#[test]
fn rack_drum_aliases_keep_pitched_808_pad_resolved() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    call(
        &mut h,
        "create_track",
        json!({"name":"Kit","plugin":"drum-rack"}),
    );
    call(
        &mut h,
        "write_midi_notes",
        json!({"track":"Kit","notes":[
            {"start":0,"pitches":[36,37,38,39],"duration":"1/2"}
        ]}),
    );
    let cfg = h.project.tracks[0].clap_instrument.as_mut().unwrap();
    let mut state = vec![];
    for (i, name) in ["808 G1", "sd", "hihat", "perc"].into_iter().enumerate() {
        let meta = daw_plugins::DrumPadMeta {
            name: name.into(),
            ..Default::default()
        };
        state = daw_plugins::update_pad_in_state(&state, i, &meta, None);
    }
    cfg.state_blob = state.into();
    let harmony = call(&mut h, "analyze_harmony", json!({}));
    assert_eq!(harmony["segments"][0]["bass"], "G1", "{harmony}");
    assert_eq!(harmony["segments"][0]["notes_total"], 1, "{harmony}");
}

#[test]
fn extended_chords_key_candidates_and_channel_passing_tones() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let t = h.project.add_track("Keys").unwrap();
    let c = h.project.add_clip(t, "Ext", 0, 3840).unwrap();
    // Beat 1: C 5 power chord. Beat 2: C 7b9 (has Bb + C#).
    for pitch in [60, 67] {
        h.project.add_note(t, c, pitch, 90, 0, 960).unwrap();
    }
    for pitch in [60, 64, 67, 70, 73] {
        h.project.add_note(t, c, pitch, 90, 960, 960).unwrap();
    }
    // Beat 3-4: Two overlapping channels where channel 0 has a stepwise passing tone (D4).
    for (pitch, at, len, ch) in [
        (60, 1920, 240, 0),
        (62, 2160, 240, 0),
        (64, 2400, 240, 0),
        (55, 2000, 600, 1),
    ] {
        let id = h.project.add_note(t, c, pitch, 90, at, len).unwrap();
        h.project
            .clip_mut(t, c)
            .unwrap()
            .notes
            .iter_mut()
            .find(|n| n.id == id)
            .unwrap()
            .channel = Some(ch);
    }
    let x = call(&mut h, "analyze_harmony", json!({}));
    assert_eq!(x["segments"][0]["chord"], "C 5", "{x}");
    assert_eq!(x["segments"][1]["chord"], "C 7b9", "{x}");
    let candidates = x["key_candidates"].as_array().unwrap();
    assert!(!candidates.is_empty() && candidates.len() <= 3, "{x}");
    assert!(candidates[0]["key"].is_string() && candidates[0]["score"].is_number());
    let passing = x["segments"].as_array().unwrap().iter().any(|seg| {
        seg["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["pitch"] == 62 && n["role"] == "passing_candidate")
    });
    assert!(
        passing,
        "Channel-separated passing tone D4 should still be detected: {x}"
    );
}
