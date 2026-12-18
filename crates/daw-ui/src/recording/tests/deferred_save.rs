use super::*;

/// A failed deferred Save As and a subsequent successful save *without* the
/// take must both keep its recovery manifest until the take itself is saved.
#[test]
fn mixed_take_survives_deferred_save_collision_undo_save_and_redo() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("Original.overdaw.json");
    let occupied = dir.path().join("Occupied.overdaw.json");
    let copy_dir = dir.path().join("Alternate");
    std::fs::create_dir(&copy_dir).unwrap();
    let copy = copy_dir.join("Copy.overdaw.json");
    let journals = dir.path().join("Journal");

    let mut app = DawApp::new();
    // No recovery snapshot is available to retire the journal early.
    app.files.recovery = None;
    let keys = app.project.tracks[0].id;
    let mic = app.project.add_track("Mic").unwrap();
    app.project.track_mut(mic).unwrap().input_source = daw_core::TrackInputSource::AudioStereo(0);
    app.save_project_as(original.clone(), false, false, 0.0);
    let original_bytes = std::fs::read(&original).unwrap();

    let mut session = midi_recording_session(keys);
    session.track_id = mic;
    let samples = [0.25, -0.5].repeat(12_000);
    let mut audio = AudioTake {
        started: true,
        sample_rate: 48_000,
        samples: samples.clone(),
        journal: Some(TakeJournal::start(&journals, "Mic", 48_000).unwrap()),
        ..Default::default()
    };
    assert_eq!(audio.sync_journal(), None);
    session.audio = Some(audio);
    app.recording.session = Some(session);
    app.transport.playhead_tick = 480;

    app.finish_recording_as_edit(0.1);
    assert!(app.recording.is_finalizing());
    app.save_project_as(occupied.clone(), false, false, 0.2);
    assert!(!occupied.exists());
    // Another writer wins before the UI processes the finalizer's reply.
    std::fs::write(&occupied, b"other song").unwrap();
    wait_for_recording(&mut app);
    assert!(
        app.status_messages_for_test()
            .iter()
            .any(|text| text.contains("Save failed")),
        "the deferred write was attempted and the collision was reported"
    );
    assert_eq!(app.doc.path.as_ref(), Some(&original));
    assert!(app.edits.is_dirty());
    assert_eq!(app.edits.undo_len(), 1);
    assert_eq!(app.recording.awaiting_save.len(), 1);
    let manifest = manifest_path_for(&app.recording.awaiting_save[0].1.path);
    assert!(manifest.is_file());

    app.perform_undo(0.3);
    assert!(!app.edits.is_dirty());
    app.save_project_as(copy.clone(), false, false, 0.4);
    assert_eq!(app.doc.path.as_ref(), Some(&copy));
    let without_take = Project::load_from_file(&copy).unwrap();
    assert!(without_take.track(keys).unwrap().clips.is_empty());
    assert!(without_take.track(mic).unwrap().audio_clips.is_empty());
    assert!(manifest.is_file(), "this save did not include the take");

    app.perform_redo(0.5);
    assert!(app.edits.is_dirty());
    assert!(manifest.is_file(), "redo alone is not a durable save");
    app.save_project_or_pick(false, 0.6);
    assert!(!app.edits.is_dirty());
    assert!(app.recording.awaiting_save.is_empty());
    assert!(!manifest.exists());
    drop(app);

    let restored = Project::load_from_file(&copy).unwrap();
    let midi = &restored.track(keys).unwrap().clips;
    assert_eq!(midi.len(), 1);
    assert_eq!(midi[0].notes.len(), 1);
    assert_eq!(midi[0].notes[0].pitch, 60);
    let audio = &restored.track(mic).unwrap().audio_clips;
    assert_eq!(audio.len(), 1);
    let wav = copy_dir.join(&audio[0].file_path);
    assert!(
        read_parked_take(&wav).unwrap() == samples,
        "recorded stereo samples must survive"
    );
    assert_eq!(std::fs::read(original).unwrap(), original_bytes);
    assert_eq!(std::fs::read(occupied).unwrap(), b"other song");
    let recovered =
        crate::recording_journal::recover_orphans(&journals, &dir.path().join("Recovered"));
    assert!(recovered.is_empty(), "no duplicate take after restart");
}
