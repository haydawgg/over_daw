// Public JSON-RPC entry and real disk SMF export/import. No MIDI device is required.
use super::recorded_takes::call;
use super::*;
use daw_core::{AudioTake, MidiControlKind as K, MidiTake};

fn bare() -> TestHost {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    h
}
fn apply(h: &mut TestHost, p: &Value) -> Value {
    call(h, "apply_preview", json!({"preview_id":p["preview_id"]})).unwrap()
}
fn text(h: &TestHost) -> String {
    h.project.to_json_pretty().unwrap()
}
fn reload(h: &mut TestHost) {
    h.project = Project::from_json(&text(h)).unwrap();
}
fn add(lane: Value, ch: Value, tick: u64, v: i16) -> Value {
    json!({"op":"add","tick":tick,"lane":lane,"channel":ch,"value":v})
}
fn bend(ch: u8, tick: u64, v: i16) -> Value {
    add(json!("pitch_bend"), json!(ch), tick, v)
}
fn request(t: u64, c: u64, edits: Vec<Value>) -> Value {
    json!({"track_id":t,"clip_id":c,"edits":edits})
}

#[test]
fn exact_id_bank_edit_preserves_ordered_companion_commands() {
    let mut h = bare();
    let t = h.project.add_track("Keys").unwrap();
    let c = h.project.add_clip(t, "Setup", 0, 3840).unwrap();
    h.project
        .add_control_point(t, c, K::ControlChange(0), 0, 0)
        .unwrap();
    h.project
        .add_control_point(t, c, K::ProgramChange, 0, 0)
        .unwrap();
    let id = h.project.allocate_id();
    h.project
        .clip_mut(t, c)
        .unwrap()
        .control_events
        .push(daw_core::MidiControlPoint {
            id,
            kind: K::ControlChange(0),
            tick: 0,
            value: 1,
            channel: None,
        });
    let before = text(&h);
    let preview = call(
        &mut h,
        "edit_midi_expression",
        request(t, c, vec![json!({"op":"update","point_id":id,"value":2})]),
    )
    .unwrap();
    assert_eq!(text(&h), before);
    apply(&mut h, &preview);
    assert_eq!(
        h.project
            .clip(t, c)
            .unwrap()
            .control_events
            .iter()
            .map(|p| (p.kind, p.value))
            .collect::<Vec<_>>(),
        [
            (K::ControlChange(0), 0),
            (K::ProgramChange, 0),
            (K::ControlChange(0), 2)
        ]
    );
    call(&mut h, "undo", json!({})).unwrap();
    assert_eq!(text(&h), before);
}

#[test]
fn expression_round_trip_has_two_independent_channels_and_the_exact_midi_in_file_order() {
    let mut h = bare();
    let t = h.project.add_track("Viola").unwrap();
    let c = h.project.add_clip(t, "Bowed phrase", 480, 960).unwrap();
    let other = h.project.add_track("Untouched").unwrap();
    let other_c = h.project.add_clip(other, "Guide", 0, 1920).unwrap();
    let seed = h
        .project
        .add_control_point_with_channel(t, c, K::PitchBend, 110, 100, Some(1))
        .unwrap();
    let remove = h
        .project
        .add_control_point_with_channel(t, c, K::ControlChange(1), 90, 10, Some(1))
        .unwrap();
    h.project
        .add_control_point_with_channel(other, other_c, K::PitchBend, 119, -11, Some(1))
        .unwrap();
    let alternate = h.project.allocate_id();
    h.project.clip_mut(t, c).unwrap().takes = vec![
        MidiTake::default(),
        MidiTake {
            name: "Dry".into(),
            notes: vec![],
            control_events: vec![daw_core::MidiControlPoint {
                id: alternate,
                kind: K::PitchBend,
                tick: 100,
                value: 49,
                channel: Some(2),
            }],
        },
    ];
    let before = text(&h);
    let other_before = h.project.track(other).unwrap().clone();
    let args = request(
        t,
        c,
        vec![
            add(json!({"cc":64}), json!(2), 40, 127),
            add(json!({"cc":64}), json!(7), 40, 23),
            bend(7, 110, -8192),
            json!({"op":"update","point_id":seed,"value":8191}),
            json!({"op":"remove","point_id":remove}),
            add(json!("channel_pressure"), json!(7), 130, 85),
            add(json!({"poly_pressure":64}), json!(7), 140, 39),
            add(json!("program_change"), json!(7), 150, 100),
            add(json!({"cc":64}), json!(2), 720, 0),
        ],
    );
    let plan = call(&mut h, "edit_midi_expression", args).unwrap();
    assert_eq!(text(&h), before);
    assert!(plan["changes"].to_string().contains("MIDI expression"));
    let points = &plan["results"][0]["result"]["points"];
    assert_eq!(points[3]["before"]["value"], 100);
    assert_eq!(points[3]["after"]["value"], 8191);
    assert!(points[4]["after"].is_null());
    apply(&mut h, &plan);
    assert_eq!(h.edits.undo_len(), 1);
    assert_eq!(h.project.track(other).unwrap(), &other_before);
    let page = call(
        &mut h,
        "list_midi_expression",
        json!({"track_id":t,"clip_id":c,"limit":2}),
    )
    .unwrap();
    assert_eq!(page["next_offset"], 2);
    assert_eq!(page["points"][0]["channel"], 2);
    assert_eq!(page["points"][1]["channel"], 7);
    let last = call(
        &mut h,
        "list_midi_expression",
        json!({"track_id":t,"clip_id":c,"offset":7,"limit":2}),
    )
    .unwrap();
    assert_eq!(last["points"].as_array().unwrap().len(), 1);
    assert!(last["next_offset"].is_null());
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("strings.mid");
    let export = |p: &Project| {
        daw_core::export_project_to_midi_file(p, &path).unwrap();
        use midly::{MetaMessage, MidiMessage as M, Smf, TrackEventKind as E};
        let bytes = std::fs::read(&path).unwrap();
        let smf = Smf::parse(&bytes).unwrap();
        let track = smf
            .tracks
            .iter()
            .find(|t| {
                t.iter()
                    .any(|e| matches!(e.kind, E::Meta(MetaMessage::TrackName(b"Viola"))))
            })
            .unwrap();
        let mut tick = 0u64;
        track
            .iter()
            .filter_map(|e| {
                tick += u64::from(e.delta.as_int());
                let E::Midi { channel, message } = e.kind else {
                    return None;
                };
                let (kind, value) = match message {
                    M::Controller { controller, value } => (
                        K::ControlChange(controller.as_int()),
                        i16::from(value.as_int()),
                    ),
                    M::PitchBend { bend } => (K::PitchBend, bend.as_int()),
                    M::ChannelAftertouch { vel } => (K::ChannelPressure, i16::from(vel.as_int())),
                    M::Aftertouch { key, vel } => {
                        (K::PolyPressure(key.as_int()), i16::from(vel.as_int()))
                    }
                    M::ProgramChange { program } => (K::ProgramChange, i16::from(program.as_int())),
                    _ => return None,
                };
                Some((tick, channel.as_int() + 1, kind, value))
            })
            .collect::<Vec<_>>()
    };
    let want = vec![
        (520, 2, K::ControlChange(64), 127),
        (520, 7, K::ControlChange(64), 23),
        (590, 2, K::PitchBend, 8191),
        (590, 7, K::PitchBend, -8192),
        (610, 7, K::ChannelPressure, 85),
        (620, 7, K::PolyPressure(64), 39),
        (630, 7, K::ProgramChange, 100),
        (1200, 2, K::ControlChange(64), 0),
    ];
    assert_eq!(export(&h.project), want);
    let saved = text(&h);
    reload(&mut h);
    assert_eq!(export(&h.project), want);
    assert_eq!(
        h.project.clip(t, c).unwrap().takes[1].control_events[0].id,
        alternate
    );
    call(&mut h, "undo", json!({})).unwrap();
    assert_eq!(text(&h), before);
    call(&mut h, "redo", json!({})).unwrap();
    assert_eq!(text(&h), saved);
    assert_eq!(export(&h.project), want);
}
#[test]
fn expression_rejects_wrong_clip_collisions_range_and_surprise_repeats_atomically() {
    let mut h = bare();
    let t = h.project.add_track("A").unwrap();
    let c = h.project.add_clip(t, "Loop", 0, 400).unwrap();
    let id = h
        .project
        .add_control_point_with_channel(t, c, K::PitchBend, 10, 1, Some(1))
        .unwrap();
    h.project.set_clip_looped(t, c, true);
    h.project.resize_clip(t, c, 800);
    let initial = text(&h);
    let q = request(t, c, vec![bend(2, 11, 9)]);
    assert!(
        call(&mut h, "edit_midi_expression", q.clone())
            .unwrap_err()
            .contains("edit_all_repeats")
    );
    let other = h.project.add_track("B").unwrap();
    let b = h.project.add_clip(other, "Diff", 0, 500).unwrap();
    let foreign = h
        .project
        .add_control_point(other, b, K::ChannelPressure, 14, 15)
        .unwrap();
    let initial2 = text(&h);
    for bad in [
        bend(2, 10, 9),
        add(json!("pitch_bend"), json!("track"), 10, 4),
        bend(2, 400, 1),
        bend(17, 4, 34),
        bend(0, 4, 34),
        bend(2, 4, 8192),
        add(json!({"cc":120}), json!(2), 8, 1),
        add(json!({"cc":64}), json!(2), 8, -1),
        add(json!({"poly_pressure":128}), json!(2), 8, 12),
        json!({"op":"update","point_id":id}),
        json!({"op":"remove","point_id":foreign}),
    ] {
        let mut args = request(t, c, vec![bend(3, 22, 4), bad.clone()]);
        args["edit_all_repeats"] = json!(true);
        assert!(call(&mut h, "edit_midi_expression", args).is_err(), "{bad}");
        assert_eq!(text(&h), initial2);
        assert_eq!(h.edits.undo_len(), 0);
    }
    assert_ne!(initial, initial2);
    let mut good = q;
    good["edit_all_repeats"] = json!(true);
    assert!(
        call(
            &mut h,
            "batch",
            json!({"actions":[{"tool":"edit_midi_expression","args":good}]})
        )
        .is_err()
    );
    let p = call(&mut h, "edit_midi_expression", good).unwrap();
    assert_eq!(p["results"][0]["result"]["affected_all_repeats"], true);
    call(&mut h, "set_track_mix", json!({"track":other,"pan":0.25})).unwrap();
    assert!(
        call(
            &mut h,
            "apply_preview",
            json!({"preview_id":p["preview_id"]})
        )
        .is_err()
    );
    assert_eq!(h.project.clip(t, c).unwrap().control_events.len(), 1);
}

fn placement(kind: &str, op: &str, at: u64, members: &[(u64, u64, u64)]) -> Value {
    json!({"kind":kind,"operation":op,"start_tick":at,"automation":"leave_on_tracks",
        "members":members.iter().map(|(t,c,d)|json!({"track_id":t,"clip_id":c,"to_track_id":d})).collect::<Vec<_>>()})
}
#[test]
fn placement_moves_a_complete_two_mic_take_to_new_tracks_and_preserves_the_mix() {
    let mut h = bare();
    let mut routes = Vec::new();
    let tmp = tempfile::tempdir().unwrap();
    for (n, name) in ["Close", "Room"].into_iter().enumerate() {
        let t = h.project.add_track(name).unwrap();
        let dest = h.project.add_track(format!("{name} dub")).unwrap();
        h.project.track_mut(t).unwrap().edit_group = 1;
        h.project.track_mut(dest).unwrap().edit_group = 2;
        let src = tmp.path().join(format!("mic{n}.wav"));
        let frequency = [220., 660.][n];
        let samples = (0..48_000)
            .map(|i| 0.25 * (i as f32 * std::f32::consts::TAU * frequency / 48_000.).sin())
            .collect::<Vec<_>>();
        write_test_stereo_wav(&src, 48_000, &samples, &samples);
        let file = src.to_string_lossy().into_owned();
        let c = h
            .project
            .add_audio_clip(t, "Verse", &file, 480, 900)
            .unwrap();
        let audio = h.project.audio_clip_mut(t, c).unwrap();
        audio.offset_secs = 0.25;
        audio.active_take = 1;
        audio.takes = [0.0, 0.25]
            .into_iter()
            .map(|offset_secs| AudioTake {
                recording_gaps: Vec::new(),
                recording_errors: 0,
                name: format!("take {offset_secs}"),
                file_path: file.clone(),
                offset_secs,
            })
            .collect();
        h.project
            .track_mut(t)
            .unwrap()
            .volume_automation
            .insert_point(700, 0.6);
        h.project.track_mut(t).unwrap().volume_automation.enabled = true;
        h.project
            .track_mut(dest)
            .unwrap()
            .pan_automation
            .insert_point(2200, 0.3);
        h.project.track_mut(dest).unwrap().pan_automation.enabled = true;
        routes.push((t, c, dest));
    }
    let (t, c, _) = routes[0];
    let before = text(&h);
    let scope = call(
        &mut h,
        "get_clip_edit_scope",
        json!({"kind":"audio","track_id":t,"clip_id":c}),
    )
    .unwrap();
    assert_eq!(scope["members"].as_array().unwrap().len(), 2);
    for fail in [
        placement("audio", "move", 1920, &routes[..1]),
        placement(
            "audio",
            "move",
            1920,
            &[(t, c, routes[0].2), (routes[1].0, routes[1].1, routes[0].2)],
        ),
    ] {
        assert!(call(&mut h, "place_arrangement_clips", fail).is_err());
        assert_eq!(text(&h), before);
    }
    let args = placement("audio", "move", 1920, &routes);
    let p = call(&mut h, "place_arrangement_clips", args.clone()).unwrap();
    assert_eq!(text(&h), before);
    let rows = p["results"][0]["result"]["affected"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row["source_mix"]["volume_automated"], true);
        assert_eq!(row["destination_mix"]["pan_automated"], true);
    }
    apply(&mut h, &p);
    assert_eq!(h.edits.undo_len(), 1);
    reload(&mut h);
    for &(s, id, to) in &routes {
        assert!(h.project.audio_clip(s, id).is_none());
        let c = h.project.audio_clip(to, id).unwrap();
        assert_eq!(
            (c.start_tick, c.length_ticks, c.active_take),
            (1920, 900, 1)
        );
        assert_eq!(c.offset_secs, 0.25);
        assert_eq!(c.takes.len(), 2);
        assert_eq!(h.project.linked_audio_members(to, id).unwrap().len(), 2);
        assert_eq!(
            h.project.track(s).unwrap().volume_automation.points[0].tick,
            700
        );
        assert_eq!(
            h.project.track(to).unwrap().pan_automation.points[0].tick,
            2200
        );
    }
    // A real 48 kHz bounce of the reopened song: both microphones enter at
    // the new time. A topology-only test would miss a silent or swapped source.
    let wav = tmp.path().join("moved-pair.wav");
    let report = call(
        &mut h,
        "bounce_and_analyze",
        json!({"range":"song","format":"float32","tail_secs":0.0,"sample_rate":48000,
        "output_path":wav,"analyze_tracks":false}),
    )
    .unwrap();
    assert_ne!(report["partial"], true);
    let out = daw_engine::decode_audio_file(&wav).unwrap();
    let meter = h.project.tempo_map();
    let old_frame = meter.tick_to_sample(620, 48000) as usize;
    assert!(
        out.left_slice()[old_frame..old_frame + 2400]
            .iter()
            .all(|v| v.abs() < 0.0001)
    );
    let new_frame = meter.tick_to_sample(2080, 48000) as usize;
    let window = &out.left_slice()[new_frame..new_frame + 2400];
    for f in [220.0, 660.0] {
        let (sin, cos) = window
            .iter()
            .enumerate()
            .fold((0f64, 0f64), |(s, c), (i, &v)| {
                let phase = std::f64::consts::TAU * f * i as f64 / 48000.;
                (
                    s + f64::from(v) * phase.sin(),
                    c + f64::from(v) * phase.cos(),
                )
            });
        assert!(
            2.0 * sin.hypot(cos) / window.len() as f64 > 0.015,
            "missing {f} Hz microphone"
        );
    }
    let after = text(&h);
    call(&mut h, "undo", json!({})).unwrap();
    assert_eq!(text(&h), before);
    call(&mut h, "redo", json!({})).unwrap();
    assert_eq!(text(&h), after);
    let routes_back = routes
        .iter()
        .map(|(s, c, d)| (*d, *c, *s))
        .collect::<Vec<_>>();
    let copy = call(
        &mut h,
        "place_arrangement_clips",
        placement("audio", "copy", 0, &routes_back),
    )
    .unwrap();
    apply(&mut h, &copy);
    for (i, &(d, id, s)) in routes_back.iter().enumerate() {
        let new = copy["results"][0]["result"]["affected"][i]["destination_clip_id"]
            .as_u64()
            .unwrap();
        assert_ne!(id, new);
        assert!(h.project.audio_clip(d, id).is_some());
        assert_eq!(h.project.linked_audio_members(s, new).unwrap().len(), 2);
    }
}
#[test]
fn placement_never_overwrites_occupied_frozen_or_partial_groups_and_midi_copies_have_independent_ids()
 {
    let mut h = bare();
    let t = h.project.add_track("Keys A").unwrap();
    let b = h.project.add_track("Keys B").unwrap();
    let c = h.project.add_clip(t, "Motif", 0, 480).unwrap();
    let nid = h.project.add_note(t, c, 70, 87, 12, 60).unwrap();
    let pid = h
        .project
        .add_control_point_with_channel(t, c, K::PitchBend, 80, -100, Some(4))
        .unwrap();
    let take = MidiTake {
        name: "Source".into(),
        notes: h.project.clip(t, c).unwrap().notes.clone(),
        control_events: h.project.clip(t, c).unwrap().control_events.clone(),
    };
    h.project.clip_mut(t, c).unwrap().takes = vec![take];
    let before = text(&h);
    let args = placement("midi", "copy", 960, &[(t, c, b)]);
    let plan = call(&mut h, "place_arrangement_clips", args.clone()).unwrap();
    let id = plan["results"][0]["result"]["affected"][0]["destination_clip_id"]
        .as_u64()
        .unwrap();
    apply(&mut h, &plan);
    reload(&mut h);
    let new = h.project.clip(b, id).unwrap();
    assert_ne!(id, c);
    assert_ne!(new.notes[0].id, nid);
    assert_ne!(new.control_events[0].id, pid);
    assert_eq!(new.control_events[0].channel, Some(4));
    assert_eq!(new.control_events[0].id, new.takes[0].control_events[0].id);
    let after = text(&h);
    assert!(
        call(&mut h, "place_arrangement_clips", args)
            .unwrap_err()
            .contains("occupied")
    );
    assert_eq!(text(&h), after);
    call(&mut h, "undo", json!({})).unwrap();
    assert_eq!(text(&h), before);
    let a = h
        .project
        .add_audio_clip(t, "scratch", "one.wav", 0, 500)
        .unwrap();
    let block = h.project.audio_clip(t, a).unwrap().clone();
    h.project.track_mut(b).unwrap().frozen = Some(block);
    assert!(
        call(
            &mut h,
            "place_arrangement_clips",
            placement("midi", "move", 1000, &[(t, c, b)])
        )
        .is_err()
    );
    let btrack = h.project.track_mut(b).unwrap();
    btrack.frozen = None;
    btrack.edit_group = 2;
    assert!(
        call(
            &mut h,
            "place_arrangement_clips",
            placement("audio", "move", 1000, &[(t, a, b)])
        )
        .is_err()
    );
    assert!(h.project.audio_clip(t, a).is_some());
    let non_source = h.project.add_return_track("Return").unwrap();
    assert!(
        call(
            &mut h,
            "place_arrangement_clips",
            placement("midi", "move", 1000, &[(t, c, non_source)])
        )
        .is_err()
    );
}

#[test]
fn expression_placement_are_discoverable_as_two_reads_and_two_preview_required_edits() {
    let defs = crate::protocol::tool_definitions();
    let at = |name: &str| defs.iter().find(|d| d["name"] == name).unwrap();
    let names =
        &at("batch")["inputSchema"]["properties"]["actions"]["items"]["properties"]["tool"]["enum"];
    for (name, read) in [
        ("list_midi_expression", true),
        ("get_clip_edit_scope", true),
        ("edit_midi_expression", false),
        ("place_arrangement_clips", false),
    ] {
        let d = at(name);
        assert_eq!(d["inputSchema"]["additionalProperties"], false);
        assert_eq!(d["annotations"]["readOnlyHint"] == true, read);
        assert_ne!(names.as_array().unwrap().iter().any(|v| v == name), read);
    }
}

#[test]
fn interchange_is_clip_scoped_no_clobber_and_one_undo() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("phrase.mid");
    let mut h = TestHost::default();
    let track = h.project.add_track("Keys").unwrap();
    let clip = h.project.add_clip(track, "Export", 3840, 1920).unwrap();
    h.project
        .add_note_with_channel(track, clip, 63, 93, 120, 840, Some(4))
        .unwrap();
    h.project
        .add_control_point_with_channel(
            track,
            clip,
            daw_core::MidiControlKind::PitchBend,
            380,
            -420,
            Some(4),
        )
        .unwrap();
    let args = json!({"track":track,"clip_id":clip,"path":path});
    let stage = call_tool(&mut h, "export_midi_clip", &args).unwrap();
    assert!(!path.exists());
    let mut commit = args.clone();
    commit["export_id"] = stage["export_id"].clone();
    std::fs::write(&path, b"keep").unwrap();
    assert!(call_tool(&mut h, "export_midi_clip", &commit).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"keep");
    std::fs::remove_file(&path).unwrap();
    commit["export_id"] =
        call_tool(&mut h, "export_midi_clip", &args).unwrap()["export_id"].clone();
    call_tool(&mut h, "export_midi_clip", &commit).unwrap();
    let before = h.project.clone();
    let mut import = json!({"track":track,"start":"3.1.1","path":path});
    assert!(call_tool(&mut h, "import_midi_clip", &import).is_err());
    import["source_track"] = json!(1);
    let stage = call_tool(&mut h, "import_midi_clip", &import).unwrap();
    assert_eq!(h.project, before);
    call_tool(
        &mut h,
        "apply_preview",
        &json!({"preview_id":stage["preview_id"]}),
    )
    .unwrap();
    let c = h
        .project
        .clip(track, stage["clip_id"].as_u64().unwrap())
        .unwrap();
    assert_eq!(c.start_tick, 7680);
    let n = c.notes[0];
    assert_eq!(
        (
            n.pitch,
            n.velocity,
            n.channel,
            n.start_tick,
            n.duration_ticks
        ),
        (63, 93, Some(4), 120, 840)
    );
    let point = c.control_events[0];
    assert_eq!(
        (point.value, point.channel, point.tick),
        (-420, Some(4), 380)
    );
    assert!(call_tool(&mut h, "import_midi_clip", &import).is_err());
    h.undo().unwrap();
    assert_eq!(h.project, before);
}

#[test]
fn type_zero_keeps_multiple_channels_and_480_ppq_expression() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("line.mid");
    let events = [
        0, 0x92, 60, 98, 0, 0xb2, 1, 69, 120, 0xe2, 0, 80, 120, 0x95, 67, 90, 0x81, 112, 0x82, 60,
        0, 120, 0x85, 67, 0, 0, 0xff, 47, 0,
    ];
    let mut file = b"MThd\0\0\0\x06\0\0\0\x01\x01\xe0MTrk".to_vec();
    file.extend((events.len() as u32).to_be_bytes());
    file.extend(events);
    std::fs::write(&path, &file).unwrap();
    let mut h = bare();
    let t = h.project.add_track("Destination").unwrap();
    let plan = call(
        &mut h,
        "import_midi_clip",
        json!({"path":path,"track":t,"start":0}),
    )
    .unwrap();
    assert_eq!(plan["source"]["source_ppq"], 480);
    std::fs::remove_file(&path).unwrap();
    apply(&mut h, &plan);
    let clip = &h.project.track(t).unwrap().clips[0];
    let n = clip.notes[1];
    assert_eq!(
        (
            n.pitch,
            n.start_tick,
            n.velocity,
            n.channel,
            n.duration_ticks
        ),
        (67, 480, 90, Some(5), 720)
    );
    assert_eq!(clip.notes[0].channel, Some(2));
    assert_eq!(clip.control_events[1].tick, 240);
    assert_eq!(clip.control_events[1].channel, Some(2));
    assert_eq!(clip.control_events[0].kind, K::ControlChange(1));
}

#[test]
fn guarded_phrase_allows_expression_after_the_final_protected_tick() {
    let mut h = bare();
    let t = h.project.add_track("Leads").unwrap();
    let c = h
        .project
        .add_clip(t, "Single performance", 960, 15360)
        .unwrap();
    for at in [0, 4000, 8400, 12000] {
        h.project.add_note(t, c, 65, 80, at, 500).unwrap();
    }
    // A point before a protected passage can be chased into its first note.
    // In contrast, events at or after the end cannot bend earlier audio.
    let original = h.project.clone();
    let batch = |tick: u64| {
        json!({
            "dry_run":true,"keep_previous":true,"preserve":{"ranges":[[4000,6000],[7500,9000]]},
            "actions":[{"tool":"edit_midi_expression","args":request(t,c,vec![bend(1,tick,3000)])}]
        })
    };
    for local_tick in [0, 5000, 7000, 8039] {
        let failure = call(&mut h, "batch", batch(local_tick)).unwrap_err();
        assert!(failure.contains("protected material"), "{failure}");
    }
    assert_eq!(h.project, original);
    let plan = call(&mut h, "batch", batch(8040)).unwrap();
    assert_eq!(h.project, original);
    apply(&mut h, &plan);
    assert_eq!(h.project.clip(t, c).unwrap().control_events[0].tick, 8040);
}
