use super::*;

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
