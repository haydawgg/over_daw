use super::*;

fn call(h: &mut TestHost, name: &str, args: Value) -> Result<Value, String> {
    let request = serde_json::from_value(json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":name,"arguments":args}})).unwrap();
    let reply = crate::protocol::handle_request(h, request)
        .unwrap()
        .result
        .unwrap();
    let body = reply["content"][0]["text"].as_str().unwrap();
    if reply["isError"] == true {
        Err(body.into())
    } else {
        Ok(serde_json::from_str(body).unwrap())
    }
}

#[test]
fn global_tempo_cannot_silently_relink_different_microphone_takes() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    h.project.transport.bpm = 120.0;
    let close = h.project.add_track("Close").unwrap();
    let room = h.project.add_track("Room").unwrap();
    for id in [close, room] {
        h.project.track_mut(id).unwrap().edit_group = 1;
    }
    let mut mic = |track, name, ticks, follow| {
        let id = h
            .project
            .add_audio_clip(track, name, "original.wav", 0, ticks)
            .unwrap();
        let c = h.project.audio_clip_mut(track, id).unwrap();
        c.follow_tempo = follow;
        c.source_window_secs = Some(ticks as f64 / 1920.0);
        id
    };
    let a = mic(close, "Close take", 5760, false);
    mic(close, "Different close take", 7680, false);
    let b = mic(room, "Room take", 5760, true);
    let spare = mic(room, "Different room take", 4320, true);
    let original = h.project.clone();
    // At 90 BPM the close take would be 4320 ticks, aligning with the
    // wrong room take; *both* original microphones would still have a match.
    for dry in [true, false] {
        let err = call(
            &mut h,
            "batch",
            json!({"dry_run":dry,"actions":[
                {"tool":"set_tempo_meter_loop","args":{"bpm":90}}
            ]}),
        )
        .unwrap_err();
        assert!(err.contains("linked microphones"), "{err}");
        assert_eq!(h.project, original);
        assert_eq!(h.edits.history().undo_len(), 0);
    }
    call(
        &mut h,
        "edit_audio_clips",
        json!({"operation":"mute","track":close,"clip_id":a}),
    )
    .unwrap();
    assert!(h.project.audio_clip(room, b).unwrap().muted);
    assert!(!h.project.audio_clip(room, spare).unwrap().muted);
    call(&mut h, "undo", json!({})).unwrap();
    assert_eq!(h.project, original);
}

#[test]
fn timeline_sample_search_preview_apply_undo_reopen_and_render_across_tempo() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Voice 440.wav");
    let tone: Vec<_> = (0..48000)
        .map(|f| 0.4 * (f as f32 * std::f32::consts::TAU * 440.0 / 48000.0).sin())
        .collect();
    write_test_stereo_wav(&path, 48000, &tone, &tone);
    let mut h = TestHost::default();
    h.project.tracks.clear();
    h.project.transport.bpm = 120.;
    h.project.tempo_points = vec![daw_core::TempoPoint {
        tick: 960,
        bpm: 60.,
    }];
    let track = h.project.add_track("Vocal").unwrap();
    let other = h.project.add_track("Also Vocal").unwrap();
    let baseline = h.project.to_json_pretty().unwrap();
    let search = call(
        &mut h,
        "search_samples",
        json!({"folder":dir.path(),"query":"Voice 440"}),
    )
    .unwrap();
    let actions = json!([{"tool":"place_audio_sample","args":{"sample_path":search["samples"][0]["path"],"track_id":track,"start_tick":480}}]);
    let dry = call(&mut h, "batch", json!({"dry_run":true,"actions":actions})).unwrap();
    let receipt = &dry["results"][0]["result"];
    assert_eq!(receipt["source_frames"], 48000);
    assert_eq!(receipt["start_tick"], 480);
    assert_eq!(receipt["end_tick"], 1680);
    assert_eq!(receipt["source_window_secs"], 1.0);
    assert!(dry["changes"].to_string().contains("Voice 440.wav"));
    assert_eq!(h.project.to_json_pretty().unwrap(), baseline);
    assert_eq!(h.edits.history().undo_len(), 0);

    call(
        &mut h,
        "apply_preview",
        json!({"preview_id":dry["preview_id"]}),
    )
    .unwrap();
    assert_eq!(h.edits.history().undo_len(), 1);
    let cid = receipt["clip_id"].as_u64().unwrap();
    let detail = call(
        &mut h,
        "get_audio_clip_detail",
        json!({"track_id":track,"clip_id":cid}),
    )
    .unwrap();
    assert_eq!(detail["source_offset_secs"], 0.);
    assert_eq!(detail["length_ticks"], 1200);
    assert_eq!(detail["name"], "Voice 440");
    assert_eq!(detail["start_secs"], 0.25);
    assert_eq!(detail["end_secs"], 1.25);
    assert!(
        call(
            &mut h,
            "get_audio_clip_detail",
            json!({"track_id":other,"clip_id":cid})
        )
        .is_err()
    );
    let with_clip = h.project.to_json_pretty().unwrap();
    call(&mut h, "undo", json!({})).unwrap();
    assert!(h.project.audio_clip(track, cid).is_none());
    call(&mut h, "redo", json!({})).unwrap();
    assert_eq!(h.project.to_json_pretty().unwrap(), with_clip);
    let session = dir.path().join("Voice session.overdaw");
    h.project.save_to_file(&session).unwrap();
    h.project = Project::load_from_file(&session).unwrap();
    let out = dir.path().join("reopened.wav");
    call(&mut h,"bounce_and_analyze",json!({"output_path":out,"format":"float32","sample_rate":48000,"range":"song","tail_secs":0,"analyze_tracks":false})).unwrap();
    let rendered = daw_engine::decode_audio_file(&out).unwrap();
    let pcm = rendered.left_slice();
    assert!(pcm[..11999].iter().all(|a| a.abs() < 1e-5));
    assert!(pcm[12000..60000].iter().any(|a| a.abs() > 0.05));
    assert!(pcm[59000..59995].iter().any(|a| a.abs() > 0.05));
    // Count positive zero crossings over a central 0.5 s: the file made
    // it through the actual engine, not merely into the .overdaw JSON.
    let cycles = pcm[14400..38400]
        .windows(2)
        .filter(|p| p[0] <= 0. && p[1] > 0.)
        .count();
    assert!((219..=221).contains(&cycles), "{cycles} cycles");
    assert_eq!(
        pcm.len(),
        60000,
        "export ends exactly at the linked source end"
    );
}

#[test]
fn bad_sample_target_position_or_late_batch_member_cannot_change_song() {
    let d = tempfile::tempdir().unwrap();
    let good = d.path().join("Loop.wav");
    let bad = d.path().join("Broken.wav");
    write_test_stereo_wav(&good, 48000, &[0.1; 96], &[0.1; 96]);
    std::fs::write(&bad, b"not audio").unwrap();
    let mut h = TestHost::default();
    let track = h.project.tracks[0].id;
    let bus = h.project.add_group_track("Group").unwrap();
    let before = h.project.to_json_pretty().unwrap();
    let args = json!({"track_id":track,"start_tick":0,"sample_path":good});
    assert!(
        call(&mut h, "place_audio_sample", args.clone())
            .unwrap_err()
            .contains("search_samples")
    );
    call(&mut h, "search_samples", json!({"folder":d.path()})).unwrap();
    for (k, v) in [
        ("sample_path", json!(bad)),
        ("sample_path", json!("Loop.wav")),
        ("track_id", json!(bus)),
        ("track_id", json!("Vocal")),
        ("track_id", json!(u64::MAX)),
        ("start_tick", json!(-1)),
        ("start_tick", json!(u64::MAX)),
    ] {
        let mut invalid = args.clone();
        invalid[k] = v;
        assert!(call(&mut h,"batch",json!({"dry_run":true,"actions":[{"tool":"place_audio_sample","args":args},{"tool":"place_audio_sample","args":invalid}]})).is_err());
        assert_eq!(h.project.to_json_pretty().unwrap(), before);
        assert_eq!(h.edits.history().undo_len(), 0);
    }
    let dry = call(
        &mut h,
        "batch",
        json!({"dry_run":true,"actions":[{"tool":"place_audio_sample","args":args}]}),
    )
    .unwrap();
    call(&mut h, "create_track", json!({"name":"Human edit"})).unwrap();
    assert!(
        call(
            &mut h,
            "apply_preview",
            json!({"preview_id":dry["preview_id"]})
        )
        .is_err()
    );
    assert!(h.project.track(track).unwrap().audio_clips.is_empty());
}

#[test]
fn search_capability_is_bounded_exact_and_not_persisted() {
    let mut memory = SessionMemory::default();
    let root = tempfile::tempdir().unwrap();
    let path = |n| root.path().join(format!("sample-{n}.wav"));
    let token = |n| json!({"sample_path":path(n)});
    for n in 0..520 {
        memory.remember_sample_search(
            &json!({"samples":[{"timeline_eligible":true,"path":path(n)}]}),
        );
    }
    assert!(
        memory
            .timeline_sample_path(token(0).as_object().unwrap())
            .is_err()
    );
    assert!(
        memory
            .timeline_sample_path(token(519).as_object().unwrap())
            .is_ok()
    );
    let relative = json!({"sample_path":"sample-519.wav"});
    assert!(
        memory
            .timeline_sample_path(relative.as_object().unwrap())
            .is_err()
    );
    assert!(
        SessionMemory::default()
            .timeline_sample_path(token(519).as_object().unwrap())
            .is_err()
    );
}

#[cfg(unix)]
#[test]
fn non_utf8_filename_is_displayable_but_not_a_placement_capability() {
    use std::os::unix::ffi::OsStringExt;
    let root = tempfile::tempdir().unwrap();
    let p = root
        .path()
        .join(std::ffi::OsString::from_vec(b"Tape-\xff.wav".to_vec()));
    let mut host = TestHost::default();
    let tid = host.project.tracks[0].id;
    // APFS rejects a non-UTF-8 filename at creation time. An imported
    // index entry still exercises the lossless-path gate on every Unix.
    let hits = search_sample_library(&[], std::slice::from_ref(&p), &[], &Map::new()).unwrap();
    host.memory().remember_sample_search(&hits);
    #[cfg(target_os = "linux")]
    {
        write_test_stereo_wav(&p, 48000, &[0.1; 24], &[0.1; 24]);
        let scanned = call(&mut host, "search_samples", json!({"folder":root.path()})).unwrap();
        assert_eq!(scanned["samples"], hits["samples"]);
    }
    let row = &hits["samples"][0];
    assert_eq!(row["timeline_eligible"], false);
    assert!(
        call(
            &mut host,
            "place_audio_sample",
            json!({"start_tick":0,"track_id":tid,"sample_path":row["path"]})
        )
        .unwrap_err()
        .contains("search_samples")
    );
}

#[test]
fn one_preview_can_create_a_track_and_place_its_sample_twice() {
    let root = tempfile::tempdir().unwrap();
    let p = root.path().join("Shaker.wav");
    write_test_stereo_wav(&p, 48000, &[0.1; 64], &[0.1; 64]);
    let mut host = TestHost::default();
    call(&mut host, "search_samples", json!({"folder":root.path()})).unwrap();
    let before = host.project.tracks.len();
    let actions = json!([{"tool":"create_track","args":{"name":"Shakers"}},{"tool":"place_audio_sample","args":{"track_id":{"from_action":"1/track_id"},"sample_path":p,"start_tick":0}},{"tool":"place_audio_sample","args":{"track_id":{"from_action":"1/track_id"},"sample_path":p,"start_tick":960}}]);
    let dry = call(
        &mut host,
        "batch",
        json!({"actions":actions,"dry_run":true}),
    )
    .unwrap();
    assert_eq!(host.project.tracks.len(), before);
    let tid = dry["results"][0]["result"]["track_id"].as_u64().unwrap();
    call(
        &mut host,
        "apply_preview",
        json!({"preview_id":dry["preview_id"]}),
    )
    .unwrap();
    let clips = &host.project.track(tid).unwrap().audio_clips;
    assert_eq!(
        (clips.len(), clips[0].start_tick, clips[1].start_tick),
        (2, 0, 960)
    );
    assert_ne!(clips[0].id, clips[1].id);
    assert_eq!(host.edits.history().undo_len(), 1);
    call(&mut host, "undo", json!({})).unwrap();
    assert!(host.project.track(tid).is_none());
}

#[test]
fn sample_layer_must_not_orphan_the_existing_linked_pair() {
    let tmp = tempfile::tempdir().unwrap();
    let wav = tmp.path().join("Tambourine.wav");
    write_test_stereo_wav(&wav, 48000, &vec![0.25; 48000], &vec![0.25; 48000]);
    let mut h = TestHost::default();
    h.project.tracks.clear();
    h.project.transport.bpm = 120.0;
    h.project.tempo_points.clear();
    let mut pair = vec![];
    for name in ["Close mic", "Room mic"] {
        let t = h.project.add_track(name).unwrap();
        h.project.track_mut(t).unwrap().edit_group = 1;
        let c = h
            .project
            .add_audio_clip(t, name, wav.to_str().unwrap(), 0, 1920)
            .unwrap();
        pair.push((t, c));
    }
    let scope = |h: &mut TestHost, (t, c): (u64, u64)| {
        call(
            h,
            "get_clip_edit_scope",
            json!({"kind":"audio","track_id":t,"clip_id":c}),
        )
    };
    assert_eq!(
        scope(&mut h, pair[1]).unwrap()["members"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let found = call(
        &mut h,
        "search_samples",
        json!({"folder":tmp.path(),"query":"Tambourine"}),
    )
    .unwrap();
    let action = json!({"tool":"place_audio_sample","args":{"track_id":pair[0].0,"start_tick":0,"sample_path":found["samples"][0]["path"]}});
    let original = h.project.to_json_pretty().unwrap();
    let error = call(&mut h, "batch", json!({"dry_run":true,"actions":[action]})).unwrap_err();
    assert!(error.contains("ungrouped"), "{error}");
    assert_eq!(h.project.to_json_pretty().unwrap(), original);
    for member in pair {
        assert_eq!(
            scope(&mut h, member).unwrap()["members"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
}

#[test]
fn apply_preview_rejects_place_audio_sample_when_wav_changes_after_dry_run() {
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("Loop.wav");
    write_test_stereo_wav(&wav, 48_000, &vec![0.1; 12_000], &vec![0.1; 12_000]);
    let mut h = TestHost::default();
    let track = h.project.tracks[0].id;
    call(&mut h, "search_samples", json!({"folder": dir.path()})).unwrap();
    let dry = call(
        &mut h,
        "batch",
        json!({
            "dry_run": true,
            "actions": [{
                "tool": "place_audio_sample",
                "args": {"track_id": track, "start_tick": 0, "sample_path": wav}
            }]
        }),
    )
    .unwrap();
    // Mutate the file on disk before Apply.
    write_test_stereo_wav(&wav, 48_000, &vec![0.25; 24_000], &vec![0.25; 24_000]);
    let err = call(
        &mut h,
        "apply_preview",
        json!({"preview_id": dry["preview_id"]}),
    )
    .unwrap_err();
    assert!(err.contains("Source audio changed"), "{err}");
    assert!(h.project.track(track).unwrap().audio_clips.is_empty());
}

#[test]
fn existing_edited_audio_clip_receipt_checks_unchanged_path_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("Owned.wav");
    write_test_stereo_wav(&wav, 48_000, &vec![0.1; 12_000], &vec![0.1; 12_000]);
    let bytes = std::fs::read(&wav).unwrap();
    let mut h = TestHost::default();
    let track = h.project.tracks[0].id;
    let clip = h
        .project
        .add_audio_clip(track, "Owned", wav.to_str().unwrap(), 0, 480)
        .unwrap();
    let original = h.project.to_json_pretty().unwrap();
    let staged = call(&mut h,"batch",json!({"dry_run":true,"actions":[
        {"tool":"edit_audio_clips","args":{"track":track,"clip_id":clip,"operation":"gain","gain":0.64}}
    ]})).unwrap();
    assert_eq!(h.project.to_json_pretty().unwrap(), original);
    write_test_stereo_wav(&wav, 48_000, &vec![0.25; 12_000], &vec![0.25; 12_000]);
    let args = json!({"preview_id": staged["preview_id"]});
    let err = call(&mut h, "apply_preview", args.clone()).unwrap_err();
    assert!(err.contains("Source audio changed"), "{err}");
    assert_eq!(h.project.to_json_pretty().unwrap(), original);
    std::fs::write(&wav, bytes).unwrap();
    call(&mut h, "apply_preview", args).unwrap();
    assert_eq!(h.project.audio_clip(track, clip).unwrap().gain, 0.64);
}

#[test]
fn mixing_existing_audio_checks_its_source_but_not_an_unrelated_track() {
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("Pulse.wav");
    let other = dir.path().join("Unrelated.wav");
    write_test_stereo_wav(&wav, 48_000, &[0.1; 480], &[0.1; 480]);
    write_test_stereo_wav(&other, 48_000, &[0.2; 480], &[0.2; 480]);
    let old_bytes = std::fs::read(&wav).unwrap();
    let mut h = TestHost::default();
    let track = h.project.tracks[0].id;
    let other_track = h.project.add_track("Unrelated").unwrap();
    h.project
        .add_audio_clip(track, "Pulse", wav.to_str().unwrap(), 0, 480)
        .unwrap();
    h.project
        .add_audio_clip(other_track, "Unrelated", other.to_str().unwrap(), 0, 480)
        .unwrap();
    let original = h.project.clone();
    let dry = call(
        &mut h,
        "batch",
        json!({"dry_run":true,"actions":[
            {"tool":"set_track_mix","args":{"track":track,"volume":0.32}}
        ]}),
    )
    .unwrap();
    assert_eq!(h.project, original);
    write_test_stereo_wav(&wav, 48_000, &[0.4; 480], &[0.4; 480]);
    let args = json!({"preview_id":dry["preview_id"]});
    let err = call(&mut h, "apply_preview", args.clone()).unwrap_err();
    assert!(err.contains("Source audio changed"), "{err}");
    assert_eq!(h.project, original);
    assert_eq!(h.edits.undo_len(), 0);
    std::fs::write(&wav, old_bytes).unwrap();
    // This is a local changed-track receipt, not an entire mix snapshot.
    write_test_stereo_wav(&other, 48_000, &[0.5; 480], &[0.5; 480]);
    call(&mut h, "apply_preview", args).unwrap();
    assert_eq!(h.project.track(track).unwrap().volume, 0.32);
    call(&mut h, "undo", json!({})).unwrap();
    assert_eq!(h.project, original);
}

#[test]
fn group_mix_approval_binds_nested_audio_members_but_not_unrelated_media() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("Printed.wav");
    let other = dir.path().join("Unrelated.wav");
    write_test_stereo_wav(&source, 48_000, &[0.2; 480], &[0.2; 480]);
    write_test_stereo_wav(&other, 48_000, &[0.1; 480], &[0.1; 480]);
    let original_bytes = std::fs::read(&source).unwrap();
    let mut h = TestHost::default();
    let member = h.project.tracks[0].id;
    let inner = h.project.add_group_track("Keys").unwrap();
    let group = h.project.add_group_track("Music bus").unwrap();
    let other_track = h.project.add_track("Unrelated").unwrap();
    assert!(h.project.set_output_bus(member, Some(inner)));
    assert!(h.project.set_output_bus(inner, Some(group)));
    h.project
        .add_audio_clip(member, "Printed", source.to_str().unwrap(), 0, 480)
        .unwrap();
    h.project
        .add_audio_clip(other_track, "Other", other.to_str().unwrap(), 0, 480)
        .unwrap();
    let original = h.project.clone();
    let depth = h.edits.undo_len();
    let staged = call(
        &mut h,
        "batch",
        json!({"dry_run":true,"actions":[
            {"tool":"set_track_mix","args":{"track":group,"volume":0.37,"pan":0.25}}
        ]}),
    )
    .unwrap();
    assert_eq!(h.project, original);
    let approval = json!({"preview_id":staged["preview_id"]});
    write_test_stereo_wav(&source, 48_000, &[0.45; 480], &[0.45; 480]);
    let err = call(&mut h, "apply_preview", approval.clone()).unwrap_err();
    assert!(err.contains("Source audio changed"), "{err}");
    assert_eq!(h.project, original);
    assert_eq!(h.edits.undo_len(), depth);
    std::fs::write(&source, original_bytes).unwrap();
    // A genuinely unrelated file does not become part of a targeted bus edit.
    write_test_stereo_wav(&other, 48_000, &[0.6; 480], &[0.6; 480]);
    call(&mut h, "apply_preview", approval).unwrap();
    assert_eq!(h.project.track(group).unwrap().volume, 0.37);
    assert_eq!(h.edits.undo_len(), depth + 1);
    call(&mut h, "undo", json!({})).unwrap();
    assert_eq!(h.project, original);
}

#[test]
fn sidechain_compressor_approval_binds_unchanged_detector_media() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("Detector.wav");
    write_test_stereo_wav(&source, 48_000, &[0.8; 480], &[0.8; 480]);
    let original_bytes = std::fs::read(&source).unwrap();
    let mut h = TestHost::default();
    let target = h.project.tracks[0].id;
    let detector = h.project.add_track("Detector").unwrap();
    let silent = h.project.add_group_track("Detector-only bus").unwrap();
    h.project.track_mut(silent).unwrap().volume = 0.;
    assert!(h.project.set_output_bus(detector, Some(silent)));
    h.project
        .add_audio_clip(detector, "Detector", source.to_str().unwrap(), 0, 480)
        .unwrap();
    call(
        &mut h,
        "mount_plugin",
        json!({"track":target,"plugin":"compressor","slot":"effect","sidechain_source":detector}),
    )
    .unwrap();
    let original = h.project.clone();
    let depth = h.edits.undo_len();
    let staged=call(&mut h,"batch",json!({"dry_run":true,"actions":[
        {"tool":"set_plugin_params","args":{"track":target,"slot":"effect","effect_index":0,"params":{"Threshold":-34,"Ratio":10}}}
    ]})).unwrap();
    assert_eq!(h.project, original);
    let args = json!({"preview_id":staged["preview_id"]});
    write_test_stereo_wav(&source, 48_000, &[0.01; 480], &[0.01; 480]);
    let err = call(&mut h, "apply_preview", args.clone()).unwrap_err();
    assert!(err.contains("Source audio changed"), "{err}");
    assert_eq!(h.project, original);
    assert_eq!(h.edits.undo_len(), depth);
    std::fs::write(&source, original_bytes).unwrap();
    call(&mut h, "apply_preview", args).unwrap();
    assert_eq!(h.edits.undo_len(), depth + 1);
    assert_ne!(h.project, original);
    call(&mut h, "undo", json!({})).unwrap();
    assert_eq!(h.project, original);
}

#[test]
fn master_fader_approval_binds_audible_group_sources_but_not_nonsolo_tracks() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("Grain.wav");
    let excluded = dir.path().join("Parked.wav");
    write_test_stereo_wav(&source, 48_000, &[0.2; 480], &[0.3; 480]);
    write_test_stereo_wav(&excluded, 48_000, &[0.1; 480], &[0.1; 480]);
    let original_bytes = std::fs::read(&source).unwrap();
    let mut h = TestHost::default();
    let member = h.project.tracks[0].id;
    let bus = h.project.add_group_track("Audition").unwrap();
    let parked = h.project.add_track("Parked").unwrap();
    assert!(h.project.set_output_bus(member, Some(bus)));
    h.project.track_mut(bus).unwrap().solo = true;
    h.project
        .add_audio_clip(member, "Grain", source.to_str().unwrap(), 0, 480)
        .unwrap();
    h.project
        .add_audio_clip(parked, "Parked", excluded.to_str().unwrap(), 0, 480)
        .unwrap();
    let original = h.project.clone();
    let depth = h.edits.undo_len();
    let staged = call(
        &mut h,
        "batch",
        json!({"dry_run":true,"actions":[
            {"tool":"set_track_mix","args":{"track":"master","volume":0.47,"mono":true}}
        ]}),
    )
    .unwrap();
    assert_eq!(h.project, original);
    let approval = json!({"preview_id":staged["preview_id"]});
    write_test_stereo_wav(&source, 48_000, &[0.7; 480], &[0.4; 480]);
    let err = call(&mut h, "apply_preview", approval.clone()).unwrap_err();
    assert!(err.contains("Source audio changed"), "{err}");
    assert_eq!(h.project, original);
    assert_eq!(h.edits.undo_len(), depth);
    std::fs::write(&source, original_bytes).unwrap();
    write_test_stereo_wav(&excluded, 48_000, &[0.6; 480], &[0.6; 480]);
    call(&mut h, "apply_preview", approval).unwrap();
    assert_eq!(h.project.master_volume, 0.47);
    assert!(h.project.master_mono);
    assert_eq!(h.edits.undo_len(), depth + 1);
    call(&mut h, "undo", json!({})).unwrap();
    assert_eq!(h.project, original);
}

#[test]
fn master_compressor_approval_binds_detector_only_source_but_not_muted_tracks() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("Detector.wav");
    let excluded = dir.path().join("Muted.wav");
    write_test_stereo_wav(&source, 48_000, &[0.8; 480], &[0.8; 480]);
    write_test_stereo_wav(&excluded, 48_000, &[0.2; 480], &[0.2; 480]);
    let original_bytes = std::fs::read(&source).unwrap();
    let mut h = TestHost::default();
    let detector = h.project.add_track("Detector").unwrap();
    let dry = h.project.add_group_track("Detector-only bus").unwrap();
    let parked = h.project.add_track("Muted").unwrap();
    h.project.track_mut(dry).unwrap().volume = 0.;
    h.project.track_mut(parked).unwrap().muted = true;
    assert!(h.project.set_output_bus(detector, Some(dry)));
    h.project
        .add_audio_clip(detector, "Detector", source.to_str().unwrap(), 0, 480)
        .unwrap();
    h.project
        .add_audio_clip(parked, "Muted", excluded.to_str().unwrap(), 0, 480)
        .unwrap();
    call(
        &mut h,
        "mount_plugin",
        json!({"track":"master","slot":"effect","plugin":"compressor","sidechain_source":detector}),
    )
    .unwrap();
    let original = h.project.clone();
    let depth = h.edits.undo_len();
    let staged=call(&mut h,"batch",json!({"dry_run":true,"actions":[
        {"tool":"set_plugin_params","args":{"track":"master","slot":"effect","effect_index":0,"params":{"Threshold":-32,"Ratio":9}}}
    ]})).unwrap();
    assert_eq!(h.project, original);
    let approval = json!({"preview_id":staged["preview_id"]});
    write_test_stereo_wav(&source, 48_000, &[0.01; 480], &[0.01; 480]);
    let err = call(&mut h, "apply_preview", approval.clone()).unwrap_err();
    assert!(err.contains("Source audio changed"), "{err}");
    assert_eq!(h.project, original);
    assert_eq!(h.edits.undo_len(), depth);
    std::fs::write(&source, original_bytes).unwrap();
    write_test_stereo_wav(&excluded, 48_000, &[0.5; 480], &[0.5; 480]);
    call(&mut h, "apply_preview", approval).unwrap();
    assert_ne!(h.project.master_effects, original.master_effects);
    assert_eq!(h.edits.undo_len(), depth + 1);
    call(&mut h, "undo", json!({})).unwrap();
    assert_eq!(h.project, original);
}

#[cfg(unix)]
#[test]
fn reopened_windows_clip_verifies_the_same_recording_that_renders() {
    let dir = tempfile::tempdir().unwrap();
    let media = dir.path().join("Media");
    std::fs::create_dir(&media).unwrap();
    let wav = media.join("print.wav");
    write_test_stereo_wav(&wav, 48_000, &[0.1; 480], &[0.1; 480]);
    let original_bytes = std::fs::read(&wav).unwrap();
    let mut h = TestHost {
        project_path: Some(dir.path().join("session.overdaw.json")),
        ..TestHost::default()
    };
    let t = h.project.tracks[0].id;
    h.project
        .add_audio_clip(t, "Print", r"Media\print.wav", 0, 480)
        .unwrap();
    let initial = h.project.clone();
    let depth = h.edits.undo_len();
    let staged = call(&mut h, "batch", json!({"dry_run":true, "actions":[{"tool":"set_track_mix","args":{"track":t,"volume":0.41}}]})).unwrap();
    let approval = json!({"preview_id": staged["preview_id"]});
    write_test_stereo_wav(&wav, 48_000, &[0.6; 480], &[0.3; 480]);
    let err = call(&mut h, "apply_preview", approval.clone()).unwrap_err();
    assert!(err.contains("Source audio changed"), "{err}");
    assert_eq!(h.project, initial);
    assert_eq!(h.edits.undo_len(), depth);
    std::fs::write(&wav, &original_bytes).unwrap();
    // A real filename containing a backslash takes precedence on Unix. If one
    // appears after staging, the renderer will select those bytes instead.
    let literal = dir.path().join(r"Media\print.wav");
    write_test_stereo_wav(&literal, 48_000, &[0.4; 480], &[0.2; 480]);
    assert!(
        call(&mut h, "apply_preview", approval.clone())
            .unwrap_err()
            .contains("Source audio changed")
    );
    assert_eq!(h.project, initial);
    std::fs::remove_file(literal).unwrap();
    call(&mut h, "apply_preview", approval).unwrap();
    assert_eq!(h.project.track(t).unwrap().volume, 0.41);
    assert_eq!(h.edits.undo_len(), depth + 1);
}

#[test]
fn vca_edit_receipt_binds_member_audio_but_not_unrelated_tracks() {
    let dir = tempfile::tempdir().unwrap();
    let member_wav = dir.path().join("member.wav");
    let other_wav = dir.path().join("other.wav");
    write_test_stereo_wav(&member_wav, 48_000, &[0.2; 480], &[0.2; 480]);
    write_test_stereo_wav(&other_wav, 48_000, &[0.2; 480], &[0.2; 480]);
    let orig_member = std::fs::read(&member_wav).unwrap();
    let mut h = TestHost {
        project_path: Some(dir.path().join("song.overdaw.json")),
        ..TestHost::default()
    };
    let member = h.project.tracks[0].id;
    let other = h.project.add_track("Unrelated").unwrap();
    let vca = h.project.add_vca_track("VCA").unwrap();
    assert!(h.project.set_track_vca(member, Some(vca)));
    h.project
        .add_audio_clip(member, "Member", member_wav.to_string_lossy(), 0, 480)
        .unwrap();
    h.project
        .add_audio_clip(other, "Other", other_wav.to_string_lossy(), 0, 480)
        .unwrap();
    let depth = h.edits.undo_len();
    let staged = call(&mut h, "batch", json!({"dry_run":true, "actions":[{"tool":"set_track_mix","args":{"track":vca,"volume":0.5}}]})).unwrap();
    let approval = json!({"preview_id": staged["preview_id"]});
    // Replacing unrelated media still approves.
    write_test_stereo_wav(&other_wav, 48_000, &[0.7; 480], &[0.7; 480]);
    // Replacing controlled member media rejects without adding undo.
    write_test_stereo_wav(&member_wav, 48_000, &[0.6; 480], &[0.6; 480]);
    let err = call(&mut h, "apply_preview", approval.clone()).unwrap_err();
    assert!(err.contains("Source audio changed"), "{err}");
    assert_eq!(h.edits.undo_len(), depth);
    // Restoring member media allows approval even though unrelated media changed.
    std::fs::write(&member_wav, orig_member).unwrap();
    call(&mut h, "apply_preview", approval).unwrap();
    assert_eq!(h.project.track(vca).unwrap().volume, 0.5);
    assert_eq!(h.edits.undo_len(), depth + 1);
}

#[test]
fn tempo_only_edit_receipt_binds_audible_audio() {
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("take.wav");
    write_test_stereo_wav(&wav, 48_000, &[0.2; 480], &[0.2; 480]);
    let mut h = TestHost {
        project_path: Some(dir.path().join("song.overdaw.json")),
        ..TestHost::default()
    };
    let t = h.project.tracks[0].id;
    h.project
        .add_audio_clip(t, "Take", wav.to_string_lossy(), 0, 480)
        .unwrap();
    let staged = call(
        &mut h,
        "batch",
        json!({"dry_run":true, "actions":[{"tool":"set_tempo_meter_loop","args":{"bpm":132.0}}]}),
    )
    .unwrap();
    write_test_stereo_wav(&wav, 48_000, &[0.6; 480], &[0.6; 480]);
    let err = call(
        &mut h,
        "apply_preview",
        json!({"preview_id": staged["preview_id"]}),
    )
    .unwrap_err();
    assert!(err.contains("Source audio changed"), "{err}");
}

#[test]
fn repitched_audio_edit_keeps_the_original_audio_at_the_cut() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("Changing tone.wav");
    // A chirp (rather than a periodic test tone) detects replay of the wrong source second.
    let rate = 8000;
    let chirp: Vec<_> = (0..8 * rate)
        .map(|n| {
            let t = f64::from(n) / f64::from(rate);
            (0.3 * (std::f64::consts::TAU * (101. * t + 17.5 * t * t)).sin()) as f32
        })
        .collect();
    write_test_stereo_wav(&src, rate, &chirp, &chirp);
    let mut h = TestHost::default();
    h.project.tracks.clear();
    h.project.transport.bpm = 120.;
    let tid = h.project.add_track("Tape").unwrap();
    call(&mut h, "search_samples", json!({"folder":d.path()})).unwrap();
    let c = call(
        &mut h,
        "place_audio_sample",
        json!({"sample_path":src,"track_id":tid,"start_tick":0}),
    )
    .unwrap()["clip_id"]
        .as_u64()
        .unwrap();
    call(
        &mut h,
        "edit_audio_clips",
        json!({"track":tid,"clip_id":c,"operation":"resize","length":"5760t"}),
    )
    .unwrap();
    fn bounce(h: &mut TestHost, path: &std::path::Path) -> Vec<f32> {
        call(h,"bounce_and_analyze",json!({"output_path":path,"format":"float32","sample_rate":48000,"range":"song","tail_secs":0,"analyze_tracks":false})).unwrap();
        daw_engine::decode_audio_file(path)
            .unwrap()
            .left_slice()
            .to_vec()
    }
    for (pitch, follow) in [
        (12, false),
        (-12, false),
        (0, false),
        (12, true),
        (-12, true),
    ] {
        let clip = h.project.audio_clip_mut(tid, c).unwrap();
        clip.stretch_mode = daw_core::StretchMode::Repitch;
        clip.pitch_semitones = pitch;
        clip.offset_secs = 0.25;
        clip.follow_tempo = follow;
        clip.source_window_secs = follow.then_some(1.5);
        let original = bounce(
            &mut h,
            &d.path().join(format!("before-{pitch}-{follow}.wav")),
        );
        for op in ["trim_start", "split"] {
            let edit = call(
                &mut h,
                "edit_audio_clips",
                json!({"operation":op,"track":tid,"clip_id":c,"position":"1920t"}),
            )
            .unwrap();
            let right = edit["clip_id"].as_u64().unwrap();
            let rendered = bounce(
                &mut h,
                &d.path().join(format!("after-{pitch}-{follow}-{op}.wav")),
            );
            let err = original[49000..140000]
                .iter()
                .zip(&rendered[49000..140000])
                .map(|(a, b)| (a - b).abs())
                .fold(0.0_f32, f32::max);
            assert!(
                err < 2e-5,
                "{pitch} semitones, follow={follow} / {op}: retained PCM peak difference {err}"
            );
            let expected =
                0.25 + (if follow { 0.5 } else { 1.0 }) * 2.0_f64.powf(f64::from(pitch) / 12.);
            assert!(
                (h.project.audio_clip(tid, right).unwrap().offset_secs - expected).abs() < 1e-12
            );
            call(&mut h, "undo", json!({})).unwrap();
        }
    }
}

#[test]
fn splitting_warped_print_at_pin_keeps_its_audible_timing_through_a_tempo_change() {
    let tmp = tempfile::tempdir().unwrap();
    let wav = tmp.path().join("Printed phrase.wav");
    let sr = 8000;
    let phrase: Vec<_> = (0..4 * sr)
        .map(|i| {
            let t = f64::from(i) / f64::from(sr);
            (0.3 * (std::f64::consts::TAU * (155. * t + 33. * t * t)).sin()) as f32
        })
        .collect();
    write_test_stereo_wav(&wav, sr, &phrase, &phrase);
    let mut h = TestHost::default();
    h.project.tracks.clear();
    h.project.transport.bpm = 120.;
    h.project.tempo_points = vec![daw_core::TempoPoint {
        tick: 1920,
        bpm: 60.,
    }];
    let t = h.project.add_track("Phrase print").unwrap();
    let id = h
        .project
        .add_audio_clip(t, "Pinned performance", wav.to_string_lossy(), 0, 5760)
        .unwrap();
    let clip = h.project.audio_clip_mut(t, id).unwrap();
    clip.stretch_mode = daw_core::StretchMode::Repitch;
    clip.source_window_secs = Some(4.);
    clip.warp_markers = vec![daw_core::WarpMarker {
        offset_ticks: 3840,
        source_secs: 3.,
    }];
    let original = h.project.clone();
    let render = |h: &mut TestHost, name: &str| {
        let out = tmp.path().join(name);
        call(
            h,
            "bounce_and_analyze",
            json!({"output_path":out,"format":"float32","sample_rate":48000,
            "range":"song","tail_secs":0,"analyze_tracks":false}),
        )
        .unwrap();
        daw_engine::decode_audio_file(&out)
            .unwrap()
            .left_slice()
            .to_vec()
    };
    let before = render(&mut h, "before.wav");
    let preview = call(
        &mut h,
        "batch",
        json!({"dry_run":true,"actions":[{"tool":"edit_audio_clips",
        "args":{"operation":"split","track":t,"clip_id":id,"position":"3840t"}}]}),
    )
    .unwrap();
    assert_eq!(h.project, original);
    call(
        &mut h,
        "apply_preview",
        json!({"preview_id":preview["preview_id"]}),
    )
    .unwrap();
    let after = render(&mut h, "after.wav");
    // Compare both sides of the tempo boundary, without testing the intentional
    // edge taper at the split (frame 144,000).
    assert!(before[1000..142000].iter().any(|s| s.abs() > 0.05));
    assert_eq!(before.len(), after.len());
    assert!(
        before[1000..142000]
            .iter()
            .zip(&after[1000..142000])
            .all(|(a, b)| (a - b).abs() < 2e-5),
        "split changed audio inside the retained phrase"
    );
    call(&mut h, "undo", json!({})).unwrap();
    assert_eq!(h.project, original);
}

#[test]
fn linked_audio_edges_are_atomic_and_return_each_microphones_pieces() {
    let mut h = TestHost {
        project: Project::default(),
        ..TestHost::default()
    };
    let pair = ["Close", "Room"].map(|name| {
        let t = h.project.add_track(name).unwrap();
        h.project.track_mut(t).unwrap().edit_group = 1;
        let c = h
            .project
            .add_audio_clip(t, name, "print.wav", 1920, 3840)
            .unwrap();
        h.project.audio_clip_mut(t, c).unwrap().offset_secs = 1.0;
        (t, c)
    });
    let (t, c) = pair[0];
    let before = h.project.clone();
    let split = json!({"track":t,"clip_id":c,"operation":"split","position":{"ticks":2880}});
    let preview = call(
        &mut h,
        "batch",
        json!({"actions":[{"tool":"edit_audio_clips","args":split}],"dry_run":true}),
    )
    .unwrap();
    assert_eq!(h.project, before);
    call(
        &mut h,
        "apply_preview",
        json!({"preview_id":preview["preview_id"]}),
    )
    .unwrap();
    for (track, _) in pair {
        let row = h.project.track(track).unwrap();
        assert_eq!(row.audio_clips.len(), 2);
        for clip in &row.audio_clips {
            assert_eq!(
                h.project
                    .linked_audio_members(track, clip.id)
                    .unwrap()
                    .len(),
                2
            );
        }
    }
    assert_eq!(h.edits.history().undo_len(), 1);
    call(&mut h, "undo", json!({})).unwrap();
    assert_eq!(h.project, before);
    let result = call(
        &mut h,
        "edit_audio_clips",
        json!({"track":t,"clip_id":c,"operation":"trim_start","position":{"ticks":2880}}),
    )
    .unwrap();
    assert_eq!(result["affected"].as_array().unwrap().len(), 2);
    for (track, id) in pair {
        let clip = h.project.audio_clip(track, id).unwrap();
        assert_eq!((clip.start_tick, clip.length_ticks), (2880, 2880));
    }
    call(&mut h, "undo", json!({})).unwrap();
    assert_eq!(h.project, before);
    let x = h.project.audio_clip_mut(t, c).unwrap();
    x.looped = true;
    x.loop_length_ticks = Some(1920);
    let mismatched = h.project.clone();
    assert!(
        call(
            &mut h,
            "batch",
            json!({"actions":[{"tool":"edit_audio_clips","args":split}],"dry_run":true})
        )
        .is_err()
    );
    assert!(call(&mut h, "edit_audio_clips", split).is_err());
    assert_eq!(h.project, mismatched);
}

#[test]
fn tempo_edit_cannot_manufacture_a_microphone_link_from_unpaired_prints() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    h.project.transport.bpm = 120.0;
    let close = h.project.add_track("Near").unwrap();
    let room = h.project.add_track("Far").unwrap();
    for id in [close, room] {
        h.project.track_mut(id).unwrap().edit_group = 1;
    }
    let mut add = |track, name, ticks: u64, follow| {
        let id = h
            .project
            .add_audio_clip(track, name, "original.wav", 1920, ticks)
            .unwrap();
        let c = h.project.audio_clip_mut(track, id).unwrap();
        c.follow_tempo = follow;
        c.source_window_secs = Some(ticks as f64 / 1920.0);
        id
    };
    let a = add(close, "Near performance", 5760, false);
    let b = add(room, "Not the same performance", 4320, true);
    let original = h.project.clone();
    assert!(original.linked_audio_members(close, a).is_none());
    assert!(original.linked_audio_members(room, b).is_none());
    for dry in [true, false] {
        let err = call(
            &mut h,
            "batch",
            json!({"dry_run":dry,"actions":[
                {"tool":"set_tempo_meter_loop","args":{"bpm":90}}
            ]}),
        )
        .unwrap_err();
        assert!(err.contains("linked microphones"), "{err}");
        assert_eq!(h.project, original);
        assert_eq!(h.edits.history().undo_len(), 0);
    }
    assert!(call(&mut h, "set_tempo_meter_loop", json!({"bpm":90})).is_err());
    assert_eq!(h.project, original);
    call(&mut h, "set_tempo_meter_loop", json!({"bpm":100})).unwrap();
    assert!(h.project.linked_audio_members(close, a).is_none());
    call(&mut h, "undo", json!({})).unwrap();
    assert_eq!(h.project, original);
    call(&mut h, "redo", json!({})).unwrap();
    assert_eq!(h.project.transport.bpm, 100.0);
}

/// A tempo-split offline repitch must agree with edits and direct playback,
/// including the silence after the physical recording is exhausted.
#[test]
fn repitch_terminal_tempo_span_preview_split_and_eof_match_direct_audio() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("Repitch phrase.wav");
    let tone: Vec<_> = (0..8 * 48000)
        .map(|i| {
            let t = f64::from(i) / 48000.;
            (0.33 * (std::f64::consts::TAU * (112. * t + 16.5 * t * t)).sin()) as f32
        })
        .collect();
    write_test_stereo_wav(&path, 48000, &tone, &tone);
    let mut h = TestHost::default();
    h.project.tracks.clear();
    h.project.transport.bpm = 120.;
    h.project.tempo_points = vec![daw_core::TempoPoint {
        tick: 1920,
        bpm: 60.,
    }];
    let track = h.project.add_track("Print").unwrap();
    let id = h
        .project
        .add_audio_clip(
            track,
            "Tempo-changing phrase",
            path.to_string_lossy(),
            0,
            5760,
        )
        .unwrap();
    let c = h.project.audio_clip_mut(track, id).unwrap();
    c.follow_tempo = true;
    c.source_window_secs = Some(3.);
    c.stretch_mode = daw_core::StretchMode::Repitch;
    c.offset_secs = 0.25;
    let bounce = |h: &mut TestHost, label: &str| {
        let out = tmp.path().join(format!("{label}.wav"));
        call(h,"bounce_and_analyze",json!({"output_path":out,"format":"float32","sample_rate":48000,"range":"song","tail_secs":0.,"analyze_tracks":false})).unwrap();
        daw_engine::decode_audio_file(&out)
            .unwrap()
            .left_slice()
            .to_vec()
    };
    let compare = |a: &[f32], b: &[f32], lo: usize, hi: usize| {
        assert_eq!(a.len(), b.len());
        let max = a[lo..hi]
            .iter()
            .zip(&b[lo..hi])
            .map(|(a, b)| (a - b).abs())
            .fold(0., f32::max);
        assert!(
            max < 2e-5,
            "retained source has changed: {lo}..{hi}, peak {max}"
        );
    };
    for pitch in [12, -12, 0] {
        h.project.audio_clip_mut(track, id).unwrap().pitch_semitones = pitch;
        let original = h.project.clone();
        let before = bounce(&mut h, &format!("before-{pitch}"));
        for operation in ["trim_start", "split"] {
            let preview=call(&mut h,"batch",json!({"dry_run":true,"actions":[{"tool":"edit_audio_clips","args":{"operation":operation,"track":track,"clip_id":id,"position":"3840t"}}]})).unwrap();
            assert_eq!(h.project, original);
            call(
                &mut h,
                "apply_preview",
                json!({"preview_id":preview["preview_id"]}),
            )
            .unwrap();
            let after = bounce(&mut h, &format!("{pitch}-{operation}"));
            compare(&before, &after, 145000, 239000);
            if operation == "split" {
                compare(&before, &after, 1000, 143000);
            }
            let approved = h.project.clone();
            call(&mut h, "undo", json!({})).unwrap();
            assert_eq!(h.project, original);
            call(&mut h, "redo", json!({})).unwrap();
            assert_eq!(h.project, approved);
            h.project = Project::from_json(&h.project.to_json_pretty().unwrap()).unwrap();
            assert_eq!(
                bounce(&mut h, &format!("{pitch}-{operation}-reopen")),
                after
            );
            call(&mut h, "undo", json!({})).unwrap();
            assert_eq!(h.project, original);
        }
    }
    let c = h.project.audio_clip_mut(track, id).unwrap();
    c.pitch_semitones = 12;
    c.offset_secs = 5.5;
    let full = bounce(&mut h, "full-eof");
    let c = h.project.audio_clip_mut(track, id).unwrap();
    c.start_tick = 1920;
    c.length_ticks = 3840;
    c.offset_secs = 6.5;
    c.source_window_secs = Some(2.);
    let reference = bounce(&mut h, "direct-reference");
    compare(&full, &reference, 49000, 239000);
    assert!(reference[132000..239000].iter().all(|x| *x == 0.));
}

#[test]
fn restoring_a_split_prints_right_edge_restores_its_fade_in_mcp() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    h.project.transport.bpm = 120.0;
    let track = h.project.add_track("Print").unwrap();
    let clip = h
        .project
        .add_audio_clip(track, "Print", "print.wav", 1920, 7680)
        .unwrap();
    h.project
        .audio_clip_mut(track, clip)
        .unwrap()
        .fade_out_ticks = 3840;

    let result = call(
        &mut h,
        "edit_audio_clips",
        json!({
            "track":track,"clip_id":clip,"operation":"split","position":{"ticks":7680}
        }),
    )
    .unwrap();
    let right = result["clip_id"].as_u64().unwrap();
    let left = h.project.audio_clip(track, clip).unwrap();
    assert_eq!(left.fade_out_offset_ticks, 1920);
    assert!(left.fade_out_sliced);
    call(
        &mut h,
        "edit_audio_clips",
        json!({"track":track,"clip_id":right,"operation":"delete"}),
    )
    .unwrap();
    let before = h.project.clone();
    let preview = call(
        &mut h,
        "batch",
        json!({
            "dry_run":true,"actions":[{"tool":"edit_audio_clips","args":{
                "track":track,"clip_id":clip,"operation":"resize","length":{"ticks":7680}
            }}]
        }),
    )
    .unwrap();
    assert_eq!(h.project, before);
    call(
        &mut h,
        "apply_preview",
        json!({"preview_id":preview["preview_id"]}),
    )
    .unwrap();
    let left = h.project.audio_clip(track, clip).unwrap();
    assert_eq!(left.fade_out_ticks, 3840);
    assert_eq!(left.fade_out_offset_ticks, 0);
    assert!(!left.fade_out_sliced);
    call(&mut h, "undo", json!({})).unwrap();
    assert_eq!(h.project, before);
    call(&mut h, "redo", json!({})).unwrap();
    assert_eq!(
        h.project
            .audio_clip(track, clip)
            .unwrap()
            .fade_out_offset_ticks,
        0
    );
}

#[test]
fn fade_durations_are_measured_from_the_edited_edge() {
    let mut h = TestHost::default();
    h.project.transport.time_signature = TimeSignature {
        numerator: 5,
        denominator: 4,
    };
    h.project.signature_points = vec![
        daw_core::SignaturePoint {
            tick: 4800,
            signature: TimeSignature {
                numerator: 7,
                denominator: 8,
            },
        },
        daw_core::SignaturePoint {
            tick: 8160,
            signature: TimeSignature {
                numerator: 3,
                denominator: 4,
            },
        },
    ];
    let t = h.project.add_track("Field").unwrap();
    let c = h
        .project
        .add_audio_clip(t, "Long brush", "brush.wav", 0, 8160)
        .unwrap();

    for (input, expect) in [
        (json!("1 bar"), 3360),
        (json!("1.5 bars"), 5760),
        (json!(1), 480),
        (json!("2 beats"), 960),
        (json!("1/4"), 960),
        (json!({"ticks":211}), 211),
        (json!(0), 0),
    ] {
        let before = h.project.clone();
        call_tool(
            &mut h,
            "edit_audio_clips",
            &json!({"track":t,"clip_id":c,"operation":"fade","fade_out":input}),
        )
        .unwrap();
        assert_eq!(
            h.project.audio_clip(t, c).unwrap().fade_out_ticks,
            expect,
            "{input}"
        );
        if expect != 0 {
            h.undo().unwrap();
            assert_eq!(h.project, before);
        }
    }
    call_tool(
        &mut h,
        "edit_audio_clips",
        &json!({"track":t,"clip_id":c,"operation":"fade","fade_in":"1 bar","fade_out":"1 bar"}),
    )
    .unwrap();
    let clip = h.project.audio_clip(t, c).unwrap();
    assert_eq!((clip.fade_in_ticks, clip.fade_out_ticks), (4800, 3360));
    let before = h.project.clone();
    assert!(
        call_tool(
            &mut h,
            "edit_audio_clips",
            &json!({"track":t,"clip_id":c,"operation":"fade","fade_out":"3 bars"})
        )
        .is_err()
    );
    assert_eq!(h.project, before);
}
