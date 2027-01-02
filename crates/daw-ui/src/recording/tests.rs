use super::*;
use daw_core::SharedTelemetry;

pub(crate) fn wait_for_recording(app: &mut DawApp) {
    let job = app
        .recording
        .finalization
        .take()
        .expect("async recording job");
    let results = job
        .finished
        .recv_timeout(Duration::from_secs(15))
        .expect("recording job finished");
    app.complete_recording_finalization(job.generation, Some(results), job.midi, 0.0);
}

#[test]
fn recording_landing_is_independent_of_a_held_mixer_fader() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, track) = midi_test_app();
    app.files.recovery = None;
    app.doc.path = Some(dir.path().join("Song.overdaw.json"));
    app.recording.session.as_mut().unwrap().audio = Some(AudioTake {
        started: true,
        sample_rate: 48_000,
        samples: vec![0.25; 9_600],
        ..Default::default()
    });
    let original = app.project.track(track).unwrap().volume;
    // Stop hands off the audio to the worker. The mixer stays editable.
    assert!(!app.finish_recording(0.0, true));
    assert!(app.recording.is_finalizing());
    app.edits.begin_frame(Some(app.project.clone()));
    app.project.track_mut(track).unwrap().volume = 0.31;
    app.commit_frame_edits(true, false);
    wait_for_recording(&mut app);
    let wav = PathBuf::from(&app.project.track(track).unwrap().audio_clips[0].file_path);
    // Moving an already-held fader normally doesn't capture a new frame
    // snapshot. A fresh gesture, on the other hand, does.
    if !app.edits.dragging() {
        app.edits.begin_frame(Some(app.project.clone()));
    }
    app.project.track_mut(track).unwrap().volume = 0.41;
    app.commit_frame_edits(true, false);
    app.commit_frame_edits(false, false);

    let state = |app: &DawApp| {
        let t = app.project.track(track).unwrap();
        (t.audio_clips.len(), t.volume)
    };
    assert_eq!(state(&app), (1, 0.41));
    for expected in [(1, 0.31), (0, 0.31), (0, original)] {
        app.perform_undo(0.5);
        assert_eq!(state(&app), expected);
    }
    assert!(!app.edits.can_undo());
    for expected in [(0, 0.31), (1, 0.31), (1, 0.41)] {
        app.perform_redo(0.6);
        assert_eq!(state(&app), expected);
    }
    assert!(wav.is_file());
}

#[test]
fn hardware_recording_preserves_channel_and_allows_one_tick_notes() {
    let mut recording = MidiRecording::default();
    let source = MidiSource::Hardware {
        port: 0,
        channel: 2,
    };
    recording.record(
        source,
        LiveMidiEvent::NoteOn {
            pitch: 60,
            velocity: 100,
        },
        0,
    );
    recording.record(source, LiveMidiEvent::NoteOff { pitch: 60 }, 1);
    assert_eq!(recording.notes.len(), 1);
    assert_eq!(recording.notes[0].channel, Some(2));
    assert_eq!(
        recording.notes[0].duration_ticks, 1,
        "a tapped key is no longer padded to 60 ticks"
    );

    recording.record(source, LiveMidiEvent::ControlChange { cc: 1, value: 64 }, 2);
    assert_eq!(recording.control_events.len(), 1);
    assert_eq!(recording.control_events[0].channel, Some(2));
}

#[test]
fn hardware_recording_keeps_same_pitch_notes_on_different_channels_apart() {
    let mut recording = MidiRecording::default();
    let ch2 = MidiSource::Hardware {
        port: 0,
        channel: 2,
    };
    let ch3 = MidiSource::Hardware {
        port: 0,
        channel: 3,
    };
    recording.record(
        ch2,
        LiveMidiEvent::NoteOn {
            pitch: 64,
            velocity: 100,
        },
        0,
    );
    recording.record(
        ch3,
        LiveMidiEvent::NoteOn {
            pitch: 64,
            velocity: 110,
        },
        10,
    );
    recording.record(ch2, LiveMidiEvent::NoteOff { pitch: 64 }, 20);
    recording.record(ch3, LiveMidiEvent::NoteOff { pitch: 64 }, 30);
    assert_eq!(recording.notes.len(), 2);
    let ch2_note = recording
        .notes
        .iter()
        .find(|note| note.channel == Some(2))
        .unwrap();
    assert_eq!((ch2_note.start_tick, ch2_note.duration_ticks), (0, 20));
    let ch3_note = recording
        .notes
        .iter()
        .find(|note| note.channel == Some(3))
        .unwrap();
    assert_eq!((ch3_note.start_tick, ch3_note.duration_ticks), (10, 20));
}

#[test]
fn retro_pairs_same_pitch_notes_per_channel() {
    use super::retro::pair_parts;
    let event = |event, channel, song_tick| RetroEvent {
        event,
        at_ns: song_tick,
        song_tick: Some(song_tick),
        port: None,
        linear: Some(song_tick),
        targets: None,
        channel,
    };
    let phrase = vec![
        event(
            LiveMidiEvent::NoteOn {
                pitch: 64,
                velocity: 100,
            },
            Some(2),
            100,
        ),
        event(
            LiveMidiEvent::NoteOn {
                pitch: 64,
                velocity: 110,
            },
            Some(3),
            110,
        ),
        event(LiveMidiEvent::NoteOff { pitch: 64 }, Some(2), 220),
        event(LiveMidiEvent::NoteOff { pitch: 64 }, Some(3), 330),
    ];
    let part = pair_parts(&phrase, |e| e.song_tick.unwrap(), Some(1))
        .remove(&Some(1))
        .unwrap();
    assert!(part.controls.is_empty());
    let notes = part.notes;
    assert_eq!(notes.len(), 2);
    let ch2 = notes.iter().find(|note| note.channel == Some(2)).unwrap();
    assert_eq!((ch2.start_tick, ch2.duration_ticks), (100, 120));
    let ch3 = notes.iter().find(|note| note.channel == Some(3)).unwrap();
    assert_eq!((ch3.start_tick, ch3.duration_ticks), (110, 220));
}

#[test]
fn retro_phrase_extracts_latest_continuous_phrase() {
    use daw_core::LiveMidiEvent;
    let mut retro = RetrospectiveMidiBuffer::default();
    // An old phrase, a >4 s gap, then the recent phrase (stopped clock).
    retro.push(
        LiveMidiEvent::NoteOn {
            pitch: 50,
            velocity: 90,
        },
        None,
        0,
        None,
    );
    retro.push(
        LiveMidiEvent::NoteOff { pitch: 50 },
        None,
        200_000_000,
        None,
    );
    retro.push(
        LiveMidiEvent::NoteOn {
            pitch: 60,
            velocity: 100,
        },
        None,
        10_000_000_000,
        None,
    );
    retro.push(
        LiveMidiEvent::NoteOff { pitch: 60 },
        None,
        10_300_000_000,
        None,
    );
    assert!(retro.has_notes());
    let phrase = retro.phrase(1_920);
    assert_eq!(phrase.len(), 2, "only the latest phrase survives the gap");
    assert!(matches!(
        phrase[0].event,
        LiveMidiEvent::NoteOn { pitch: 60, .. }
    ));

    // While playing, only the last 8 bars are kept.
    let mut playing = RetrospectiveMidiBuffer::default();
    playing.push(
        LiveMidiEvent::NoteOn {
            pitch: 60,
            velocity: 100,
        },
        None,
        0,
        Some(0),
    );
    playing.push(
        LiveMidiEvent::NoteOn {
            pitch: 62,
            velocity: 100,
        },
        None,
        500_000_000,
        Some(20_000),
    );
    let phrase = playing.phrase(1_920);
    assert_eq!(phrase.len(), 1, "events older than 8 bars are dropped");
    assert!(matches!(
        phrase[0].event,
        LiveMidiEvent::NoteOn { pitch: 62, .. }
    ));
}

#[test]
fn record_offset_trims_or_pads_whole_stereo_frames() {
    let take: Vec<f32> = (0..20).map(|i| i as f32).collect();
    let mut late = take.clone();
    apply_record_offset(&mut late, 3.0, 1000);
    assert_eq!(late[..2], [6.0, 7.0], "3 ms at 1 kHz drops 3 frames");
    let mut early = take.clone();
    apply_record_offset(&mut early, -2.0, 1000);
    assert_eq!(early.len(), 24);
    assert_eq!(early[..5], [0.0, 0.0, 0.0, 0.0, 0.0]);
    let mut short = take;
    apply_record_offset(&mut short, 500.0, 1000);
    assert!(short.is_empty());
    assert_eq!(
        recordings_dir(Some(std::path::Path::new("/music/Song.overdaw"))),
        std::path::PathBuf::from("/music/Song Recordings")
    );
}

#[test]
fn failed_take_is_parked_and_retry_commits_it() {
    let mut app = DawApp::new();
    let track_id = app.project.tracks[0].id;
    let dir = std::env::temp_dir().join(format!("overdaw-parked-take-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Block the recordings directory: its parent is a regular file, so the
    // take write fails and the finished take must be parked, not dropped.
    let blocker = dir.join("blocker");
    std::fs::write(&blocker, b"x").unwrap();
    app.doc.path = Some(blocker.join("Song.overdaw.json"));
    app.recording.session = Some(RecordSession {
        track_id,
        extra_audio: Vec::new(),
        midi: Vec::new(),
        phase: RecordPhase::Recording {
            start_tick: 0,
            loop_len_ticks: 0,
            wrap_count: 0,
            last_raw_tick: 0,
            prev_playhead_tick: 0,
            audio_pass_frames: Vec::new(),
        },
        audio: Some(AudioTake {
            journal: None,
            journal_error: None,
            samples: vec![0.25; 48_000 * 2],
            started: true,
            sample_rate: 48_000,
            dropped_at_start: 0,
            dropped_seen: 0,
            errors_at_start: 0,
            pass_frames: Vec::new(),
            ..Default::default()
        }),
    });

    assert!(!app.finish_recording(0.0, true), "stop queues finalization");
    assert!(app.recording.is_finalizing());
    app.start_recording(0.0);
    assert!(
        app.recording.session.is_none(),
        "start is held until finalization"
    );
    wait_for_recording(&mut app);
    assert!(app.recording.session.is_none(), "transport is unlocked");
    assert!(
        !app.recording.unsaved_takes.is_empty(),
        "the take is parked"
    );
    assert!(app.project.track(track_id).unwrap().audio_clips.is_empty());

    // Point the project at a writable folder and retry: the same parked
    // samples land as a clip, with one undo step.
    app.doc.path = Some(dir.join("Song.overdaw.json"));
    let undo_before = app.edits.undo_len();
    assert!(app.retry_unsaved_take(0.0));
    assert!(app.recording.unsaved_takes.is_empty());
    assert_eq!(app.project.track(track_id).unwrap().audio_clips.len(), 1);
    assert_eq!(app.edits.undo_len(), undo_before + 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The journal's drive fills up mid-take while the project folder is fine:
/// the whole take, including everything captured after the failure, still
/// lands as a clip.
#[test]
fn journal_write_failure_mid_take_still_lands_the_whole_take() {
    let mut app = DawApp::new();
    let track_id = app.project.tracks[0].id;
    let dir = tempfile::tempdir().unwrap();
    app.doc.path = Some(dir.path().join("Song.overdaw.json"));
    let journal_dir = dir.path().join("journal");
    std::fs::create_dir_all(&journal_dir).unwrap();
    let journal =
        crate::recording_journal::TakeJournal::start(&journal_dir, "Take", 48_000).unwrap();
    journal.fail_writes_at(100_000);
    let frames = 240_000;
    let take: Vec<f32> = (0..frames * 2).map(|i| (i % 997) as f32 * 0.001).collect();
    let mut audio = AudioTake {
        journal: Some(journal),
        started: true,
        sample_rate: 48_000,
        ..Default::default()
    };
    for chunk in take.chunks(4_800) {
        audio.samples.extend_from_slice(chunk);
        let _ = audio.sync_journal();
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(audio.captured_frames(), frames as u64);
    app.recording.session = Some(RecordSession {
        track_id,
        extra_audio: Vec::new(),
        midi: Vec::new(),
        phase: RecordPhase::Recording {
            start_tick: 0,
            loop_len_ticks: 0,
            wrap_count: 0,
            last_raw_tick: 0,
            prev_playhead_tick: 0,
            audio_pass_frames: Vec::new(),
        },
        audio: Some(audio),
    });
    assert!(!app.finish_recording(0.0, true));
    wait_for_recording(&mut app);
    assert!(app.recording.unsaved_takes.is_empty(), "nothing parked");
    let clips = &app.project.track(track_id).unwrap().audio_clips;
    assert_eq!(clips.len(), 1, "the take landed");
    let mut reader = hound::WavReader::open(&clips[0].file_path).unwrap();
    assert_eq!(reader.duration() as usize, frames, "no audio was lost");
    let landed: Vec<f32> = reader.samples::<f32>().map(Result::unwrap).collect();
    assert_eq!(landed, take);
}

#[test]
fn normal_save_retires_a_take_after_a_missing_recovery_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let journal_dir = dir.path().join("journal");
    let project_path = dir.path().join("Song.overdaw.json");
    let (mut app, id) = midi_test_app();
    app.files.recovery = None;
    app.doc.path = Some(project_path.clone());
    let mut audio = AudioTake {
        journal: Some(TakeJournal::start(&journal_dir, "Vocal", 48_000).unwrap()),
        started: true,
        sample_rate: 48_000,
        samples: vec![0.25; 9_600],
        ..Default::default()
    };
    assert_eq!(audio.sync_journal(), None);
    app.recording.session.as_mut().unwrap().audio = Some(audio);
    assert!(!app.finish_recording(0.0, true));
    wait_for_recording(&mut app);
    let published = PathBuf::from(&app.project.track(id).unwrap().audio_clips[0].file_path);
    assert_eq!(app.recording.awaiting_save.len(), 1);
    let manifest = manifest_path_for(&app.recording.awaiting_save[0].1.path);
    assert!(manifest.exists());
    // A stale save, or one from before placement, must not retire this take.
    app.recording.release_saved_journals(&Project::demo_4bar());
    assert!(manifest.exists());
    app.finish_save(project_path.clone(), false, false, 0.1);
    assert!(project_path.is_file());
    assert!(app.recording.awaiting_save.is_empty());
    assert!(!manifest.exists());
    drop(app);
    let recovered =
        crate::recording_journal::recover_orphans(&journal_dir, &dir.path().join("Recovered"));
    assert!(recovered.is_empty());
    let saved = Project::load_from_file(&project_path).unwrap();
    let file = &saved.track(id).unwrap().audio_clips[0].file_path;
    assert_eq!(dir.path().join(file), published);
    assert!(published.is_file());
}

#[test]
fn project_switch_during_finalization_parks_the_finished_take() {
    let mut app = DawApp::new();
    let track_id = app.project.tracks[0].id;
    let dir = tempfile::tempdir().unwrap();
    app.doc.path = Some(dir.path().join("Old.overdaw.json"));
    app.recording.session = Some(RecordSession {
        track_id,
        extra_audio: Vec::new(),
        midi: Vec::new(),
        phase: RecordPhase::Recording {
            start_tick: 0,
            loop_len_ticks: 0,
            wrap_count: 0,
            last_raw_tick: 0,
            prev_playhead_tick: 0,
            audio_pass_frames: Vec::new(),
        },
        audio: Some(AudioTake {
            journal: None,
            journal_error: None,
            samples: vec![0.25; 48_000 * 2],
            started: true,
            sample_rate: 48_000,
            dropped_at_start: 0,
            dropped_seen: 0,
            errors_at_start: 0,
            pass_frames: Vec::new(),
            ..Default::default()
        }),
    });

    assert!(!app.finish_recording(0.0, true));
    // Simulate loading another project while the worker is publishing.
    app.doc.generation = app.doc.generation.wrapping_add(1);
    wait_for_recording(&mut app);

    assert!(app.project.track(track_id).unwrap().audio_clips.is_empty());
    assert_eq!(app.recording.unsaved_takes.len(), 1);
    let parked = &app.recording.unsaved_takes[0];
    let ParkedSamples::File { path, .. } = &parked.source else {
        panic!("published media must be parked as a file");
    };
    let path = path.clone();
    assert!(path.exists(), "the finished take stays recoverable");
    assert!(!read_parked_take(&path).unwrap().is_empty());
    app.discard_unsaved_takes();
    assert!(!path.exists());
}

/// Stop a mixed take but don't poll the worker yet, so callers can exercise
/// the window between Stop and the single edit that places both clips.
pub(crate) fn stop_mixed_take(app: &mut DawApp, keys: u64, mic: u64) {
    let mut session = midi_recording_session(keys);
    session.track_id = mic;
    session.audio = Some(AudioTake {
        samples: vec![0.125; 24_000],
        sample_rate: 48_000,
        started: true,
        ..Default::default()
    });
    app.recording.session = Some(session);
    app.transport.playhead_tick = 480;
    app.finish_recording_as_edit(0.0);
    assert!(app.recording.is_finalizing());
}

#[test]
fn tempo_stays_locked_until_async_finalization_completes() {
    let mut app = DawApp::new();
    let track_id = app.project.tracks[0].id;
    let dir = tempfile::tempdir().unwrap();
    app.doc.path = Some(dir.path().join("Song.overdaw.json"));
    app.recording.timing_lock = Some(TimingLock::of(&app.project));
    let locked_bpm = app.project.transport.bpm;
    app.recording.session = Some(RecordSession {
        track_id,
        extra_audio: Vec::new(),
        midi: Vec::new(),
        phase: RecordPhase::Recording {
            start_tick: 0,
            loop_len_ticks: 0,
            wrap_count: 0,
            last_raw_tick: 0,
            prev_playhead_tick: 0,
            audio_pass_frames: Vec::new(),
        },
        audio: Some(AudioTake {
            journal: None,
            journal_error: None,
            samples: vec![0.1; 4_800 * 2],
            started: true,
            sample_rate: 48_000,
            dropped_at_start: 0,
            dropped_seen: 0,
            errors_at_start: 0,
            pass_frames: Vec::new(),
            ..Default::default()
        }),
    });

    assert!(!app.finish_recording(0.0, true));
    assert!(app.recording.is_finalizing());
    let ctx = egui::Context::default();
    for id in [crate::CommandId::ToggleLoop, crate::CommandId::SetTempo] {
        assert!(!app.command_enabled(id, &ctx));
    }
    app.project.transport.bpm = locked_bpm * 2.0;
    app.enforce_timing_lock(0.0);
    assert_eq!(
        app.project.transport.bpm, locked_bpm,
        "the finalizing take still defines the timeline"
    );

    wait_for_recording(&mut app);
    assert!(app.recording.timing_lock.is_none());
    app.project.transport.bpm = locked_bpm / 2.0;
    app.enforce_timing_lock(1.0);
    assert_eq!(
        app.project.transport.bpm,
        locked_bpm / 2.0,
        "the lock is released after finalization"
    );
}

#[test]
fn secondary_take_is_an_edit_even_when_primary_cannot_land() {
    let mut app = DawApp::new();
    let dir = tempfile::tempdir().unwrap();
    app.doc.path = Some(dir.path().join("Song.overdaw.json"));
    let primary = app.project.tracks[0].id;
    let secondary = app.project.add_track("Extra").unwrap();
    let take = || AudioTake {
        samples: vec![0.25; 9600],
        started: true,
        sample_rate: 48_000,
        ..Default::default()
    };
    let mut session = midi_recording_session(primary);
    session.midi.clear();
    session.audio = Some(take());
    app.recording.session = Some(session);
    app.recording.session.as_mut().unwrap().extra_audio = vec![(secondary, take())];
    app.finish_recording_as_edit(0.0);
    // Simulate the primary destination disappearing before placement.
    assert!(app.project.delete_track(primary));
    app.edits.mark_saved(app.project.clone(), &app.project);
    app.edits.mark_clean();
    let before = app.edits.undo_len();
    wait_for_recording(&mut app);
    assert_eq!(app.recording.unsaved_takes.len(), 1);
    assert_eq!(app.recording.unsaved_takes[0].track_id, primary);
    assert_eq!(app.project.track(secondary).unwrap().audio_clips.len(), 1);
    assert!(app.edits.is_dirty());
    assert_eq!(app.edits.undo_len(), before + 1);
}

#[test]
fn multi_track_failed_takes_are_all_parked_and_recoverable() {
    let mut app = DawApp::new();
    let track_id = app.project.tracks[0].id;
    let extra_id = app.project.add_track("Extra").unwrap();
    let dir =
        std::env::temp_dir().join(format!("overdaw-multi-parked-take-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Blocked recordings dir (parent is a regular file): every take
    // write fails, as in failed_take_is_parked_and_retry_commits_it.
    let blocker = dir.join("blocker");
    std::fs::write(&blocker, b"x").unwrap();
    app.doc.path = Some(blocker.join("Song.overdaw.json"));
    let take = |v: f32| AudioTake {
        journal: None,
        journal_error: None,
        samples: vec![v; 48_000 * 2],
        started: true,
        sample_rate: 48_000,
        dropped_at_start: 0,
        dropped_seen: 0,
        errors_at_start: 0,
        pass_frames: Vec::new(),
        ..Default::default()
    };
    app.recording.session = Some(RecordSession {
        track_id,
        extra_audio: Vec::new(),
        midi: Vec::new(),
        phase: RecordPhase::Recording {
            start_tick: 0,
            loop_len_ticks: 0,
            wrap_count: 0,
            last_raw_tick: 0,
            prev_playhead_tick: 0,
            audio_pass_frames: Vec::new(),
        },
        audio: Some(take(0.25)),
    });
    app.recording.session.as_mut().unwrap().extra_audio = vec![(extra_id, take(0.5))];

    assert!(!app.finish_recording(0.0, true), "stop queues both tracks");
    wait_for_recording(&mut app);
    assert_eq!(
        app.recording.unsaved_takes.len(),
        2,
        "primary and extra failed takes are both parked, not dropped"
    );
    assert_eq!(app.recording.unsaved_takes[0].track_id, track_id);
    assert_eq!(app.recording.unsaved_takes[1].track_id, extra_id);

    // Retry into a writable folder: both parked takes land as clips.
    app.doc.path = Some(dir.join("Song.overdaw.json"));
    assert!(app.retry_unsaved_take(0.0), "both parked takes recover");
    assert!(app.recording.unsaved_takes.is_empty());
    assert_eq!(app.project.track(track_id).unwrap().audio_clips.len(), 1);
    assert_eq!(app.project.track(extra_id).unwrap().audio_clips.len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn commit_adopts_the_finished_journal_by_moving_it() {
    let mut app = DawApp::new();
    let dir = tempfile::tempdir().unwrap();
    app.doc.path = Some(dir.path().join("Song.overdaw.json"));
    let track_id = app.project.tracks[0].id;
    let samples: Vec<f32> = (0..48_000 * 2)
        .map(|i| (i as f32 * 0.001).sin() * 0.25)
        .collect();
    let journal = dir.path().join("journal.wav");
    daw_engine::write_recording_wav(&journal, 48_000, &samples).unwrap();

    let result = app.commit_audio_take(
        track_id,
        0,
        &samples,
        48_000,
        0,
        &[],
        0,
        None,
        false,
        &[],
        None,
        Some(&journal),
        0.0,
    );
    assert!(result.is_ok());
    assert!(!journal.exists(), "the journal was moved, not copied");
    let clip = &app.project.track(track_id).unwrap().audio_clips[0];
    let adopted = std::path::Path::new(&clip.file_path);
    assert!(adopted.exists());
    assert_ne!(
        adopted,
        journal.as_path(),
        "the take now lives in project recordings"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn commit_falls_back_to_encoding_when_the_journal_is_missing() {
    let mut app = DawApp::new();
    let dir = tempfile::tempdir().unwrap();
    app.doc.path = Some(dir.path().join("Song.overdaw.json"));
    let track_id = app.project.tracks[0].id;
    let samples = vec![0.25_f32; 4_800 * 2];
    let missing = dir.path().join("vanished-journal.wav");
    let result = app.commit_audio_take(
        track_id,
        0,
        &samples,
        48_000,
        0,
        &[],
        0,
        None,
        false,
        &[],
        None,
        Some(&missing),
        0.0,
    );
    assert!(result.is_ok());
    let clip = &app.project.track(track_id).unwrap().audio_clips[0];
    assert!(
        std::path::Path::new(&clip.file_path).exists(),
        "the fallback wrote a real file"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn parked_take_on_disk_pins_no_ram_and_lands_on_retry() {
    let mut app = DawApp::new();
    let dir = tempfile::tempdir().unwrap();
    app.doc.path = Some(dir.path().join("Song.overdaw.json"));
    let track_id = app.project.tracks[0].id;
    let samples = vec![0.2_f32; 9_600 * 2];
    let path = dir.path().join("parked.wav");
    daw_engine::write_recording_wav(&path, 48_000, &samples).unwrap();
    let take = UnsavedTake {
        gaps: vec![],
        stream_errors: 0,
        max_frames: None,
        track_id,
        start_tick: 0,
        source: ParkedSamples::File {
            path: path.clone(),
            offset_ms: 0.0,
        },
        recovery: None,
        sample_rate: 48_000,
        dropped: 0,
        take_offsets: Vec::new(),
        loop_span: None,
    };
    assert_eq!(take.source.resident_bytes(), 0);
    assert!(app.try_commit_parked_take(take, None, false, 0.0).is_ok());
    assert!(!path.exists(), "retry adopted the file");
    let clips = &app.project.track(track_id).unwrap().audio_clips;
    assert_eq!(clips.len(), 1);
    let cached = app
        .audio_cache
        .get_cached(std::path::Path::new(&clips[0].file_path))
        .expect("the adopted take is playable");
    assert_eq!(cached.left_slice().len(), 9_600);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn parked_file_applies_the_record_offset_when_read_back() {
    let mut app = DawApp::new();
    let dir = tempfile::tempdir().unwrap();
    app.doc.path = Some(dir.path().join("Song.overdaw.json"));
    let track_id = app.project.tracks[0].id;
    // 0.5 s at 48 kHz; a 10 ms record offset drops 480 frames.
    let samples: Vec<f32> = (0..24_000 * 2).map(|i| i as f32).collect();
    let path = dir.path().join("parked-offset.wav");
    daw_engine::write_recording_wav(&path, 48_000, &samples).unwrap();
    let take = UnsavedTake {
        gaps: vec![],
        stream_errors: 0,
        max_frames: None,
        track_id,
        start_tick: 0,
        source: ParkedSamples::File {
            path,
            offset_ms: 10.0,
        },
        recovery: None,
        sample_rate: 48_000,
        dropped: 0,
        take_offsets: Vec::new(),
        loop_span: None,
    };
    assert!(app.try_commit_parked_take(take, None, false, 0.0).is_ok());
    let clip = &app.project.track(track_id).unwrap().audio_clips[0];
    let cached = app
        .audio_cache
        .get_cached(std::path::Path::new(&clip.file_path))
        .expect("the adopted take is playable");
    assert_eq!(cached.left_slice().len(), 24_000 - 480);
    assert_eq!(
        cached.left_slice()[0],
        960.0,
        "the first 480 stereo frames are gone"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn failed_commit_parks_the_journal_file_not_the_take_buffer() {
    let mut app = DawApp::new();
    let dir = tempfile::tempdir().unwrap();
    let samples = vec![0.3_f32; 4_800 * 2];
    let journal = TakeJournal::start(dir.path(), "Take", 48_000).unwrap();
    let mut take = AudioTake {
        samples: samples.clone(),
        started: true,
        sample_rate: 48_000,
        dropped_at_start: 0,
        dropped_seen: 0,
        errors_at_start: 0,
        pass_frames: Vec::new(),
        journal: Some(journal),
        journal_error: None,
        ..Default::default()
    };
    // Simulate capture: the pending tail drains into the journal.
    take.sync_journal();
    // A track id that no longer exists makes placement fail before any
    // new WAV is written.
    app.start_recording_finalization(
        vec![StoppedTake {
            track_id: 999_999,
            audio: take,
            pass_frames: Vec::new(),
            destination: None,
        }],
        FinalizeSettings {
            max_frames: None,
            start_tick: 0,
            offset_ms: 0.0,
            loop_span: None,
            loop_lead: LoopLead::default(),
            input_counters: None,
            project_path: None,
        },
        StoppedMidi::default(),
        0.0,
    );
    wait_for_recording(&mut app);
    assert_eq!(app.recording.unsaved_takes.len(), 1);
    let parked = &app.recording.unsaved_takes[0];
    assert_eq!(
        parked.source.resident_bytes(),
        0,
        "the take waits on disk, not in RAM"
    );
    let ParkedSamples::File { path, .. } = &parked.source else {
        panic!("a finished journal is parked as its file");
    };
    assert!(path.exists());
    assert_eq!(read_parked_take(path).unwrap(), samples);
    let path = path.clone();
    app.discard_unsaved_takes();
    assert!(!path.exists(), "explicit discard removes the parked file");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn journaled_clicks_keep_frame_positions_across_first_drain_and_reload() {
    for (block, offset_ms, shift) in [(64_usize, 0.0, 0_isize), (128, 1.0, -48), (256, -1.0, 48)] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clicks.overdaw.json");
        let (mut app, id) = midi_test_app();
        app.doc.path = Some(path.clone());
        app.recording.offset_ms = offset_ms;
        let mut take = AudioTake {
            sample_rate: 48_000,
            journal: Some(TakeJournal::start(dir.path(), "Clicks", 48_000).unwrap()),
            ..Default::default()
        };
        // The first drain contains 16 pre-roll frames, then one full block.
        let mut input = vec![0.0; (16 + 4096) * 2];
        input[..32].fill(0.75);
        for (frame, value) in [(block - 1, 0.25), (block, 0.5), (block + 1, 1.0)] {
            input[(16 + frame) * 2] = value;
            input[(16 + frame) * 2 + 1] = -value;
        }
        set_midi_clock(&mut app, 0);
        let t = app.latest_telemetry.as_mut().unwrap();
        t.block_frames = block as u32;
        t.playhead_sample = 2 * block as u64;
        let elapsed = capture_elapsed_frames(
            t,
            t.published_at_ns,
            &app.project.tempo_map(),
            0,
            take.sample_rate,
        );
        take.append_first_drain(&input[..32 + block * 2], elapsed);
        for chunk in input[32 + block * 2..].chunks(block * 2) {
            take.append_interleaved(chunk);
            assert_eq!(take.sync_journal(), None);
        }
        app.recording.session.as_mut().unwrap().audio = Some(take);
        assert!(!app.finish_recording(0.0, true));
        wait_for_recording(&mut app);
        app.project.save_to_file(&path).unwrap();
        let project = Project::load_from_file(&path).unwrap();
        let clip = &project.track(id).unwrap().audio_clips[0];
        assert_eq!(clip.start_tick, 0);
        let samples = read_parked_take(&dir.path().join(&clip.file_path)).unwrap();
        let mut expected = vec![0.0; 4096_usize.checked_add_signed(shift).unwrap() * 2];
        let center = block.checked_add_signed(shift).unwrap() * 2;
        expected[center - 2..center + 4].copy_from_slice(&[0.25, -0.25, 0.5, -0.5, 1.0, -1.0]);
        assert_eq!(
            samples.len(),
            expected.len(),
            "block {block}, offset {offset_ms}"
        );
        assert_eq!(
            samples.iter().zip(expected).position(|(a, b)| *a != b),
            None,
            "first mismatched sample, block {block}, offset {offset_ms}"
        );
    }
}

#[test]
fn journaled_take_with_offset_publishes_via_splice() {
    // Streaming finalize: the journal holds the capture, a positive
    // record offset forces the splice path (not move-adoption), and
    // the landed clip starts after the dropped frames.
    let mut app = DawApp::new();
    let dir = tempfile::tempdir().unwrap();
    app.doc.path = Some(dir.path().join("Song.overdaw.json"));
    let track_id = app.project.tracks[0].id;
    // Realistic levels: publication decodes the published WAV through
    // the standard decoder (which sanitizes to ±16, exactly as a
    // reopened project would), so fixture values stay in range.
    let samples: Vec<f32> = (0..24_000 * 2).map(|i| i as f32 * 0.001).collect();
    let journal = TakeJournal::start(dir.path(), "Take", 48_000).unwrap();
    let mut take = AudioTake {
        samples: samples.clone(),
        started: true,
        sample_rate: 48_000,
        dropped_at_start: 0,
        dropped_seen: 0,
        errors_at_start: 0,
        pass_frames: Vec::new(),
        journal: Some(journal),
        journal_error: None,
        ..Default::default()
    };
    take.sync_journal(); // pending tail drains into the journal
    let destination = app.recording_destination(track_id).unwrap();
    app.start_recording_finalization(
        vec![StoppedTake {
            track_id,
            audio: take,
            pass_frames: Vec::new(),
            destination: Some(destination),
        }],
        FinalizeSettings {
            max_frames: None,
            start_tick: 0,
            offset_ms: 10.0,
            loop_span: None,
            loop_lead: LoopLead::default(),
            input_counters: None,
            project_path: app.doc.path.clone(),
        },
        StoppedMidi::default(),
        0.0,
    );
    assert!(
        app.recording.protects_track(track_id),
        "pending mic-only WAV is protected"
    );
    wait_for_recording(&mut app);
    assert!(!app.recording.protects_track(track_id));
    assert!(
        app.recording.unsaved_takes.is_empty(),
        "take landed, not parked: {:?}; statuses: {:?}",
        app.recording
            .unsaved_takes
            .iter()
            .map(|t| t.track_id)
            .collect::<Vec<_>>(),
        app.status_messages_for_test()
    );
    let clip = &app.project.track(track_id).unwrap().audio_clips[0];
    let cached = app
        .audio_cache
        .get_cached(std::path::Path::new(&clip.file_path))
        .expect("the spliced take is playable");
    assert_eq!(cached.left_slice().len(), 24_000 - 480);
    assert!(
        (cached.left_slice()[0] - 0.96).abs() < 1e-6,
        "10 ms offset spliced off the front, got {}",
        cached.left_slice()[0]
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn save_take_as_rescues_missing_track_without_discarding_source() {
    let mut app = DawApp::new();
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("parked.wav");
    let output = dir.path().join("rescued.wav");
    daw_engine::write_recording_wav(&input, 48_000, &[0.25; 200]).unwrap();
    app.recording.unsaved_takes.push(UnsavedTake {
        max_frames: None,
        track_id: 999_999,
        start_tick: 0,
        source: ParkedSamples::File {
            path: input.clone(),
            offset_ms: 0.0,
        },
        recovery: None,
        sample_rate: 48_000,
        dropped: 0,
        gaps: vec![],
        stream_errors: 0,
        take_offsets: vec![],
        loop_span: None,
    });
    let before = app.project.clone();
    let undo = app.edits.undo_len();
    assert!(app.commit_unsaved_take_to(&output, false, 0.0));
    assert_eq!(
        read_parked_take(&input).unwrap(),
        read_parked_take(&output).unwrap()
    );
    assert_eq!(app.project, before);
    assert_eq!(app.edits.undo_len(), undo);
    assert_eq!(app.recording.unsaved_takes.len(), 1);
    assert!(!app.commit_unsaved_take_to(&output, false, 0.1));
    assert_eq!(app.recording.unsaved_takes.len(), 1);
}

#[test]
fn commit_take_to_missing_track_writes_no_orphan_wav() {
    // A regular commit to a now-missing track must not leave an untracked
    // WAV behind on every Retry. The explicit rescue picker is tested separately.
    let mut app = DawApp::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("take.wav");
    let result = app.commit_audio_take(
        999_999,
        0,
        &[0.25; 200],
        48_000,
        0,
        &[],
        0,
        Some(&path),
        false,
        &[],
        None,
        None,
        0.0,
    );
    assert!(result.is_err(), "missing target track rejects the commit");
    assert!(
        !path.exists(),
        "no WAV may be written when the take cannot be placed"
    );
}

#[test]
fn punch_out_stop_lands_take_as_one_undoable_edit() {
    let mut app = DawApp::new();
    let track_id = app.project.tracks[0].id;
    let dir = std::env::temp_dir().join(format!("overdaw-punch-out-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    app.doc.path = Some(dir.join("Song.overdaw.json"));
    // No live input device in tests: pre-seed the open-failure cache so
    // poll_recording's update_live_input does not try to open one.
    app.recording.input_failure = Some((
        app.recording.input_device.clone(),
        app.audio.selected_host_id,
        None,
    ));
    app.recording.session = Some(RecordSession {
        track_id,
        extra_audio: Vec::new(),
        midi: Vec::new(),
        phase: RecordPhase::Recording {
            start_tick: 0,
            loop_len_ticks: 0,
            wrap_count: 0,
            last_raw_tick: 0,
            prev_playhead_tick: 0,
            audio_pass_frames: Vec::new(),
        },
        audio: Some(AudioTake {
            journal: None,
            journal_error: None,
            samples: vec![0.25; 24_480 * 2],
            started: true,
            sample_rate: 48_000,
            dropped_at_start: 0,
            dropped_seen: 0,
            errors_at_start: 0,
            pass_frames: Vec::new(),
            ..Default::default()
        }),
    });
    app.recording.punch_out_tick = Some(960);
    // The UI observes punch-out 10 ms late.
    app.project.transport.bpm = 120.0;
    app.recording.offset_ms = 0.0;
    app.transport.playhead_tick = 979;
    let undo_before = app.edits.undo_len();

    let ctx = egui::Context::default();
    app.poll_recording(&ctx, 0.0);
    wait_for_recording(&mut app);

    assert!(
        app.recording.session.is_none(),
        "punch-out stopped the take"
    );
    assert_eq!(
        app.project.track(track_id).unwrap().audio_clips.len(),
        1,
        "take landed"
    );
    assert_eq!(
        app.edits.undo_len(),
        undo_before + 1,
        "auto-stopped take is its own undo step"
    );
    let clip = &app.project.track(track_id).unwrap().audio_clips[0];
    assert_eq!(clip.start_tick + clip.length_ticks, 960);
    assert_eq!(clip.source_window_secs, Some(0.5));
    assert_eq!(
        hound::WavReader::open(&clip.file_path).unwrap().duration(),
        24_000
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn midi_overdub_merges_into_existing_clip_as_one_undo_step() {
    let mut app = DawApp::new();
    let track_id = app.project.tracks[0].id;
    let existing = app.project.add_clip(track_id, "Verse", 0, 3_840).unwrap();
    app.project
        .add_note(track_id, existing, 60, 100, 0, 480)
        .unwrap();
    app.recording.midi_overdub = true;
    app.recording.session = Some(RecordSession {
        track_id,
        extra_audio: Vec::new(),
        midi: vec![MidiRecording {
            track_id,
            active_notes: HashMap::new(),
            notes: vec![MidiNote {
                channel: None,
                id: 0,
                pitch: 38,
                velocity: 100,
                start_tick: 960,
                duration_ticks: 240,
            }],
            control_events: vec![MidiControlPoint {
                channel: None,
                id: 0,
                tick: 480,
                kind: MidiControlKind::ControlChange(64),
                value: 127,
            }],
        }],
        phase: RecordPhase::Recording {
            start_tick: 0,
            loop_len_ticks: 0,
            wrap_count: 0,
            last_raw_tick: 0,
            prev_playhead_tick: 0,
            audio_pass_frames: Vec::new(),
        },
        audio: None,
    });
    app.transport.playhead_tick = 4_800;

    let before = app.project.clone();
    let undo_before = app.edits.undo_len();
    assert!(app.finish_recording(0.0, true));
    app.edits.record_pending_change(&before, None);

    assert_eq!(app.edits.undo_len(), undo_before + 1, "one undo step");
    let clips = &app.project.track(track_id).unwrap().clips;
    assert_eq!(clips.len(), 1, "no duplicate overlapping clip");
    let clip = &clips[0];
    assert_eq!(clip.id, existing);
    assert_eq!(clip.length_ticks, 7_680, "clip extends past the take end");
    let starts: Vec<_> = clip.notes.iter().map(|n| (n.start_tick, n.pitch)).collect();
    assert_eq!(starts, vec![(0, 60), (960, 38)], "existing note survives");
    assert_eq!(clip.control_events.len(), 1);
    assert_eq!(clip.control_events[0].tick, 480);
    assert_eq!(
        app.selected_clip,
        Some(SelectedClip::Midi(existing)),
        "merged clip stays selected"
    );
}

#[test]
fn loop_recording_captures_one_take_per_pass() {
    let mut app = DawApp::new();
    let track_id = app.project.tracks[0].id;
    let sig = app.project.transport.time_signature;
    app.project.transport.loop_region = daw_core::LoopRegion::bars(0, 1, sig, true);
    app.recording.session = Some(RecordSession {
        track_id,
        extra_audio: Vec::new(),
        midi: vec![MidiRecording {
            track_id,
            active_notes: HashMap::new(),
            notes: Vec::new(),
            control_events: Vec::new(),
        }],
        phase: RecordPhase::Recording {
            start_tick: 0,
            loop_len_ticks: 3_840,
            wrap_count: 0,
            last_raw_tick: 0,
            prev_playhead_tick: 0,
            audio_pass_frames: Vec::new(),
        },
        audio: None,
    });
    // Pass 1 at pitch 60, then the playhead wraps back to the loop start.
    app.transport.playhead_tick = 0;
    app.record_note_on(60, 100, 0);
    app.transport.playhead_tick = 480;
    app.record_note_off(60, 0);
    app.transport.playhead_tick = 0;
    app.poll_loop_wraps();
    app.record_note_on(62, 100, 0);
    app.transport.playhead_tick = 480;
    app.record_note_off(62, 0);
    app.transport.playhead_tick = 960;

    let before = app.project.clone();
    let undo_before = app.edits.undo_len();
    assert!(app.finish_recording(0.0, true));
    app.edits.record_pending_change(&before, None);
    assert_eq!(app.edits.undo_len(), undo_before + 1, "one undo step");

    let recorded = app
        .project
        .track(track_id)
        .unwrap()
        .clips
        .iter()
        .find(|clip| clip.takes.len() == 2)
        .expect("loop recording produced a two-take clip");
    assert_eq!(recorded.start_tick, 0);
    assert_eq!(recorded.length_ticks, 3_840);
    assert_eq!(recorded.takes[0].notes.len(), 1);
    assert_eq!(
        (
            recorded.takes[0].notes[0].start_tick,
            recorded.takes[0].notes[0].pitch
        ),
        (0, 60)
    );
    assert_eq!(recorded.takes[1].notes.len(), 1);
    assert_eq!(
        (
            recorded.takes[1].notes[0].start_tick,
            recorded.takes[1].notes[0].pitch
        ),
        (0, 62)
    );
    assert_eq!(recorded.active_take, 1, "latest completed pass is active");
    // The clip mirrors the active take.
    assert_eq!(recorded.notes.len(), 1);
    assert_eq!(recorded.notes[0].pitch, 62);
}

#[test]
fn escape_cancels_count_in_unless_a_dialog_owns_escape() {
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let escape = |app: &mut DawApp, ctx: &egui::Context| {
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 480.0),
                )),
                events: vec![egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ui| app.handle_keyboard_input(ui.ctx(), 0.0),
        );
        output.textures_delta.clear();
    };
    let mut app = DawApp::new();
    let track_id = app.project.tracks[0].id;
    let count_in = || RecordSession {
        track_id,
        extra_audio: Vec::new(),
        midi: vec![MidiRecording {
            track_id,
            ..Default::default()
        }],
        phase: RecordPhase::CountIn {
            started_at: 0.0,
            total_beats: 4,
            start_tick: 0,
            generation: 0,
        },
        audio: None,
    };

    app.recording.session = Some(count_in());
    escape(&mut app, &ctx);
    assert!(
        app.recording.session.is_none(),
        "Escape cancelled the count-in"
    );

    // With the shortcuts window open, Escape belongs to the dialog: the
    // count-in is left alone (the window closes on the same keypress).
    app.recording.session = Some(count_in());
    app.layout.show_shortcuts = true;
    escape(&mut app, &egui::Context::default());
    assert!(!app.layout.show_shortcuts);
    assert!(
        app.recording.session.is_some(),
        "dialog-owned Escape leaves the count-in alone"
    );
}

#[test]
fn midi_timestamps_map_to_the_heard_tick_between_frames() {
    let telemetry = SharedTelemetry::new(48_000, 120.0, false);
    let mut t = telemetry.read_and_reset_peaks();
    t.playing = true;
    t.bpm = 120.0;
    t.sample_rate = 48_000;
    t.playhead_sample = 96_000; // bar 2 at 120 BPM (one beat = 24_000 frames)
    t.published_at_ns = 1_000_000_000;
    t.block_frames = 480;
    // 0.25 s after publishing = +12_000 frames; minus the 480-frame block being rendered.
    let tempo = TempoMap::constant(t.bpm);
    let tick = heard_tick(&t, 1_250_000_000, &tempo).unwrap();
    let expected = daw_core::sample_to_tick(96_000 + 12_000 - 480, 120.0, 48_000);
    assert_eq!(tick, expected);
    // Events stamped before the publish (common: MIDI arrives mid-frame) still map backwards.
    assert!(heard_tick(&t, 990_000_000, &tempo).unwrap() < tick);
    // Plug-in latency delays what is heard by the same amount.
    t.output_latency_frames = 1_000;
    assert_eq!(
        heard_tick(&t, 1_250_000_000, &tempo).unwrap(),
        daw_core::sample_to_tick(96_000 + 12_000 - 480 - 1_000, 120.0, 48_000)
    );
    t.playing = false;
    assert_eq!(heard_tick(&t, 1_250_000_000, &tempo), None);
}

#[test]
fn clean_project_action_is_guarded_by_a_parked_take() {
    // Regression test (audit test #7 / still-open #1): even on a clean
    // (non-dirty) project, a parked take must route New/Close through
    // the pending-action guard instead of being silently discarded.
    let mut app = DawApp::new();
    assert!(!app.edits.is_dirty());
    app.project.name = "Keep Me".to_owned();
    let track_id = app.project.tracks[0].id;
    app.recording.unsaved_takes = vec![UnsavedTake {
        gaps: vec![],
        stream_errors: 0,
        max_frames: None,
        track_id,
        start_tick: 0,
        source: ParkedSamples::Memory(vec![0.0, 0.0]),
        recovery: None,
        sample_rate: 48_000,
        dropped: 0,
        take_offsets: Vec::new(),
        loop_span: None,
    }];

    app.request_project_action(crate::project_files::ProjectAction::New, 0.0);
    assert_eq!(app.project.name, "Keep Me", "project must not be replaced");
    assert!(matches!(
        app.files.pending_action,
        Some(crate::project_files::ProjectAction::New)
    ));
    assert!(!app.recording.unsaved_takes.is_empty(), "take must survive");

    app.files.pending_action = None;
    app.request_project_action(crate::project_files::ProjectAction::Close, 0.1);
    assert!(!app.files.closing, "close must wait for the guard");
    assert!(matches!(
        app.files.pending_action,
        Some(crate::project_files::ProjectAction::Close)
    ));
}

pub(crate) fn midi_recording_session(track_id: u64) -> RecordSession {
    RecordSession {
        track_id,
        extra_audio: Vec::new(),
        midi: vec![MidiRecording {
            track_id,
            active_notes: HashMap::new(),
            notes: vec![MidiNote {
                channel: None,
                id: 0,
                pitch: 60,
                velocity: 100,
                start_tick: 0,
                duration_ticks: 480,
            }],
            control_events: Vec::new(),
        }],
        phase: RecordPhase::Recording {
            start_tick: 0,
            loop_len_ticks: 0,
            wrap_count: 0,
            last_raw_tick: 0,
            prev_playhead_tick: 0,
            audio_pass_frames: Vec::new(),
        },
        audio: None,
    }
}

/// Records `notes` from song tick `start` to `end` on `track`, as pressing
/// Record, playing and pressing Stop does.
pub(crate) fn record_midi_take(
    app: &mut DawApp,
    track: u64,
    (start, end): (u64, u64),
    notes: Vec<MidiNote>,
) {
    let mut session = midi_recording_session(track);
    session.midi[0].notes = notes;
    if let RecordPhase::Recording { start_tick, .. } = &mut session.phase {
        *start_tick = start;
    }
    app.recording.session = Some(session);
    // The clock runs on, so stop shortly before the end. Bars fill up.
    set_midi_clock(app, end - u64::from(daw_core::PPQ) / 2);
    app.latest_telemetry.as_mut().unwrap().published_at_ns = monotonic_ns();
    app.finish_recording(2.0, true);
    app.latest_telemetry = None;
}

fn midi_test_app() -> (DawApp, u64) {
    let mut app = DawApp::new();
    app.project.transport.bpm = 120.0;
    app.recording.midi_overdub = false;
    app.midi.host = None; // Test fixtures use enabled-list slots without opening hardware.
    let id = app.project.tracks[0].id;
    let mut session = midi_recording_session(id);
    session.midi[0].notes.clear();
    app.recording.session = Some(session);
    (app, id)
}

#[test]
fn piano_pointer_gestures_record_once_across_repaints() {
    use eframe::egui::{Context, Event, Modifiers, PointerButton, RawInput, Rect, pos2, vec2};
    let (mut app, t) = midi_test_app();
    app.project.track_mut(t).unwrap().armed = true;
    let ctx = Context::default();
    crate::theme::install(&ctx);
    let pos = pos2(24., 105.);
    let press = |pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::default(),
    };
    let mut frame = |events| {
        app.transport.playhead_tick += 30;
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(760., 155.))),
            events,
            ..Default::default()
        };
        ctx.run_ui(input, |ui| app.draw_piano_keyboard(ui))
            .textures_delta
            .clear();
    };
    frame(vec![Event::PointerMoved(pos)]);
    frame(vec![press(true)]);
    for _ in 0..8 {
        frame(vec![]);
    }
    frame(vec![press(false)]);
    frame(vec![]);
    frame(vec![press(true), press(false)]);
    frame(vec![]);
    let midi = &app.recording.session.as_ref().unwrap().midi[0];
    assert_eq!(midi.notes.len(), 2, "{:?}", midi.notes);
    assert!(midi.active_notes.is_empty());
    assert!(app.keys.mouse_held_note.is_none());
}

fn tagged(port_index: u8, channel: u8, event: LiveMidiEvent) -> TaggedMidiEvent {
    TaggedMidiEvent {
        port_index,
        channel,
        event,
    }
}

fn set_midi_clock(app: &mut DawApp, tick: u64) {
    let mut t = SharedTelemetry::new(48_000, 120.0, false).read_and_reset_peaks();
    t.playing = true;
    t.published_at_ns = 1_000_000_000;
    t.block_frames = 0;
    t.playhead_sample = app.project.tempo_map().tick_to_sample(tick, t.sample_rate);
    app.latest_telemetry = Some(t);
    app.transport.playhead_tick = tick;
}

#[test]
fn learned_record_stop_commits_the_preceding_midi_and_guards_new() {
    let (mut app, id) = midi_test_app();
    let stop = tagged(0, 0, LiveMidiEvent::ControlChange { cc: 24, value: 127 });
    app.midi_learn.mode = true;
    app.arm_midi_learn(daw_core::MidiLearnTarget::TransportRecord, 0.0);
    assert!(app.handle_hardware_midi_control(&stop, 0.0));
    app.midi_learn.mode = false;
    app.edits.reset(&app.project, app.edits.is_dirty());
    app.edits.mark_saved(app.project.clone(), &app.project);
    app.update_dirty_state();
    assert!(!app.edits.is_dirty());
    let note = tagged(
        0,
        0,
        LiveMidiEvent::NoteOn {
            pitch: 55,
            velocity: 101,
        },
    );
    app.process_recording_batch(&mut [(note, 100), (stop, 150)], 1.0);
    assert!(app.recording.session.is_none());
    assert_eq!(app.edits.undo_len(), 1);
    assert!(app.edits.is_dirty());
    assert_eq!(app.project.track(id).unwrap().clips[0].notes[0].pitch, 55);
    app.request_project_action(crate::project_files::ProjectAction::New, 2.0);
    assert!(matches!(
        app.files.pending_action,
        Some(crate::project_files::ProjectAction::New)
    ));
    assert!(
        app.edits
            .undo_project(&app.project)
            .unwrap()
            .track(id)
            .unwrap()
            .clips
            .is_empty()
    );
}

#[test]
fn overdub_beyond_the_source_cycle_keeps_a_playable_linear_take() {
    for (start, end) in [(4_000, 4_120), (3_800, 3_920), (240, 360)] {
        let (mut app, id) = midi_test_app();
        let old_id = app.project.add_clip(id, "Loop", 0, 3_840).unwrap();
        app.project.add_note(id, old_id, 55, 100, 120, 60).unwrap();
        assert!(app.project.set_clip_looped(id, old_id, true));
        assert!(app.project.resize_clip(id, old_id, 7_680));
        let old = app.project.clip(id, old_id).unwrap().clone();
        app.recording.midi_overdub = true;
        app.transport.playhead_tick = start;
        app.record_note_on(60, 90, 0);
        app.transport.playhead_tick = end;
        app.record_note_off(60, 0);
        // A controller alone outside the source is enough to require a new take.
        if start == 240 {
            app.record_midi_event(MidiSource::Local, LiveMidiEvent::PitchBend(500), 3_840);
        }
        app.transport.playhead_tick = 4_200;
        assert!(app.finish_recording_as_edit(1.0));
        let loaded = Project::from_json(&app.project.to_json_pretty().unwrap()).unwrap();
        assert_eq!(loaded.clip(id, old_id).unwrap(), &old);
        let clips = &loaded.track(id).unwrap().clips;
        assert_eq!(clips.len(), 2);
        let take = clips.iter().find(|c| c.id != old_id).unwrap();
        assert!(!take.looped);
        let notes = take.effective_note_occurrences();
        assert_eq!(notes.len(), 1);
        assert_eq!((notes[0].1, notes[0].2), (start, end));
        if start == 240 {
            let points = take.effective_control_occurrences();
            assert_eq!(points.len(), 1);
            assert_eq!((points[0].1, points[0].0.value), (3_840, 500));
        }
        let undone = app.edits.undo_project(&app.project).unwrap();
        assert_eq!(undone.track(id).unwrap().clips, vec![old]);
    }
}

#[test]
fn mid_loop_recording_keeps_notes_and_controllers_on_their_playable_pass() {
    for origin in [0, 2_880] {
        let mut app = DawApp::new();
        let id = app.project.tracks[0].id;
        app.project.tracks[0].armed = true;
        app.project.transport.loop_region = daw_core::LoopRegion {
            enabled: true,
            start_tick: origin,
            end_tick: origin + 960,
        };
        app.transport.playhead_tick = origin + 480;
        app.project.transport.playhead_tick = app.transport.playhead_tick;
        app.recording.count_in_bars = 0;
        app.recording.midi_overdub = false;
        let _engine = crate::edit::tests::attach_engine(&mut app);
        app.start_recording(0.0);

        // Hold one note through the wrap, bend at the seam, then play another.
        app.transport.playhead_tick = origin + 600;
        app.record_note_on(60, 100, 0);
        app.transport.playhead_tick = origin;
        app.poll_loop_wraps();
        let rel = app.record_rel_tick(0);
        app.record_midi_event(MidiSource::Local, LiveMidiEvent::PitchBend(500), rel);
        app.transport.playhead_tick = origin + 60;
        app.record_note_off(60, 0);
        app.transport.playhead_tick = origin + 120;
        app.record_note_on(62, 100, 0);
        app.transport.playhead_tick = origin + 240;
        assert!(app.finish_recording_as_edit(1.0));

        let loaded = Project::from_json(&app.project.to_json_pretty().unwrap()).unwrap();
        let clip = &loaded.track(id).unwrap().clips[0];
        let playable: Vec<_> = clip
            .effective_note_occurrences()
            .into_iter()
            .map(|(note, start, end)| (note.pitch, start, end))
            .collect();
        assert_eq!(playable, [(60, 0, 60), (62, 120, 240)]);
        assert_eq!((clip.start_tick, clip.length_ticks), (origin, 960));
        assert_eq!((clip.takes.len(), clip.active_take), (2, 1));
        let first = &clip.takes[0].notes[0];
        assert_eq!(
            (first.pitch, first.start_tick, first.end_tick()),
            (60, 600, 960)
        );
        assert!(clip.takes[0].control_events.is_empty());
        assert_eq!(clip.control_events.len(), 1);
        assert_eq!(clip.control_events[0].tick, 0);
        let undone = app.edits.undo_project(&app.project).unwrap();
        assert!(undone.track(id).unwrap().clips.is_empty());
    }
}

#[test]
fn mid_loop_overdub_ending_at_the_seam_stays_in_the_existing_clip() {
    let (mut app, id) = midi_test_app();
    let old = app.project.add_clip(id, "Verse", 0, 3_840).unwrap();
    app.recording.midi_overdub = true;
    app.project.transport.loop_region = daw_core::LoopRegion {
        enabled: true,
        start_tick: 0,
        end_tick: 960,
    };
    let RecordPhase::Recording {
        start_tick,
        loop_len_ticks,
        ..
    } = &mut app.recording.session.as_mut().unwrap().phase
    else {
        unreachable!();
    };
    *start_tick = 480;
    *loop_len_ticks = 960;
    app.recording.punch_out_tick = Some(960);
    app.transport.playhead_tick = 600;
    app.record_note_on(64, 90, 0);
    // The UI observes punch-out just after the wrap.
    app.transport.playhead_tick = 20;
    assert!(app.finish_recording_as_edit(1.0));
    assert_eq!(app.project.track(id).unwrap().clips.len(), 1);
    let clip = app.project.clip(id, old).unwrap();
    assert!(clip.takes.is_empty());
    assert_eq!(
        (clip.notes[0].start_tick, clip.notes[0].end_tick()),
        (600, 960)
    );
}

#[test]
fn sustained_midi_note_survives_both_sides_of_a_loop_seam() {
    let (mut app, id) = midi_test_app();
    let sig = app.project.transport.time_signature;
    app.project.transport.loop_region = daw_core::LoopRegion::bars(0, 1, sig, true);
    let session = app.recording.session.as_mut().unwrap();
    if let RecordPhase::Recording { loop_len_ticks, .. } = &mut session.phase {
        *loop_len_ticks = 3_840;
    }
    app.transport.playhead_tick = 3_700;
    app.record_note_on(60, 90, 0);
    app.transport.playhead_tick = 60;
    app.poll_loop_wraps();
    app.record_note_off(60, 0);
    assert!(app.finish_recording_as_edit(1.0));
    let loaded = Project::from_json(&app.project.to_json_pretty().unwrap()).unwrap();
    let clip = &loaded.track(id).unwrap().clips[0];
    assert_eq!(clip.takes.len(), 2);
    assert_eq!(clip.active_take, 1);
    assert_eq!(clip.notes, clip.takes[1].notes);
    let first = &clip.takes[0].notes[0];
    let second = &clip.notes[0];
    assert_ne!(first.id, second.id);
    assert_eq!((first.start_tick, first.duration_ticks), (3_700, 140));
    assert_eq!((second.start_tick, second.duration_ticks), (0, 60));
}

#[test]
fn overdub_keeps_early_events_and_the_original_clip_through_reload() {
    for early_note in [true, false] {
        let (mut app, id) = midi_test_app();
        let old_id = app.project.add_clip(id, "Verse", 960, 1_920).unwrap();
        app.project.add_note(id, old_id, 55, 100, 120, 60).unwrap();
        let old = app.project.clip(id, old_id).unwrap().clone();
        app.recording.midi_overdub = true;
        if early_note {
            app.transport.playhead_tick = 240;
            app.record_note_on(60, 90, 0);
            app.transport.playhead_tick = 360;
            app.record_note_off(60, 0);
        }
        app.record_midi_event(
            MidiSource::Local,
            LiveMidiEvent::ControlChange { cc: 64, value: 127 },
            480,
        );
        app.record_midi_event(MidiSource::Local, LiveMidiEvent::PitchBend(-512), 600);
        app.transport.playhead_tick = 1_200;
        app.record_note_on(62, 90, 0);
        app.transport.playhead_tick = 1_320;
        app.record_note_off(62, 0);
        assert!(app.finish_recording_as_edit(1.0));
        let loaded = Project::from_json(&app.project.to_json_pretty().unwrap()).unwrap();
        assert_eq!(loaded.clip(id, old_id).unwrap(), &old);
        let take = loaded
            .track(id)
            .unwrap()
            .clips
            .iter()
            .find(|c| c.id != old_id)
            .unwrap();
        assert_eq!(take.start_tick, 0);
        let expected = if early_note {
            vec![240, 1200]
        } else {
            vec![1200]
        };
        assert_eq!(
            take.notes.iter().map(|n| n.start_tick).collect::<Vec<_>>(),
            expected
        );
        assert_eq!(
            take.control_events
                .iter()
                .map(|p| (p.tick, p.kind, p.value))
                .collect::<Vec<_>>(),
            vec![
                (480, MidiControlKind::ControlChange(64), 127),
                (600, MidiControlKind::PitchBend, -512)
            ]
        );
        let undone = app.edits.undo_project(&app.project).unwrap();
        assert_eq!(undone.track(id).unwrap().clips, vec![old]);
    }
}

#[test]
fn monitor_off_still_records_only_the_session_port_and_channel() {
    let (mut app, id) = midi_test_app();
    app.midi.enabled_ports = vec!["Other".into(), "Keys".into()];
    let track = app.project.track_mut(id).unwrap();
    track.armed = true;
    track.monitor_input = false;
    track.midi_input_port = Some("Keys".into());
    track.midi_input_channel = Some(2);
    assert!(!monitors_live_midi(track));
    let on = LiveMidiEvent::NoteOn {
        pitch: 64,
        velocity: 100,
    };
    let off = LiveMidiEvent::NoteOff { pitch: 64 };
    let cc = LiveMidiEvent::ControlChange { cc: 1, value: 31 };
    let mut events = vec![(tagged(1, 2, on), 500_000_000)];
    for (port, channel) in [(0, 2), (1, 0)] {
        for event in [
            on,
            off,
            cc,
            LiveMidiEvent::PitchBend(321),
            LiveMidiEvent::AllNotesOff,
        ] {
            events.push((tagged(port, channel, event), 600_000_000));
        }
    }
    events.push((tagged(1, 2, off), 750_000_000));
    set_midi_clock(&mut app, 960);
    app.process_recording_batch(&mut events, 0.1);
    assert!(app.finish_recording_as_edit(0.2));
    let clip = &app.project.track(id).unwrap().clips[0];
    assert_eq!(clip.notes.len(), 1);
    assert_eq!(clip.notes[0].duration_ticks, 480);
    assert!(clip.control_events.is_empty());
    app.project.track_mut(id).unwrap().monitor_input = true;
    assert!(monitors_live_midi(app.project.track(id).unwrap()));
}

#[test]
fn omni_recording_merges_by_timestamp_and_keeps_same_pitch_owners() {
    let (mut app, id) = midi_test_app();
    let on = LiveMidiEvent::NoteOn {
        pitch: 60,
        velocity: 90,
    };
    let cc = |value| LiveMidiEvent::ControlChange { cc: 7, value };
    set_midi_clock(&mut app, 960);
    // Port queues drain separately. The later CC must win on a shared tick.
    app.process_recording_batch(
        &mut [
            (tagged(0, 0, on), 500_000_000),
            (tagged(0, 0, cc(60)), 625_100_000),
            (
                tagged(0, 0, LiveMidiEvent::NoteOff { pitch: 60 }),
                1_000_000_000,
            ),
            (tagged(1, 0, on), 562_500_000),
            (tagged(1, 0, cc(20)), 625_000_000),
            (tagged(1, 0, LiveMidiEvent::AllNotesOff), 750_000_000),
        ],
        0.1,
    );
    assert!(app.finish_recording_as_edit(0.2));
    let clip = &app.project.track(id).unwrap().clips[0];
    let mut notes = clip
        .notes
        .iter()
        .map(|n| (n.start_tick, n.duration_ticks))
        .collect::<Vec<_>>();
    notes.sort_unstable();
    assert_eq!(notes, [(0, 960), (120, 360)]);
    assert_eq!(clip.control_events[0].value, 60);
}

#[test]
fn punch_and_audio_start_use_the_same_rounded_frame_at_44100_hz() {
    let (mut app, _) = midi_test_app();
    // At 120 BPM tick 977 is at 22,440.46875 frames, rendered at 22,440.
    let tempo = app.project.tempo_map();
    app.recording.punch_out_tick = Some(977);
    set_midi_clock(&mut app, 977);
    let t = app.latest_telemetry.as_mut().unwrap();
    t.sample_rate = 44_100;
    t.block_frames = 128;
    t.output_latency_frames = 37;
    t.playhead_sample = 22_440 + 128 + 37;
    let at = t.published_at_ns;
    assert_eq!(capture_elapsed_frames(t, at, &tempo, 977, 48_000), 0);
    assert_eq!(
        capture_elapsed_frames(t, at + 10_000_000, &tempo, 977, 48_000),
        480
    );
    assert_eq!(app.hardware_midi_tick(at - 22_676, &tempo, 0, 0), 976);
    assert_eq!(app.hardware_midi_tick(at, &tempo, 0, 0), 977);
}

#[test]
fn midi_punch_boundary_survives_block_timing_and_project_reload() {
    // At 120 BPM and 48 kHz each tick spans 25 samples. The punch
    // ends at frame 24,000, exactly one block after the clock anchor.
    for block in [64_u32, 128, 256] {
        for latency in [0, 37] {
            let (mut app, id) = midi_test_app();
            app.recording.punch_out_tick = Some(960);
            set_midi_clock(&mut app, 960);
            let t = app.latest_telemetry.as_mut().unwrap();
            t.block_frames = block;
            t.output_latency_frames = latency;
            t.playhead_sample = 24_000 + u64::from(latency);
            let stamp = |delta: i64| {
                (1_000_000_000
                    + ((i64::from(block) + delta) as f64 * 1e9 / 48_000.0).round() as i64)
                    as u64
            };
            let on = |pitch| {
                tagged(
                    0,
                    0,
                    LiveMidiEvent::NoteOn {
                        pitch,
                        velocity: 90,
                    },
                )
            };
            app.process_recording_batch(
                &mut [
                    (on(60), stamp(-2400)),
                    (
                        tagged(0, 0, LiveMidiEvent::NoteOff { pitch: 60 }),
                        stamp(-600),
                    ),
                    (on(61), stamp(-1)),
                    (on(62), stamp(0)),
                    (on(63), stamp(1)),
                ],
                0.1,
            );
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("timing.overdaw.json");
            app.project.save_to_file(&path).unwrap();
            let project = daw_core::Project::load_from_file(&path).unwrap();
            let notes = &project.track(id).unwrap().clips[0].notes;
            let positions: Vec<_> = notes
                .iter()
                .map(|n| (n.pitch, n.start_tick, n.duration_ticks))
                .collect();
            assert_eq!(
                positions,
                [(60, 864, 72), (61, 959, 1)],
                "block {block}, latency {latency}"
            );
        }
    }
}

#[test]
fn punch_out_keeps_only_events_before_the_boundary_including_a_wrap() {
    for wrapped in [false, true] {
        let (mut app, id) = midi_test_app();
        let end = 3_840;
        app.recording.punch_out_tick = Some(end);
        if wrapped {
            app.project.transport.loop_region =
                daw_core::LoopRegion::bars(0, 1, daw_core::TimeSignature::FOUR_FOUR, true);
            if let RecordPhase::Recording {
                loop_len_ticks,
                last_raw_tick,
                ..
            } = &mut app.recording.session.as_mut().unwrap().phase
            {
                *loop_len_ticks = end;
                *last_raw_tick = end - 120;
            }
        }
        set_midi_clock(&mut app, if wrapped { 48 } else { end + 48 });
        let on = |pitch| {
            tagged(
                0,
                0,
                LiveMidiEvent::NoteOn {
                    pitch,
                    velocity: 100,
                },
            )
        };
        let cc = |value| tagged(0, 0, LiveMidiEvent::ControlChange { cc: 7, value });
        app.process_recording_batch(
            &mut [
                (on(60), 900_000_000),
                (
                    tagged(0, 0, LiveMidiEvent::NoteOff { pitch: 60 }),
                    950_000_000,
                ),
                (on(62), 962_500_000),
                (cc(64), 962_500_000),
                (tagged(0, 0, LiveMidiEvent::PitchBend(-50)), 974_900_000),
                (cc(65), 975_000_000),
                (on(64), 1_000_000_000),
            ],
            0.1,
        );
        assert!(app.recording.session.is_none());
        assert_eq!(app.edits.undo_len(), 1);
        let clip = &app.project.track(id).unwrap().clips[0];
        assert_eq!(clip.notes.len(), 2);
        assert_eq!(clip.notes[0].duration_ticks, 96);
        assert_eq!(clip.notes[1].pitch, 62);
        assert_eq!(clip.notes[1].start_tick, end - 24);
        assert_eq!(clip.notes[1].duration_ticks, 24);
        assert_eq!(clip.control_events.len(), 2);
        assert_eq!(clip.control_events[0].value, 64);
        assert_eq!(clip.control_events[1].tick, end - 1);
        assert_eq!(clip.control_events[1].value, -50);
        assert_eq!(clip.takes.len(), usize::from(wrapped));
    }
}

#[test]
fn guard_save_commits_the_active_take_before_replacing_the_project() {
    let path = std::env::temp_dir().join(format!(
        "overdaw-guard-save-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut app = DawApp::new();
    app.doc.path = Some(path.clone());
    let track_id = app.project.tracks[0].id;
    app.recording.session = Some(midi_recording_session(track_id));
    app.files.pending_action = Some(crate::project_files::ProjectAction::New);

    app.apply_project_guard_choice("Save", 0.0);

    assert!(app.recording.session.is_none(), "session resolved");
    let saved = daw_core::Project::load_from_file(&path).unwrap();
    let track = saved
        .tracks
        .iter()
        .find(|t| t.id == track_id)
        .expect("recorded track in saved project");
    assert!(
        track
            .clips
            .iter()
            .any(|c| c.notes.iter().any(|n| n.pitch == 60)),
        "saved project contains the committed take"
    );
    assert_eq!(app.project.name, "Untitled", "New applied after the save");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn guard_discard_changes_ends_the_active_recording_without_a_clip() {
    let mut app = DawApp::new();
    let track_id = app.project.tracks[0].id;
    app.recording.session = Some(midi_recording_session(track_id));
    app.files.pending_action = Some(crate::project_files::ProjectAction::New);

    app.apply_project_guard_choice("Discard Changes", 0.0);

    assert!(app.recording.session.is_none(), "session ended cleanly");
    assert_eq!(app.project.name, "Untitled", "New applied");
    assert!(
        app.project.tracks.iter().all(|t| t.clips.is_empty()),
        "discarded take left no clip behind"
    );
}

#[test]
fn guard_discard_take_only_does_not_apply_the_action_during_recording() {
    let mut app = DawApp::new();
    app.project.name = "Keep Me".to_owned();
    let track_id = app.project.tracks[0].id;
    app.recording.unsaved_takes = vec![UnsavedTake {
        gaps: vec![],
        stream_errors: 0,
        max_frames: None,
        track_id,
        start_tick: 0,
        source: ParkedSamples::Memory(vec![0.0, 0.0]),
        recovery: None,
        sample_rate: 48_000,
        dropped: 0,
        take_offsets: Vec::new(),
        loop_span: None,
    }];
    app.recording.session = Some(midi_recording_session(track_id));
    app.files.pending_action = Some(crate::project_files::ProjectAction::New);

    app.apply_project_guard_choice("Discard Take Only", 0.0);

    assert!(
        app.recording.unsaved_takes.is_empty(),
        "parked take discarded"
    );
    assert!(
        app.recording.session.is_some(),
        "active recording untouched"
    );
    assert_eq!(app.project.name, "Keep Me", "action must not apply yet");
    assert!(matches!(
        app.files.pending_action,
        Some(crate::project_files::ProjectAction::New)
    ));
}

#[test]
fn start_recording_refuses_while_a_take_is_parked() {
    let mut app = DawApp::new();
    let track_id = app.project.tracks[0].id;
    app.recording.unsaved_takes = vec![UnsavedTake {
        gaps: vec![],
        stream_errors: 0,
        max_frames: None,
        track_id,
        start_tick: 0,
        source: ParkedSamples::Memory(vec![0.0, 0.0]),
        recovery: None,
        sample_rate: 48_000,
        dropped: 0,
        take_offsets: Vec::new(),
        loop_span: None,
    }];

    app.start_recording(0.0);

    assert!(app.recording.session.is_none(), "recording must not start");
    assert!(
        !app.recording.unsaved_takes.is_empty(),
        "parked take survives the refused start"
    );
}

#[test]
fn undo_redo_and_history_jump_are_guarded_during_recording() {
    let mut app = DawApp::new();
    let before = app.project.clone();
    app.project.name = "Edited".to_owned();
    app.edits.record_pending_change(&before, None);
    let track_id = app.project.tracks[0].id;
    app.recording.session = Some(midi_recording_session(track_id));

    app.perform_undo(0.0);
    assert_eq!(app.project.name, "Edited", "undo must not fire mid-take");
    app.jump_history(-1, 0.0);
    assert_eq!(app.project.name, "Edited", "history jump must not fire");
    app.perform_redo(0.0);
    assert_eq!(app.project.name, "Edited", "redo must not fire mid-take");
    assert!(
        app.recording.session.is_some(),
        "session survives the refused history operations"
    );

    // Same guard while the take is finalizing (session already gone,
    // completion worker still in flight).
    app.recording.session = None;
    let (_tx, finished) = std::sync::mpsc::channel();
    app.recording.finalization = Some(RecordingFinalization {
        audio_tracks: Vec::new(),
        midi: StoppedMidi::default(),
        generation: app.doc.generation,
        finished,
    });
    app.perform_undo(0.0);
    assert_eq!(
        app.project.name, "Edited",
        "undo must not fire mid-finalization"
    );
    app.jump_history(-1, 0.0);
    assert_eq!(app.project.name, "Edited", "history jump must not fire");
    app.perform_redo(0.0);
    assert_eq!(
        app.project.name, "Edited",
        "redo must not fire mid-finalization"
    );
    assert!(
        app.recording.is_finalizing(),
        "finalization survives the refused history operations"
    );
}

#[test]
fn guard_save_with_parked_take_routes_to_save_take_as() {
    let mut app = DawApp::new();
    app.project.name = "Keep Me".to_owned();
    app.doc.path = Some(std::path::PathBuf::from("song.json"));
    let track_id = app.project.tracks[0].id;
    app.recording.unsaved_takes = vec![UnsavedTake {
        gaps: vec![],
        stream_errors: 0,
        max_frames: None,
        track_id,
        start_tick: 0,
        source: ParkedSamples::Memory(vec![0.0, 0.0]),
        recovery: None,
        sample_rate: 48_000,
        dropped: 0,
        take_offsets: Vec::new(),
        loop_span: None,
    }];
    app.files.pending_action = Some(crate::project_files::ProjectAction::New);

    app.apply_project_guard_choice("Save", 0.0);

    assert!(
        matches!(
            app.files.picker,
            Some(crate::project_files::FilePicker::SaveTakeAs)
        ),
        "parked take must be saved explicitly before replacing"
    );
    assert_eq!(app.project.name, "Keep Me", "project not replaced yet");
    assert!(!app.recording.unsaved_takes.is_empty(), "take not dropped");
    assert!(matches!(
        app.files.pending_action,
        Some(crate::project_files::ProjectAction::New)
    ));
}

#[test]
fn save_take_as_refuses_project_media_and_keeps_take_parked() {
    let dir = std::env::temp_dir().join(format!(
        "overdaw-save-take-as-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let sentinel = dir.join("referenced.wav");
    let other = dir.join("other.wav");
    std::fs::write(&sentinel, b"keep me").unwrap();
    std::fs::write(&other, b"other").unwrap();

    let mut app = DawApp::new();
    let track_id = app.project.tracks[0].id;
    let clip_id = app
        .project
        .add_audio_clip(track_id, "Take", other.to_string_lossy(), 0, 960)
        .unwrap();
    {
        let clip = app.project.audio_clip_mut(track_id, clip_id).unwrap();
        clip.takes = vec![
            daw_core::AudioTake {
                recording_gaps: Vec::new(),
                recording_errors: 0,
                name: "Take 1".to_owned(),
                file_path: other.to_string_lossy().into_owned(),
                offset_secs: 0.0,
            },
            daw_core::AudioTake {
                recording_gaps: Vec::new(),
                recording_errors: 0,
                name: "Take 2".to_owned(),
                file_path: sentinel.to_string_lossy().into_owned(),
                offset_secs: 0.0,
            },
        ];
        clip.active_take = 0;
    }
    app.recording.unsaved_takes = vec![UnsavedTake {
        gaps: vec![],
        stream_errors: 0,
        max_frames: None,
        track_id,
        start_tick: 0,
        source: ParkedSamples::Memory(vec![0.25; 4_800 * 2]),
        recovery: None,
        sample_rate: 48_000,
        dropped: 0,
        take_offsets: Vec::new(),
        loop_span: None,
    }];

    assert!(!app.commit_unsaved_take_to(&sentinel, true, 0.0));
    assert_eq!(
        std::fs::read(&sentinel).unwrap(),
        b"keep me",
        "referenced media must survive"
    );
    assert!(
        !app.recording.unsaved_takes.is_empty(),
        "take stays parked and retryable"
    );

    let safe = dir.join("parked.wav");
    assert!(app.commit_unsaved_take_to(&safe, false, 0.0));
    assert!(app.recording.unsaved_takes.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn recording_target_rejects_group_and_return_tracks() {
    let mut app = DawApp::new();
    let group = app.project.add_group_track("Bus").unwrap();
    let instrument = app.project.tracks[0].id;
    for track in &mut app.project.tracks {
        track.armed = false;
    }
    assert_eq!(
        recording_target(&app.project, Some(group)),
        Err("Group and return tracks can't record: select an instrument track")
    );
    assert_eq!(
        recording_target(&app.project, Some(instrument)),
        Ok(instrument)
    );
    app.project.track_mut(instrument).unwrap().armed = true;
    assert_eq!(recording_target(&app.project, Some(group)), Ok(instrument));
}

#[test]
fn guard_save_without_path_keeps_take_dirty_and_undoable() {
    let mut app = DawApp::new();
    let name_before = app.project.name.clone();
    let track_id = app.project.tracks[0].id;
    app.recording.session = Some(midi_recording_session(track_id));
    app.files.pending_action = Some(crate::project_files::ProjectAction::New);

    app.apply_project_guard_choice("Save", 0.0);

    assert!(app.recording.session.is_none(), "session resolved");
    assert!(
        app.edits.is_dirty(),
        "committed take must mark the project dirty"
    );
    assert_eq!(app.edits.undo_len(), 1, "take commit is one undo step");
    assert_eq!(app.project.name, name_before, "project not replaced yet");
    assert!(
        matches!(
            app.files.picker,
            Some(crate::project_files::FilePicker::SaveProject { .. })
        ),
        "save picker opens for the unsaved project"
    );
    assert!(
        app.project
            .track(track_id)
            .unwrap()
            .clips
            .iter()
            .any(|c| c.notes.iter().any(|n| n.pitch == 60)),
        "take clip is in the project awaiting save"
    );
}

#[test]
fn loop_stop_after_wrap_selects_last_nonempty_pass() {
    let mut app = DawApp::new();
    let track_id = app.project.tracks[0].id;
    let sig = app.project.transport.time_signature;
    app.project.transport.loop_region = daw_core::LoopRegion::bars(0, 1, sig, true);
    app.recording.session = Some(RecordSession {
        track_id,
        extra_audio: Vec::new(),
        midi: vec![MidiRecording {
            track_id,
            active_notes: HashMap::new(),
            notes: Vec::new(),
            control_events: Vec::new(),
        }],
        phase: RecordPhase::Recording {
            start_tick: 0,
            loop_len_ticks: 3_840,
            wrap_count: 0,
            last_raw_tick: 0,
            prev_playhead_tick: 0,
            audio_pass_frames: Vec::new(),
        },
        audio: None,
    });
    app.transport.playhead_tick = 0;
    app.record_note_on(60, 100, 0);
    app.transport.playhead_tick = 480;
    app.record_note_off(60, 0);
    app.transport.playhead_tick = 3_000;
    app.poll_loop_wraps();
    app.transport.playhead_tick = 100;
    app.poll_loop_wraps();

    assert!(app.finish_recording(0.0, true));
    let recorded = app
        .project
        .track(track_id)
        .unwrap()
        .clips
        .iter()
        .find(|clip| !clip.takes.is_empty())
        .expect("recorded loop clip");
    assert_eq!(recorded.takes.len(), 1, "no empty trailing take");
    assert_eq!(recorded.active_take, 0, "last non-empty pass is active");
    assert_eq!(recorded.notes.len(), 1);
    assert_eq!(recorded.notes[0].pitch, 60);
}

#[test]
fn loop_take_boundaries_ignore_ui_poll_delay_after_reload() {
    let (mut app, id) = midi_test_app();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("loop.overdaw.json");
    app.doc.path = Some(path.clone());
    app.project.transport.loop_region =
        daw_core::LoopRegion::bars(0, 1, daw_core::TimeSignature::FOUR_FOUR, true);
    let session = app.recording.session.as_mut().unwrap();
    let RecordPhase::Recording {
        loop_len_ticks,
        last_raw_tick,
        ..
    } = &mut session.phase
    else {
        unreachable!()
    };
    *loop_len_ticks = 3840;
    *last_raw_tick = 3800;
    session.audio = Some(AudioTake {
        sample_rate: 48000,
        started: true,
        samples: vec![0.125; 2 * (96000 + 912)],
        ..Default::default()
    });
    // The UI drained another 19 ms of input before seeing the wrap.
    app.transport.playhead_tick = 36;
    app.poll_loop_wraps();
    assert!(!app.finish_recording(0.0, true));
    wait_for_recording(&mut app);
    app.project.save_to_file(&path).unwrap();
    let reopened = Project::load_from_file(&path).unwrap();
    let takes = &reopened.track(id).unwrap().audio_clips[0].takes;
    assert_eq!(takes.len(), 2, "the tail belongs to a second take");
    assert_eq!(takes[1].offset_secs, 2.0);
}

#[test]
fn compensated_midi_across_wrap_survives_reload_and_export() {
    use daw_engine::clap_host::{BUILTIN_BUNDLE_PATH, ClapPluginRole, LoadedClapPlugin};
    let (mut app, id) = midi_test_app();
    let parallel = app.project.add_track("Lookahead").unwrap();
    let cfg = daw_core::ClapPluginConfig {
        bundle_path: BUILTIN_BUNDLE_PATH.into(),
        plugin_id: "org.overdaw.limiter".into(),
        ..Default::default()
    };
    let role = ClapPluginRole::Effect(0);
    let (_plugin, node) = LoadedClapPlugin::load_from_path(
        Path::new(BUILTIN_BUNDLE_PATH),
        &cfg.plugin_id,
        "",
        role,
        48000,
        daw_engine::MAX_BLOCK_FRAMES,
        None,
    )
    .unwrap();
    app.project
        .track_mut(parallel)
        .unwrap()
        .clap_effects
        .push(cfg);
    app.project.transport.loop_region =
        daw_core::LoopRegion::bars(0, 1, daw_core::TimeSignature::FOUR_FOUR, true);
    let (mut engine, mut io) = daw_engine::AudioEngine::from_project(48000, &app.project);
    io.clap_cmd_tx
        .push(ClapTrackCommand::SetNode {
            track_id: parallel,
            role,
            node: Some(node),
        })
        .unwrap();
    io.cmd_tx
        .push(Command::SeekTick {
            tick: 3600,
            generation: 1,
        })
        .unwrap();
    io.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    // Advance 6,000 frames to the wrap, then 2,448 beyond it.
    for _ in 0..66 {
        engine.render_interleaved_f32(&mut [0.0; 256], 2);
    }
    let mut t = io.telemetry.read_and_reset_peaks();
    assert_eq!((t.playhead_sample, t.output_latency_frames), (2448, 240));
    t.published_at_ns = 1_000_000_000;
    app.transport.playhead_tick = t.playhead_tick;
    app.latest_telemetry = Some(t);
    let RecordPhase::Recording {
        loop_len_ticks,
        last_raw_tick,
        ..
    } = &mut app.recording.session.as_mut().unwrap().phase
    else {
        unreachable!()
    };
    *loop_len_ticks = 3840;
    *last_raw_tick = 3600;
    // First audible frame at callback entry is 2448 - 128 - 240 = 2080.
    let stamp = |frame: i64| {
        (1_000_000_000 + ((frame - 2080) as f64 * 1e9 / 48000.0).round() as i64) as u64
    };
    let on = |pitch| {
        tagged(
            0,
            0,
            LiveMidiEvent::NoteOn {
                pitch,
                velocity: 100,
            },
        )
    };
    let off = |pitch| tagged(0, 0, LiveMidiEvent::NoteOff { pitch });
    app.process_recording_batch(
        &mut [
            (on(60), stamp(-2400)),
            (off(60), stamp(-600)),
            (on(62), stamp(250)),
            (off(62), stamp(2050)),
        ],
        0.0,
    );
    app.latest_telemetry = None;
    assert!(app.finish_recording_as_edit(0.1));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("recorded.overdaw.json");
    app.project.save_to_file(&path).unwrap();
    let reopened = Project::load_from_file(&path).unwrap();
    let clip = &reopened.track(id).unwrap().clips[0];
    assert_eq!(clip.takes.len(), 2);
    for (take, (pitch, tick)) in clip.takes.iter().zip([(60, 3744), (62, 10)]) {
        assert_eq!(take.notes.len(), 1);
        let n = take.notes[0];
        assert_eq!((n.pitch, n.start_tick, n.duration_ticks), (pitch, tick, 72));
    }
    let wav = dir.path().join("recorded.wav");
    daw_engine::export_project_to_wav(
        &reopened,
        &wav,
        daw_engine::ExportConfig {
            sample_rate: 48000,
            format: daw_engine::WavFormat::Float32,
            range: daw_engine::ExportRange::LoopRegion,
            tail_secs: 0.0,
            dither: false,
            ..Default::default()
        },
    )
    .unwrap();
    let samples = read_parked_take(&wav).unwrap();
    assert_eq!(samples.len(), 96000 * 2);
    assert!(samples[..250 * 2].iter().all(|s| *s == 0.0));
    assert!(samples[250 * 2..500 * 2].iter().any(|s| s.abs() > 0.001));
}

#[test]
fn audio_loop_takes_stay_a_cycle_apart_at_any_record_latency() {
    // The stamp is the loop edge in song time, and the offset has already
    // moved the stored audio onto song time. The passes stay a cycle apart.
    for (offset_ms, expected) in [(500.0, 1.0), (-500.0, 1.0)] {
        let dir = tempfile::tempdir().unwrap();
        let mut app = DawApp::new();
        app.doc.path = Some(dir.path().join("Song.overdaw.json"));
        app.recording.offset_ms = offset_ms;
        let track_id = app.project.tracks[0].id;
        let sig = app.project.transport.time_signature;
        app.project.transport.loop_region = daw_core::LoopRegion::bars(0, 1, sig, true);
        app.recording.session = Some(RecordSession {
            track_id,
            extra_audio: Vec::new(),
            midi: Vec::new(),
            phase: RecordPhase::Recording {
                start_tick: 0,
                loop_len_ticks: 3_840,
                wrap_count: 1,
                last_raw_tick: 0,
                prev_playhead_tick: 0,
                audio_pass_frames: vec![48_000],
            },
            audio: Some(AudioTake {
                journal: None,
                journal_error: None,
                samples: vec![0.1; 96_000 * 2],
                started: true,
                sample_rate: 48_000,
                dropped_at_start: 0,
                dropped_seen: 0,
                errors_at_start: 0,
                pass_frames: Vec::new(),
                ..Default::default()
            }),
        });

        assert!(!app.finish_recording(0.0, true));
        wait_for_recording(&mut app);
        let clip = &app.project.track(track_id).unwrap().audio_clips[0];
        let offsets: Vec<f64> = clip.takes.iter().map(|take| take.offset_secs).collect();
        assert_eq!(offsets.len(), 2, "latency {offset_ms} ms");
        assert!(
            (offsets[1] - expected).abs() < 1e-9,
            "with {offset_ms} ms latency pass 2 starts at {expected} s, got {offsets:?}"
        );
    }
}

#[test]
fn escape_with_popup_open_leaves_recording_alone() {
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let mut app = DawApp::new();
    let track_id = app.project.tracks[0].id;
    app.recording.session = Some(midi_recording_session(track_id));
    // One frame: open a popup (context-menu stand-in), then run the
    // keyboard handler with Escape pressed.
    let mut output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 480.0),
            )),
            events: vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        },
        |ui| {
            let resp = ui.button("menu");
            egui::Popup::menu(&resp).open(true).show(|ui| {
                ui.label("menu");
            });
            assert!(ui.ctx().any_popup_open(), "popup registered open");
            app.handle_keyboard_input(ui.ctx(), 0.0);
            app.focus.end_pass(ui.ctx());
        },
    );
    output.textures_delta.clear();
    assert!(
        app.recording.session.is_some(),
        "first Escape only dismisses the menu"
    );

    // Previous-frame tracking: the real handler runs before menus draw,
    // so a popup tracked from last frame also owns Escape.
    let mut output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 480.0),
            )),
            events: vec![
                egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: false,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        },
        |ui| app.handle_keyboard_input(ui.ctx(), 0.0),
    );
    output.textures_delta.clear();
    assert!(
        app.recording.session.is_some(),
        "tracked popup state also owns Escape"
    );
}
#[test]
fn sparse_loop_recording_keeps_pass_indices_across_silent_wrap() {
    let mut app = DawApp::new();
    let track_id = app.project.tracks[0].id;
    let sig = app.project.transport.time_signature;
    app.project.transport.loop_region = daw_core::LoopRegion::bars(0, 1, sig, true);
    app.recording.session = Some(RecordSession {
        track_id,
        extra_audio: Vec::new(),
        midi: vec![MidiRecording {
            track_id,
            active_notes: HashMap::new(),
            notes: Vec::new(),
            control_events: Vec::new(),
        }],
        phase: RecordPhase::Recording {
            start_tick: 0,
            loop_len_ticks: 3_840,
            wrap_count: 0,
            last_raw_tick: 0,
            prev_playhead_tick: 0,
            audio_pass_frames: Vec::new(),
        },
        audio: None,
    });
    // Pass 1: one note.
    app.transport.playhead_tick = 0;
    app.record_note_on(60, 100, 0);
    app.transport.playhead_tick = 480;
    app.record_note_off(60, 0);
    // Wrap into pass 2, which stays silent, then wrap into pass 3.
    app.transport.playhead_tick = 3_000;
    app.poll_loop_wraps();
    app.transport.playhead_tick = 100;
    app.poll_loop_wraps();
    app.transport.playhead_tick = 3_000;
    app.poll_loop_wraps();
    app.transport.playhead_tick = 100;
    app.poll_loop_wraps();
    app.record_note_on(62, 100, 0);
    app.transport.playhead_tick = 480;
    app.record_note_off(62, 0);

    assert!(app.finish_recording(0.0, true));
    let recorded = app
        .project
        .track(track_id)
        .unwrap()
        .clips
        .iter()
        .find(|clip| !clip.takes.is_empty())
        .expect("recorded loop clip");
    assert_eq!(
        recorded.takes.len(),
        3,
        "silent middle pass kept as empty take"
    );
    assert_eq!(recorded.takes[0].notes[0].pitch, 60);
    assert!(recorded.takes[1].notes.is_empty());
    assert_eq!(recorded.active_take, 2, "last non-empty pass is active");
    assert_eq!(recorded.notes[0].pitch, 62);
    assert_eq!(recorded.notes[0].start_tick, 100);
}

#[test]
fn recording_target_refuses_frozen_return_and_group_arming() {
    let mut app = DawApp::new();
    let group = app.project.add_group_track("Bus").unwrap();
    let ret = app.project.add_return_track("Return").unwrap();
    let frozen_track = app.project.add_track("Frozen").unwrap();
    let clip_id = app
        .project
        .add_audio_clip(frozen_track, "Take", "take.wav", 0, 960)
        .unwrap();
    let rendered = app
        .project
        .audio_clip(frozen_track, clip_id)
        .unwrap()
        .clone();
    app.project.track_mut(frozen_track).unwrap().frozen = Some(rendered);
    for track in &mut app.project.tracks {
        track.armed = false;
    }
    assert_eq!(
        recording_target(&app.project, Some(ret)),
        Err("Group and return tracks can't record: select an instrument track")
    );
    assert_eq!(
        recording_target(&app.project, Some(frozen_track)),
        Err("Unfreeze the track before recording")
    );
    for track_id in [group, ret, frozen_track] {
        set_track_armed(&mut app.project, track_id, true);
        assert!(
            !app.project.track(track_id).unwrap().armed,
            "non-clip-accepting track must never arm"
        );
    }
}

#[test]
fn multiple_tracks_can_stay_armed_and_exclusive_arming_clears_others() {
    let mut app = DawApp::new();
    let first = app.project.tracks[0].id;
    let second = app.project.add_track("Second").unwrap();
    set_track_armed(&mut app.project, first, true);
    set_track_armed(&mut app.project, second, true);
    assert!(app.project.track(first).unwrap().armed);
    assert!(app.project.track(second).unwrap().armed);
    set_track_armed_exclusive(&mut app.project, second, true);
    assert!(!app.project.track(first).unwrap().armed);
    assert!(app.project.track(second).unwrap().armed);
    normalize_armed_tracks(&mut app.project);
    assert!(app.project.track(second).unwrap().armed);
}

#[test]
fn escape_with_clap_editor_open_leaves_recording_alone() {
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let mut app = DawApp::new();
    let track_id = app.project.tracks[0].id;
    app.recording.session = Some(midi_recording_session(track_id));
    app.clap.editor_slot = Some((track_id, daw_engine::clap_host::ClapPluginRole::Instrument));
    let mut output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 480.0),
            )),
            events: vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        },
        |ui| app.handle_keyboard_input(ui.ctx(), 0.0),
    );
    output.textures_delta.clear();
    assert!(
        app.recording.session.is_some(),
        "Escape closes the editor window first; the take survives"
    );
    assert!(app.clap.editor_slot.is_none());
}

#[test]
fn input_overflow_is_padded_with_silence_to_keep_the_take_aligned() {
    let mut take = AudioTake {
        journal: None,
        journal_error: None,
        samples: vec![0.5; 8],
        started: true,
        sample_rate: 48_000,
        dropped_at_start: 10,
        dropped_seen: 10,
        errors_at_start: 0,
        pass_frames: Vec::new(),
        ..Default::default()
    };
    take.pad_dropped(10);
    assert_eq!(take.samples.len(), 8, "no drop, no padding");
    take.pad_dropped(13);
    assert_eq!(
        take.samples.len(),
        14,
        "3 dropped frames -> 3 silent frames"
    );
    assert_eq!(take.gaps, vec![(4, 7)]);
    assert!(take.samples[8..].iter().all(|s| *s == 0.0));
    take.pad_dropped(13);
    assert_eq!(take.samples.len(), 14, "a gap is padded once");
    // A counter jump far beyond any real stall is not padded.
    take.pad_dropped(u64::MAX);
    assert_eq!(take.samples.len(), 14);
}

#[test]
fn section_edits_preserve_song_and_history_when_count_in_starts_mid_drag() {
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    ctx.enable_accesskit();
    let mut app = DawApp::new();
    app.apply_capture_scenario(crate::capture::Scenario::Sections);
    let mut frame = eframe::Frame::_new_kittest();
    let mut draw = |app: &mut DawApp, events| {
        let mut result = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1300., 800.),
                )),
                focused: true,
                events,
                ..Default::default()
            },
            |ui| eframe::App::ui(app, ui, &mut frame),
        );
        result.textures_delta.clear();
        result.platform_output.accesskit_update.unwrap().nodes
    };
    draw(&mut app, vec![]);
    let nodes = draw(&mut app, vec![]);
    let at = |name: &str| {
        let b = nodes
            .iter()
            .find(|(_, n)| {
                n.label()
                    .is_some_and(|s| s.starts_with(name) && s.ends_with(" bars"))
            })
            .unwrap()
            .1
            .bounds()
            .unwrap();
        egui::pos2(b.x0 as f32 + 14., ((b.y0 + b.y1) / 2.) as f32)
    };
    let start = at("Intro");
    let target = at("Chorus");
    let click = |pos, button, pressed| egui::Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    app.project.transport.loop_region.enabled = true;
    assert!(app.project.transport.loop_region.is_valid());
    let before = app.project.clone();
    let history = app.edits.undo_len();
    draw(&mut app, vec![egui::Event::PointerMoved(start)]);
    draw(
        &mut app,
        vec![click(start, egui::PointerButton::Primary, true)],
    );
    draw(&mut app, vec![egui::Event::PointerMoved(target)]);
    let mut session = midi_recording_session(before.tracks[0].id);
    session.phase = RecordPhase::CountIn {
        started_at: 0.,
        total_beats: 4,
        start_tick: 0,
        generation: 0,
    };
    app.recording.session = Some(session);
    draw(
        &mut app,
        vec![click(target, egui::PointerButton::Primary, false)],
    );
    assert_eq!(app.project.markers, before.markers);
    assert_eq!(app.project.tracks, before.tracks);
    assert_eq!(app.edits.undo_len(), history);

    // Commands may have been queued before recording acquired the lock.
    for command in [
        crate::CommandId::InsertSilence,
        crate::CommandId::DuplicateTime,
        crate::CommandId::RepeatToLoopEnd,
        crate::CommandId::DeleteTime,
        crate::CommandId::LoopSelection,
    ] {
        app.palette.edit = Some((crate::EditorFocus::Timeline, command));
        draw(&mut app, vec![]);
        assert!(app.palette.edit.is_none());
        assert_eq!(app.project.tracks, before.tracks);
        assert_eq!(app.project.markers, before.markers);
        assert_eq!(
            app.project.transport.loop_region,
            before.transport.loop_region
        );
        assert_eq!(app.edits.undo_len(), history);
    }

    let pos = at("Verse");
    draw(&mut app, vec![egui::Event::PointerMoved(pos)]);
    draw(
        &mut app,
        vec![
            click(pos, egui::PointerButton::Secondary, true),
            click(pos, egui::PointerButton::Secondary, false),
        ],
    );
    for phase in 0..4 {
        let (_tx, finished) = mpsc::channel();
        match phase {
            1 => {
                app.recording.session.as_mut().unwrap().phase = RecordPhase::PreRoll {
                    punch_in_tick: 960,
                    punch_out_tick: None,
                    generation: 0,
                }
            }
            2 => app.recording.session = Some(midi_recording_session(before.tracks[0].id)),
            3 => {
                app.recording.session = None;
                app.recording.finalization = Some(RecordingFinalization {
                    audio_tracks: Vec::new(),
                    generation: 0,
                    midi: StoppedMidi::default(),
                    finished,
                });
            }
            _ => {}
        }
        let menu = draw(&mut app, vec![]);
        for label in [
            "Jump to Start",
            "Loop This Section",
            "Duplicate Section",
            "Move Earlier",
            "Move Later",
            "Delete Section and Its Bars",
        ] {
            let node = &menu
                .iter()
                .find(|(_, n)| n.label() == Some(label))
                .unwrap_or_else(|| panic!("missing {label}"))
                .1;
            assert!(node.is_disabled(), "{label} in phase {phase}");
        }
    }
    app.recording.finalization = None;
    let menu = draw(&mut app, vec![]);
    assert!(
        menu.iter()
            .any(|(_, n)| n.label() == Some("Loop This Section") && !n.is_disabled())
    );
    assert_eq!(
        app.project.transport.loop_region,
        before.transport.loop_region
    );
    assert_eq!(app.edits.undo_len(), history);
}

#[test]
fn go_to_bar_respects_the_take_from_count_in_through_finalization() {
    let (mut app, _) = midi_test_app();
    let ctx = egui::Context::default();
    let locked = |app: &mut DawApp| {
        assert!(!app.command_enabled(crate::CommandId::GoToBar, &ctx));
        app.run_command(crate::CommandId::GoToBar, &ctx, 0.);
        assert!(app.go_to_bar.is_none());
    };
    locked(&mut app);
    app.recording.session.as_mut().unwrap().phase = RecordPhase::CountIn {
        started_at: 0.0,
        total_beats: 4,
        start_tick: 0,
        generation: 0,
    };
    locked(&mut app);
    app.recording.session.as_mut().unwrap().phase = RecordPhase::PreRoll {
        punch_in_tick: 960,
        punch_out_tick: None,
        generation: 0,
    };
    locked(&mut app);
    app.recording.session = None;
    let (_tx, finished) = mpsc::channel();
    app.recording.finalization = Some(RecordingFinalization {
        audio_tracks: Vec::new(),
        generation: 0,
        midi: StoppedMidi::default(),
        finished,
    });
    locked(&mut app);
    app.recording.finalization = None;
    assert!(app.command_enabled(crate::CommandId::GoToBar, &ctx));
}

#[test]
fn loop_and_tempo_stay_locked_while_a_take_records() {
    let mut app = DawApp::new();
    app.project = Project::demo_4bar();
    let track_id = app.project.tracks[0].id;
    app.recording.session = Some(midi_recording_session(track_id));
    app.enforce_timing_lock(0.0);
    let locked = app.recording.timing_lock.clone().expect("lock captured");

    // Engine commands carry the locked values whatever an editor sends.
    let lock = app.recording.timing_lock.as_ref().unwrap();
    assert!(matches!(
        lock.pin(Command::SetLoopEnabled(!locked.loop_region.enabled)),
        Command::SetLoopEnabled(enabled) if enabled == locked.loop_region.enabled
    ));
    assert!(matches!(
        lock.pin(Command::SetLoopRange { start_tick: 1, end_tick: 2 }),
        Command::SetLoopRange { start_tick, end_tick }
            if (start_tick, end_tick)
                == (locked.loop_region.start_tick, locked.loop_region.end_tick)
    ));
    assert!(matches!(lock.pin(Command::SetBpm(61.0)), Command::SetBpm(bpm) if bpm == locked.bpm));

    // An editor moves the loop and changes the tempo mid-take: restored.
    app.project.transport.loop_region.end_tick += 960;
    app.project.transport.loop_region.enabled = !locked.loop_region.enabled;
    app.project.transport.bpm = locked.bpm / 2.0;
    app.enforce_timing_lock(1.0);
    assert_eq!(TimingLock::of(&app.project), locked);

    // Ending the take releases the lock.
    app.recording.session = None;
    app.enforce_timing_lock(2.0);
    assert!(app.recording.timing_lock.is_none());
    app.project.transport.bpm = 90.0;
    app.enforce_timing_lock(3.0);
    assert_eq!(app.project.transport.bpm, 90.0);
}

#[test]
fn finish_drain_demuxes_residual_into_primary_and_extras() {
    // 3 frames of 4-channel input; primary takes pair (0,1), the
    // extra takes pair (2,3). Both must receive the residual tail.
    let raw: Vec<f32> = vec![
        0.0, 10.0, 20.0, 30.0, //
        1.0, 11.0, 21.0, 31.0, //
        2.0, 12.0, 22.0, 32.0,
    ];
    let take = |v: f32| AudioTake {
        journal: None,
        journal_error: None,
        samples: vec![v, v],
        started: true,
        sample_rate: 48_000,
        dropped_at_start: 0,
        dropped_seen: 0,
        errors_at_start: 0,
        pass_frames: Vec::new(),
        ..Default::default()
    };
    let mut primary = take(99.0);
    let mut extra = take(88.0);
    primary.map = daw_engine::InputChannelMap::StereoPair(0);
    extra.map = daw_engine::InputChannelMap::StereoPair(2);
    assert_eq!(apply_drained_raw(&mut primary, &raw, 4, 0, 0), None);
    assert_eq!(apply_drained_raw(&mut extra, &raw, 4, 0, 0), None);
    assert_eq!(
        primary.samples,
        vec![99.0, 99.0, 0.0, 10.0, 1.0, 11.0, 2.0, 12.0],
        "primary receives its channel pair of the residual"
    );
    assert_eq!(
        extra.samples,
        vec![88.0, 88.0, 20.0, 30.0, 21.0, 31.0, 22.0, 32.0],
        "extra receives its channel pair of the residual (no lost tail)"
    );
}

#[test]
fn poll_loop_wraps_stamps_extra_pass_frames() {
    let mut app = DawApp::new();
    let track_id = app.project.tracks[0].id;
    let extra_id = app.project.add_track("Extra").unwrap();
    app.transport.playhead_tick = 0;
    let take = |frames: usize| AudioTake {
        journal: None,
        journal_error: None,
        samples: vec![0.0; frames * 2],
        started: true,
        sample_rate: 48_000,
        dropped_at_start: 0,
        dropped_seen: 0,
        errors_at_start: 0,
        pass_frames: Vec::new(),
        ..Default::default()
    };
    app.recording.session = Some(RecordSession {
        track_id,
        extra_audio: Vec::new(),
        midi: Vec::new(),
        phase: RecordPhase::Recording {
            start_tick: 0,
            loop_len_ticks: 1_920,
            wrap_count: 0,
            last_raw_tick: 3_840,
            prev_playhead_tick: 3_840,
            audio_pass_frames: Vec::new(),
        },
        audio: Some(take(4_800)),
    });
    app.recording.session.as_mut().unwrap().extra_audio = vec![(extra_id, take(2_400))];

    app.poll_loop_wraps();

    assert_eq!(
        app.recording.session.as_ref().unwrap().extra_audio[0]
            .1
            .pass_frames,
        vec![2_400],
        "extra take stamps its own loop-pass frame"
    );
    match &app.recording.session {
        Some(RecordSession {
            phase:
                RecordPhase::Recording {
                    audio_pass_frames,
                    wrap_count,
                    ..
                },
            ..
        }) => {
            assert_eq!(*wrap_count, 1);
            assert_eq!(*audio_pass_frames, vec![4_800], "primary pass stamped");
        }
        _ => panic!("recording session with phase list expected"),
    }
}

#[test]
fn guard_dont_save_requires_confirmation_before_deleting_a_parked_take() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("only-copy.wav");
    let samples = vec![0.1_f32; 1_024 * 2];
    daw_engine::write_recording_wav(&path, 48_000, &samples).unwrap();
    let mut app = DawApp::new();
    let track_id = app.project.tracks[0].id;
    app.project.name = "Parked take guard".to_owned();
    app.recording.unsaved_takes.push(UnsavedTake {
        gaps: vec![],
        stream_errors: 0,
        max_frames: None,
        track_id,
        start_tick: 0,
        source: ParkedSamples::File {
            path: path.clone(),
            offset_ms: 0.0,
        },
        recovery: None,
        sample_rate: 48_000,
        dropped: 0,
        take_offsets: Vec::new(),
        loop_span: None,
    });
    app.request_project_action(crate::project_files::ProjectAction::New, 0.0);
    assert!(app.files.pending_action.is_some());

    app.apply_project_guard_choice("Discard Changes", 0.1);
    assert!(
        path.exists(),
        "Don't Save must not delete the only copy before confirmation"
    );
    assert_eq!(app.project.name, "Parked take guard");

    app.apply_project_guard_choice("Discard Take And Changes", 0.2);
    assert!(!path.exists(), "explicit discard deletes the parked take");
    assert_eq!(app.project.name, "Untitled");
}

#[test]
fn armed_midi_tracks_record_independent_ports_channels_and_controllers() {
    let mut app = DawApp::new();
    let first = app.project.tracks[0].id;
    let second = app.project.add_track("Pads").unwrap();
    let third = app.project.add_track("Layer").unwrap();
    let idle = app.project.add_track("Not armed").unwrap();
    for (id, port, channel) in [(first, "A", 0), (second, "B", 1), (third, "A", 0)] {
        let track = app.project.track_mut(id).unwrap();
        track.armed = true;
        track.monitor_input = id != second;
        track.midi_input_port = Some(port.to_owned());
        track.midi_input_channel = Some(channel);
    }
    app.midi.host = None;
    app.midi.enabled_ports = vec!["A".into(), "B".into()];
    app.recording.count_in_bars = 0;
    app.recording.midi_overdub = false;
    let _engine = crate::edit::tests::attach_engine(&mut app);
    app.start_recording(0.0);
    assert!(app.recording.session.as_ref().unwrap().includes(second));
    set_midi_clock(&mut app, 960);
    let on = |pitch| LiveMidiEvent::NoteOn {
        pitch,
        velocity: 100,
    };
    let off = |pitch| LiveMidiEvent::NoteOff { pitch };
    app.process_recording_batch(
        &mut [
            (tagged(0, 0, on(60)), 500_000_000),
            (tagged(1, 1, on(60)), 550_000_000),
            (tagged(1, 0, on(87)), 570_000_000),
            (tagged(1, 1, LiveMidiEvent::PitchBend(123)), 600_000_000),
            (tagged(0, 0, off(60)), 750_000_000),
            (tagged(1, 1, off(60)), 900_000_000),
        ],
        0.1,
    );
    assert!(app.finish_recording_as_edit(0.2));
    let project = Project::from_json(&app.project.to_json_pretty().unwrap()).unwrap();
    for id in [first, second, third] {
        let clip = &project.track(id).unwrap().clips[0];
        assert_eq!(clip.notes.len(), 1);
        assert_eq!(clip.notes[0].pitch, 60);
        assert_eq!(
            clip.notes[0].duration_ticks,
            if id == second { 672 } else { 480 }
        );
        assert_eq!(clip.control_events.len(), usize::from(id == second));
    }
    assert!(project.track(idle).unwrap().clips.is_empty());
    assert_eq!(app.edits.undo_len(), 1);
    let before = app.edits.undo_project(&app.project).unwrap();
    assert!(before.tracks.iter().all(|t| t.clips.is_empty()));
}

#[test]
fn a_record_button_sweep_does_not_stop_the_take() {
    let mut app = DawApp::new();
    app.project.tracks[0].armed = true;
    app.recording.count_in_bars = 0;
    let _engine = crate::edit::tests::attach_engine(&mut app);
    app.project.midi_mappings.push(daw_core::MidiMapping {
        source: daw_core::MidiControlSource {
            channel: 0,
            kind: daw_core::MidiLearnSourceKind::Cc(20),
        },
        target: daw_core::MidiLearnTarget::TransportRecord,
        min: 0.,
        max: 1.,
        invert: false,
    });
    for (value, on) in [
        (63, false),
        (64, true),
        (65, true),
        (90, true),
        (127, true),
        (0, true),
        (64, false),
    ] {
        app.process_recording_batch(
            &mut [(
                tagged(0, 0, LiveMidiEvent::ControlChange { cc: 20, value }),
                0,
            )],
            0.1,
        );
        assert_eq!(app.recording.session.is_some(), on);
    }
}

#[test]
fn learned_pan_is_not_recorded_but_notes_and_other_channels_are() {
    let mut app = DawApp::new();
    let id = app.project.tracks[0].id;
    app.project.track_mut(id).unwrap().armed = true;
    app.midi.host = None;
    app.midi.enabled_ports = vec!["A".into()];
    app.recording.count_in_bars = 0;
    app.recording.midi_overdub = false;
    let (mut engine, mut midi_in) = crate::edit::tests::attach_engine_with_midi(&mut app);
    app.project.midi_mappings.push(daw_core::MidiMapping {
        source: daw_core::MidiControlSource {
            channel: 0,
            kind: daw_core::MidiLearnSourceKind::Cc(1),
        },
        target: daw_core::MidiLearnTarget::TrackPan { track_id: id },
        min: 0.,
        max: 1.,
        invert: false,
    });
    app.sync_midi_control();
    app.start_recording(0.);
    set_midi_clock(&mut app, 960);
    let cc = LiveMidiEvent::ControlChange { cc: 1, value: 127 };
    let events = [
        (
            tagged(
                0,
                0,
                LiveMidiEvent::NoteOn {
                    pitch: 60,
                    velocity: 100,
                },
            ),
            500_000_000,
        ),
        (tagged(0, 0, cc), 600_000_000),
        (tagged(0, 1, cc), 650_000_000),
        (
            tagged(0, 0, LiveMidiEvent::NoteOff { pitch: 60 }),
            750_000_000,
        ),
    ];
    // The device feeds the engine and the recorder the same events.
    for (event, _) in events {
        midi_in[0].push(event).unwrap();
    }
    let mut out = vec![0.0_f32; 256 * 2];
    engine.render_interleaved_f32(&mut out, 2);
    app.process_recording_batch(&mut events.clone(), 0.1);
    app.drain_midi_control_feedback(0.1);
    assert!(app.finish_recording_as_edit(0.2));
    let project = Project::from_json(&app.project.to_json_pretty().unwrap()).unwrap();
    let track = project.track(id).unwrap();
    assert_eq!(track.pan, 1.);
    assert_eq!(track.clips[0].notes.len(), 1);
    let events = &track.clips[0].control_events;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].channel, Some(1));
}

#[test]
fn recorded_channel_and_poly_pressure_survive_save_and_reload() {
    let mut app = DawApp::new();
    let keys = app.project.tracks[0].id;
    {
        let track = app.project.track_mut(keys).unwrap();
        track.armed = true;
        track.midi_input_port = Some("A".to_owned());
        track.midi_input_channel = None;
    }
    app.midi.host = None;
    app.midi.enabled_ports = vec!["A".into()];
    app.recording.count_in_bars = 0;
    app.recording.midi_overdub = false;
    let _engine = crate::edit::tests::attach_engine(&mut app);
    app.start_recording(0.0);
    set_midi_clock(&mut app, 960);
    app.process_recording_batch(
        &mut [
            (
                tagged(
                    0,
                    3,
                    LiveMidiEvent::NoteOn {
                        pitch: 60,
                        velocity: 100,
                    },
                ),
                500_000_000,
            ),
            (
                tagged(0, 3, LiveMidiEvent::ChannelPressure { value: 64 }),
                550_000_000,
            ),
            (
                tagged(
                    0,
                    3,
                    LiveMidiEvent::PolyPressure {
                        pitch: 60,
                        value: 110,
                    },
                ),
                600_000_000,
            ),
            (
                tagged(0, 3, LiveMidiEvent::NoteOff { pitch: 60 }),
                750_000_000,
            ),
        ],
        0.1,
    );
    assert!(app.finish_recording_as_edit(0.2));
    let project = Project::from_json(&app.project.to_json_pretty().unwrap()).unwrap();
    let clip = &project.track(keys).unwrap().clips[0];
    let mut points: Vec<_> = clip
        .control_events
        .iter()
        .map(|p| (p.kind, p.value, p.channel))
        .collect();
    points.sort_by_key(|&(kind, ..)| kind.dispatch_order());
    assert_eq!(
        points,
        vec![
            (MidiControlKind::ChannelPressure, 64, Some(3)),
            (MidiControlKind::PolyPressure(60), 110, Some(3)),
        ]
    );
    assert_eq!(clip.notes[0].channel, Some(3));
}

#[test]
fn mixed_pass_uses_matching_routes_and_lands_together_at_punch_out() {
    use daw_core::TrackInputSource::*;
    use daw_engine::InputChannelMap::{Mono, StereoPair};
    let (mut app, keys) = midi_test_app();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mixed.overdaw.json");
    app.doc.path = Some(path.clone());
    let mic = app.project.add_track("Mic").unwrap();
    let pair = app.project.add_track("Line").unwrap();
    for (id, source) in [(keys, Midi), (mic, AudioMono(1)), (pair, AudioStereo(2))] {
        let track = app.project.track_mut(id).unwrap();
        track.armed = true;
        track.input_source = source;
        track.monitor_input = true;
    }
    assert_eq!(app.live_input_targets(), Some(vec![keys]));
    assert!(!monitors_live_midi(app.project.track(mic).unwrap()));
    let (midi, routes) = start_stop::armed_inputs(&app.project, keys);
    assert_eq!(routes, vec![(mic, Mono(1)), (pair, StereoPair(2))]);
    assert_eq!(live_input::monitor_routes(&app.project), routes);
    app.project.track_mut(mic).unwrap().monitor_input = false;
    assert_eq!(
        live_input::monitor_routes(&app.project),
        vec![(pair, StereoPair(2))]
    );
    assert_eq!(start_stop::armed_inputs(&app.project, keys).1, routes);
    assert_eq!(midi.len(), 1);
    assert_eq!(midi[0].track_id, keys);
    let raw = [0.0, 0.25, 0.5, -0.75].repeat(24_480);
    let capture = |name, map| {
        let mut take = AudioTake {
            map,
            sample_rate: 48_000,
            journal: Some(TakeJournal::start(dir.path(), name, 48_000).unwrap()),
            ..Default::default()
        };
        assert_eq!(apply_drained_raw(&mut take, &raw, 4, 0, 24_480), None);
        take
    };
    let session = app.recording.session.as_mut().unwrap();
    session.track_id = mic;
    session.midi = midi;
    session.audio = Some(capture("Mic", routes[0].1));
    session
        .extra_audio
        .push((pair, capture("Line", routes[1].1)));
    for id in [mic, pair, keys] {
        assert_eq!(session.preview_start(id), Some(0));
    }
    assert!(session.waveform(keys).is_none());
    assert_eq!(session.waveform(mic).unwrap().0[0], 0.25);
    assert_eq!(session.waveform(pair).unwrap().0[0], 0.75);
    app.recording.offset_ms = 1.0;
    app.recording.punch_out_tick = Some(960);
    set_midi_clock(&mut app, 979);
    app.process_recording_batch(
        &mut [
            (
                tagged(
                    0,
                    0,
                    LiveMidiEvent::NoteOn {
                        pitch: 67,
                        velocity: 96,
                    },
                ),
                750_000_000,
            ),
            (
                tagged(
                    0,
                    0,
                    LiveMidiEvent::NoteOn {
                        pitch: 70,
                        velocity: 96,
                    },
                ),
                999_000_000,
            ),
        ],
        0.2,
    );
    wait_for_recording(&mut app);
    assert_eq!(app.edits.undo_len(), 1);
    app.project.save_to_file(&path).unwrap();
    let loaded = Project::load_from_file(&path).unwrap();
    let clip = &loaded.track(keys).unwrap().clips[0];
    assert_eq!(clip.notes.len(), 1);
    assert_eq!(clip.notes[0].end_tick(), 960);
    for (id, expected) in [(mic, [0.25, 0.25]), (pair, [0.5, -0.75])] {
        let track = loaded.track(id).unwrap();
        assert!(track.clips.is_empty());
        let audio = &track.audio_clips[0];
        assert_eq!(audio.length_ticks, 960);
        let samples = read_parked_take(&dir.path().join(&audio.file_path)).unwrap();
        assert_eq!(samples.len(), 48_000);
        assert!(
            samples
                .as_chunks::<2>()
                .0
                .iter()
                .all(|frame| *frame == expected)
        );
    }
    let before = app.edits.undo_project(&app.project).unwrap();
    assert!(
        before
            .tracks
            .iter()
            .all(|t| t.clips.is_empty() && t.audio_clips.is_empty())
    );
}

#[test]
fn local_keyboard_records_armed_layers_even_when_one_monitor_is_off() {
    let mut app = DawApp::new();
    let first = app.project.tracks[0].id;
    let second = app.project.add_track("Quiet layer").unwrap();
    set_track_armed(&mut app.project, first, true);
    set_track_armed(&mut app.project, second, true);
    app.project.track_mut(second).unwrap().monitor_input = false;
    app.recording.count_in_bars = 0;
    app.recording.midi_overdub = false;
    let _engine = crate::edit::tests::attach_engine(&mut app);
    app.start_recording(0.0);
    assert_eq!(app.live_input_targets(), Some(vec![first]));
    app.transport.playhead_tick = 120;
    app.record_note_on(65, 90, 0);
    app.transport.playhead_tick = 480;
    app.record_note_off(65, 0);
    assert!(app.finish_recording_as_edit(0.2));
    for id in [first, second] {
        let note = &app.project.track(id).unwrap().clips[0].notes[0];
        assert_eq!(
            (note.pitch, note.start_tick, note.duration_ticks),
            (65, 120, 360)
        );
    }
}

#[test]
fn parked_punch_retry_does_not_adopt_untrimmed_journal() {
    let mut app = DawApp::new();
    let dir = tempfile::tempdir().unwrap();
    app.doc.path = Some(dir.path().join("song.json"));
    let id = app.project.tracks[0].id;
    let take = AudioTake {
        journal: Some(TakeJournal::start(dir.path(), "late", 44_100).unwrap()),
        sample_rate: 44_100,
        samples: vec![0.25; 46000],
        ..Default::default()
    };
    let stopped = StoppedTake {
        track_id: id,
        audio: take,
        pass_frames: Vec::new(),
        destination: None,
    };
    let settings = FinalizeSettings {
        start_tick: 0,
        offset_ms: 0.0,
        loop_span: None,
        loop_lead: LoopLead::default(),
        input_counters: None,
        project_path: None,
        max_frames: Some(22050),
    };
    let result = finalize_take(stopped, &settings, true).unwrap();
    assert!(
        app.try_commit_parked_take(result.take, None, false, 0.0)
            .is_ok()
    );
    let clip = &app.project.track(id).unwrap().audio_clips[0];
    assert_eq!(
        hound::WavReader::open(&clip.file_path).unwrap().duration(),
        22_050
    );
}

#[test]
fn recording_gaps_survive_latency_trim_and_punch_out() {
    let mut audio = AudioTake {
        sample_rate: 48000,
        ..Default::default()
    };
    apply_drained_raw(&mut audio, &[0.25; 200], 2, 12, 112);
    apply_drained_raw(&mut audio, &[0.5; 200], 2, 24, 224);
    assert_eq!(audio.gaps, [(100, 112), (212, 224)]);
    let settings = FinalizeSettings {
        max_frames: Some(170),
        start_tick: 0,
        offset_ms: 1.,
        loop_span: None,
        loop_lead: LoopLead::default(),
        input_counters: Some((24, 0)),
        project_path: None,
    };
    let result = finalize_take(
        StoppedTake {
            track_id: 1,
            audio,
            pass_frames: vec![],
            destination: None,
        },
        &settings,
        false,
    )
    .unwrap();
    assert_eq!(
        result.take.gaps,
        [(52. / 48000., 64. / 48000.), (164. / 48000., 170. / 48000.)]
    );
}

#[test]
#[ignore = "Opt-in sustained recording and insert processing stress check"]
fn multitrack_capture_under_insert_load() {
    use daw_engine::clap_host::{BUILTIN_BUNDLE_PATH, ClapPluginRole, LoadedClapPlugin};
    use daw_engine::{AudioEngine, MAX_BLOCK_FRAMES};
    let mut p = Project::demo_4bar();
    let lead = p.tracks[0].id;
    while p.tracks.len() < 24 {
        p.duplicate_track(lead).unwrap();
    }
    let mut owners = Vec::new();
    let (mut engine, mut io) = AudioEngine::from_project_live(48000, &p);
    for t in &p.tracks {
        let role = ClapPluginRole::Effect(0);
        let (plugin, node) = LoadedClapPlugin::load_from_path(
            Path::new(BUILTIN_BUNDLE_PATH),
            "org.overdaw.compressor",
            "",
            role,
            48000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        io.clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: t.id,
                role,
                node: Some(node),
            })
            .unwrap();
        owners.push(plugin);
    }
    io.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut output = [0f32; 256];
    for _ in 0..32 {
        engine.render_interleaved_f32(&mut output, 2);
    }
    for plugin in &owners {
        plugin.measure_processing(48000);
    }
    let before = io.telemetry.read_and_reset_peaks();
    let mut takes: Vec<_> = (0..8)
        .map(|i| AudioTake {
            map: daw_engine::InputChannelMap::Mono(i),
            sample_rate: 48000,
            started: true,
            ..Default::default()
        })
        .collect();
    for n in 0..1875 {
        engine.render_interleaved_f32(&mut output, 2);
        let mut raw = [0.; 8 * 128];
        for (i, x) in raw.iter_mut().enumerate() {
            *x = ((n * 128 * 8 + i) % 8192) as f32 / 8192.;
        }
        for take in &mut takes {
            assert!(apply_drained_raw(take, &raw, 8, 0, 0).is_none());
        }
    }
    for (channel, take) in takes.iter().enumerate() {
        assert_eq!(take.captured_frames(), 240000);
        for (frame, pair) in take.samples.as_chunks::<2>().0.iter().copied().enumerate() {
            let expected = ((frame * 8 + channel) % 8192) as f32 / 8192.;
            assert_eq!(pair, [expected, expected]);
        }
    }
    assert!(
        owners
            .iter()
            .all(|p| p.measure_processing(48000).frames >= 48000)
    );
    let after = io.telemetry.read_and_reset_peaks();
    assert_eq!(after.sample_position - before.sample_position, 240000);
    println!(
        "8 inputs, 24 compressors, 240000 frames, {} late render blocks",
        after.overruns - before.overruns
    );
}

#[test]
fn parked_multi_part_journal_retry_keeps_every_part() {
    let mut app = DawApp::new();
    let dir = tempfile::tempdir().unwrap();
    app.doc.path = Some(dir.path().join("Song.overdaw.json"));
    let track_id = app.project.tracks[0].id;
    // A journal that rolled over: `long.wav` then `long.part2.wav`.
    let first = dir.path().join("long.wav");
    let second = dir.path().join("long.part2.wav");
    // A backup adjacent to a rolled WAV is not a third part of the take.
    let backup = dir.path().join("long.part2.wav.bak");
    std::fs::write(&backup, b"keep this backup").unwrap();
    daw_engine::write_recording_wav(&first, 48_000, &vec![0.1_f32; 4_800 * 2]).unwrap();
    daw_engine::write_recording_wav(&second, 48_000, &vec![0.3_f32; 2_400 * 2]).unwrap();
    let take = UnsavedTake {
        gaps: vec![],
        stream_errors: 0,
        max_frames: None,
        track_id,
        start_tick: 0,
        source: ParkedSamples::File {
            path: first.clone(),
            offset_ms: 0.0,
        },
        recovery: None,
        sample_rate: 48_000,
        dropped: 0,
        take_offsets: Vec::new(),
        loop_span: None,
    };
    assert!(app.try_commit_parked_take(take, None, false, 0.0).is_ok());
    let clip = &app.project.track(track_id).unwrap().audio_clips[0];
    let mut reader = hound::WavReader::open(&clip.file_path).unwrap();
    assert_eq!(reader.duration(), 4_800 + 2_400, "both parts landed");
    let samples: Vec<f32> = reader.samples::<f32>().map(Result::unwrap).collect();
    assert_eq!(samples[0], 0.1);
    assert_eq!(
        *samples.last().unwrap(),
        0.3,
        "the second part is in the clip"
    );
    assert_eq!(std::fs::read(backup).unwrap(), b"keep this backup");
}

fn parked_memory_take(app: &DawApp) -> UnsavedTake {
    UnsavedTake {
        gaps: vec![],
        stream_errors: 0,
        max_frames: None,
        track_id: app.project.tracks[0].id,
        start_tick: 0,
        source: ParkedSamples::Memory(vec![0.1; 960]),
        recovery: None,
        sample_rate: 48_000,
        dropped: 0,
        take_offsets: Vec::new(),
        loop_span: None,
    }
}

#[test]
fn banner_discard_deletes_parked_takes_only_after_confirmation() {
    use crate::recording::takes::DiscardChoice;
    let mut app = DawApp::new();
    for _ in 0..2 {
        let take = parked_memory_take(&app);
        app.recording.unsaved_takes.push(take);
    }
    // Clicking Discard… only opens the question, which blocks the editors.
    app.recording.confirm_discard = true;
    app.apply_discard_takes_choice(DiscardChoice::Cancel, 0.0);
    assert_eq!(app.recording.unsaved_takes.len(), 2, "Cancel keeps both");
    assert!(!app.recording.confirm_discard);

    app.recording.confirm_discard = true;
    app.apply_discard_takes_choice(DiscardChoice::SaveAs, 0.0);
    assert_eq!(app.recording.unsaved_takes.len(), 2);
    assert!(matches!(
        app.files.picker,
        Some(crate::project_files::FilePicker::SaveTakeAs)
    ));

    app.recording.confirm_discard = true;
    app.apply_discard_takes_choice(DiscardChoice::Delete, 0.0);
    assert!(app.recording.unsaved_takes.is_empty());
    assert!(!app.recording.confirm_discard);
}

#[test]
fn save_as_while_finalizing_waits_for_the_take() {
    let mut app = DawApp::new();
    let track_id = app.project.tracks[0].id;
    let dir = tempfile::tempdir().unwrap();
    app.doc.path = Some(dir.path().join("Song.overdaw.json"));
    app.recording.session = Some(RecordSession {
        track_id,
        extra_audio: Vec::new(),
        midi: Vec::new(),
        phase: RecordPhase::Recording {
            start_tick: 0,
            loop_len_ticks: 0,
            wrap_count: 0,
            last_raw_tick: 0,
            prev_playhead_tick: 0,
            audio_pass_frames: Vec::new(),
        },
        audio: Some(AudioTake {
            samples: vec![0.25; 4_800 * 2],
            started: true,
            sample_rate: 48_000,
            ..Default::default()
        }),
    });
    assert!(!app.finish_recording(0.0, true));
    assert!(app.recording.is_finalizing());

    let destination = dir.path().join("Copy.overdaw.json");
    app.save_project_as(destination.clone(), false, false, 0.0);
    app.poll_pending_save(true, 0.0);
    assert!(
        !destination.exists(),
        "nothing is written before the take lands"
    );

    wait_for_recording(&mut app);
    app.poll_pending_save(true, 0.0);
    assert!(destination.exists(), "the deferred Save As ran");
    let saved: daw_core::Project =
        serde_json::from_slice(&std::fs::read(&destination).unwrap()).unwrap();
    assert_eq!(
        saved.track(track_id).unwrap().audio_clips.len(),
        1,
        "the saved file has the take"
    );
    assert_eq!(app.doc.path.as_deref(), Some(destination.as_path()));
    assert!(!app.edits.is_dirty());
}

#[test]
fn recording_stops_and_keeps_the_take_when_unwritten_audio_passes_the_limit() {
    let mut app = DawApp::new();
    let track_id = app.project.tracks[0].id;
    let dir = tempfile::tempdir().unwrap();
    app.doc.path = Some(dir.path().join("Song.overdaw.json"));
    app.recording.session = Some(RecordSession {
        track_id,
        extra_audio: Vec::new(),
        midi: Vec::new(),
        phase: RecordPhase::Recording {
            start_tick: 0,
            loop_len_ticks: 0,
            wrap_count: 0,
            last_raw_tick: 0,
            prev_playhead_tick: 0,
            audio_pass_frames: Vec::new(),
        },
        // No journal: everything captured is still in memory.
        audio: Some(AudioTake {
            samples: vec![0.25; 4_800 * 2],
            started: true,
            sample_rate: 48_000,
            ..Default::default()
        }),
    });
    let held = 4_800 * 2 * size_of::<f32>();
    app.stop_if_pending_audio_exceeds(held, 0.0);
    assert!(
        app.recording.session.is_some(),
        "at the limit it keeps going"
    );

    app.stop_if_pending_audio_exceeds(held - 1, 0.0);
    assert!(app.recording.session.is_none(), "past it the take stops");
    let messages = app.status_messages_for_test();
    assert!(
        messages.iter().any(|m| m.starts_with("Recording stopped")),
        "{messages:?}"
    );
    wait_for_recording(&mut app);
    let clips = &app.project.track(track_id).unwrap().audio_clips;
    assert_eq!(clips.len(), 1, "the captured audio is kept");
}

#[test]
fn parked_finalizer_handoff_retains_written_prefix_and_unsent_tail() {
    for (publish, fail_after_queue) in [(true, false), (false, false), (false, true)] {
        let dir = tempfile::tempdir().unwrap();
        let mut app = DawApp::new();
        app.doc.path = Some(dir.path().join("mix.json"));
        let mut take = AudioTake {
            sample_rate: 48_000,
            journal: Some(TakeJournal::start(dir.path(), "Guitar", 48000).unwrap()),
            ..Default::default()
        };
        if fail_after_queue {
            take.journal.as_ref().unwrap().fail_writes_at(100);
        }
        take.append_interleaved(&vec![0.25; 4800 * 2]);
        let _ = take.sync_journal();
        assert!(take.samples.is_empty());
        take.append_interleaved(&vec![0.75; 1200 * 2]);
        assert_eq!(take.captured_frames(), 6000);
        let stopped = StoppedTake {
            track_id: app.project.tracks[0].id,
            audio: take,
            pass_frames: Vec::new(),
            destination: None,
        };
        let settings = FinalizeSettings {
            start_tick: 0,
            offset_ms: 0.0,
            loop_span: None,
            loop_lead: LoopLead::default(),
            input_counters: None,
            project_path: None,
            max_frames: None,
        };
        let result = finalize_take(stopped, &settings, publish).unwrap();
        app.recording.unsaved_takes.push(result.take);
        let saved = dir.path().join("saved.wav");
        // The journal writer seals on its own thread. Wait on the clock, as
        // `wait_for_recording` does: 200 naps of 5 ms (about 1 s) were too
        // short for a loaded Windows CI runner.
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while !app.commit_unsaved_take_to(&saved, false, 0.0) {
            assert!(!saved.exists());
            assert_eq!(app.recording.unsaved_takes.len(), 1);
            assert!(
                std::time::Instant::now() < deadline,
                "the parked take's writer never finished"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.recording.unsaved_takes.is_empty());
        let frames = hound::WavReader::open(&saved).unwrap().duration();
        assert_eq!(frames, 6000);
        let samples = read_parked_take(&saved).unwrap();
        assert_eq!(samples[..4800 * 2], vec![0.25; 4800 * 2]);
        assert_eq!(samples[4800 * 2..], vec![0.75; 1200 * 2]);
    }
}

fn begin_loop_recording(
    punch: Option<(u64, u64)>,
    pre_roll: u8,
) -> (DawApp, daw_engine::AudioEngine) {
    let mut app = DawApp::new();
    app.project.tracks[0].armed = true;
    app.project.transport.bpm = 120.0;
    app.project.transport.loop_region = daw_core::LoopRegion {
        enabled: true,
        start_tick: 0,
        end_tick: 960,
    };
    if let Some((st, en)) = punch {
        app.project.transport.punch_region = daw_core::PunchRegion {
            punch_in: true,
            punch_out: true,
            start_tick: st,
            end_tick: en,
        };
    }
    app.recording.count_in_bars = 0;
    app.recording.pre_roll_bars = pre_roll;
    app.recording.midi_overdub = false;
    let engine = crate::edit::tests::attach_engine(&mut app);
    app.start_recording(0.0);
    (app, engine)
}

fn render_then_poll(app: &mut DawApp, engine: &mut daw_engine::AudioEngine, n: usize) {
    for slice in vec![0.0; n * 2].chunks_mut(2 * 256) {
        engine.render_interleaved_f32(slice, 2);
    }
    let t = app
        .audio
        .engine
        .as_ref()
        .unwrap()
        .telemetry
        .read_and_reset_peaks();
    app.transport
        .sync_from_telemetry(&t, &mut app.project.transport);
    app.latest_telemetry = Some(t);
    app.poll_recording(&egui::Context::default(), 0.0);
}
#[test]
fn unreachable_punch_is_rejected_before_recording() {
    for bars in [0, 1] {
        for range in [(960, 1920), (1920, 2880), (0, 1920)] {
            let (app, _engine) = begin_loop_recording(Some(range), bars);
            assert!(app.recording.session.is_none());
            assert!(app.recording.timing_lock.is_none());
        }
        let (app, _engine) = begin_loop_recording(Some((120, 960)), bars);
        assert!(app.recording.session.is_some());
    }
    let (mut app, _engine) = begin_loop_recording(Some((0, 960)), 0);
    app.finish_recording(0., false);
    app.project.transport.loop_region.enabled = false;
    app.project.transport.punch_region.punch_in = false;
    app.transport.playhead_tick = 1440;
    app.start_recording(0.);
    assert!(
        app.recording.session.is_none(),
        "Punch Out alone cannot be behind the playhead"
    );
}

#[test]
fn same_cursor_after_multiple_loops_does_not_drop_passes() {
    let (mut app, mut engine) = begin_loop_recording(None, 0);
    render_then_poll(&mut app, &mut engine, 2400);
    let start = app.transport.playhead_tick;
    render_then_poll(&mut app, &mut engine, 72000);
    assert_eq!(start, app.transport.playhead_tick);
    app.poll_loop_wraps();
    let RecordPhase::Recording { wrap_count, .. } = app.recording.session.as_ref().unwrap().phase
    else {
        panic!()
    };
    assert_eq!(wrap_count, 3);
}

#[test]
fn count_in_can_complete_before_the_first_poll_but_not_on_stale_playback() {
    let mut app = DawApp::new();
    app.project.tracks[0].armed = true;
    app.project.transport.bpm = 120.0;
    app.project.transport.loop_region.enabled = false;
    app.recording.count_in_bars = 1;
    let mut engine = crate::edit::tests::attach_engine(&mut app);
    app.start_recording(0.0);
    set_midi_clock(&mut app, 960);
    app.poll_recording(&egui::Context::default(), 0.);
    assert!(matches!(
        app.recording.session.as_ref().unwrap().phase,
        RecordPhase::CountIn { .. }
    ));
    render_then_poll(&mut app, &mut engine, 100000);
    assert!(app.project.transport.playing);
    assert!(matches!(
        app.recording.session.as_ref().unwrap().phase,
        RecordPhase::Recording { start_tick: 0, .. }
    ));
}

#[test]
fn audio_passes_survive_a_missed_ui_poll_and_reload() {
    for stalled in [false, true] {
        let (mut app, mut engine) = begin_loop_recording(None, 0);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Result.overdaw.json");
        app.doc.path = Some(path.clone());
        let id = app.project.tracks[0].id;
        // This synthetic take is the sole input. As in the punch-out
        // fixture, prevent poll_recording from also opening a system
        // stream on runners that expose an audio device.
        app.recording.input_failure = Some((
            app.recording.input_device.clone(),
            app.audio.selected_host_id,
            None,
        ));
        app.recording.session.as_mut().unwrap().audio = Some(AudioTake {
            sample_rate: 48000,
            started: true,
            ..Default::default()
        });
        let mut run = |size: usize, value: f32| {
            app.recording
                .session
                .as_mut()
                .unwrap()
                .audio
                .as_mut()
                .unwrap()
                .append_interleaved(&vec![value; size * 2]);
            render_then_poll(&mut app, &mut engine, size);
        };
        run(2400, 0.125);
        if stalled {
            run(24000, 0.25);
        } else {
            for _ in 0..30 {
                run(800, 0.25);
            }
        }
        assert!(!app.finish_recording(0.0, true));
        wait_for_recording(&mut app);
        app.project.save_to_file(&path).unwrap();
        let reloaded = Project::load_from_file(&path).unwrap();
        let clip = &reloaded.track(id).unwrap().audio_clips[0];
        let dur = hound::WavReader::open(dir.path().join(&clip.file_path))
            .unwrap()
            .duration();
        assert!(app.recording.live_input.is_none());
        assert_eq!(dur, 26400);
        assert_eq!(clip.takes.len(), 2);
        assert_eq!(clip.takes[1].offset_secs, 0.5);
    }
}

mod deferred_save;
mod overdub_targets;

#[test]
fn phrase_rescue_keeps_original_instruments_in_one_undo() {
    let mut app = DawApp::new();
    app.project = Project::default();
    let mic = app.project.add_track("Mic").unwrap();
    let keys = app.project.add_track("Keys").unwrap();
    let pad = app.project.add_track("Pad").unwrap();
    for t in &mut app.project.tracks {
        t.armed = [mic, keys, pad].contains(&t.id);
        t.monitor_input = true;
    }
    app.project.track_mut(mic).unwrap().input_source = daw_core::TrackInputSource::AudioMono(0);
    app.selected_track_id = Some(keys);
    app.record_note_on(60, 101, 0);
    app.record_note_off(60, 500_000_000);
    app.project.track_mut(keys).unwrap().armed = false;
    app.project.track_mut(pad).unwrap().armed = false;
    app.selected_track_id = Some(mic);
    let before = app.project.tracks.clone();
    app.capture_retrospective_midi(1.0);
    assert_eq!(app.project.track(mic).unwrap().clips.len(), 0);
    for id in [keys, pad] {
        let clip = &app.project.track(id).unwrap().clips[0];
        assert_eq!(
            (clip.notes[0].pitch, clip.notes[0].duration_ticks),
            (60, 960)
        );
    }
    app.perform_undo(2.0);
    assert_eq!(app.project.tracks, before);
    app.perform_redo(3.0);
    assert_eq!(app.project.track(keys).unwrap().clips.len(), 1);
    assert_eq!(app.project.track(pad).unwrap().clips.len(), 1);
}

#[test]
fn phrase_rescue_unfolds_sustain_across_loop_after_many_previous_passes() {
    check_phrase_across_loop(false);
}
#[test]
fn sound_held_across_a_live_section_wrap_is_not_a_one_tick_note() {
    check_phrase_across_loop(true);
}

fn check_phrase_across_loop(held: bool) {
    let mut app = DawApp::new();
    app.project = Project::default();
    for t in &mut app.project.tracks {
        t.armed = false;
    }
    let keys = app.project.add_track("Keys").unwrap();
    app.project.track_mut(keys).unwrap().armed = true;
    app.selected_track_id = Some(keys);
    app.project.transport.playing = true;
    let region = daw_core::LoopRegion {
        enabled: true,
        start_tick: 960,
        end_tick: 4800,
    };
    app.project.transport.loop_region.enabled = false;
    if !held {
        app.project.transport.loop_region = region;
    }
    let mut t = daw_core::SharedTelemetry::new(48_000, 120., true).read_and_reset_peaks();
    t.playing = true;
    t.held_section = held.then_some(region);
    t.loop_wraps = 23;
    t.published_at_ns = 10_000_000_000;
    t.playhead_tick = 4560;
    t.playhead_sample = 114000;
    t.block_frames = 0;
    app.latest_telemetry = Some(t);
    app.transport.playhead_tick = t.playhead_tick;
    app.record_note_on(60, 90, t.published_at_ns);
    t.loop_wraps = 24;
    t.published_at_ns += 250_000_000;
    t.playhead_tick = 1200;
    t.playhead_sample = 30000;
    app.latest_telemetry = Some(t);
    app.transport.playhead_tick = t.playhead_tick;
    app.record_note_off(60, t.published_at_ns);
    app.project.transport.playing = false;
    app.transport.playhead_tick = 80_000;
    app.capture_retrospective_midi(1.);
    let clip = &app.project.track(keys).unwrap().clips[0];
    assert_eq!((clip.start_tick, clip.notes[0].duration_ticks), (4560, 480));
    assert_eq!(clip.length_ticks, 480);
}

#[test]
fn launching_a_cue_preserves_the_last_phrase_until_a_new_one_is_played() {
    // No recording session: these are notes a player can rescue retrospectively.
    let mut app = DawApp::new();
    app.project.tracks[0].armed = true;
    app.project.transport.playing = true;
    app.project.transport.loop_region.enabled = false;
    let mut t = SharedTelemetry::new(48_000, 120., false).read_and_reset_peaks();
    t.playing = true;
    t.published_at_ns = 10_000_000_000;
    t.playhead_tick = 960;
    t.playhead_sample = 24_000;
    app.latest_telemetry = Some(t);
    app.record_note_on(60, 110, t.published_at_ns);
    // The player releases a held note just after the cue's discontinuity.
    t.cue_launched = 7;
    t.playhead_tick = 15_360;
    t.playhead_sample = 384_000;
    t.published_at_ns += 250_000_000;
    app.latest_telemetry = Some(t);
    app.record_note_off(60, t.published_at_ns);
    let old = app.retro.phrase(3840);
    assert_eq!(old.len(), 2);
    assert_eq!(old[1].song_tick.unwrap() - old[0].song_tick.unwrap(), 480);
    // Only the next played onset starts a new phrase in the new section.
    app.record_note_on(68, 100, t.published_at_ns);
    let new = app.retro.phrase(3840);
    assert_eq!(new.len(), 1);
    assert_eq!(new[0].song_tick, Some(15_360));
}

#[test]
fn phrase_route_filters_and_same_key_on_two_ports_survive_save() {
    let mut app = DawApp::new();
    app.project = Project::default();
    for t in &mut app.project.tracks {
        t.armed = false;
    }
    let a = app.project.add_track("Upper").unwrap();
    let b = app.project.add_track("Lower").unwrap();
    for (id, port) in [(a, "A"), (b, "B")] {
        let t = app.project.track_mut(id).unwrap();
        t.midi_input_port = Some(port.into());
        t.midi_input_channel = Some(2);
        t.armed = true;
        t.monitor_input = true;
    }
    let ports = [(0, "A".into()), (1, "B".into())];
    let tempo = app.project.tempo_map();
    let send = |app: &mut DawApp, port, channel, event, ns| {
        app.remember_played_midi(
            event,
            MidiSource::Hardware { port, channel },
            ns,
            &tempo,
            &ports,
        );
    };
    let on = LiveMidiEvent::NoteOn {
        pitch: 62,
        velocity: 105,
    };
    send(&mut app, 0, 3, on, 0);
    assert!(
        !app.retro.has_notes(),
        "a rejected channel must not light Capture"
    );
    send(&mut app, 0, 2, on, 1_000_000_000);
    send(&mut app, 1, 2, on, 1_125_000_000);
    send(
        &mut app,
        1,
        2,
        LiveMidiEvent::ControlChange { cc: 1, value: 95 },
        1_200_000_000,
    );
    send(&mut app, 0, 2, LiveMidiEvent::AllNotesOff, 1_250_000_000);
    send(
        &mut app,
        1,
        2,
        LiveMidiEvent::NoteOff { pitch: 62 },
        1_625_000_000,
    );
    app.capture_retrospective_midi(4.);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("duet.overdaw.json");
    app.project.save_to_file(&path).unwrap();
    let p = Project::load_from_file(&path).unwrap();
    let first = &p.track(a).unwrap().clips[0];
    let second = &p.track(b).unwrap().clips[0];
    assert_eq!(first.notes.len(), 1);
    assert_eq!(second.notes.len(), 1);
    assert_eq!(first.notes[0].duration_ticks, 480);
    assert_eq!(second.notes[0].duration_ticks, 960);
    assert_eq!(
        first.start_tick, 0,
        "filtered traffic cannot move stopped notes off the cursor"
    );
    assert_eq!(second.start_tick - first.start_tick, 240);
    assert_eq!(second.notes[0].channel, Some(2));
    assert!(first.control_events.is_empty());
    assert_eq!(second.control_events.len(), 1);
    assert_eq!(second.control_events[0].value, 95);
}

#[test]
fn phrase_rescue_refuses_partial_layer_and_retries_after_restore() {
    let mut app = DawApp::new();
    app.project = Project::default();
    for t in &mut app.project.tracks {
        t.armed = false;
    }
    let a = app.project.add_track("A").unwrap();
    let b = app.project.add_track("B").unwrap();
    for id in [a, b] {
        let t = app.project.track_mut(id).unwrap();
        t.armed = true;
        t.monitor_input = true;
    }
    app.record_note_on(62, 80, 0);
    app.record_note_off(62, 6_000_000_000);
    let idx = app.project.tracks.iter().position(|t| t.id == b).unwrap();
    let gone = app.project.tracks.remove(idx);
    app.capture_retrospective_midi(1.0);
    assert!(app.retro.has_notes());
    assert!(app.project.track(a).unwrap().clips.is_empty());
    app.project.tracks.insert(idx, gone);
    app.capture_retrospective_midi(2.0);
    assert!(!app.retro.has_notes());
    for id in [a, b] {
        assert_eq!(
            app.project.track(id).unwrap().clips[0].notes[0].duration_ticks,
            11_520
        );
    }
}

#[test]
fn phrase_rescue_never_reuses_a_previous_documents_track_ids() {
    let mut app = DawApp::new();
    let tid = app.project.tracks[0].id;
    app.selected_track_id = Some(tid);
    app.record_note_on(65, 90, 0);
    app.record_note_off(65, 250_000_000);
    assert!(app.retro.has_notes());
    app.request_project_action(crate::project_files::ProjectAction::New, 1.);
    assert!(!app.retro.has_notes());
    app.capture_retrospective_midi(2.);
    assert!(app.project.tracks.iter().all(|t| t.clips.is_empty()));
}

#[test]
fn punch_starts_at_its_locator_not_the_cursor_with_or_without_preroll_and_loop() {
    const IN: u64 = 4_800;
    const OUT: u64 = 5_760;
    for (lead, count, loop_on) in [(0, 0, false), (1, 0, false), (0, 1, true), (1, 1, true)] {
        let mut app = DawApp::new();
        let track = app.project.tracks[0].id;
        app.project.tracks[0].armed = true;
        app.project.transport.bpm = 120.0;
        app.project.transport.loop_region = daw_core::LoopRegion {
            enabled: loop_on,
            start_tick: 0,
            end_tick: OUT,
        };
        app.project.transport.punch_region = crate::punch::both(IN, OUT);
        app.recording.pre_roll_bars = lead;
        app.recording.count_in_bars = count;
        app.recording.midi_overdub = false;
        let mut engine = crate::edit::tests::attach_engine(&mut app);
        // A late cursor must not shorten the take or use stale engine counters.
        set_midi_clock(&mut app, IN + 480);
        app.start_recording(0.);
        let seek = IN - u64::from(lead) * 3_840;
        assert_eq!(
            app.transport.playhead_tick, seek,
            "lead {lead}, count {count}"
        );
        let ctx = egui::Context::default();
        app.poll_recording(&ctx, 0.);
        assert!(
            !app.is_recording(),
            "stale playback did not activate capture"
        );
        app.record_note_on(33, 96, 1_000_000_000);
        app.record_note_off(33, 1_020_000_000);
        // Four audible count-in beats and exactly one bar of pre-roll at 120 BPM.
        let warmup = (usize::from(lead) + usize::from(count)) * 96_000;
        render_then_poll(&mut app, &mut engine, warmup + 1_200);
        assert!(
            matches!(
                app.recording.session.as_ref().unwrap().phase,
                RecordPhase::Recording { start_tick: IN, .. }
            ),
            "lead {lead}, count {count}"
        );
        let elapsed = 1_000_000_000;
        set_midi_clock(&mut app, IN);
        // The block has reached the cut but this key is a millisecond earlier:
        // do not silently pin it to the first sample of the saved take.
        app.record_note_on(38, 96, elapsed - 1_000_000);
        app.record_note_off(38, elapsed + 5_000_000);
        app.record_note_on(64, 96, elapsed + 20_000_000);
        app.record_note_off(64, elapsed + 110_000_000);
        render_then_poll(&mut app, &mut engine, 24_000);
        assert!(
            app.recording.session.is_none(),
            "both punch modes stop at Punch Out"
        );
        let reloaded = Project::from_json(&app.project.to_json_pretty().unwrap()).unwrap();
        let takes = &reloaded.track(track).unwrap().clips;
        assert_eq!(takes.len(), 1);
        assert_eq!(takes[0].start_tick, IN);
        assert_eq!(takes[0].length_ticks, OUT - IN);
        assert_eq!(takes[0].notes.len(), 1, "no pre-punch MIDI survived");
        assert_eq!(takes[0].notes[0].pitch, 64);
        assert_eq!(takes[0].notes[0].start_tick, 38);
        assert_eq!(reloaded.transport.loop_region.enabled, loop_on);
    }
}

#[test]
fn punch_commands_and_timing_lock_do_not_change_a_running_take() {
    let mut app = DawApp::new();
    let ctx = egui::Context::default();
    let track = app.project.tracks[0].id;
    app.project.transport.punch_region = crate::punch::both(480, 960);
    app.recording.session = Some(midi_recording_session(track));
    app.enforce_timing_lock(0.);
    for id in [
        crate::CommandId::TogglePunch,
        crate::CommandId::PunchSelection,
        crate::CommandId::PunchInPlayhead,
        crate::CommandId::PunchOutPlayhead,
    ] {
        assert!(!app.command_enabled(id, &ctx), "{id:?}");
        app.run_command(id, &ctx, 0.);
    }
    assert_eq!(
        app.project.transport.punch_region,
        crate::punch::both(480, 960)
    );
    app.project.transport.punch_region = crate::punch::both(20, 40);
    app.enforce_timing_lock(0.);
    assert_eq!(
        app.project.transport.punch_region,
        crate::punch::both(480, 960)
    );
}
#[test]
fn phrase_survives_filtered_note_after_stop() {
    let mut app = DawApp::new();
    app.project = Project::default();
    for t in &mut app.project.tracks {
        t.armed = false;
    }
    let a = app.project.add_track("Upper").unwrap();
    let b = app.project.add_track("Lower").unwrap();
    for (id, port) in [(a, "A"), (b, "B")] {
        let t = app.project.track_mut(id).unwrap();
        t.midi_input_port = Some(port.into());
        t.midi_input_channel = Some(2);
        t.armed = true;
        t.monitor_input = true;
    }
    let ports = [(0, "A".into()), (1, "B".into())];
    let tempo = app.project.tempo_map();
    let send = |app: &mut DawApp, port, channel, event, ns| {
        app.remember_played_midi(
            event,
            MidiSource::Hardware { port, channel },
            ns,
            &tempo,
            &ports,
        );
    };
    let on = LiveMidiEvent::NoteOn {
        pitch: 62,
        velocity: 105,
    };
    app.project.transport.playing = true;
    send(&mut app, 0, 2, on, 1_000_000_000);
    send(
        &mut app,
        0,
        2,
        LiveMidiEvent::NoteOff { pitch: 62 },
        1_200_000_000,
    );
    assert!(app.retro.has_notes());
    app.project.transport.playing = false;
    send(&mut app, 0, 3, on, 1_300_000_000);
    assert!(
        app.retro.has_notes(),
        "filtered note erased accepted phrase"
    );
}
#[test]
fn phrase_keeps_controller_lead_in_after_gap() {
    let mut b = RetrospectiveMidiBuffer::default();
    let on = LiveMidiEvent::NoteOn {
        pitch: 62,
        velocity: 105,
    };
    b.push(on, None, 0, None);
    b.push(
        LiveMidiEvent::NoteOff { pitch: 62 },
        None,
        200_000_000,
        None,
    );
    b.push(
        LiveMidiEvent::ControlChange { cc: 1, value: 20 },
        None,
        10_000_000_000,
        None,
    );
    b.push(on, None, 10_100_000_000, None);
    let phrase = b.phrase(3840);
    assert_eq!(phrase.len(), 2);
    assert_eq!(phrase[0].at_ns, 10_000_000_000);
    b.push(on, None, 16_000_000_000, None);
    assert_eq!(b.phrase(3840).len(), 3, "a held key spans the gap");
}

#[test]
fn coproducer_transport_cannot_interrupt_a_take_or_bypass_read_only() {
    use daw_mcp::tools::{LiveHostBackend, TransportCommand::*};
    let (mut app, id) = midi_test_app();
    let _engine = crate::edit::tests::attach_engine(&mut app);
    for recording in [true, false] {
        app.recording.session = recording.then(|| midi_recording_session(id));
        app.coproducer.read_only = !recording;
        let before = app.project.clone();
        let click = app.metronome.enabled;
        for cmd in [
            Play,
            Pause,
            TogglePlay,
            Stop,
            SeekTick(720),
            SetLoopEnabled(true),
            SetMetronome {
                enabled: Some(!click),
                gain: Some(0.5),
            },
        ] {
            let mut host = crate::coproducer::DawAppMcpAdapter {
                app: &mut app,
                ui_time: 1.,
            };
            let err = host.run_transport(cmd).unwrap_err();
            assert!(err.contains(if recording { "recording" } else { "Read-Only" }));
            assert_eq!(app.recording.session.is_some(), recording);
            assert_eq!(app.metronome.enabled, click);
            assert_eq!(app.project, before);
            assert_eq!(app.edits.undo_len(), 0);
        }
    }
}

#[test]
fn recording_audio_over_a_take_keeps_one_clip_and_one_undo_step_of_takes() {
    let mut app = DawApp::new();
    let dir = tempfile::tempdir().unwrap();
    app.doc.path = Some(dir.path().join("Song.overdaw.json"));
    let track_id = app.project.tracks[0].id;
    for (level, frames) in [(0.25_f32, 48_000), (0.5, 47_000)] {
        let samples = vec![level; frames * 2];
        let landed = app.commit_audio_take(
            track_id,
            0,
            &samples,
            48_000,
            0,
            &[],
            0,
            None,
            false,
            &[],
            None,
            None,
            0.0,
        );
        assert!(landed.is_ok());
    }
    let clips = &app.project.track(track_id).unwrap().audio_clips;
    assert_eq!(clips.len(), 1, "the first take must not keep sounding");
    assert_eq!((clips[0].takes.len(), clips[0].active_take), (2, 1));
    assert_ne!(clips[0].takes[0].file_path, clips[0].takes[1].file_path);
    assert_eq!(clips[0].file_path, clips[0].takes[1].file_path);
}

#[test]
fn replace_mode_midi_stacks_takes_and_overdub_mode_does_not() {
    let (mut app, id) = midi_test_app();
    for pitch in [60, 64] {
        let mut session = midi_recording_session(id);
        session.midi[0].notes.clear();
        app.recording.session = Some(session);
        set_midi_clock(&mut app, 0);
        let on = LiveMidiEvent::NoteOn {
            pitch,
            velocity: 100,
        };
        app.process_recording_batch(&mut [(tagged(0, 0, on), 100)], 1.0);
        app.finish_recording(2.0, true);
    }
    let clips = &app.project.track(id).unwrap().clips;
    assert_eq!(clips.len(), 1);
    assert_eq!((clips[0].takes.len(), clips[0].active_take), (2, 1));
    assert_eq!(
        clips[0].notes.iter().map(|n| n.pitch).collect::<Vec<_>>(),
        [64]
    );
    assert_eq!(clips[0].takes[0].notes[0].pitch, 60);
}

fn arm_follow_app() -> (DawApp, u64, u64) {
    let mut app = DawApp::new();
    while app
        .project
        .tracks
        .iter()
        .filter(|t| t.accepts_clips())
        .count()
        < 2
    {
        app.project.add_track("Extra").unwrap();
    }
    let ids: Vec<u64> = app
        .project
        .tracks
        .iter()
        .filter(|t| t.accepts_clips())
        .map(|t| t.id)
        .take(2)
        .collect();
    for track in &mut app.project.tracks {
        track.armed = false;
    }
    app.recording.arm_follows = true;
    app.selected_track_id = None;
    app.arm_selected_track();
    (app, ids[0], ids[1])
}

#[test]
fn undo_and_redo_leave_the_record_arm_on_the_selected_track() {
    let (mut app, a, b) = arm_follow_app();
    app.selected_track_id = Some(a);
    app.arm_selected_track();
    app.edit(crate::edit::Sync::NONE, |app| {
        app.project.track_mut(b).unwrap().name = "Renamed".into();
    });
    app.selected_track_id = Some(b);
    app.arm_selected_track();
    let armed = |app: &DawApp, id| app.project.track(id).unwrap().armed;
    assert!(armed(&app, b) && !armed(&app, a));
    assert!(app.perform_undo(0.0));
    app.arm_selected_track();
    assert!(armed(&app, b) && !armed(&app, a), "undo kept the arm on B");
    assert!(app.perform_redo(0.0));
    assert!(armed(&app, b) && !armed(&app, a), "redo kept the arm on B");
    app.jump_history(-1, 0.0);
    assert!(
        armed(&app, b) && !armed(&app, a),
        "history jump kept it too"
    );
}

#[test]
fn undo_and_redo_never_arm_a_track_when_none_is_armed() {
    let (mut app, a, _) = arm_follow_app();
    app.selected_track_id = Some(a);
    app.arm_selected_track();
    app.edit(crate::edit::Sync::NONE, |app| {
        app.project.track_mut(a).unwrap().name = "Renamed".into();
    });
    assert!(app.project.track(a).unwrap().armed);
    app.project.track_mut(a).unwrap().armed = false;
    app.accept_followed_arming();
    let armed = |app: &DawApp| app.project.tracks.iter().any(|t| t.armed);
    assert!(app.perform_undo(0.0));
    assert!(!armed(&app), "undo armed a track again");
    assert!(app.perform_redo(0.0));
    assert!(!armed(&app), "redo armed a track again");
    app.jump_history(-1, 0.0);
    assert!(!armed(&app), "a history jump armed a track again");
}

#[test]
fn undoing_a_deletion_brings_the_track_back_armed() {
    let (mut app, a, _) = arm_follow_app();
    app.selected_track_id = Some(a);
    app.arm_selected_track();
    app.edit(crate::edit::Sync::NONE, |app| {
        app.project.tracks.retain(|t| t.id != a);
    });
    assert!(app.project.tracks.iter().all(|t| !t.armed));
    assert!(app.perform_undo(0.0));
    assert!(app.project.track(a).unwrap().armed);
}

#[test]
fn a_track_selected_by_starting_a_drag_is_armed_once_the_drag_ends() {
    let (mut app, a, b) = arm_follow_app();
    app.selected_track_id = Some(a);
    app.arm_selected_track();
    app.selected_track_id = Some(b);
    let before = app.project.clone();
    app.edits.begin_frame(Some(before));
    app.edits.commit_frame(&mut app.project, true, false);
    assert!(app.edits.dragging());
    app.arm_selected_track();
    assert!(!app.project.track(b).unwrap().armed, "not mid-drag");
    app.edits.commit_frame(&mut app.project, false, false);
    app.arm_selected_track();
    assert!(app.project.track(b).unwrap().armed);
    assert!(!app.project.track(a).unwrap().armed);
}

/// Records over a one-bar loop (ticks 3840 to 7680, 2 s a pass) from
/// `start_tick`, stopping halfway through the third pass. Sample values
/// count recorded frames in seconds.
fn record_round_a_loop(start_tick: u64, offset_ms: f32) -> (DawApp, u64, tempfile::TempDir) {
    let (mut app, id) = midi_test_app();
    let dir = tempfile::tempdir().unwrap();
    app.doc.path = Some(dir.path().join("loop.overdaw.json"));
    app.recording.offset_ms = offset_ms;
    app.project.transport.loop_region =
        daw_core::LoopRegion::bars(1, 1, daw_core::TimeSignature::FOUR_FOUR, true);
    let latency = (offset_ms * 48.0) as usize;
    let first_pass = (7_680 - start_tick) as usize * 25;
    let frames = latency + first_pass + 96_000 + 48_000;
    let session = app.recording.session.as_mut().unwrap();
    session.midi.clear();
    session.phase = RecordPhase::Recording {
        start_tick,
        loop_len_ticks: 3_840,
        wrap_count: 0,
        last_raw_tick: 7_600,
        prev_playhead_tick: 7_600,
        audio_pass_frames: Vec::new(),
    };
    session.audio = Some(AudioTake {
        sample_rate: 48_000,
        started: true,
        // Song time in tens of seconds, heard `latency` frames late.
        samples: (0..frames)
            .flat_map(|i| [(i as f32 - latency as f32) / 480_000.0; 2])
            .collect(),
        ..Default::default()
    });
    for _ in 0..2 {
        app.transport.playhead_tick = 7_600;
        app.poll_loop_wraps();
        app.transport.playhead_tick = 3_850;
        app.poll_loop_wraps();
    }
    let _ = app.finish_recording(0.0, true);
    wait_for_recording(&mut app);
    assert!(app.recording.unsaved_takes.is_empty());
    (app, id, dir)
}

#[test]
fn loop_recording_from_the_middle_of_the_loop_makes_aligned_takes() {
    for (start_tick, offset_ms) in [(5_760, 0.0), (5_760, 10.0), (3_840, 10.0)] {
        let (app, id, _dir) = record_round_a_loop(start_tick, offset_ms);
        let clips = &app.project.track(id).unwrap().audio_clips;
        assert_eq!(clips.len(), 1, "from {start_tick}");
        let clip = &clips[0];
        assert_eq!((clip.start_tick, clip.length_ticks), (3_840, 3_840));
        let offsets: Vec<f64> = clip.takes.iter().map(|take| take.offset_secs).collect();
        assert_eq!(
            offsets,
            [0.0, 2.0, 4.0],
            "from {start_tick} at {offset_ms} ms"
        );
        assert_eq!(clip.active_take, 2);

        let audio = app
            .audio_cache
            .get_cached(std::path::Path::new(&clip.file_path))
            .unwrap();
        let heard = |frame: usize| audio.left_slice()[frame];
        let missing = (start_tick - 3_840) as usize * 25;
        if missing > 0 {
            // Silent until Record, bar the input latency's worth of sound
            // that was already on its way in.
            let latency = (offset_ms * 48.0) as usize;
            assert_eq!(heard(0), 0.0, "nothing was recorded before Record");
            assert_eq!(heard(missing - latency - 1), 0.0);
        }
        // Whatever the input latency, each pass starts with what was played
        // at the loop's first beat.
        for pass in 1..3 {
            let song = (pass * 96_000 - missing) as f32 / 480_000.0;
            assert!((heard(pass * 96_000) - song).abs() < 1e-4, "pass {pass}");
        }
    }
}

#[test]
fn loop_recording_started_before_the_loop_keeps_the_pickup_and_the_takes() {
    let (mut app, id, _dir) = record_round_a_loop(1_920, 0.0);
    let clips = &app.project.track(id).unwrap().audio_clips;
    let spans: Vec<(u64, u64, usize)> = clips
        .iter()
        .map(|clip| (clip.start_tick, clip.end_tick(), clip.takes.len()))
        .collect();
    assert_eq!(spans, [(1_920, 3_840, 0), (3_840, 7_680, 3)]);
    let offsets: Vec<f64> = clips[1].takes.iter().map(|take| take.offset_secs).collect();
    assert_eq!(offsets, [1.0, 3.0, 5.0], "the pickup is a second long");
    assert_eq!(clips[0].offset_secs, 0.0);
    assert_eq!(clips[0].source_window_secs, Some(1.0));
    app.perform_undo(1.0);
    assert!(app.project.track(id).unwrap().audio_clips.is_empty());
}

#[test]
fn recording_that_never_goes_round_the_loop_stays_one_clip() {
    let (mut app, id) = midi_test_app();
    let dir = tempfile::tempdir().unwrap();
    app.doc.path = Some(dir.path().join("loop.overdaw.json"));
    app.project.transport.loop_region =
        daw_core::LoopRegion::bars(1, 1, daw_core::TimeSignature::FOUR_FOUR, true);
    let session = app.recording.session.as_mut().unwrap();
    session.midi.clear();
    session.phase = RecordPhase::Recording {
        start_tick: 4_800,
        loop_len_ticks: 3_840,
        wrap_count: 0,
        last_raw_tick: 4_800,
        prev_playhead_tick: 4_800,
        audio_pass_frames: Vec::new(),
    };
    session.audio = Some(AudioTake {
        sample_rate: 48_000,
        started: true,
        samples: vec![0.125; 48_000],
        ..Default::default()
    });
    app.transport.playhead_tick = 5_760;
    let _ = app.finish_recording(0.0, true);
    wait_for_recording(&mut app);
    let clip = &app.project.track(id).unwrap().audio_clips[0];
    assert_eq!((clip.start_tick, clip.length_ticks), (4_800, 960));
    assert!(clip.takes.is_empty());
}

#[test]
fn midi_recorded_from_before_the_loop_makes_a_pickup_and_takes() {
    let mut app = DawApp::new();
    let id = app.project.tracks[0].id;
    app.project.tracks[0].armed = true;
    app.project.tracks[0].clips.clear();
    app.project.transport.loop_region = daw_core::LoopRegion {
        enabled: true,
        start_tick: 3_840,
        end_tick: 7_680,
    };
    app.transport.playhead_tick = 1_920;
    app.project.transport.playhead_tick = 1_920;
    app.recording.count_in_bars = 0;
    app.recording.midi_overdub = false;
    let _engine = crate::edit::tests::attach_engine(&mut app);
    app.start_recording(0.0);
    app.transport.playhead_tick = 2_880;
    app.record_note_on(48, 100, 0);
    // Held across the loop start.
    app.transport.playhead_tick = 4_000;
    app.record_note_off(48, 0);
    for pass in 0..3_u8 {
        app.transport.playhead_tick = 4_320;
        app.poll_loop_wraps();
        app.record_note_on(60 + pass, 100, 0);
        app.transport.playhead_tick = 4_800;
        app.record_note_off(60 + pass, 0);
        app.transport.playhead_tick = 7_600;
        app.poll_loop_wraps();
    }
    app.finish_recording_as_edit(1.0);

    let clips = &app.project.track(id).unwrap().clips;
    let notes = |notes: &[daw_core::MidiNote]| -> Vec<(u8, u64, u64)> {
        notes
            .iter()
            .map(|n| (n.pitch, n.start_tick, n.duration_ticks))
            .collect()
    };
    assert_eq!(clips.len(), 2);
    let (pickup, passes) = (&clips[0], &clips[1]);
    assert_eq!((pickup.start_tick, pickup.length_ticks), (0, 3_840));
    assert_eq!(notes(&pickup.notes), [(48, 2_880, 960)]);
    assert_eq!((passes.start_tick, passes.length_ticks), (3_840, 3_840));
    let takes: Vec<_> = passes.takes.iter().map(|take| notes(&take.notes)).collect();
    assert_eq!(
        takes,
        [
            vec![(48, 0, 160), (60, 480, 480)],
            vec![(61, 480, 480)],
            vec![(62, 480, 480)],
        ]
    );
    app.perform_undo(2.0);
    assert!(app.project.track(id).unwrap().clips.is_empty());
}

/// A MIDI take in progress on a saved song, with one finished and one held note.
fn midi_take_with_recovery(dir: &std::path::Path) -> (DawApp, u64, PathBuf) {
    let snapshot = dir.join("session.json");
    let (mut app, track) = midi_test_app();
    app.files.recovery = Some(daw_save::RecoveryStore::unlocked(snapshot.clone(), None));
    app.edits.mark_saved(app.project.clone(), &app.project);
    app.update_dirty_state();
    for (event, tick) in [
        (
            LiveMidiEvent::NoteOn {
                pitch: 60,
                velocity: 90,
            },
            0,
        ),
        (LiveMidiEvent::NoteOff { pitch: 60 }, 480),
        (
            LiveMidiEvent::NoteOn {
                pitch: 64,
                velocity: 90,
            },
            960,
        ),
    ] {
        app.record_midi_event(MidiSource::Local, event, tick);
    }
    app.transport.playhead_tick = 1_440;
    (app, track, snapshot)
}

#[test]
fn a_crash_during_a_midi_take_leaves_the_notes_in_the_recovery_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, track, snapshot) = midi_take_with_recovery(dir.path());
    let before = app.project.clone();
    let selected = (app.selected_track_id, app.selected_clip);
    app.poll_recovery(100.);
    app.reap_recovery_writer(true, 100.);
    // The song on screen is untouched, and the take goes on.
    assert!(app.recording.session.is_some());
    assert!(!daw_core::unsaved_change(&before, &app.project));
    assert_eq!(selected, (app.selected_track_id, app.selected_clip));

    let saved = daw_save::read_snapshot(&snapshot).expect("a snapshot of the take");
    let clips = |p: &Project| p.track(track).unwrap().clips.clone();
    let recovered = clips(&saved.project)
        .into_iter()
        .find(|c| clips(&before).iter().all(|b| b.id != c.id))
        .expect("the take is a clip in the recovered song");
    let mut pitches: Vec<u8> = recovered.notes.iter().map(|n| n.pitch).collect();
    pitches.sort_unstable();
    assert_eq!(pitches, [60, 64], "the held note is kept too");

    // Stopping lands the same take for real.
    assert!(app.finish_recording(101., true));
    assert_eq!(clips(&app.project).len(), clips(&before).len() + 1);
}

#[test]
fn a_cancelled_midi_take_is_not_offered_for_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _, snapshot) = midi_take_with_recovery(dir.path());
    app.poll_recovery(100.);
    app.reap_recovery_writer(true, 100.);
    assert!(snapshot.is_file());
    app.finish_recording(101., false);
    app.poll_recovery(102.);
    app.reap_recovery_writer(true, 102.);
    assert!(!snapshot.exists(), "the song has nothing unsaved");
}

#[test]
fn save_and_save_as_during_midi_take_preserve_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, track, snapshot) = midi_take_with_recovery(dir.path());
    let song = dir.path().join("working.overdaw.json");
    app.save_project_as(song.clone(), false, false, 1.);
    app.poll_pending_save(true, 1.);
    app.poll_recovery(100.);
    app.reap_recovery_writer(true, 100.);
    let before = daw_save::read_snapshot(&snapshot).unwrap();
    assert!(
        before.project.track(track).unwrap().clips.len()
            > app.project.track(track).unwrap().clips.len()
    );
    app.save_project_or_pick(false, 101.);
    app.poll_pending_save(true, 101.);
    assert!(app.recording.session.is_some());
    let moved = dir.path().join("moved.overdaw.json");
    app.save_project_as(moved.clone(), false, false, 102.);
    app.poll_pending_save(true, 102.);
    // Even before a new snapshot is written the old one must survive.
    assert_eq!(
        daw_save::read_snapshot(&snapshot).unwrap().project,
        before.project
    );
    app.poll_recovery(103.);
    app.reap_recovery_writer(true, 103.);
    let after = daw_save::read_snapshot(&snapshot).unwrap();
    assert_eq!(after.origin, Some(moved));
    assert_eq!(
        after.project.track(track).unwrap().clips,
        before.project.track(track).unwrap().clips
    );
}

#[test]
fn stopping_early_at_loop_start_preserves_later_midi() {
    for enabled in [false, true] {
        let (mut app, track) = midi_test_app();
        app.project.track_mut(track).unwrap().clips.clear();
        let old = app.project.add_clip(track, "Verse", 0, 3840).unwrap();
        app.project
            .add_note_with_channel(track, old, 72, 100, 2880, 240, None)
            .unwrap();
        app.project.transport.loop_region = daw_core::LoopRegion {
            enabled,
            start_tick: 0,
            end_tick: 3840,
        };
        let RecordPhase::Recording { loop_len_ticks, .. } =
            &mut app.recording.session.as_mut().unwrap().phase
        else {
            unreachable!()
        };
        *loop_len_ticks = if enabled { 3840 } else { 0 };
        app.record_midi_event(
            MidiSource::Local,
            LiveMidiEvent::NoteOn {
                pitch: 60,
                velocity: 100,
            },
            0,
        );
        app.record_midi_event(MidiSource::Local, LiveMidiEvent::NoteOff { pitch: 60 }, 480);
        app.transport.playhead_tick = 960;
        assert!(app.finish_recording(1., true));
        let pitches: Vec<_> = app
            .project
            .track(track)
            .unwrap()
            .clips
            .iter()
            .filter(|c| !c.muted)
            .flat_map(|c| c.notes.iter().map(|n| n.pitch))
            .collect();
        assert_eq!(
            pitches,
            [60, 72],
            "loop enabled = {enabled}, stopped before first wrap"
        );
    }
}

#[test]
fn stopping_early_at_loop_start_preserves_later_audio() {
    let (mut app, id) = midi_test_app();
    let dir = tempfile::tempdir().unwrap();
    app.doc.path = Some(dir.path().join("loop.overdaw.json"));
    app.project.transport.loop_region =
        daw_core::LoopRegion::bars(1, 1, daw_core::TimeSignature::FOUR_FOUR, true);
    app.project
        .add_audio_clip(id, "Later", "later.wav", 6720, 480)
        .unwrap();
    let session = app.recording.session.as_mut().unwrap();
    session.midi.clear();
    session.phase = RecordPhase::Recording {
        start_tick: 3_840,
        loop_len_ticks: 3_840,
        wrap_count: 0,
        last_raw_tick: 3_840,
        prev_playhead_tick: 3_840,
        audio_pass_frames: Vec::new(),
    };
    session.audio = Some(AudioTake {
        sample_rate: 48_000,
        started: true,
        samples: vec![0.125; 48_000],
        ..Default::default()
    });
    app.transport.playhead_tick = 4_800;
    let _ = app.finish_recording(0.0, true);
    wait_for_recording(&mut app);
    let clips = &app.project.track(id).unwrap().audio_clips;
    let clip = clips.iter().find(|c| c.start_tick == 3840).unwrap();
    assert!(
        clips.iter().any(|c| c.start_tick == 6720 && !c.muted),
        "later clip was muted, recorded length was {} ticks",
        clip.length_ticks
    );
    assert_eq!((clip.start_tick, clip.length_ticks), (3_840, 960));
    assert!(clip.takes.is_empty());
}

#[test]
fn input_loss_keeps_captured_audio_and_midi_together() {
    let (mut app, track) = midi_test_app();
    let dir = tempfile::tempdir().unwrap();
    app.doc.path = Some(dir.path().join("input.overdaw.json"));
    app.recording.session = Some(midi_recording_session(track));
    app.recording.session.as_mut().unwrap().audio = Some(AudioTake {
        sample_rate: 48_000,
        started: true,
        samples: vec![0.25; 48_000],
        ..Default::default()
    });
    app.transport.playhead_tick = 960;
    app.handle_input_loss(1.);
    assert!(app.recording.session.is_none());
    assert!(
        app.status_messages_for_test()
            .iter()
            .any(|msg| msg.contains("audio input was lost"))
    );
    wait_for_recording(&mut app);
    let t = app.project.track(track).unwrap();
    assert_eq!(t.audio_clips[0].length_ticks, 960);
    assert_eq!(t.clips[0].notes[0].pitch, 60);
    assert_eq!(app.edits.undo_len(), 1);
}

#[test]
fn losing_a_monitored_input_does_not_stop_midi_only_recording() {
    let (mut app, _) = midi_test_app();
    app.recording.monitor_audio = true;
    app.handle_input_loss(1.);
    assert!(!app.recording.monitor_audio);
    assert!(app.is_recording());
}
