// Exercise the public tool boundary, real SMF export/import and native offline WAV renderer.
use super::*;
use daw_core::{AudioTake, MidiNote, MidiTake};

pub(super) fn call(h: &mut TestHost, name: &str, args: Value) -> Result<Value, String> {
    let req=serde_json::from_value(json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":name,"arguments":args}})).unwrap();
    let reply = crate::protocol::handle_request(h, req)
        .unwrap()
        .result
        .unwrap();
    let text = reply["content"][0]["text"].as_str().unwrap();
    if reply["isError"] == true {
        Err(text.to_owned())
    } else {
        Ok(serde_json::from_str(text).unwrap())
    }
}
fn fixture() -> (TestHost, u64, u64) {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let t = h.project.add_track("Lead keys").unwrap();
    let c = h.project.add_clip(t, "Loop", 0, 1920).unwrap();
    let passes: Vec<_> = [48, 72]
        .into_iter()
        .map(|pitch| MidiTake {
            name: format!("Pitch {pitch}"),
            notes: [120, 600, 1080, 1560]
                .into_iter()
                .map(|start_tick| MidiNote {
                    id: h.project.allocate_id(),
                    pitch,
                    velocity: 95,
                    start_tick,
                    duration_ticks: 90,
                    channel: None,
                })
                .collect(),
            control_events: vec![],
        })
        .collect();
    let clip = h.project.clip_mut(t, c).unwrap();
    clip.notes = passes[0].notes.clone();
    clip.takes = passes;
    // A desktop edit not yet mirrored into the stored pass snapshot.
    clip.notes[0].pitch = 50;
    h.project.normalize_derived_state();
    (h, t, c)
}
fn select(h: &mut TestHost, args: Value) -> Value {
    call(h, "choose_clip_take", args).unwrap()
}
fn apply(h: &mut TestHost, p: &Value) -> Value {
    call(h, "apply_preview", json!({"preview_id":p["preview_id"]})).unwrap()
}

#[test]
fn recorded_takes_midi_phrase_matches_real_midi_after_save_and_undo() {
    let (mut h, t, c) = fixture();
    let target = json!({"kind":"midi","track_id":t,"clip_id":c});
    let mut page = target.clone();
    page["limit"] = json!(1);
    let first = call(&mut h, "list_clip_takes", page.clone()).unwrap();
    assert_eq!(
        (first["active_take"].clone(), first["next_offset"].clone()),
        (json!(1), json!(1))
    );
    assert_eq!(first["takes"][0]["name"], "Pitch 48");
    page["offset"] = json!(1);
    assert!(call(&mut h, "list_clip_takes", page).unwrap()["next_offset"].is_null());
    let tmp = tempfile::tempdir().unwrap();
    let notes = |h: &TestHost| {
        let path = tmp.path().join("lead.mid");
        daw_core::midi::export_project_to_midi_file(&h.project, &path).unwrap();
        daw_core::midi::import_midi_file(&path)
            .unwrap()
            .tracks
            .into_iter()
            .flat_map(|t| t.notes.into_iter().map(|n| (n.pitch, n.start_tick)))
            .collect::<Vec<_>>()
    };
    let before = h.project.to_json_pretty().unwrap();
    let orig = notes(&h);
    let mut edit = target;
    edit["take"] = json!(2);
    edit["start_tick"] = json!(480);
    edit["end_tick"] = json!(1440);
    let plan = select(&mut h, edit);
    assert_eq!(notes(&h), orig);
    assert_eq!(h.edits.undo_len(), 0);
    assert!(plan["changes"].to_string().contains("Take 2"));
    let result = apply(&mut h, &plan);
    assert_eq!(
        result["results"][0]["result"]["affected"][0]["pieces"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    let want = vec![(50, 120), (72, 600), (72, 1080), (48, 1560)];
    assert_eq!(notes(&h), want);
    h.project = Project::from_json(&h.project.to_json_pretty().unwrap()).unwrap();
    assert_eq!(notes(&h), want);
    assert_eq!(h.edits.undo_len(), 1);
    call(&mut h, "undo", json!({})).unwrap();
    assert_eq!(h.project.to_json_pretty().unwrap(), before);
    call(&mut h, "redo", json!({})).unwrap();
    assert_eq!(notes(&h), want);
}

#[test]
fn recorded_takes_audio_swipe_changes_only_the_middle_of_a_real_wav() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let t = h.project.add_track("Vocal").unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("loop.wav");
    let n = h.project.tempo_map().tick_to_sample(1920, 48000) as usize;
    let tone = |freq: f32| {
        (0..n).map(move |i| 0.4 * (i as f32 * freq * std::f32::consts::TAU / 48000.0).sin())
    };
    let samples = tone(220.).chain(tone(660.)).collect::<Vec<_>>();
    write_test_stereo_wav(&src, 48000, &samples, &samples);
    let c = h
        .project
        .add_audio_clip(t, "Hook", src.to_string_lossy(), 0, 1920)
        .unwrap();
    h.project.audio_clip_mut(t, c).unwrap().takes = [0., n as f64 / 48000.]
        .into_iter()
        .enumerate()
        .map(|(i, offset_secs)| AudioTake {
            name: format!("Pass {}", i + 1),
            file_path: src.to_string_lossy().into_owned(),
            offset_secs,
        })
        .collect();
    h.project.normalize_derived_state();
    let target = json!({"track_id":t,"clip_id":c,"kind":"audio"});
    let inventory = call(&mut h, "list_clip_takes", target.clone()).unwrap();
    assert_eq!(inventory["takes"][1]["number"], 2);
    assert!(!inventory.to_string().contains(&*src.to_string_lossy()));
    let hear = |h: &mut TestHost, label: &str| {
        let path = tmp.path().join(format!("{label}.wav"));
        let report=call(h,"bounce_and_analyze",json!({"range":"song","format":"float32","tail_secs":0.0,"sample_rate":48000,"output_path":path,"analyze_tracks":false})).unwrap();
        assert_ne!(report["partial"], true);
        let audio = daw_engine::decode_audio_file(&path).unwrap();
        // After each cut, count rising zero crossings in 100ms windows.
        [240, 960, 1680].map(|tick| {
            let frame = h.project.tempo_map().tick_to_sample(tick, 48000) as usize;
            audio.left_slice()[frame..frame + 4800]
                .windows(2)
                .filter(|x| x[0] <= 0. && x[1] > 0.)
                .count() as i32
                * 10
        })
    };
    let before = hear(&mut h, "before");
    let close = |got: [i32; 3], expected: [i32; 3]| {
        assert!(
            got.iter().zip(expected).all(|(a, b)| (a - b).abs() <= 10),
            "{got:?} vs {expected:?}"
        )
    };
    close(before, [220, 220, 220]);
    let mut edit = target;
    edit["take"] = json!(2);
    edit["start_tick"] = json!(480);
    edit["end_tick"] = json!(1440);
    let plan = select(&mut h, edit);
    close(hear(&mut h, "preview_has_not_committed"), before);
    apply(&mut h, &plan);
    h.project = Project::from_json(&h.project.to_json_pretty().unwrap()).unwrap();
    close(hear(&mut h, "after_reopen"), [220, 660, 220]);
    call(&mut h, "undo", json!({})).unwrap();
    close(hear(&mut h, "undo"), before);
}

#[test]
fn recorded_takes_linked_microphones_all_or_none_and_precise_targets() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let mut ids = vec![];
    for name in ["Room", "Close"] {
        let t = h.project.add_track(name).unwrap();
        h.project.track_mut(t).unwrap().edit_group = 1;
        let c = h
            .project
            .add_audio_clip(t, name, "source.wav", 100, 960)
            .unwrap();
        h.project.audio_clip_mut(t, c).unwrap().takes = [0., 1.]
            .into_iter()
            .enumerate()
            .map(|(i, offset_secs)| AudioTake {
                name: format!("Take {}", i + 1),
                file_path: "source.wav".into(),
                offset_secs,
            })
            .collect();
        ids.push((t, c));
    }
    let [(a, x), (b, y)] = ids[..] else {
        unreachable!()
    };
    let args =
        json!({"track_id":a,"clip_id":x,"kind":"audio","take":2,"start_tick":340,"end_tick":820});
    let initial = h.project.clone();
    let plan = select(&mut h, args.clone());
    assert_eq!(h.project, initial);
    let changes = apply(&mut h, &plan);
    assert_eq!(
        changes["results"][0]["result"]["affected"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    for t in [a, b] {
        let comps = h
            .project
            .track(t)
            .unwrap()
            .audio_clips
            .iter()
            .map(|c| (c.start_tick, c.end_tick(), c.active_take))
            .collect::<Vec<_>>();
        assert_eq!(comps, [(100, 340, 0), (340, 820, 1), (820, 1060, 0)]);
    }
    call(&mut h, "undo", json!({})).unwrap();
    assert_eq!(h.project, initial);
    // Both original clips match, but the planned middle duplicates another
    // clip's bounds on only one microphone. A trial must not split either.
    let stacked = h
        .project
        .add_audio_clip(b, "Unrelated edit", "overlap.wav", 340, 480)
        .unwrap();
    let before = h.project.clone();
    assert!(
        call(&mut h, "choose_clip_take", args.clone())
            .unwrap_err()
            .contains("ambiguous")
    );
    assert_eq!(h.project, before);
    h.project
        .track_mut(b)
        .unwrap()
        .audio_clips
        .retain(|clip| clip.id != stacked);
    assert!(h.project.set_audio_clip_take(b, y, 1));
    let before = h.project.clone();
    assert!(
        call(&mut h, "choose_clip_take", args.clone())
            .unwrap_err()
            .contains("different active takes")
    );
    assert_eq!(h.project, before);
    assert!(h.project.set_audio_clip_take(b, y, 0));
    h.project.audio_clip_mut(b, y).unwrap().takes.pop();
    let before = h.project.clone();
    assert!(call(&mut h, "choose_clip_take", args.clone()).is_err());
    assert_eq!(h.project, before);
    let batch = json!({"actions":[{"tool":"choose_clip_take","args":args}]});
    assert!(
        call(&mut h, "batch", batch)
            .unwrap_err()
            .contains("dry_run")
    );
}

#[test]
fn recorded_takes_invalid_inputs_stale_state_and_already_active_are_non_destructive() {
    let (mut h, t, c) = fixture();
    let args = json!({"track_id":t,"clip_id":c,"kind":"midi","take":2});
    let initial = h.project.clone();
    for wrong in [
        json!({"track_id":99999}),
        json!({"kind":"audio"}),
        json!({"take":0}),
        json!({"take":3}),
        json!({"start_tick":50}),
        json!({"start_tick":51,"end_tick":50}),
        json!({"start_tick":0,"end_tick":1921}),
        json!({"start_tick":null}),
        json!({"strat_tick":50}),
    ] {
        let mut bad = args.clone();
        bad.as_object_mut()
            .unwrap()
            .extend(wrong.as_object().unwrap().clone());
        assert!(call(&mut h, "choose_clip_take", bad).is_err(), "{wrong}");
        assert_eq!(h.project, initial);
    }
    let mut no_op = args.clone();
    no_op["take"] = json!(1);
    no_op["start_tick"] = json!(100);
    no_op["end_tick"] = json!(200);
    let same = select(&mut h, no_op);
    assert_eq!(same["results"][0]["result"]["changed"], false);
    apply(&mut h, &same);
    assert_eq!(h.edits.undo_len(), 0);
    assert_eq!(h.project, initial);
    let proposal = select(&mut h, args);
    // A user's subsequent desktop change is not overridden by stale approval.
    h.project.clip_mut(t, c).unwrap().name = "Edited meanwhile".into();
    let before = h.project.clone();
    assert!(
        call(
            &mut h,
            "apply_preview",
            json!({"preview_id":proposal["preview_id"]})
        )
        .is_err()
    );
    assert_eq!(h.project, before);
}
