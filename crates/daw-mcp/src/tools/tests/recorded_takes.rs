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
fn standalone_take_respects_the_same_four_slot_limit() {
    let (mut h, t, c) = fixture();
    let args = json!({"kind":"midi","track_id":t,"clip_id":c,"take":2});
    for _ in 0..4 {
        select(&mut h, args.clone());
    }
    let before = call(&mut h, "get_preview_status", json!({})).unwrap();
    let err = call(&mut h, "choose_clip_take", args).unwrap_err();
    assert!(err.contains("preview_capacity"));
    assert_eq!(
        before,
        call(&mut h, "get_preview_status", json!({})).unwrap()
    );
    assert_eq!(h.edits.undo_len(), 0);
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
            recording_gaps: Vec::new(),
            recording_errors: 0,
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
                recording_gaps: Vec::new(),
                recording_errors: 0,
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
    assert_eq!(same["staged"], false);
    assert!(same["preview_id"].is_null());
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

#[test]
fn phrase_comp_preserves_and_restores_performers_pitch_bend() {
    use daw_core::{MidiControlKind::PitchBend, MidiControlPoint};
    let (mut h, t, c) = fixture();
    let id0 = h.project.allocate_id();
    let id1 = h.project.allocate_id();
    let id2 = h.project.allocate_id();
    let point = |id, tick, value| MidiControlPoint {
        id,
        tick,
        kind: PitchBend,
        value,
        channel: Some(2),
    };
    let clip = h.project.clip_mut(t, c).unwrap();
    for n in &mut clip.notes {
        n.channel = Some(2)
    }
    for take in &mut clip.takes {
        for n in &mut take.notes {
            n.channel = Some(2)
        }
    }
    clip.control_events = vec![point(id0, 0, 512)];
    clip.takes[0].control_events = clip.control_events.clone();
    clip.takes[1].control_events = vec![point(id1, 100, 3072), point(id2, 830, -2048)];
    h.project.normalize_derived_state();
    let sel =
        json!({"kind":"midi","track_id":t,"clip_id":c,"take":2,"start_tick":480,"end_tick":1440});
    let initial = h.project.to_json_pretty().unwrap();
    let p = select(&mut h, sel);
    assert_eq!(h.project.to_json_pretty().unwrap(), initial);
    apply(&mut h, &p);
    h.project = Project::from_json(&h.project.to_json_pretty().unwrap()).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("comped.mid");
    daw_core::midi::export_project_to_midi_file(&h.project, &path).unwrap();
    let bytes = std::fs::read(path).unwrap();
    let smf = midly::Smf::parse(&bytes).unwrap();
    let events = smf
        .tracks
        .iter()
        .flat_map(|track| {
            let mut at = 0u64;
            track.iter().filter_map(move |e| {
                at += u64::from(e.delta.as_int());
                if let midly::TrackEventKind::Midi {
                    channel,
                    message: midly::MidiMessage::PitchBend { bend },
                } = e.kind
                {
                    (channel.as_int() == 2).then_some((at, bend.as_int()))
                } else {
                    None
                }
            })
        })
        .collect::<Vec<_>>();
    let now = |t| {
        events
            .iter()
            .rfind(|(at, _)| *at <= t)
            .map(|(_, v)| *v)
            .unwrap_or(0)
    };
    let readings = [120, 600, 1080, 1560].map(now);
    assert_eq!(
        readings,
        [512, 3072, -2048, 512],
        "chosen take occupies [480,1440), so both boundary states must match the original performances"
    );
}

#[test]
fn comp_exact_and_default_controls() {
    use daw_core::{MidiControlKind::PitchBend, MidiControlPoint};
    let mut observed = Vec::new();
    for case in ["no_prior", "exact"] {
        let (mut h, t, c) = fixture();
        let mut pt = |tick, value| MidiControlPoint {
            id: h.project.allocate_id(),
            tick,
            kind: PitchBend,
            value,
            channel: Some(2),
        };
        let take1 = if case == "no_prior" {
            vec![]
        } else {
            vec![pt(0, 512), pt(1440, 1300)]
        };
        let take2 = if case == "no_prior" {
            vec![pt(480, 1742)]
        } else {
            vec![pt(50, 740), pt(480, -1460)]
        };
        let clip = h.project.clip_mut(t, c).unwrap();
        for n in &mut clip.notes {
            n.channel = Some(2)
        }
        for take in &mut clip.takes {
            for n in &mut take.notes {
                n.channel = Some(2)
            }
        }
        clip.control_events = take1.clone();
        clip.takes[0].control_events = take1;
        clip.takes[1].control_events = take2;
        h.project.normalize_derived_state();
        let p = select(
            &mut h,
            json!({"kind":"midi","track_id":t,"clip_id":c,"take":2,"start_tick":480,"end_tick":1440}),
        );
        apply(&mut h, &p);
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("bounds.mid");
        daw_core::midi::export_project_to_midi_file(&h.project, &path).unwrap();
        let bytes = std::fs::read(path).unwrap();
        let smf = midly::Smf::parse(&bytes).unwrap();
        let mut bends = Vec::new();
        for tr in smf.tracks {
            let mut tick = 0;
            for event in tr {
                tick += u64::from(event.delta.as_int());
                if let midly::TrackEventKind::Midi {
                    channel,
                    message: midly::MidiMessage::PitchBend { bend },
                } = event.kind
                    && channel.as_int() == 2
                {
                    bends.push((tick, bend.as_int()));
                }
            }
        }
        observed.push(bends);
    }
    assert_eq!(
        observed[1],
        vec![(0, 512), (480, -1460), (1440, 1300)],
        "already-authored exact boundary values must be kept, not doubled"
    );
    assert_eq!(
        observed[0],
        vec![(480, 1742), (1440, 0)],
        "the underlying song had no pitch bend, so a lifted middle cannot detune the original outro"
    );
}

#[test]
fn fixed_length_note_write_refuses_a_wholly_inaudible_note_atomically() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let t = h.project.add_track("Bass").unwrap();
    let c = h.project.add_clip(t, "One bar", 0, 3840).unwrap();
    let args = json!({"track":t,"clip_id":c,"auto_extend":false,"notes":[{"start":{"ticks":0},"pitch":60},{"start":{"ticks":3840},"pitch":48}]});
    let original = h.project.clone();
    let error = call(&mut h, "write_midi_notes", args).unwrap_err();
    assert!(error.contains("auto_extend"), "{error}");
    assert_eq!(h.project, original);
    assert_eq!(h.edits.undo_len(), 0);
}

#[test]
fn punch_returns_to_expression_inherited_from_an_earlier_clip() {
    use daw_core::{MidiControlKind, MidiControlPoint};
    let (mut h, t, c) = fixture();
    assert!(h.project.move_clip(t, c, 3840));
    let before = h.project.add_clip(t, "Intro", 0, 1920).unwrap();
    h.project
        .add_control_point_with_channel(
            t,
            before,
            MidiControlKind::ControlChange(11),
            0,
            40,
            Some(2),
        )
        .unwrap();
    let id = h.project.allocate_id();
    let clip = h.project.clip_mut(t, c).unwrap();
    clip.takes[1].control_events.push(MidiControlPoint {
        id,
        kind: MidiControlKind::ControlChange(11),
        tick: 90,
        value: 89,
        channel: Some(2),
    });
    let proposal = select(
        &mut h,
        json!({"kind":"midi","track_id":t,"clip_id":c,"take":2,"start_tick":4320,"end_tick":5280}),
    );
    apply(&mut h, &proposal);
    let real: Vec<_> = h
        .project
        .track(t)
        .unwrap()
        .clips
        .iter()
        .flat_map(|c| {
            c.control_events.iter().filter_map(move |p| {
                (p.kind == MidiControlKind::ControlChange(11))
                    .then_some((c.start_tick + p.tick, p.value))
            })
        })
        .collect();
    assert!(real.contains(&(4320, 89)), "{real:?}");
    assert!(
        real.contains(&(5280, 40)),
        "restore the intro's expression, not a reset: {real:?}"
    );
}

#[test]
fn audio_take_readback_exposes_file_diagnostics_and_active_timeline_gaps() {
    let mut h = TestHost::default();
    h.project.transport.bpm = 120.0;
    let t = h.project.tracks[0].id;
    let id = h
        .project
        .add_audio_clip(t, "Take", "passes.wav", 0, 3840)
        .unwrap();
    let c = h.project.audio_clip_mut(t, id).unwrap();
    c.recording_gaps = vec![(0.32, 0.47), (2.65, 2.88)];
    c.recording_errors = 2;
    c.takes = vec![
        AudioTake {
            name: "Pass 1".into(),
            file_path: "passes.wav".into(),
            offset_secs: 0.,
            recording_gaps: c.recording_gaps.clone(),
            recording_errors: 2,
        },
        AudioTake {
            name: "Pass 2".into(),
            file_path: "passes.wav".into(),
            offset_secs: 2.,
            recording_gaps: c.recording_gaps.clone(),
            recording_errors: 2,
        },
    ];
    let before = h.project.clone();
    let list = call(
        &mut h,
        "list_clip_takes",
        json!({"kind":"audio","track_id":t,"clip_id":id}),
    )
    .unwrap();
    assert_eq!(list["takes"][1]["recording_errors"], 2);
    assert_eq!(list["takes"][1]["source_recording_gap_count"], 2);
    assert_eq!(
        list["takes"][1]["source_recording_gaps_secs"],
        json!([[0.32, 0.47], [2.65, 2.88]])
    );
    let detail = call(
        &mut h,
        "get_audio_clip_detail",
        json!({"track_id":t,"clip_id":id}),
    )
    .unwrap();
    assert_eq!(detail["recording_errors"], 2);
    assert_eq!(detail["recording_gap_ticks"], json!([[615, 903]]));
    assert_eq!(detail["recording_gap_ticks_more"], false);
    assert_eq!(h.project, before);
    assert_eq!(h.edits.undo_len(), 0);
}

#[test]
fn recording_diagnostic_readback_is_bounded_and_flags_omitted_ranges() {
    let mut h = TestHost::default();
    h.project.transport.bpm = 120.0;
    let t = h.project.tracks[0].id;
    let id = h
        .project
        .add_audio_clip(t, "Many gaps", "passes.wav", 0, 3840)
        .unwrap();
    let c = h.project.audio_clip_mut(t, id).unwrap();
    c.recording_gaps = (0..80)
        .map(|i| {
            let s = i as f64 * 0.02;
            (s, s + 0.01)
        })
        .collect();
    c.takes = vec![AudioTake {
        name: "Pass".into(),
        file_path: "passes.wav".into(),
        offset_secs: 0.,
        recording_gaps: vec![],
        recording_errors: 0,
    }];
    let list = call(
        &mut h,
        "list_clip_takes",
        json!({"kind":"audio","track_id":t,"clip_id":id}),
    )
    .unwrap();
    assert_eq!(list["takes"][0]["source_recording_gap_count"], 80);
    assert_eq!(
        list["takes"][0]["source_recording_gaps_secs"]
            .as_array()
            .unwrap()
            .len(),
        16
    );
    assert_eq!(list["takes"][0]["source_recording_gaps_more"], true);
    let detail = call(
        &mut h,
        "get_audio_clip_detail",
        json!({"track_id":t,"clip_id":id}),
    )
    .unwrap();
    assert_eq!(detail["visible_recording_gap_count"], 80);
    assert_eq!(detail["recording_gap_ticks"].as_array().unwrap().len(), 64);
    assert_eq!(detail["recording_gap_ticks_more"], true);
    assert_eq!(detail["visible_recording_gap_count_capped"], false);
}

/// A swipe must use the same physical source offset as selecting the whole
/// alternate and then hearing that time range. Include later loop iterations.
#[test]
fn repitched_audio_comp_and_later_take_switch_keep_the_same_source_cursor() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("changing-pitch.wav");
    let samples: Vec<f32> = (0..8 * 48000)
        .map(|n| {
            let t = f64::from(n) / 48000.;
            (0.33 * (std::f64::consts::TAU * (97. * t + 15.5 * t * t)).sin()) as f32
        })
        .collect();
    write_test_stereo_wav(&src, 48000, &samples, &samples);
    for (pitch, follow, looped) in [
        (12, false, false),
        (-12, true, true),
        (0, false, false),
        (0, true, true),
    ] {
        let mut h = TestHost::default();
        h.project.tracks.clear();
        h.project.transport.bpm = 120.;
        let t = h.project.add_track("Printed phrase").unwrap();
        let c = h
            .project
            .add_audio_clip(
                t,
                "Takes",
                src.to_string_lossy(),
                0,
                if looped { 7680 } else { 5760 },
            )
            .unwrap();
        let clip = h.project.audio_clip_mut(t, c).unwrap();
        clip.stretch_mode = daw_core::StretchMode::Repitch;
        clip.pitch_semitones = pitch;
        clip.offset_secs = 0.25;
        clip.follow_tempo = follow;
        clip.looped = looped;
        clip.loop_length_ticks = looped.then_some(3840);
        clip.source_window_secs = follow.then_some(3.0);
        clip.takes = [0.25, 1.25]
            .into_iter()
            .enumerate()
            .map(|(i, offset_secs)| AudioTake {
                recording_gaps: vec![],
                recording_errors: 0,
                name: format!("Pass {}", i + 1),
                file_path: src.to_string_lossy().into_owned(),
                offset_secs,
            })
            .collect();
        h.project.normalize_derived_state();
        let bounce = |h: &mut TestHost, label: &str| {
            let path = tmp.path().join(format!("{pitch}-{follow}-{label}.wav"));
            call(h,"bounce_and_analyze",json!({"range":"song","format":"float32","tail_secs":0.,"sample_rate":48000,"output_path":path,"analyze_tracks":false})).unwrap();
            let audio = daw_engine::decode_audio_file(&path).unwrap();
            audio.left_slice().to_vec()
        };
        let origin = h.project.clone();
        let first = bounce(&mut h, "active");
        let whole = select(
            &mut h,
            json!({"track_id":t,"clip_id":c,"kind":"audio","take":2}),
        );
        apply(&mut h, &whole);
        let second = bounce(&mut h, "alternate");
        call(&mut h, "undo", json!({})).unwrap();
        assert_eq!(h.project, origin);
        let (x, y) = if looped { (4800, 6720) } else { (1920, 3840) };
        let plan = select(
            &mut h,
            json!({"track_id":t,"clip_id":c,"kind":"audio","take":2,"start_tick":x,"end_tick":y}),
        );
        assert_eq!(h.project, origin);
        apply(&mut h, &plan);
        let a = x as usize * 25;
        let b = y as usize * 25;
        let comped = bounce(&mut h, "comp");
        let compare = |from, to, got: &[f32], want: &[f32]| {
            let max = got[from..to]
                .iter()
                .zip(&want[from..to])
                .map(|(x, y)| (x - y).abs())
                .fold(0., f32::max);
            assert!(
                max < 2e-5,
                "pitch={pitch}, follow={follow}, looped={looped}, {from}..{to}, peak error={max}"
            );
        };
        compare(1000, a - 1000, &comped, &first);
        compare(a + 1000, b - 1000, &comped, &second);
        compare(b + 1000, first.len() - 1000, &comped, &first);
        let approved = h.project.clone();
        call(&mut h, "undo", json!({})).unwrap();
        assert_eq!(h.project, origin);
        call(&mut h, "redo", json!({})).unwrap();
        assert_eq!(h.project, approved);
        h.project = Project::from_json(&h.project.to_json_pretty().unwrap()).unwrap();
        assert_eq!(bounce(&mut h, "reopen"), comped);
        let tail = h
            .project
            .track(t)
            .unwrap()
            .audio_clips
            .iter()
            .find(|c| c.start_tick == y)
            .unwrap()
            .id;
        let tail_plan = select(
            &mut h,
            json!({"track_id":t,"clip_id":tail,"kind":"audio","take":2}),
        );
        apply(&mut h, &tail_plan);
        let selected = bounce(&mut h, "tail");
        compare(b + 1000, first.len() - 1000, &selected, &second);
        call(&mut h, "undo", json!({})).unwrap();
        assert_eq!(h.project, approved);
    }
}

#[test]
fn repitched_recording_diagnostics_report_the_played_source_window() {
    let mut h = TestHost::default();
    h.project.transport.bpm = 120.0;
    h.project.tempo_points.clear();
    let t = h.project.tracks[0].id;
    let id = h
        .project
        .add_audio_clip(t, "Repitched", "recording.wav", 0, 7680)
        .unwrap();
    let c = h.project.audio_clip_mut(t, id).unwrap();
    c.pitch_semitones = 12;
    c.stretch_mode = daw_core::model::StretchMode::Repitch;
    c.source_window_secs = Some(4.0);
    c.recording_gaps = vec![(2.0, 2.5), (5.2, 5.4)];
    c.recording_errors = 2;
    let before = h.project.clone();
    let d = call(
        &mut h,
        "get_audio_clip_detail",
        json!({"track_id":t,"clip_id":id}),
    )
    .unwrap();
    assert_eq!(
        d["recording_gap_ticks"],
        json!([[1920, 2400], [4992, 5184]])
    );
    assert_eq!(d["source_recording_gap_count"], 2);
    assert_eq!(h.project, before);
    assert_eq!(h.edits.undo_len(), 0);
}
