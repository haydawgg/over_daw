use super::*;

#[test]
fn a_stale_midi_approval_does_not_consume_the_current_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = TestHost::default();
    let t = &h.project.tracks[0];
    let mut args = json!({"track":t.id,"clip_id":t.clips[0].id,"path":dir.path().join("a.mid")});
    let first = call_tool(&mut h, "export_midi_clip", &args).unwrap()["export_id"].clone();
    let mut current = args.clone();
    current["path"] = json!(dir.path().join("b.mid"));
    let second = call_tool(&mut h, "export_midi_clip", &current).unwrap()["export_id"].clone();
    args["export_id"] = first;
    assert!(call_tool(&mut h, "export_midi_clip", &args).is_err());
    assert!(!dir.path().join("a.mid").exists());
    current["export_id"] = second;
    call_tool(&mut h, "export_midi_clip", &current).unwrap();
    assert!(dir.path().join("b.mid").exists());
}

#[test]
fn clip_export_requires_playable_events_not_hidden_source_data() {
    let dir = tempfile::tempdir().unwrap();
    for (label, length, cycle, first_outside) in [
        ("cropped", 960, None, 960),
        ("hidden-cycle", 2880, Some(480), 480),
        ("partial-first-cycle", 480, Some(1920), 480),
    ] {
        let mut h = TestHost::default();
        let t = h.project.add_track("Dispatch").unwrap();
        let c = h.project.add_clip(t, "Late answer", 480, 3840).unwrap();
        h.project
            .add_note(t, c, 74, 98, first_outside + 36, 100)
            .unwrap();
        h.project
            .add_control_point(
                t,
                c,
                daw_core::MidiControlKind::PitchBend,
                first_outside,
                100,
            )
            .unwrap();
        let clip = h.project.clip_mut(t, c).unwrap();
        clip.length_ticks = length;
        clip.looped = cycle.is_some();
        clip.loop_length_ticks = cycle;

        let path = dir.path().join(format!("{label}.mid"));
        let mut args = json!({"path":path,"track":t,"clip_id":c});
        let before = h.project.clone();
        let error = call_tool(&mut h, "export_midi_clip", &args).unwrap_err();
        assert!(error.contains("no notes or controllers in the playable range"));
        assert_eq!(h.project, before);
        assert!(h.memory.midi_export.is_none());
        assert!(!path.exists());

        // A visible controller with no playable notes is still a useful part.
        h.project
            .add_control_point(t, c, daw_core::MidiControlKind::ControlChange(1), 7, 77)
            .unwrap();
        args["export_id"] =
            call_tool(&mut h, "export_midi_clip", &args).unwrap()["export_id"].clone();
        call_tool(&mut h, "export_midi_clip", &args).unwrap();
        let bytes = std::fs::read(path).unwrap();
        let source = daw_core::midi::clip_sources(&bytes).unwrap();
        assert_eq!(source.parts.len(), 1);
        assert!(source.parts[0].1.notes.is_empty());
        assert!(
            source.parts[0]
                .1
                .control_events
                .iter()
                .all(|p| p.value == 77)
        );
    }
}

#[test]
fn clip_export_keeps_its_channel_in_the_full_arrangement() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("lead.mid");
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let mut selected = None;
    for (name, pitch) in [("Bass", 43), ("Lead", 72)] {
        let t = h.project.add_track(name).unwrap();
        let c = h.project.add_clip(t, "Phrase", 240, 960).unwrap();
        h.project.add_note(t, c, pitch, 100, 10, 240).unwrap();
        h.project
            .add_control_point(t, c, daw_core::MidiControlKind::PitchBend, 10, 384)
            .unwrap();
        selected = Some((t, c));
    }
    let (t, c) = selected.unwrap();
    let full =
        daw_core::midi::clip_sources(&daw_core::export_project_to_midi_bytes(&h.project).unwrap())
            .unwrap();
    let lead = &full.parts[1].1;
    assert_eq!(lead.notes[0].channel, Some(1));
    let mut args = json!({"track":t,"clip_id":c,"path":out});
    args["export_id"] = call_tool(&mut h, "export_midi_clip", &args).unwrap()["export_id"].clone();
    call_tool(&mut h, "export_midi_clip", &args).unwrap();
    let isolated = daw_core::midi::clip_sources(&std::fs::read(&out).unwrap()).unwrap();
    let clip = &isolated.parts[0].1;
    assert_eq!(clip.notes[0].channel, lead.notes[0].channel);
    assert_eq!(
        clip.control_events[0].channel,
        lead.control_events[0].channel
    );
    assert_eq!(clip.notes[0].start_tick, 10);
}

#[test]
fn clip_export_rebases_the_conductor_and_excludes_the_next_clip() {
    use daw_core::{SignaturePoint, TempoPoint, TimeSignature};
    let dir = tempfile::tempdir().unwrap();
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let t = h.project.add_track("Timing").unwrap();
    let start = 2_000;
    let length = 960;
    let c = h.project.add_clip(t, "Meter test", start, length).unwrap();
    h.project
        .add_control_point(t, c, daw_core::MidiControlKind::PitchBend, 123, 384)
        .unwrap();
    let sig = |n| TimeSignature {
        numerator: n,
        denominator: 8,
    };
    let maps = [
        (1800, 75., 3),
        (start, 100., 5),
        (start + 1, 125., 7),
        (start + length - 1, 150., 9),
        (start + length, 200., 11),
        (start + length + 1, 240., 13),
    ];
    for (tick, bpm, n) in maps {
        h.project.tempo_points.push(TempoPoint { tick, bpm });
        h.project.signature_points.push(SignaturePoint {
            tick,
            signature: sig(n),
        });
    }
    for (name, expected_tempo, expected_meter) in [
        ("on-change", 100., sig(5)),
        ("between-changes", 75., sig(3)),
        ("constant", 120., TimeSignature::FOUR_FOUR),
    ] {
        if name == "between-changes" {
            h.project.tempo_points.retain(|p| p.tick != start);
            h.project.signature_points.retain(|p| p.tick != start);
        } else if name == "constant" {
            h.project.tempo_points.clear();
            h.project.signature_points.clear();
            h.project.transport.bpm = expected_tempo;
            h.project.transport.time_signature = expected_meter;
        }
        let path = dir.path().join(format!("{name}.mid"));
        let mut args = json!({"track":t,"clip_id":c,"path":path});
        let preview = call_tool(&mut h, "export_midi_clip", &args).unwrap();
        assert!(!path.exists());
        args["export_id"] = preview["export_id"].clone();
        call_tool(&mut h, "export_midi_clip", &args).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let imported = daw_core::midi::import_midi_bytes(&bytes).unwrap();
        assert_eq!(imported.bpm, Some(expected_tempo));
        assert_eq!(imported.time_signature, Some(expected_meter));
        let expected = if name == "constant" {
            &maps[0..0]
        } else {
            &maps[2..4]
        };
        assert_eq!(
            imported.tempo_points,
            expected
                .iter()
                .map(|&(tick, bpm, _)| TempoPoint {
                    tick: tick - start,
                    bpm
                })
                .collect::<Vec<_>>()
        );
        assert_eq!(
            imported.signature_points,
            expected
                .iter()
                .map(|&(tick, _, n)| SignaturePoint {
                    tick: tick - start,
                    signature: sig(n)
                })
                .collect::<Vec<_>>()
        );
        let part = daw_core::midi::clip_sources(&bytes).unwrap();
        assert_eq!(part.parts[0].1.control_events[0].tick, 123);
    }
}

#[test]
fn repeated_increment_messages_survive_a_single_clip_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("step.mid");
    let dest = dir.path().join("export.mid");
    // Same-tick Data Increment twice is two increments, not a duplicate value.
    let events = [
        0, 0xb2, 101, 0, 0, 0xb2, 100, 1, 0, 0xb2, 96, 0, 0, 0xb2, 96, 0, 0, 0x92, 60, 90, 120,
        0x82, 60, 0, 0, 0xff, 47, 0,
    ];
    let mut bytes = b"MThd\0\0\0\x06\0\0\0\x01\x01\xe0MTrk".to_vec();
    bytes.extend((events.len() as u32).to_be_bytes());
    bytes.extend(events);
    std::fs::write(&path, bytes).unwrap();
    let mut h = TestHost::default();
    let t = h.project.add_track("MIDI").unwrap();
    let p = call_tool(
        &mut h,
        "import_midi_clip",
        &json!({"path":path,"track":t,"start":0}),
    )
    .unwrap();
    call_tool(
        &mut h,
        "apply_preview",
        &json!({"preview_id":p["preview_id"]}),
    )
    .unwrap();
    let mut args = json!({"path":dest,"track":t,"clip_id":p["clip_id"]});
    args["export_id"] = call_tool(&mut h, "export_midi_clip", &args).unwrap()["export_id"].clone();
    call_tool(&mut h, "export_midi_clip", &args).unwrap();
    let parsed = daw_core::midi::clip_sources(&std::fs::read(&dest).unwrap()).unwrap();
    let seq: Vec<_> = parsed.parts[0]
        .1
        .control_events
        .iter()
        .map(|p| p.kind)
        .collect();
    assert_eq!(
        seq,
        [101, 100, 96, 96].map(daw_core::MidiControlKind::ControlChange)
    );
}

#[test]
fn a_journal_write_cannot_follow_the_user_to_another_project() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("A.overdaw.json");
    let b = dir.path().join("B.overdaw.json");
    let mut h = TestHost::default();
    h.project.journal_id = Some("0123456789abcdef0123456789abcdef".into());
    // A copied song deliberately has the same persistent identity and journal revision.
    h.project.save_to_file(&a).unwrap();
    h.project.save_to_file(&b).unwrap();
    h.project_path = Some(a.clone());
    let read = call_tool(&mut h, "session_journal", &json!({"operation":"read"})).unwrap();
    let mut args =
        json!({"operation":"add","category":"key","text":"D minor","revision":read["revision"]});
    assert!(read["journal_token"].is_string());
    assert!(call_tool(&mut h, "session_journal", &args).is_err());
    args["journal_token"] = read["journal_token"].clone();
    h.project_path = Some(b.clone());
    let newer = call_tool(&mut h, "session_journal", &json!({"operation":"read"})).unwrap();
    assert!(
        call_tool(&mut h, "session_journal", &args).is_err(),
        "a pending edit switched songs"
    );
    assert!(!crate::journal::sidecar(&b).exists());
    args["journal_token"] = newer["journal_token"].clone();
    let saved = call_tool(&mut h, "session_journal", &args).unwrap();
    assert_eq!(saved["suggestions"][0]["text"], "D minor");
    assert!(!crate::journal::sidecar(&a).exists());
}

#[test]
fn an_enum_in_another_case_runs_as_the_listed_value() {
    let dir = tempfile::tempdir().unwrap();
    let song = dir.path().join("Song.overdaw.json");
    let mut h = TestHost::default();
    h.project.journal_id = Some("0123456789abcdef0123456789abcdef".into());
    h.project.save_to_file(&song).unwrap();
    h.project_path = Some(song);
    let lower = call_tool(&mut h, "session_journal", &json!({"operation":"read"})).unwrap();
    let upper = call_tool(&mut h, "session_journal", &json!({"operation":" Read "})).unwrap();
    assert_eq!(upper["revision"], lower["revision"]);
    assert!(upper["journal_token"].is_string());
}
