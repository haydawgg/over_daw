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
        state = daw_plugins::update_pad_in_state(
            &state,
            i,
            &meta,
            Some((48_000, &[0.1; 48], &[0.1; 48])),
        );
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
fn mixer_snapshot_ignores_deleted_source_strip_but_not_missing_return() {
    let mut h = TestHost::default();
    let lead = h.project.tracks[0].id;
    let scratch = h.project.add_track("Scratch").unwrap();
    let room = h.project.add_return_track("Room").unwrap();
    assert!(h.project.set_send_level(lead, room, 0.38));
    assert!(h.project.set_send_level(scratch, room, 0.27));
    call(
        &mut h,
        "mix_snapshot",
        json!({"operation":"capture","slot":"A"}),
    );
    call(&mut h, "delete_track", json!({"track":scratch}));
    let captured = h.project.clone();
    call(
        &mut h,
        "set_track_mix",
        json!({"track":lead,"volume":0.24,"pan":0.7,"sends":[{"return":room,"level":0.06}]}),
    );
    let changed = h.project.clone();
    let undo = h.edits.undo_len();
    let dry = call(
        &mut h,
        "batch",
        json!({"dry_run":true,"actions":[
            {"tool":"mix_snapshot","args":{"operation":"recall","slot":"A"}}
        ]}),
    );
    assert_eq!(h.project, changed);
    call(
        &mut h,
        "apply_preview",
        json!({"preview_id":dry["preview_id"]}),
    );
    assert_eq!(h.project, captured);
    assert_eq!(h.edits.undo_len(), undo + 1);
    call(&mut h, "undo", json!({}));
    assert_eq!(h.project, changed);
    call(&mut h, "delete_track", json!({"track":room}));
    let without_room = h.project.clone();
    let error = call_tool_with_discovery(
        &mut h,
        "batch",
        &json!({"dry_run":true,"actions":[
            {"tool":"mix_snapshot","args":{"operation":"recall","slot":"A"}}
        ]}),
    )
    .unwrap_err();
    assert!(error.contains("Cannot restore 1 saved sends"), "{error}");
    assert_eq!(h.project, without_room);
}

fn held_level(value: f32) -> daw_core::AutomationLane {
    use daw_core::{AutomationLane, AutomationPoint};
    AutomationLane {
        enabled: true,
        points: vec![
            AutomationPoint {
                tick: 0,
                value,
                curve: 0.,
            },
            AutomationPoint {
                tick: 3839,
                value,
                curve: 0.,
            },
        ],
    }
}

#[test]
fn harmony_and_phrase_sketch_match_muted_control_when_automation_silences_chords() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let bed = h.project.add_track("Bed").unwrap();
    let parked = h.project.add_track("Parked").unwrap();
    let dest = h.project.add_track("Response").unwrap();
    let c = h.project.add_clip(bed, "D minor", 0, 3840).unwrap();
    for pitch in [50, 53, 57] {
        h.project.add_note(bed, c, pitch, 90, 120, 2800).unwrap();
    }
    let c = h.project.add_clip(parked, "Alternate", 0, 3840).unwrap();
    for pitch in [66, 70, 73, 78, 82, 85, 90, 94, 97] {
        h.project.add_note(parked, c, pitch, 90, 0, 3700).unwrap();
    }
    h.project.track_mut(parked).unwrap().volume_automation = held_level(0.);
    let a = call(&mut h, "analyze_harmony", json!({}));
    let s = call(&mut h, "suggest_phrase_contour", json!({"track":dest}));
    h.project.track_mut(parked).unwrap().muted = true;
    let b = call(&mut h, "analyze_harmony", json!({}));
    let control = call(&mut h, "suggest_phrase_contour", json!({"track":dest}));
    assert_eq!(a["key_estimate"], "D minor");
    assert_eq!(a["segments"], b["segments"]);
    assert_eq!(s["candidates"], control["candidates"]);
    // Disabled automation is not silence: the static fader drives playback.
    let row = h.project.track_mut(parked).unwrap();
    row.muted = false;
    row.volume_automation.enabled = false;
    let audible = call(&mut h, "analyze_harmony", json!({}));
    assert_ne!(audible["segments"], b["segments"]);
}

#[test]
fn harmony_and_phrase_sketch_include_automation_opened_group_and_master() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let keys = h.project.add_track("Keys").unwrap();
    let bus = h.project.add_group_track("Bus").unwrap();
    let dest = h.project.add_track("Response").unwrap();
    assert!(h.project.set_output_bus(keys, Some(bus)));
    let c = h.project.add_clip(keys, "Eb minor", 0, 3840).unwrap();
    for pitch in [51, 54, 58] {
        h.project.add_note(keys, c, pitch, 90, 0, 3840).unwrap();
    }
    let row = h.project.track_mut(bus).unwrap();
    row.volume = 0.;
    row.volume_automation = held_level(0.68);
    h.project.master_volume = 0.;
    h.project.master_volume_automation = held_level(0.72);
    let before = call(&mut h, "analyze_harmony", json!({}));
    assert_eq!(before["segments"][0]["chord"], "Eb minor");
    let sketch = call(&mut h, "suggest_phrase_contour", json!({"track":dest}));
    assert_eq!(sketch["estimate_scope"], "project_fallback");
    let row = h.project.track_mut(bus).unwrap();
    row.volume = 0.68;
    row.volume_automation.enabled = false;
    h.project.master_volume = 0.72;
    h.project.master_volume_automation.enabled = false;
    let control = call(&mut h, "analyze_harmony", json!({}));
    let control_sketch = call(&mut h, "suggest_phrase_contour", json!({"track":dest}));
    assert_eq!(before["segments"], control["segments"]);
    assert_eq!(sketch["candidates"], control_sketch["candidates"]);
}

#[test]
fn harmony_automation_respects_window_boundaries_send_taps_and_external_midi() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let t = h.project.add_track("Chord").unwrap();
    let bus = h.project.add_group_track("Silent group").unwrap();
    let ret = h.project.add_return_track("Wet return").unwrap();
    let c = h.project.add_clip(t, "Chord", 0, 7680).unwrap();
    for start in [0, 3840] {
        for pitch in [60, 64, 67] {
            h.project.add_note(t, c, pitch, 90, start, 960).unwrap();
        }
    }
    let read = |h: &mut TestHost, start: u64| {
        call(h, "analyze_harmony", json!({"start":{"ticks":start}}))["segments"][0]["chord"].clone()
    };
    let row = h.project.track_mut(t).unwrap();
    row.volume_automation = held_level(0.);
    row.volume_automation.insert_point(3840, 0.68);
    assert_eq!(read(&mut h, 0), Value::Null);
    assert_eq!(read(&mut h, 3840), "C major");

    assert!(h.project.set_output_bus(t, Some(bus)));
    h.project.track_mut(bus).unwrap().muted = true;
    assert!(h.project.set_send_level_and_tap(t, ret, 0.5, Some(true)));
    assert_eq!(read(&mut h, 0), "C major", "pre-fader bypass");
    h.project
        .track_mut(t)
        .unwrap()
        .send_automation
        .push(daw_core::SendLane {
            return_id: ret,
            lane: held_level(0.),
        });
    assert_eq!(read(&mut h, 0), Value::Null, "automation shuts the send");
    // A positive post-fader automation-only send has no static TrackSend.
    assert!(h.project.set_send_level_and_tap(t, ret, 0., Some(false)));
    h.project.track_mut(t).unwrap().send_automation[0].lane = held_level(0.5);
    assert_eq!(read(&mut h, 0), Value::Null, "post follows zero fader");
    assert_eq!(read(&mut h, 3840), "C major", "automation-only route");
    h.project.track_mut(ret).unwrap().muted = true;
    h.project.track_mut(t).unwrap().midi_output_port = Some("External test synth".into());
    assert_eq!(
        read(&mut h, 0),
        "C major",
        "external MIDI bypasses audio fader"
    );
}

fn level_points(points: &[(u64, f32)]) -> daw_core::AutomationLane {
    let mut lane = daw_core::AutomationLane {
        enabled: true,
        ..Default::default()
    };
    for &(tick, value) in points {
        lane.insert_point(tick, value);
    }
    lane
}

fn time_local_harmony_fixture(routed: bool) -> (TestHost, u64, u64) {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let bed = h.project.add_track("Bed").unwrap();
    let draft = h.project.add_track("Draft and return").unwrap();
    let dest = h.project.add_track("Response").unwrap();
    let c = h.project.add_clip(bed, "Progression", 0, 15360).unwrap();
    for (i, pitches) in [[50, 53, 57], [46, 50, 53], [43, 46, 50], [45, 48, 52]]
        .into_iter()
        .enumerate()
    {
        for pitch in pitches {
            h.project
                .add_note(bed, c, pitch, 90, i as u64 * 3840 + 120, 2800)
                .unwrap();
        }
    }
    let c = h.project.add_clip(draft, "Draft", 0, 11520).unwrap();
    for i in 0..3 {
        for pitch in [66, 70, 73, 78, 82, 85, 90, 94, 97] {
            h.project
                .add_note(draft, c, pitch, 80, i * 3840 + 60, 2600)
                .unwrap();
        }
    }
    let audible = h.project.add_clip(draft, "Return", 11520, 3840).unwrap();
    h.project
        .add_note(draft, audible, 69, 90, 360, 900)
        .unwrap();
    if routed {
        let bus = h.project.add_group_track("Draft bus").unwrap();
        assert!(h.project.set_output_bus(draft, Some(bus)));
        h.project.track_mut(bus).unwrap().volume_automation =
            level_points(&[(0, 0.), (7260, 0.), (7500, 0.6)]);
        h.project.track_mut(draft).unwrap().volume_automation =
            level_points(&[(0, 0.5), (6840, 0.5), (7140, 0.), (11040, 0.), (11280, 0.5)]);
    } else {
        h.project.track_mut(draft).unwrap().volume_automation =
            level_points(&[(0, 0.), (11040, 0.), (11280, 0.5)]);
    }
    (h, draft, dest)
}

fn assert_time_local_harmony_matches_control(routed: bool) {
    let (mut h, draft, dest) = time_local_harmony_fixture(routed);
    let read = json!({"bars":4});
    let sketch = json!({"track":dest,"bars":4,"density":4,"role":"counter_melody","seed":41});
    let a = call(&mut h, "analyze_harmony", read.clone());
    let s = call(&mut h, "suggest_phrase_contour", sketch.clone());
    h.project.track_mut(draft).unwrap().clips[0].muted = true;
    let b = call(&mut h, "analyze_harmony", read);
    let control = call(&mut h, "suggest_phrase_contour", sketch);
    assert_eq!(a["key_estimate"], b["key_estimate"]);
    assert_eq!(a["segments"], b["segments"]);
    assert_eq!(s["candidates"], control["candidates"]);
    assert!(
        a["segments"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|s| s["notes"].as_array().unwrap())
            .any(|n| n["track"] == draft)
    );
    assert_eq!(a["partial"], false);
}

#[test]
fn harmony_and_phrase_sketch_exclude_draft_notes_behind_a_locally_closed_fader() {
    assert_time_local_harmony_matches_control(false);
}

#[test]
fn harmony_and_phrase_sketch_require_source_and_bus_routes_to_coincide() {
    assert_time_local_harmony_matches_control(true);
}

#[test]
fn harmony_clips_sustained_evidence_to_route_windows_but_preserves_pre_fader_and_midi() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let t = h.project.add_track("Held chord").unwrap();
    let ret = h.project.add_return_track("Pre send").unwrap();
    let c = h.project.add_clip(t, "Chord", 0, 3840).unwrap();
    for pitch in [60, 64, 67] {
        h.project.add_note(t, c, pitch, 90, 0, 3840).unwrap();
    }
    h.project.track_mut(t).unwrap().volume_automation =
        level_points(&[(0, 0.), (960, 0.), (1440, 0.5), (1920, 0.5), (2400, 0.)]);
    let spans = |h: &mut TestHost| {
        call(h, "analyze_harmony", json!({}))["segments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                (
                    s["start_tick"].as_u64().unwrap(),
                    s["end_tick"].as_u64().unwrap(),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(spans(&mut h), [(961, 2400)]);
    assert!(h.project.set_send_level_and_tap(t, ret, 0.5, Some(true)));
    h.project
        .track_mut(t)
        .unwrap()
        .send_automation
        .push(daw_core::SendLane {
            return_id: ret,
            lane: level_points(&[(0, 0.), (240, 0.), (480, 0.5), (720, 0.)]),
        });
    assert_eq!(spans(&mut h), [(241, 720), (961, 2400)]);
    h.project.master_volume_automation =
        level_points(&[(0, 0.), (600, 0.), (900, 0.75), (1800, 0.75), (2000, 0.)]);
    assert_eq!(spans(&mut h), [(601, 720), (961, 2000)]);
    h.project.track_mut(t).unwrap().midi_output_port = Some("External instrument".into());
    assert_eq!(spans(&mut h), [(0, 3840)]);
}

#[test]
fn harmony_limits_dense_route_sweeps_and_requires_explicit_key_for_sketches() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let t = h.project.add_track("Rapid fader cuts").unwrap();
    let dst = h.project.add_track("Response").unwrap();
    let c = h.project.add_clip(t, "Chord", 0, 3840).unwrap();
    for pitch in [60, 64, 67] {
        h.project.add_note(t, c, pitch, 90, 0, 3840).unwrap();
    }
    let points = (0..600)
        .map(|i| (i * 4, if i % 2 == 0 { 0. } else { 0.8 }))
        .collect::<Vec<_>>();
    h.project.track_mut(t).unwrap().volume_automation = level_points(&points);
    let report = call(&mut h, "analyze_harmony", json!({}));
    assert_eq!(report["partial"], true);
    assert_eq!(report["segments"][0]["chord"], "C major");
    let err = call_tool_with_discovery(&mut h, "suggest_phrase_contour", &json!({"track":dst}))
        .unwrap_err();
    assert!(err.contains("work-limited"), "{err}");
    assert!(
        call(
            &mut h,
            "suggest_phrase_contour",
            json!({"track":dst,"key":"C","mode":"major"})
        )["candidates"]
            .is_array()
    );
}

#[test]
fn harmony_and_sketch_ignore_named_but_empty_rack_slots() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let rack = call(
        &mut h,
        "create_track",
        json!({"name":"Palette","plugin":"drum-rack"}),
    )["track_id"]
        .as_u64()
        .unwrap();
    let keys = h.project.add_track("Keys").unwrap();
    let dest = h.project.add_track("Response").unwrap();
    let c = h.project.add_clip(keys, "D minor", 0, 3840).unwrap();
    for k in [50, 53, 57] {
        h.project.add_note(keys, c, k, 90, 120, 2800).unwrap();
    }
    let cfg = h
        .project
        .track_mut(rack)
        .unwrap()
        .clap_instrument
        .as_mut()
        .unwrap();
    let meta = daw_plugins::DrumPadMeta {
        name: "D3".into(),
        ..Default::default()
    };
    cfg.state_blob = daw_plugins::update_pad_in_state(
        &cfg.state_blob,
        0,
        &meta,
        Some((48_000, &[0.1; 48], &[0.1; 48])),
    )
    .into();
    for (i, name) in [
        "F#4", "Bb4", "C#5", "F#5", "Bb5", "C#6", "F#6", "Bb6", "C#7",
    ]
    .into_iter()
    .enumerate()
    {
        call(
            &mut h,
            "load_drum_rack_pad",
            json!({"track":rack,"pad":i+1,"name":name}),
        );
    }
    let c = h
        .project
        .add_clip(rack, "Palette triggers", 0, 3840)
        .unwrap();
    h.project.add_note(rack, c, 36, 80, 0, 300).unwrap();
    for k in 37..46 {
        h.project.add_note(rack, c, k, 90, 0, 3700).unwrap();
    }
    let a = call(&mut h, "analyze_harmony", json!({}));
    let s = call(
        &mut h,
        "suggest_phrase_contour",
        json!({"track":dest,"seed":41}),
    );
    h.project
        .clip_mut(rack, c)
        .unwrap()
        .notes
        .retain(|n| n.pitch == 36);
    let b = call(&mut h, "analyze_harmony", json!({}));
    let control = call(
        &mut h,
        "suggest_phrase_contour",
        json!({"track":dest,"seed":41}),
    );
    assert_eq!(a["key_estimate"], b["key_estimate"]);
    assert_eq!(a["segments"], b["segments"]);
    assert_eq!(s["candidates"], control["candidates"]);
    assert_eq!(a["key_estimate"], "D minor");
}

#[test]
fn frozen_print_rejects_baked_mixer_edits_without_parking_hidden_changes() {
    let mut h = TestHost::default();
    let t = h.project.tracks[0].id;
    let print = h
        .project
        .add_audio_clip(t, "Printed mix", "take.wav", 0, 3840)
        .unwrap();
    let strip = h.project.track_mut(t).unwrap();
    let i = strip
        .audio_clips
        .iter()
        .position(|c| c.id == print)
        .unwrap();
    strip.frozen = Some(strip.audio_clips.remove(i));
    let before = h.project.clone();
    for (tool, args) in [
        (
            "set_track_mix",
            json!({"track":t,"name":"not renamed","volume":0.,"disable_automation":true}),
        ),
        ("set_track_mix", json!({"track":t,"pan":-1.})),
        ("set_track_mix", json!({"track":t,"stereo_width":0.})),
        ("set_track_mix", json!({"track":t,"input_trim_db":-24.})),
        (
            "edit_automation",
            json!({"track":t,"lane":"volume","points":[{"position":0,"value":0.}]}),
        ),
        (
            "edit_automation",
            json!({"track":t,"lane":"pan","enabled":false}),
        ),
        (
            "edit_automation",
            json!({"track":t,"lane":"parameter","slot":"instrument","param_id":0,"points":[{"position":0,"value":0.3}]}),
        ),
    ] {
        let direct = call_tool(&mut h, tool, &args).unwrap_err();
        assert!(
            direct.to_ascii_lowercase().contains("unfreeze"),
            "{tool}: {direct}"
        );
        for preview in [true, false] {
            let response = call_tool(
                &mut h,
                "batch",
                &json!({"dry_run":preview,
                "actions":[{"tool":"set_track_mix","args":{"track":t,"name":"not renamed"}},{"tool":tool,"args":args}]}),
            );
            assert!(
                response
                    .unwrap_err()
                    .to_ascii_lowercase()
                    .contains("unfreeze")
            );
        }
        assert_eq!(h.project, before);
        assert_eq!(h.edits.undo_len(), 0);
    }
    call_tool(
        &mut h,
        "set_track_mix",
        &json!({"track":t,"muted":true,"solo":true,"name":"Printed"}),
    )
    .unwrap();
    assert!(h.project.track(t).unwrap().muted);
    assert!(h.project.track(t).unwrap().solo);
    call_tool(
        &mut h,
        "set_track_mix",
        &json!({"track":"master","volume":0.6}),
    )
    .unwrap();
    h.project.track_mut(t).unwrap().frozen = None;
    call_tool(&mut h, "set_track_mix", &json!({"track":t,"volume":0.})).unwrap();
    assert_eq!(h.project.track(t).unwrap().volume, 0.);
}
