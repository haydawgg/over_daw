//! Exercise the public MCP dispatcher, not only parser helpers.
use super::recorded_takes::call;
use super::*;
fn empty() -> TestHost {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    h
}
fn apply(h: &mut TestHost, p: &Value) {
    call(h, "apply_preview", json!({"preview_id":p["preview_id"]})).unwrap();
}
#[test]
fn note_tick_aliases_do_not_multiply_by_ppq_and_glide_is_atomic() {
    let mut h = empty();
    let t = h.project.add_track("Motor").unwrap();
    let c = h.project.add_clip(t, "Line", 0, 3840).unwrap();
    let n = h
        .project
        .add_note_with_channel(t, c, 31, 99, 96, 960, Some(3))
        .unwrap();
    let mut update =
        json!({"track":t,"clip":c,"note_ids":[n],"start_tick":180,"duration_ticks":220});
    call(&mut h, "edit_midi_notes", update.clone()).unwrap();
    let note = &h.project.clip(t, c).unwrap().notes[0];
    assert_eq!((note.start_tick, note.duration_ticks), (180, 220));
    update["duration"] = json!(1);
    assert!(call(&mut h, "edit_midi_notes", update.clone()).is_err());
    update.as_object_mut().unwrap().remove("duration");
    update["duration_ticks"] = json!(2.5);
    assert!(call(&mut h, "edit_midi_notes", update).is_err());
    let before = h.project.clone();
    let a =
        json!({"track_id":t,"clip_id":c,"note_id":n,"semitones":-2,"duration_ticks":80,"steps":5});
    let plan = call(&mut h, "write_pitch_glide", a.clone()).unwrap();
    assert_eq!(h.project, before);
    let g = &plan["results"][0]["result"]["glide"];
    assert_eq!(g["start_tick"], 320);
    assert_eq!(g["reset_tick"], 400);
    apply(&mut h, &plan);
    let clip = h.project.clip(t, c).unwrap();
    assert_eq!(clip.notes, before.clip(t, c).unwrap().notes);
    let points = &clip.control_events;
    assert_eq!(points.len(), 6);
    assert!(
        points
            .iter()
            .all(|p| p.channel == Some(3) && p.kind == daw_core::MidiControlKind::PitchBend)
    );
    assert_eq!((points[4].tick, points[4].value), (399, -8192));
    assert_eq!((points[5].tick, points[5].value), (400, 0));
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("808.mid");
    daw_core::export_project_to_midi_file(&h.project, &out).unwrap();
    let data = std::fs::read(out).unwrap();
    let smf = midly::Smf::parse(&data).unwrap();
    let bends: Vec<i16> = smf
        .tracks
        .iter()
        .flatten()
        .filter_map(|e| {
            if let midly::TrackEventKind::Midi {
                channel,
                message: midly::MidiMessage::PitchBend { bend },
            } = e.kind
            {
                assert_eq!(channel.as_int(), 3);
                Some(bend.as_int())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(bends.len(), 6);
    assert_eq!(bends[4..], [-8192, 0]);
    let after = h.project.clone();
    assert!(call(&mut h, "write_pitch_glide", a.clone()).is_err());
    assert_eq!(h.project, after);
    call(&mut h, "undo", json!({})).unwrap();
    assert_eq!(h.project, before);
    h.project
        .add_note_with_channel(t, c, 55, 80, 357, 80, Some(3))
        .unwrap();
    assert!(
        call(&mut h, "write_pitch_glide", a)
            .unwrap_err()
            .contains("channel-wide")
    );
    call(
        &mut h,
        "edit_midi_notes",
        json!({"track":t,"clip":c,"note_ids":[n],"duration":2}),
    )
    .unwrap();
    assert_eq!(h.project.clip(t, c).unwrap().notes[0].duration_ticks, 1920);
}

#[test]
fn a_glide_resets_before_an_adjoining_note_but_not_before_an_overlap() {
    let mut h = empty();
    let t = h.project.add_track("Reeds").unwrap();
    let c = h.project.add_clip(t, "Joined phrase", 0, 2880).unwrap();
    let lead = h.project.add_note(t, c, 64, 88, 0, 1440).unwrap();
    let next = h.project.add_note(t, c, 71, 86, 1440, 740).unwrap();
    let args = json!({"track_id":t,"clip_id":c,"note_id":lead,"semitones":-2,
                      "duration_ticks":480,"curve":"linear","steps":4});
    let before = h.project.clone();
    let p = call(&mut h, "write_pitch_glide", args.clone()).unwrap();
    assert_eq!(h.project, before);
    apply(&mut h, &p);
    let clip = h.project.clip(t, c).unwrap();
    assert_eq!(clip.notes, before.clip(t, c).unwrap().notes);
    assert_eq!(
        clip.control_events
            .iter()
            .map(|e| (e.tick, e.value))
            .collect::<Vec<_>>(),
        [
            (960, 0),
            (1119, -2731),
            (1279, -5461),
            (1439, -8192),
            (1440, 0)
        ]
    );
    call(&mut h, "undo", json!({})).unwrap();
    assert_eq!(h.project, before);
    call(
        &mut h,
        "edit_midi_notes",
        json!({"track":t,"clip":c,"note_ids":[next],"start_tick":1439}),
    )
    .unwrap();
    let overlapping = h.project.clone();
    assert!(
        call(&mut h, "write_pitch_glide", args)
            .unwrap_err()
            .contains("overlaps")
    );
    assert_eq!(h.project, overlapping);
}

#[test]
fn glide_rejects_a_note_held_from_the_previous_repeat() {
    let mut h = empty();
    let t = h.project.add_track("Lead").unwrap();
    let c = h.project.add_clip(t, "Repeat", 0, 1920).unwrap();
    let clip = h.project.clip_mut(t, c).unwrap();
    clip.looped = true;
    clip.loop_length_ticks = Some(960);
    let a = h.project.add_note(t, c, 69, 90, 480, 240).unwrap();
    h.project.add_note(t, c, 60, 90, 840, 60).unwrap();
    for (tick, value) in [(700, 0), (800, 127)] {
        h.project
            .add_control_point(
                t,
                c,
                daw_core::MidiControlKind::ControlChange(64),
                tick,
                value,
            )
            .unwrap();
    }
    let err=call(&mut h,"write_pitch_glide",json!({"track_id":t,"clip_id":c,"note_id":a,"semitones":2.0,"duration_ticks":120,"edit_all_repeats":true})).unwrap_err();
    assert!(err.contains("previous loop"), "{err}");
}

#[test]
fn write_pitch_glide_rejects_notes_sustained_by_cc64_and_allows_released_ones() {
    let mut h = empty();
    let t = h.project.add_track("Lead").unwrap();
    let c = h.project.add_clip(t, "Phrase", 0, 7_680).unwrap();
    h.project.clip_mut(t, c).unwrap().notes.clear();
    let _c4 = h.project.add_note(t, c, 60, 90, 0, 960).unwrap();
    let a4 = h.project.add_note(t, c, 69, 90, 1_920, 2_880).unwrap();
    // Sustain down from tick 0 until after A4 ends.
    let pedal_hold = call(
        &mut h,
        "edit_midi_expression",
        json!({"track_id":t,"clip_id":c,"edits":[
            {"op":"add","lane":{"cc":64},"channel":"track","tick":0,"value":127},
            {"op":"add","lane":{"cc":64},"channel":"track","tick":5040,"value":0}
        ]}),
    )
    .unwrap();
    apply(&mut h, &pedal_hold);
    let glide_args = json!({
        "track_id": t,
        "clip_id": c,
        "note_id": a4,
        "semitones": 2.0,
        "duration_ticks": 1440,
        "steps": 8
    });
    let err = call(&mut h, "write_pitch_glide", glide_args.clone()).unwrap_err();
    assert!(err.contains("sustain"), "unexpected error: {err}");

    // Releasing pedal at C4's note-off (tick 960) frees A4 to glide.
    h.project.clip_mut(t, c).unwrap().control_events.clear();
    let pedal_release = call(
        &mut h,
        "edit_midi_expression",
        json!({"track_id":t,"clip_id":c,"edits":[
            {"op":"add","lane":{"cc":64},"channel":"track","tick":0,"value":127},
            {"op":"add","lane":{"cc":64},"channel":"track","tick":960,"value":0}
        ]}),
    )
    .unwrap();
    apply(&mut h, &pedal_release);
    assert!(call(&mut h, "write_pitch_glide", glide_args).is_ok());
}

#[test]
fn physical_hz_matches_stored_normalized_automation_and_rejects_incompatible_units() {
    let mut h = empty();
    let t = h.project.add_track("Hooks").unwrap();
    call(
        &mut h,
        "mount_plugin",
        json!({"track":t,"plugin":"eq","slot":"effect"}),
    )
    .unwrap();
    let a = call(
        &mut h,
        "list_plugin_params",
        json!({"track":t,"slot":"effect"}),
    )
    .unwrap();
    let params = a["params"]
        .as_array()
        .or_else(|| a["parameters"].as_array())
        .unwrap_or_else(|| panic!("{a}"));
    let p = params.iter().find(|p| p["unit"] == "Hz").unwrap();
    let v = p["min"].as_f64().unwrap()
        + (p["max"].as_f64().unwrap() - p["min"].as_f64().unwrap()) * 0.36;
    let mut req = json!({"track":t,"slot":"effect","lane":"parameter","param_id":p["id"],"value_unit":"Hz","points":[{"position":"2.1.1","value":v}]});
    call(&mut h, "edit_automation", req.clone()).unwrap();
    let expected = h.project.clone();
    assert!(
        (expected.track(t).unwrap().param_automation[0].lane.points[0].value - 0.36).abs() < 1e-5
    );
    req["value_unit"] = json!("dB");
    assert!(call(&mut h, "edit_automation", req.clone()).is_err());
    assert_eq!(h.project, expected);
    req["value_unit"] = json!("Hz");
    req["points"][0]["value"] = json!(-1);
    assert!(call(&mut h, "edit_automation", req.clone()).is_err());
    assert_eq!(h.project, expected);
    call(&mut h, "undo", json!({})).unwrap();
    req["value_unit"] = json!("normalized");
    req["points"][0]["value"] = json!(0.36);
    call(&mut h, "edit_automation", req).unwrap();
    assert_eq!(h.project, expected);
}
#[test]
fn mixed_drum_rack_uses_pad_pitch_while_keeping_its_drum_lanes() {
    let mut h = empty();
    let response = call(
        &mut h,
        "create_track",
        json!({"name":"Mixed","plugin":"drum-rack"}),
    )
    .unwrap();
    let t = response["track_id"].as_u64().unwrap();
    let cfg = h
        .project
        .track_mut(t)
        .unwrap()
        .clap_instrument
        .as_mut()
        .unwrap();
    for (i, name) in [(0, "Kick"), (6, "G1"), (7, "Ab1 to G2 lift")] {
        cfg.state_blob = daw_plugins::update_pad_in_state(
            &cfg.state_blob,
            i,
            &daw_plugins::DrumPadMeta {
                name: name.into(),
                ..Default::default()
            },
            Some((48_000, &[0.1; 48], &[0.1; 48])),
        )
        .into();
    }
    let c = h.project.add_clip(t, "Pattern", 0, 3840).unwrap();
    for i in 0..10 {
        h.project
            .add_note(t, c, 42 + (i % 2) as u8, 90, i * 240, 100)
            .unwrap();
    }
    h.project.add_note(t, c, 36, 110, 0, 100).unwrap();
    let rep = call(&mut h, "beat_report", json!({})).unwrap();
    let roles = rep["parts"].as_array().unwrap();
    let bass = roles
        .iter()
        .find(|p| p["role"] == "bass")
        .unwrap_or_else(|| panic!("{rep}"));
    assert_eq!(bass["notes"], 10);
    let kit = roles.iter().find(|p| p["role"] == "drums").unwrap();
    assert_eq!(kit["notes"], 1);
    assert_eq!(kit["lanes"], json!(["kick"]));
    assert!(!rep["findings"].to_string().contains("hat hits"));
}
#[test]
fn searched_chromatic_sample_roundtrips_and_undo_restores_instrument() {
    let tmp = tempfile::tempdir().unwrap();
    let wav = tmp.path().join("Glass root.wav");
    let tone: Vec<_> = (0..22050)
        .map(|i| 0.35 * (i as f32 * std::f32::consts::TAU * 110. / 22050.).sin())
        .collect();
    write_test_stereo_wav(&wav, 22050, &tone, &tone);
    let mut h = empty();
    let t = call(
        &mut h,
        "create_track",
        json!({"name":"Sampler","plugin":"sampler"}),
    )
    .unwrap()["track_id"]
        .as_u64()
        .unwrap();
    let arg = json!({"track_id":t,"sample_path":wav,"root_note":"A2","play_mode":"gated"});
    assert!(
        call(&mut h, "load_sampler_instrument", arg.clone())
            .unwrap_err()
            .contains("search")
    );
    call(
        &mut h,
        "search_samples",
        json!({"folder":tmp.path(),"query":"Glass","describe":false}),
    )
    .unwrap();
    let before = h.project.clone();
    let p = call(&mut h, "load_sampler_instrument", arg).unwrap();
    assert_eq!(h.project, before);
    assert_eq!(p["results"][0]["result"]["root_note"], 45);
    apply(&mut h, &p);
    let after = Project::from_json(&h.project.to_json_pretty().unwrap()).unwrap();
    let cfg = after.track(t).unwrap().clap_instrument.as_ref().unwrap();
    assert_eq!(
        daw_engine::sample_refs::sampler_sample_ref(&cfg.state_blob)
            .unwrap()
            .path,
        wav.to_str().unwrap()
    );
    let vals = inspect_builtin_params(&cfg.plugin_id, &cfg.state_blob).unwrap();
    assert_eq!(vals.iter().find(|p| p.id == 0).unwrap().value, 45.);
    assert_eq!(vals.iter().find(|p| p.id == 5).unwrap().value, 0.);
    call(&mut h, "undo", json!({})).unwrap();
    assert_eq!(h.project, before);
}

#[test]
fn sampler_swap_names_both_samples_and_readback_surfaces_identity() {
    let tmp = tempfile::tempdir().unwrap();
    let wav_a = tmp.path().join("GlassA.wav");
    let wav_b = tmp.path().join("GlassB.wav");
    let tone: Vec<_> = (0..22_050)
        .map(|i| 0.35 * (i as f32 * std::f32::consts::TAU * 110. / 22_050.).sin())
        .collect();
    write_test_stereo_wav(&wav_a, 22_050, &tone, &tone);
    write_test_stereo_wav(&wav_b, 22_050, &tone, &tone);
    let mut h = empty();
    let t = call(
        &mut h,
        "create_track",
        json!({"name": "Sampler", "plugin": "sampler"}),
    )
    .unwrap()["track_id"]
        .as_u64()
        .unwrap();
    call(
        &mut h,
        "search_samples",
        json!({"folder": tmp.path(), "query": "Glass", "describe": false}),
    )
    .unwrap();
    let first = call(
        &mut h,
        "load_sampler_instrument",
        json!({"track_id": t, "sample_path": wav_a, "root_note": "A2", "play_mode": "gated"}),
    )
    .unwrap();
    apply(&mut h, &first);
    let params = call(&mut h, "list_plugin_params", json!({"track": t})).unwrap();
    assert_eq!(params["sample"]["name"], "GlassA.wav", "{params:#}");
    let swap = call(
        &mut h,
        "load_sampler_instrument",
        json!({"track_id": t, "sample_path": wav_b, "root_note": "A2", "play_mode": "gated"}),
    )
    .unwrap();
    let details = swap["changes"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|c| c["details"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(" | ");
    assert!(
        details.contains("GlassA.wav") && details.contains("GlassB.wav"),
        "{details}"
    );
}

#[test]
fn sampled_midi_revision_rejects_changed_source_without_plugin_state_edit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Pluck.wav");
    write_test_stereo_wav(&path, 48_000, &[0.1; 480], &[0.1; 480]);
    let original_bytes = std::fs::read(&path).unwrap();
    let mut h = empty();
    let track = call(
        &mut h,
        "create_track",
        json!({"name":"Pluck","plugin":"sampler"}),
    )
    .unwrap()["track_id"]
        .as_u64()
        .unwrap();
    call(&mut h, "search_samples", json!({"folder":dir.path()})).unwrap();
    let load = call(
        &mut h,
        "load_sampler_instrument",
        json!({
            "track_id":track,"sample_path":path,"root_note":"A3","play_mode":"gated"
        }),
    )
    .unwrap();
    apply(&mut h, &load);
    let clip = h.project.add_clip(track, "Phrase", 0, 3840).unwrap();
    let note = h
        .project
        .add_note_with_channel(track, clip, 57, 90, 0, 480, None)
        .unwrap();
    let original = h.project.clone();
    let undo_depth = h.edits.undo_len();
    let dry = call(&mut h, "batch", json!({"dry_run":true,"actions":[
        {"tool":"edit_midi_notes","args":{"track":track,"clip":clip,"note_ids":[note],"pitch":60}}
    ]})).unwrap();
    assert_eq!(h.project, original);
    write_test_stereo_wav(&path, 48_000, &[0.3; 480], &[0.3; 480]);
    let err = call(
        &mut h,
        "apply_preview",
        json!({"preview_id":dry["preview_id"]}),
    )
    .unwrap_err();
    assert!(err.contains("Source audio changed"), "{err}");
    assert_eq!(h.project, original);
    assert_eq!(h.edits.undo_len(), undo_depth);
    std::fs::write(&path, original_bytes).unwrap();
    apply(&mut h, &dry);
    assert_eq!(h.project.clip(track, clip).unwrap().notes[0].pitch, 60);
    call(&mut h, "undo", json!({})).unwrap();
    assert_eq!(h.project, original);
}

#[test]
fn partial_repeat_cannot_leave_the_following_phrase_detuned() {
    let mut h = empty();
    let t = h.project.add_track("Current").unwrap();
    let c = h.project.add_clip(t, "Looped answer", 0, 3840).unwrap();
    let n = h.project.add_note(t, c, 65, 86, 480, 1920).unwrap();
    assert!(h.project.set_clip_looped(t, c, true));
    let a = json!({"track_id":t,"clip_id":c,"note_id":n,"semitones":2.0,
        "duration_ticks":1920,"steps":5,"curve":"linear","edit_all_repeats":true});
    // Last onset 480, bend points 480/959/1439/1919/2399, reset 2400.
    for (tail, safe) in [
        (2100, false),
        (2400, false), // end is exclusive: even the last-tick full bend remains
        (960, false),  // only the first nonzero step is heard
        (959, true),   // only a neutral step passes the cut
        (2401, true),  // reset plays
        (0, true),     // exact whole cycles
    ] {
        h.project.resize_clip(t, c, 7680 + tail);
        let before = h.project.clone();
        let plan = call(&mut h, "write_pitch_glide", a.clone());
        if safe {
            let plan = plan.unwrap();
            apply(&mut h, &plan);
            let seq = h.project.compile_sequence();
            let last = seq
                .control_events
                .iter()
                .rfind(|e| e.kind == daw_core::MidiControlKind::PitchBend)
                .unwrap();
            assert_eq!(last.value, 0, "tail {tail}");
            call(&mut h, "undo", json!({})).unwrap();
        } else {
            assert!(
                plan.unwrap_err().contains("partial repeat"),
                "a truncated gesture needs a specific correction: tail {tail}"
            );
        }
        assert_eq!(h.project, before, "tail {tail} must be reversible");
    }
}

#[test]
fn repeated_glide_respects_a_bend_inherited_from_the_previous_cycle() {
    use daw_core::MidiControlKind::PitchBend;
    let mut h = empty();
    let t = h.project.add_track("Bell").unwrap();
    let c = h.project.add_clip(t, "Return", 0, 1920).unwrap();
    let n = h.project.add_note(t, c, 66, 80, 90, 480).unwrap();
    h.project
        .add_control_point(t, c, PitchBend, 1440, -3072)
        .unwrap();
    h.project.set_clip_looped(t, c, true);
    h.project.resize_clip(t, c, 3840);
    let a = json!({"track_id":t,"clip_id":c,"note_id":n,"semitones":1.0,
        "duration_ticks":300,"steps":5,"edit_all_repeats":true});
    let before = h.project.clone();
    assert!(
        call(&mut h, "write_pitch_glide", a.clone())
            .unwrap_err()
            .contains("bend")
    );
    assert_eq!(h.project, before);
    h.project.add_control_point(t, c, PitchBend, 60, 0).unwrap();
    assert!(
        call(&mut h, "write_pitch_glide", a).is_ok(),
        "authored reset at each cycle start"
    );
}

#[test]
fn rack_reports_follow_velocity_and_round_robin_across_the_review_boundary() {
    for velocity in [0, 1] {
        let mut h = empty();
        let t = h.project.add_track("Variation Rack").unwrap();
        call(&mut h,"mount_plugin",json!({"track":t,"plugin":"drum_rack","params":{"Variation count":2,"Velocity selection":velocity}})).unwrap();
        let cfg = h
            .project
            .track_mut(t)
            .unwrap()
            .clap_instrument
            .as_mut()
            .unwrap();
        cfg.state_blob = daw_plugins::update_pad_in_state(
            &cfg.state_blob,
            1,
            &daw_plugins::DrumPadMeta {
                name: "Snare".into(),
                ..Default::default()
            },
            Some((48000, &[0.2; 480], &[0.2; 480])),
        )
        .into();
        let c = h.project.add_clip(t, "Vel", 0, 3840).unwrap();
        // The low hit selects the empty base. The second selects the snare.
        for (start, vel) in [(120, 30), (1100, 120)] {
            h.project.add_note(t, c, 36, vel, start, 120).unwrap();
        }
        let rep = call(&mut h, "beat_report", json!({})).unwrap();
        let inactive = rep["findings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["code"] == "inactive_rack_hits")
            .unwrap();
        assert_eq!(inactive["empty_pad_hits"], 1);
        let mut details = Value::Null;
        crate::tools::beat_report::review::review_events(
            &h.project,
            960,
            1920,
            &Value::Null,
            None,
            &mut details,
        );
        assert_eq!(details["groove"]["instruments"][0]["instrument"], "snare");
        assert_eq!(details["groove"]["instruments"][0]["attacks"], 1);

        // A soloed variation is audible even when its trigger pad is not.
        let cfg = h
            .project
            .track_mut(t)
            .unwrap()
            .clap_instrument
            .as_mut()
            .unwrap();
        let mut snare = daw_plugins::parse_pad_metas(&cfg.state_blob)[1].clone();
        snare.solo = true;
        cfg.state_blob = daw_plugins::update_pad_in_state(&cfg.state_blob, 1, &snare, None).into();
        let mut solo = Value::Null;
        crate::tools::beat_report::review::review_events(
            &h.project,
            960,
            1920,
            &Value::Null,
            None,
            &mut solo,
        );
        assert_eq!(
            solo["groove"]["instruments"],
            details["groove"]["instruments"]
        );
    }
}

#[test]
fn return_tail_is_analyzed_even_when_the_source_clip_has_ended() {
    let mut h = empty();
    h.project.transport.bpm = 120.;
    let t = h.project.add_track("Keys").unwrap();
    let bus = h.project.add_return_track("Space").unwrap();
    assert!(h.project.set_send_level(t, bus, 1.));
    call(
        &mut h,
        "mount_plugin",
        json!({"track":bus,"slot":"effect","plugin":"reverb","params":{"Size":0.95,"Mix":1.0}}),
    )
    .unwrap();
    let c = h.project.add_clip(t, "Keys", 0, 960).unwrap();
    for note in [48, 60, 64, 67] {
        h.project.add_note(t, c, note, 120, 0, 920).unwrap();
    }
    h.project.transport.loop_region = daw_core::LoopRegion {
        enabled: true,
        start_tick: 960,
        end_tick: 1920,
    };
    let dir = tempfile::tempdir().unwrap();
    let args = json!({"range":"loop","tail_secs":0,"stem_track_ids":[bus],"musical_review":true,"output_path":dir.path().join("out.wav"),"format":"float32"});
    let r =
        crate::analysis::bounce_and_analyze_project(&h.project, None, args.as_object().unwrap())
            .unwrap();
    assert_eq!(r["buses"][0]["has_content_in_range"], false);
    let production = &r["musical_review"]["production"];
    assert_eq!(production["profiles"][0]["track_id"], bus);
    assert!(
        production["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["type"] == "reverb_buildup")
    );
}
