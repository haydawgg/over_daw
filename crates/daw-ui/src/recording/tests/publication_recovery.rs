//! Restart boundaries for publishing a sealed, unedited take.

use super::*;

pub(super) fn test_placement(journal: &FinishedJournal) -> RecordingManifest {
    RecordingManifest {
        published_path: journal.path.clone(),
        track_id: 42,
        start_tick: 1_920,
        sample_rate: 48_000,
        loop_span: Some((1_920, 9_600)),
        take_offsets: vec![0.0],
        project_path: Some("Song.overdaw.json".into()),
        parts: journal.parts.clone(),
    }
}

#[test]
fn published_take_is_recoverable_if_finalization_stops_before_the_final_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let journal_dir = dir.path().join("journal");
    let recovered = dir.path().join("Recovered Takes");
    let samples = vec![0.375; 4_800 * 2];
    let journal = TakeJournal::start(&journal_dir, "Voice", 48_000)
        .unwrap()
        .finish_keep(&samples);
    let destination = RecordingDestination {
        dir: dir.path().join("Recordings"),
        name: "Voice.wav".into(),
    };
    std::fs::create_dir_all(&destination.dir).unwrap();
    let preexisting = destination.dir.join(&destination.name);
    std::fs::write(&preexisting, b"unrelated existing media").unwrap();
    let (media, _) =
        publish_journal_take(&destination, &journal, &test_placement(&journal), 0, None).unwrap();
    let path = media.path.clone();
    assert!(
        crate::recording_journal::recover_orphans(&journal_dir, &recovered).is_empty(),
        "an active finalizer still owns the take"
    );
    drop(media);
    drop(journal); // A restart releases the active writer's OS leases.
    let found = crate::recording_journal::recover_orphans(&journal_dir, &recovered);
    assert_eq!(found.len(), 1, "startup must discover the published take");
    assert_eq!(read_parked_take(&found[0]).unwrap(), samples);
    assert_eq!(read_parked_take(&path).unwrap(), samples);
    assert_eq!(
        std::fs::read(&preexisting).unwrap(),
        b"unrelated existing media"
    );
    let record = crate::recording_journal::read_manifest(&manifest_path_for(&found[0])).unwrap();
    assert_eq!(
        (record.track_id, record.start_tick, record.sample_rate),
        (42, 1_920, 48_000)
    );
    assert_eq!(record.published_path, found[0]);
    assert_eq!(record.loop_span, Some((1_920, 9_600)));
    assert_eq!(record.take_offsets, vec![0.0]);
    assert_eq!(record.project_path, Some("Song.overdaw.json".into()));
    assert!(crate::recording_journal::recover_orphans(&journal_dir, &recovered).is_empty());
}

fn synthetic_take(dir: &Path) -> (StoppedTake, FinalizeSettings) {
    let journal = TakeJournal::start(&dir.join("journal"), "Vocal", 48_000).unwrap();
    let stopped = StoppedTake {
        track_id: 42,
        audio: AudioTake {
            journal: Some(journal),
            samples: vec![0.375; 4_800 * 2],
            sample_rate: 48_000,
            ..Default::default()
        },
        pass_frames: Vec::new(),
        destination: Some(RecordingDestination {
            dir: dir.join("Recordings"),
            name: "Voice.wav".into(),
        }),
    };
    (
        stopped,
        FinalizeSettings {
            start_tick: 1_920,
            offset_ms: 0.0,
            loop_span: None,
            loop_lead: LoopLead::default(),
            input_counters: None,
            project_path: Some(dir.join("Song.overdaw.json")),
            max_frames: None,
        },
    )
}

#[test]
fn failed_final_manifest_parks_the_publication_and_recovers_with_placement() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (stopped, settings) = synthetic_take(dir);
    let result =
        finalize_take_with_manifest_writer(stopped, &settings, true, |source, final_record| {
            assert!(source.is_file());
            assert!(final_record.published_path.is_file());
            Err(std::io::Error::other(
                "injected final manifest write failure",
            ))
        })
        .unwrap();
    assert!(
        result.media.is_none(),
        "do not land a file the manifest cannot identify"
    );
    assert!(result.warning.as_deref().unwrap().contains("injected"));
    let ParkedSamples::File { path, .. } = &result.take.source else {
        panic!("expected parked WAV")
    };
    assert_eq!(path, &dir.join("Recordings/Voice.wav"));
    drop(result); // application restart
    let recovered = dir.join("Recovered Takes");
    let found = crate::recording_journal::recover_orphans(&dir.join("journal"), &recovered);
    assert_eq!(found.len(), 1);
    let placement = crate::recording_journal::read_manifest(&manifest_path_for(&found[0])).unwrap();
    assert_eq!((placement.track_id, placement.start_tick), (42, 1_920));
    assert_eq!(read_parked_take(&found[0]).unwrap(), vec![0.375; 9_600]);
    assert_eq!(
        read_parked_take(&dir.join("Recordings/Voice.wav")).unwrap(),
        vec![0.375; 9_600]
    );
    assert!(crate::recording_journal::recover_orphans(&dir.join("journal"), &recovered).is_empty());
}

#[test]
fn successful_handoff_recovers_only_takes_absent_from_the_snapshot() {
    for saved in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let (stopped, settings) = synthetic_take(dir);
        let result = finalize_take(stopped, &settings, true).unwrap();
        let published = result.media.as_ref().unwrap().path.clone();
        let manifest_path = manifest_path_for(&result.take.recovery.as_ref().unwrap().path);
        let manifest = crate::recording_journal::read_manifest(&manifest_path).unwrap();
        assert_eq!(manifest.published_path, published);
        let persisted = if saved {
            std::slice::from_ref(&published)
        } else {
            &[]
        };
        drop(result);
        let scan = || {
            crate::recording_journal::recover_orphans_with_persisted(
                &dir.join("journal"),
                &dir.join("Recovered Takes"),
                persisted,
            )
        };
        let found = scan();
        assert_eq!(found.len(), usize::from(!saved));
        if let Some(path) = found.first() {
            assert_eq!(read_parked_take(path).unwrap(), vec![0.375; 9_600]);
        }
        assert_eq!(read_parked_take(&published).unwrap(), vec![0.375; 9_600]);
        assert!(scan().is_empty(), "restart must not duplicate recovery");
    }
}

#[test]
fn unavailable_initial_manifest_parks_without_removing_the_only_journal() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (stopped, settings) = synthetic_take(dir);
    let source = stopped.audio.journal.as_ref().unwrap().path().to_owned();
    std::fs::create_dir(manifest_path_for(&source)).unwrap(); // No permission assumptions.
    let result = finalize_take(stopped, &settings, true).unwrap();
    assert!(result.media.is_none());
    assert!(
        result
            .warning
            .unwrap()
            .contains("prepare recording recovery")
    );
    assert!(!dir.join("Recordings/Voice.wav").exists());
    assert!(source.is_file());
    drop(result.take);
    let scan = || {
        crate::recording_journal::recover_orphans(
            &dir.join("journal"),
            &dir.join("Recovered Takes"),
        )
    };
    let found = scan();
    assert_eq!(found.len(), 1);
    assert_eq!(read_parked_take(&found[0]).unwrap(), vec![0.375; 9_600]);
    assert!(scan().is_empty());
}
