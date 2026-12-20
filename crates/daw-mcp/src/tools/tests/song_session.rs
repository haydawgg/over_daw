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
    for (i, name) in [(6, "G1"), (7, "Ab1 to G2 lift")] {
        cfg.state_blob = daw_engine::sample_refs::update_pad_meta(
            &cfg.state_blob,
            i,
            &daw_plugins::DrumPadMeta {
                name: name.into(),
                ..Default::default()
            },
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
