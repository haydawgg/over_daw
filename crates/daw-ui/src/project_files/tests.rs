//! Tests of the File menu workflows: open, save, recovery, export.

use daw_save::{RecoverySnapshot, RecoveryStore};

use super::*;

#[test]
fn missing_media_checks_inactive_takes_even_without_a_cached_failure() {
    let dir = tempfile::tempdir().unwrap();
    let present = dir.path().join("current.wav");
    let missing = dir.path().join("alternate.wav");
    std::fs::write(&present, b"readable").unwrap();
    let mut app = DawApp::new();
    let t = app.project.tracks[0].id;
    let id = app
        .project
        .add_audio_clip(t, "active", present.to_string_lossy(), 0, 480)
        .unwrap();
    app.project
        .audio_clip_mut(t, id)
        .unwrap()
        .takes
        .push(daw_core::AudioTake {
            recording_gaps: Vec::new(),
            recording_errors: 0,
            name: "alt".into(),
            file_path: missing.to_string_lossy().into_owned(),
            offset_secs: 0.,
        });
    app.files.show_missing_media = true;
    let ctx = egui::Context::default();
    for _ in 0..100 {
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.draw_missing_media(ui.ctx())
        });
        output.textures_delta.clear();
        let scan = app.files.media_scan.as_ref().unwrap();
        if let Some(paths) = &scan.missing {
            assert_eq!(paths, &[missing]);
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("media check did not finish");
}

#[test]
fn cancel_collect_cannot_rewrite_the_next_save() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("external.wav");
    std::fs::write(&original, b"sample").unwrap();
    let folder = dir.path().join("song");
    std::fs::create_dir(&folder).unwrap();
    let mut app = DawApp::new();
    app.files.background_saves = true;
    let track = app.project.tracks[0].id;
    let clip = app
        .project
        .add_audio_clip(track, "Audio", original.to_string_lossy(), 0, 480)
        .unwrap();
    app.collect_all_media(0.);
    assert!(matches!(
        app.files.picker,
        Some(FilePicker::CollectProject(_))
    ));
    export_picker_result(&mut app, &egui::Context::default(), None);
    app.save_project_as(folder.join("project.json"), false, false, 0.);
    app.poll_pending_save(true, 0.);
    assert!(!folder.join("Media/external.wav").exists());
    assert_eq!(
        Path::new(&app.project.audio_clip(track, clip).unwrap().file_path),
        original
    );
    assert!(folder.join("project.json").exists());
}

#[test]
fn record_starter_respects_tested_input() {
    let mut app = DawApp::new();
    app.recording.input_channel_map = daw_engine::InputChannelMap::Mono(1);
    app.apply_project_action(ProjectAction::Starter(crate::demo::Starter::Record), 0.);
    let t = app.project.tracks.iter().find(|t| t.armed).unwrap();
    assert_eq!(t.input_source, daw_core::TrackInputSource::AudioMono(1));
    assert!(!t.monitor_input);
}

fn finish_collecting(app: &mut DawApp) {
    for _ in 0..2_000 {
        app.poll_collecting(0.05);
        if app.collect_progress().is_none() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("Collect All did not finish");
}

/// A saved song in its own folder that plays `external.wav` from outside
/// it, with Collect All copying in the background.
fn collecting_app(dir: &Path) -> (DawApp, u64, PathBuf) {
    let external = dir.join("external.wav");
    std::fs::write(&external, b"sample").unwrap();
    let folder = dir.join("song");
    std::fs::create_dir(&folder).unwrap();
    let song = folder.join("Song.overdaw.json");
    let mut app = DawApp::new();
    let track = app.project.tracks[0].id;
    app.project
        .add_audio_clip(track, "Audio", external.to_string_lossy(), 0, 960)
        .unwrap();
    app.save_project_as(song, false, false, 0.0);
    assert!(!app.edits.is_dirty());
    app.files.background_saves = true;
    app.collect_all_media(0.0);
    assert!(app.collect_progress().is_some(), "copying, window free");
    (app, track, folder)
}

#[test]
fn collect_all_copies_in_the_background_and_keeps_edits_made_meanwhile() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, track, folder) = collecting_app(dir.path());
    let external = dir.path().join("external.wav");
    let clip = app.project.track(track).unwrap().audio_clips[0].id;
    assert_eq!(
        Path::new(&app.project.audio_clip(track, clip).unwrap().file_path),
        external,
        "nothing changes until the copies are there"
    );
    // Work goes on: a new name, and another file from outside.
    let second = dir.path().join("second.wav");
    std::fs::write(&second, b"more").unwrap();
    app.edit(crate::edit::Sync::NONE, |app| {
        app.project.track_mut(track).unwrap().name = "Renamed".into();
        app.project
            .add_audio_clip(track, "Late", second.to_string_lossy(), 1_920, 960)
            .unwrap();
    });
    app.collect_all_media(0.01);
    finish_collecting(&mut app);
    assert!(app.poll_pending_save(true, 0.1));
    assert!(!app.edits.is_dirty());
    let saved = Project::load_from_file(&folder.join("Song.overdaw.json")).unwrap();
    let saved = saved.track(track).unwrap();
    assert_eq!(saved.name, "Renamed");
    let media = folder.join("Media");
    assert_eq!(
        std::fs::read(media.join("external.wav")).unwrap(),
        b"sample"
    );
    assert_eq!(std::fs::read(media.join("second.wav")).unwrap(), b"more");
    assert_eq!(
        std::fs::read_dir(&media).unwrap().count(),
        2,
        "no duplicates"
    );
    for clip in &app.project.track(track).unwrap().audio_clips {
        assert_eq!(Path::new(&clip.file_path).parent(), Some(media.as_path()));
    }
}

#[test]
fn cancelling_collect_all_leaves_the_song_and_its_folder_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _, folder) = collecting_app(dir.path());
    let before = app.project.clone();
    app.cancel_collecting();
    finish_collecting(&mut app);
    assert_eq!(app.project, before);
    assert!(!app.edits.is_dirty());
    assert_eq!(
        std::fs::read_dir(folder.join("Media")).map_or(0, Iterator::count),
        0
    );
    assert!(
        app.status_messages_for_test()
            .contains(&"Collect All cancelled".into())
    );
    // And it can be started again.
    app.collect_all_media(0.2);
    finish_collecting(&mut app);
    assert!(folder.join("Media/external.wav").exists());
}

#[test]
fn a_song_saved_elsewhere_during_collect_all_is_not_pointed_at_the_old_folder() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, track, folder) = collecting_app(dir.path());
    app.save_project_as(dir.path().join("Moved.overdaw.json"), false, false, 0.0);
    app.poll_pending_save(true, 0.0);
    finish_collecting(&mut app);
    assert_eq!(
        Path::new(&app.project.track(track).unwrap().audio_clips[0].file_path),
        dir.path().join("external.wav")
    );
    assert_eq!(std::fs::read_dir(folder.join("Media")).unwrap().count(), 0);
    assert!(
        app.status_messages_for_test()
            .iter()
            .any(|msg| msg.contains("Choose Collect All again"))
    );
}

#[test]
fn collect_all_holds_off_closing_and_switching_songs() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _, _) = collecting_app(dir.path());
    let before = app.project.clone();
    app.request_project_action(ProjectAction::New, 0.0);
    assert_eq!(app.project, before);
    assert!(app.files.pending_action.is_none());
    // Hold the finished copies back, as a drag does.
    let snapshot = app.project.clone();
    app.edits.begin_frame(Some(snapshot));
    app.edits.commit_frame(&mut app.project, true, false);
    let ctx = egui::Context::default();
    let mut input = egui::RawInput::default();
    input
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .events
        .push(egui::ViewportEvent::Close);
    let mut output = ctx.run_ui(input, |ui| app.poll_file_jobs(ui.ctx(), 0.0));
    output.textures_delta.clear();
    assert!(
        output.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .contains(&egui::ViewportCommand::CancelClose)
    );
    assert!(app.files.pending_action.is_none() && !app.files.closing);
    app.edits.commit_frame(&mut app.project, false, false);
    finish_collecting(&mut app);
}

#[test]
fn collect_all_reserves_missing_references_and_warns_after_background_save() {
    for external_first in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("song");
        let project_path = folder.join("project.overdaw.json");
        let missing = folder.join("Media").join("kick.wav");
        let external = dir.path().join("kick.wav");
        std::fs::write(&external, b"different kick").unwrap();
        let mut app = DawApp::new();
        app.files.background_saves = true;
        app.doc.path = Some(project_path.clone());
        let track = app.project.tracks[0].id;
        let mut sources = [&external, &missing];
        if !external_first {
            sources.reverse();
        }
        for (index, source) in sources.into_iter().enumerate() {
            app.project
                .add_audio_clip(
                    track,
                    "Kick",
                    source.to_string_lossy(),
                    index as u64 * 960,
                    960,
                )
                .unwrap();
        }
        app.collect_all_media(0.0);
        finish_collecting(&mut app);
        app.poll_pending_save(true, 0.1);
        assert!(!missing.exists());
        assert_eq!(
            std::fs::read(folder.join("Media").join("kick (2).wav")).unwrap(),
            b"different kick"
        );
        let saved = Project::load_from_file(&project_path).unwrap();
        let clips = &saved.track(track).unwrap().audio_clips;
        assert_ne!(clips[0].file_path, clips[1].file_path);
        assert!(
            app.status_messages_for_test()
                .iter()
                .any(|msg| msg.contains("is missing") && msg.contains("kick.wav"))
        );
    }
}

/// A store writing this session's snapshot to `new_path`, with
/// `old_path` as the pending previous snapshot, without file locks.
fn recovery_with_previous(new_path: PathBuf, old_path: PathBuf) -> RecoveryStore {
    RecoveryStore::unlocked(new_path, Some(old_path))
}

fn write_snapshot(path: &Path, project: Project) {
    let snapshot = RecoverySnapshot {
        origin: None,
        origin_modified: None,
        origin_stamp: None,
        project,
    };
    std::fs::write(path, serde_json::to_vec(&snapshot).unwrap()).unwrap();
}

#[test]
fn setup_picker_resolves_relative_instruments_before_detaching_the_document() {
    use daw_engine::sample_refs::{SampleRef, pack_sampler_ref_state, project_sample_paths};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Source.overdaw.json");
    let mut source = Project::demo_4bar();
    source.tracks[0].clap_instrument = Some(daw_core::ClapPluginConfig {
        bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
        plugin_id: daw_plugins::SAMPLER_ID.to_owned(),
        state_blob: pack_sampler_ref_state(&[], &SampleRef::whole("Media/kick.wav"), None).into(),
        ..Default::default()
    });
    source.save_to_file(&path).unwrap();
    let mut app = DawApp::new();
    app.files.active_picker = Some(ActivePicker {
        request: FilePicker::SetupFromStart,
        future: Box::pin(std::future::ready(Some(path.into()))),
    });
    app.run_file_picker(
        &egui::Context::default(),
        &eframe::Frame::_new_kittest(),
        0.,
    );
    assert_eq!(app.project.name, "Untitled");
    assert!(app.doc.path.is_none());
    let samples = project_sample_paths(&app.project);
    assert_eq!(samples.len(), 1);
    assert_eq!(Path::new(&samples[0]), dir.path().join("Media/kick.wav"));
}

#[test]
fn cancelling_open_returns_only_to_the_screen_that_launched_it() {
    for (request, from_start) in [
        (FilePicker::OpenFromStart, true),
        (FilePicker::SetupFromStart, true),
        (FilePicker::OpenProject, false),
    ] {
        let mut app = DawApp::new();
        app.edits.mark_unsaved();
        app.files.active_picker = Some(ActivePicker {
            request,
            future: Box::pin(std::future::ready(None)),
        });
        let frame = eframe::Frame::_new_kittest();
        app.run_file_picker(&egui::Context::default(), &frame, 0.0);
        assert!(!app.files.modal_open());
        assert_eq!(app.start_screen_visible(), from_start);
        assert!(app.edits.is_dirty());
    }
}

#[test]
fn native_picker_and_recovery_block_keys_only_while_pending() {
    let dir = tempfile::tempdir().unwrap();
    let mut files = FileWorkflow {
        active_picker: Some(ActivePicker {
            request: FilePicker::OpenProject,
            future: Box::pin(std::future::pending()),
        }),
        ..Default::default()
    };
    assert!(files.modal_open());
    files.active_picker = None;
    assert!(!files.modal_open());
    files.recovery = Some(recovery_with_previous(
        dir.path().join("new.json"),
        dir.path().join("old.json"),
    ));
    assert!(files.modal_open());
    files.recovery.as_mut().unwrap().forget_previous();
    assert!(!files.modal_open());
}

#[test]
fn recovery_restore_writes_new_snapshot_and_deletes_old_once() {
    let dir = tempfile::tempdir().unwrap();
    let old_path = dir.path().join("session-old.json");
    let mut recovered = Project::demo_4bar();
    recovered.name = "Recovered song".to_owned();
    write_snapshot(&old_path, recovered);

    // Discovery finds the crashed session's snapshot and locks it.
    let recovery = RecoveryStore::discover_in(dir.path()).unwrap();
    assert_eq!(recovery.previous(), Some(old_path.as_path()));
    assert!(recovery.holds_previous_lock());
    let new_path = recovery.path().to_owned();
    let mut app = DawApp::new();
    app.files.recovery = Some(recovery);
    app.restore_recovery_snapshot(&old_path, 0.0);

    assert_eq!(app.project.name, "Recovered song");
    let recovery = app.files.recovery.as_ref().unwrap();
    assert!(
        recovery.previous().is_none(),
        "previous cleared: the dialog cannot loop"
    );
    assert!(!recovery.holds_previous_lock(), "lock released on success");
    assert!(!old_path.exists(), "old snapshot deleted once replaced");
    let new_snapshot: RecoverySnapshot =
        serde_json::from_slice(&std::fs::read(&new_path).unwrap()).unwrap();
    assert_eq!(new_snapshot.project.name, "Recovered song");
}

#[test]
fn recovering_a_snapshot_older_than_its_saved_song_restores_an_untitled_copy() {
    let dir = tempfile::tempdir().unwrap();
    let song = dir.path().join("Song.overdaw.json");
    Project::demo_4bar().save_to_file(&song).unwrap();
    let recorded = daw_save::file_modified_nanos(&song).unwrap();
    let old_path = dir.path().join("session-old.json");
    let mut recovered = Project::demo_4bar();
    recovered.name = "Crashed edits".to_owned();
    let snapshot = RecoverySnapshot {
        origin: Some(song.clone()),
        origin_modified: Some(recorded),
        origin_stamp: None,
        project: recovered,
    };
    std::fs::write(&old_path, serde_json::to_vec(&snapshot).unwrap()).unwrap();
    // Another window saves the same song after the crash.
    std::fs::File::options()
        .write(true)
        .open(&song)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5))
        .unwrap();
    let mut app = DawApp::new();
    app.files.recovery = Some(recovery_with_previous(
        dir.path().join("session-new.json"),
        old_path.clone(),
    ));
    app.restore_recovery_snapshot(&old_path, 0.0);
    assert_eq!(app.project.name, "Crashed edits");
    assert_eq!(app.doc.path, None, "Save must not overwrite the newer song");
}

#[test]
fn recovery_restore_keeps_old_snapshot_when_the_new_write_fails() {
    let dir = tempfile::tempdir().unwrap();
    let old_path = dir.path().join("session-old.json");
    // The new snapshot's parent is a regular file: its write must fail.
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"x").unwrap();
    let new_path = blocker.join("session-new.json");
    let mut recovered = Project::demo_4bar();
    recovered.name = "Recovered song".to_owned();
    write_snapshot(&old_path, recovered);

    let mut app = DawApp::new();
    app.files.recovery = Some(recovery_with_previous(new_path, old_path.clone()));
    app.restore_recovery_snapshot(&old_path, 0.0);

    assert_eq!(
        app.project.name, "Recovered song",
        "the edits are still restored live"
    );
    assert!(
        app.files.recovery.as_ref().unwrap().previous().is_none(),
        "the modal does not reopen"
    );
    assert!(
        old_path.exists(),
        "old snapshot kept when the new write fails"
    );
    assert!(
        app.status_messages_for_test()
            .iter()
            .any(|msg| msg.contains("previous snapshot was kept")),
        "user is warned: {:?}",
        app.status_messages_for_test()
    );
}

#[test]
fn stem_filenames_are_sanitized_and_numbered_uniquely() {
    assert_eq!(stem_filename("Lead Synth"), "Lead Synth");
    assert_eq!(stem_filename("A/B:C*D?E\"F<G>H|I"), "A_B_C_D_E_F_G_H_I");
    assert_eq!(stem_filename("..."), "Track");
    assert_eq!(stem_filename("  "), "Track");
    assert_eq!(stem_filename("Name...  "), "Name");

    let mut app = DawApp::new();
    let first = app.project.tracks[0].id;
    let second = app.project.add_track("Track 1").unwrap();
    // A rename can repeat a name even though new tracks never do.
    app.project.track_mut(first).unwrap().name = "Track 1".to_owned();
    app.project.track_mut(second).unwrap().name = "Track 1".to_owned();
    app.files.export.destination = Some(PathBuf::from("/tmp/stems"));
    app.files.export.stem_selection.insert(first);
    app.files.export.stem_selection.insert(second);
    let items = app.files.export.stem_items(&app.project);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].1, PathBuf::from("/tmp/stems/01 - Track 1.wav"));
    assert_eq!(items[1].1, PathBuf::from("/tmp/stems/02 - Track 1.wav"));
    assert_eq!(items[0].0, first);
    assert_eq!(items[1].0, second);
}

#[test]
fn stem_approval_is_one_shot_and_bound_to_exact_outputs() {
    let mut app = DawApp::new();
    let track = app.project.tracks[0].id;
    let export = &mut app.files.export;
    export.choose_preset(ExportPreset::Stems);
    let dir = tempfile::tempdir().unwrap();
    export.destination = Some(dir.path().to_owned());
    export.stem_selection.insert(track);
    let first = export.stem_items(&app.project);
    std::fs::write(&first[0].1, b"mix").unwrap();
    let approve = || StemApproval {
        items: first.clone(),
        existing: existing_stems(&first),
    };
    export.approved_stems = Some(approve());
    assert_eq!(
        export.take_stem_approval(&first).unwrap(),
        existing_stems(&first)
    );
    assert!(export.take_stem_approval(&first).is_err());

    export.approved_stems = Some(approve());
    app.project.track_mut(track).unwrap().name = "Renamed".to_owned();
    let renamed = export.stem_items(&app.project);
    std::fs::write(&renamed[0].1, b"other mix").unwrap();
    assert!(export.take_stem_approval(&renamed).is_err());
    assert!(export.take_stem_approval(&first).is_err());
}

#[test]
fn stem_approval_excludes_new_collisions_in_the_same_selection() {
    let dir = tempfile::tempdir().unwrap();
    let mut export = ExportDialog::default();
    let items = vec![(1, dir.path().join("A.wav")), (2, dir.path().join("B.wav"))];
    std::fs::write(&items[0].1, b"old A").unwrap();
    let approve = || StemApproval {
        items: items.clone(),
        existing: existing_stems(&items),
    };
    export.approved_stems = Some(approve());
    assert_eq!(
        export.take_stem_approval(&items).unwrap(),
        BTreeSet::from([items[0].1.clone()])
    );

    export.approved_stems = Some(approve());
    std::fs::write(&items[1].1, b"new B").unwrap();
    assert!(matches!(
        export.take_stem_approval(&items),
        Err(ExportError::DestinationExists)
    ));
    assert!(export.approved_stems.is_none());
}

#[test]
fn safe_export_keeps_its_project_until_the_worker_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = egui::Context::default();
    let mut app = DawApp::new();
    let other = dir.path().join("other.overdaw.json");
    empty_project().save_to_file(&other).unwrap();
    app.replace_project(Project::demo_4bar(), None, false, 0.);
    let generation = app.doc.generation;
    let dest = dir.path().join("mix.wav");
    app.files.export.choose_preset(ExportPreset::Wav);
    app.files.export.destination = Some(dest.clone());
    // Use the real renderer and job channel. A libtest executable
    // cannot relaunch itself as the desktop --render-wav worker.
    let (tx, rx) = mpsc::channel();
    app.files.export.bound_generation = generation;
    app.files.export.state = ExportState::Rendering(rx);
    let project = app.project.clone();
    let config = app.files.export.config;
    let output = dest.clone();
    let render = std::thread::spawn(move || {
        tx.send(daw_engine::export_project_to_audio(
            &project,
            &output,
            config,
            daw_engine::ExportOptions::default(),
        ))
        .unwrap();
    });

    // Hiding the dialog, or asking for cancellation before the worker
    // acknowledges it, must not release the project lock early.
    app.files.export.open = false;
    app.request_project_action(ProjectAction::Open(other.clone()), 0.1);
    let held = app.doc.generation == generation && app.files.pending_action.is_none();
    let switch_notice = app.toast_state().0;
    app.files
        .export
        .cancel
        .store(true, std::sync::atomic::Ordering::Relaxed);
    app.request_project_action(ProjectAction::New, 0.15);
    render.join().unwrap();
    app.poll_file_jobs(&ctx, 0.2);
    assert_eq!(app.doc.generation, generation);
    assert!(held, "the old job must never run across a project switch");
    assert!(switch_notice.unwrap().contains("cancel the export"));
    assert!(app.toast_state().0.unwrap().starts_with("Exported "));
    assert!(matches!(
        app.files.export.state,
        ExportState::Finished(Ok(_))
    ));
    assert!(dest.is_file());
    app.request_project_action(ProjectAction::Open(other.clone()), 0.3);
    assert_eq!(app.doc.path, Some(other));
    assert!(app.files.export.destination.is_none());
}

#[test]
fn safe_export_does_not_start_during_an_unsaved_changes_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = DawApp::new();
    app.project.name = "Working copy".into();
    app.update_dirty_state();
    app.request_project_action(ProjectAction::New, 0.0);
    assert!(app.files.pending_action.is_some());
    app.files.export.destination = Some(dir.path().join("bounce.wav"));
    app.start_wav_export(false, egui::Context::default());
    assert!(!app.files.export.is_running());
    assert!(app.files.pending_action.is_some());
}

#[test]
fn successful_stem_export_does_not_authorize_the_next_selection() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = DawApp::new();
    let drums = app.project.tracks[0].id;
    app.project.track_mut(drums).unwrap().name = "Drums".to_owned();
    let bass = app.project.add_track("Bass").unwrap();
    let export = &mut app.files.export;
    export.choose_preset(ExportPreset::Stems);
    export.destination = Some(dir.path().to_owned());
    export.stem_selection.insert(drums);
    export.bound_generation = app.doc.generation;
    let (tx, rx) = mpsc::channel();
    export.state = ExportState::Rendering(rx);
    tx.send(Ok(ExportSummary {
        frames_written: 48_000,
        duration_secs: 1.0,
        peak_amplitude: 0.5,
        latency_capped: false,
        omissions: vec![],
    }))
    .unwrap();
    let ctx = egui::Context::default();
    app.poll_file_jobs(&ctx, 0.0);
    assert!(matches!(
        app.files.export.state,
        ExportState::Finished(Ok(_))
    ));

    let existing = dir.path().join("01 - Bass.wav");
    std::fs::write(&existing, b"previous mix").unwrap();
    app.files.export.stem_selection = [bass].into_iter().collect();
    app.start_wav_export(false, ctx);
    assert!(matches!(
        app.files.export.state,
        ExportState::Finished(Err(ExportError::DestinationExists))
    ));
    assert_eq!(std::fs::read(existing).unwrap(), b"previous mix");
}

#[test]
fn sharing_presets_render_decodable_stereo() {
    let project = Project::demo_4bar();
    let dir = tempfile::tempdir().unwrap();
    for preset in [ExportPreset::Wav, ExportPreset::Mp3] {
        if preset == ExportPreset::Mp3 && !daw_engine::ffmpeg_available() {
            continue;
        }
        let mut e = ExportDialog::default();
        e.choose_preset(preset);
        let rate = e.config.sample_rate;
        let path = dir
            .path()
            .join(format!("mix.{}", e.config.effective_format().extension()));
        let summary = daw_engine::export_project_to_audio(
            &project,
            &path,
            e.config,
            daw_engine::ExportOptions::default(),
        )
        .unwrap();
        let audio = daw_engine::decode_audio_file(&path).unwrap();
        assert_eq!(audio.sample_rate, rate);
        assert_eq!(audio.left_slice().len(), audio.right_slice().len());
        assert!(audio.left_slice().iter().any(|s| s.abs() > 0.001));
        let padding = if preset == ExportPreset::Mp3 { 2304 } else { 0 };
        assert!((audio.frame_count() as u64).abs_diff(summary.frames_written) <= padding);
    }
}
#[test]
fn presets_preserve_range_and_invalidate_incompatible_destinations() {
    let mut e = ExportDialog::default();
    e.config.range = ExportRange::LoopRegion;
    e.choose_preset(ExportPreset::Wav);
    assert_eq!(
        e.config.effective_format(),
        ExportFormat::Wav(WavFormat::Pcm24)
    );
    e.destination = Some("old.wav".into());
    e.overwrite_mix = true;
    e.choose_preset(ExportPreset::Mp3);
    assert_eq!(
        e.config.effective_format(),
        ExportFormat::Mp3 { bitrate_kbps: 320 }
    );
    assert!(e.destination.is_none() && !e.overwrite_mix);
    e.choose_preset(ExportPreset::Stems);
    assert_eq!(e.mode, ExportMode::Stems);
    assert_eq!(e.config.range, ExportRange::LoopRegion);
}
fn export_picker_result(app: &mut DawApp, ctx: &egui::Context, path: Option<PathBuf>) {
    app.files.active_picker = Some(ActivePicker {
        request: app
            .files
            .picker
            .take()
            .unwrap_or_else(|| app.files.export.picker()),
        future: Box::pin(std::future::ready(path.map(Into::into))),
    });
    app.run_file_picker(ctx, &eframe::Frame::_new_kittest(), 0.);
    assert!(!app.files.export.start_after_pick);
    assert!(!app.files.modal_open());
}

// Use the actual painted button location; a node below the viewport
// must not pass this check merely because it is in the accessibility tree.
fn export_control(app: &mut DawApp, ctx: &egui::Context, text: &str, click: bool) {
    export_control_at(app, ctx, text, click, egui::vec2(768., 432.));
}
fn export_control_at(
    app: &mut DawApp,
    ctx: &egui::Context,
    text: &str,
    click: bool,
    size: egui::Vec2,
) {
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
    let mut draw = |events| {
        let mut frame = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            },
            |_| app.draw_export_dialog(ctx),
        );
        frame.textures_delta.clear();
        frame.shapes
    };
    for _ in 0..3 {
        draw(vec![]);
    }
    let at = draw(vec![])
        .iter()
        .find_map(|shape| {
            let egui::Shape::Text(t) = &shape.shape else {
                return None;
            };
            let bounds = t.visual_bounding_rect();
            ((t.galley.text() == text || (!click && t.galley.text().contains(text)))
                && screen.intersect(shape.clip_rect).contains_rect(bounds))
            .then(|| bounds.center())
        })
        .unwrap_or_else(|| panic!("not visible: {text}"));
    if click {
        draw(vec![egui::Event::PointerMoved(at)]);
        for pressed in [true, false] {
            draw(vec![egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
    }
}

#[test]
fn keyboard_layout_compact_existing_destination_keeps_recovery_and_primary_visible() {
    let size = egui::vec2(384., 216.);
    let mut app = DawApp::new();
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    app.files.export.open = true;
    app.files.export.destination = Some("Song.wav".into());
    app.files.export.existing_mix = true;

    export_control_at(&mut app, &ctx, "Use next version", false, size);
    export_control_at(&mut app, &ctx, "Advanced", true, size);
    export_control_at(&mut app, &ctx, "Song.wav", false, size);
    export_control_at(&mut app, &ctx, "Use next version", false, size);
    export_control_at(&mut app, &ctx, "Replace existing file", true, size);
    assert!(app.files.export.overwrite_mix);
    export_control_at(&mut app, &ctx, "Replace & export", false, size);
    export_control_at(&mut app, &ctx, "Replace existing file", true, size);
    assert!(!app.files.export.overwrite_mix);
    export_control_at(&mut app, &ctx, "Choose another file…", true, size);
    assert!(app.files.picker.is_some() && !app.files.export.start_after_pick);
}

#[test]
fn export_next_version_keeps_settings_and_protects_a_late_arrival() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir
        .path()
        .join("Working bounces for the album with a deliberately long folder name");
    std::fs::create_dir(&folder).unwrap();
    let mix = folder.join("Song.wav");
    let second = folder.join("Song v2.wav");
    let third = folder.join("Song v3.wav");
    std::fs::write(&mix, b"original").unwrap();
    std::fs::write(&second, b"previous").unwrap();
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let mut app = DawApp::new();
    app.run_command(crate::CommandId::ExportAudio, &ctx, 0.);
    app.files.export.choose_preset(ExportPreset::Wav);
    app.files.export.config.range = ExportRange::LoopRegion;
    app.files.export.metadata.artist = "The Session".into();
    let settings = app.files.export.config;
    export_control(&mut app, &ctx, "Choose destination…", true);
    export_picker_result(&mut app, &ctx, Some(mix.clone()));
    assert!(app.files.export.overwrite_mix);
    export_control(&mut app, &ctx, "Use next version", true);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while app.files.export.destination.as_ref() != Some(&third) {
        assert!(std::time::Instant::now() < deadline, "no new filename");
        app.files.export.poll_mix_version();
        std::thread::yield_now();
    }
    let visible_name = format!("…{}Song v3.wav", std::path::MAIN_SEPARATOR);
    export_control(&mut app, &ctx, &visible_name, false);
    let export = &app.files.export;
    assert!(!export.overwrite_mix && !export.existing_mix);
    assert!(!export.is_running() && !app.files.modal_open() && !third.exists());
    assert_eq!(export.config, settings);
    assert_eq!(export.metadata.artist, "The Session");

    std::fs::write(&third, b"late").unwrap();
    export_control(&mut app, &ctx, "Export", true);
    assert!(matches!(
        app.files.export.state,
        ExportState::Finished(Err(ExportError::DestinationExists))
    ));
    export_control(&mut app, &ctx, "Use next version", false);
    assert_eq!(std::fs::read(mix).unwrap(), b"original");
    assert_eq!(std::fs::read(second).unwrap(), b"previous");
    assert_eq!(std::fs::read(third).unwrap(), b"late");
}

#[test]
fn compact_export_footer_is_painted_and_clickable_at_high_zoom() {
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let mut app = DawApp::new();
    app.files.export.open = true;
    let size = egui::vec2(384., 216.);
    export_control_at(&mut app, &ctx, "Choose destination…", true, size);
    assert!(matches!(app.files.picker, Some(FilePicker::ExportWav(_))));
    assert!(!app.files.export.start_after_pick);
    export_picker_result(&mut app, &ctx, None);
    export_control_at(&mut app, &ctx, "Advanced", true, size);
    export_control_at(&mut app, &ctx, "Export…", true, size);
    assert!(matches!(app.files.picker, Some(FilePicker::ExportWav(_))));
    assert!(app.files.export.start_after_pick);
}

#[test]
fn export_suffix_collision_can_choose_another_file_or_approve_once() {
    let dir = tempfile::tempdir().unwrap();
    let mix = dir.path().join("mix.wav");
    std::fs::write(&mix, b"original").unwrap();
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let mut app = DawApp::new();
    app.files.export.open = true;
    app.files.export.choose_preset(ExportPreset::Wav);
    app.files.export.config.range = ExportRange::LoopRegion;
    export_control(&mut app, &ctx, "Export…", true);
    assert!(app.files.export.start_after_pick);
    export_picker_result(&mut app, &ctx, Some(dir.path().join("mix")));
    assert_eq!(app.files.export.destination.as_ref(), Some(&mix));
    assert!(!app.files.export.is_running() && !app.files.export.overwrite_mix);
    export_control(&mut app, &ctx, "mix.wav already exists", false);
    export_control(&mut app, &ctx, "Choose another file…", true);
    assert!(matches!(app.files.picker, Some(FilePicker::ExportWav(_))));
    export_picker_result(&mut app, &ctx, None);
    export_control(&mut app, &ctx, "Replace existing file", true);
    export_control(&mut app, &ctx, "Replace & export", false);
    let export = &mut app.files.export;
    assert!(export.take_mix_approval(&mix));
    assert!(!export.take_mix_approval(&mix));
    assert_eq!(export.config.range, ExportRange::LoopRegion);
    assert_eq!(
        export.config.effective_format(),
        ExportFormat::Wav(WavFormat::Pcm24)
    );

    export_control(&mut app, &ctx, "Choose another file…", true);
    // A native confirmation for "take.2" cannot authorize "take.2.wav".
    let other = dir.path().join("take.2");
    std::fs::write(&other, b"some other file").unwrap();
    export_picker_result(&mut app, &ctx, Some(other.clone()));
    let suffixed = dir.path().join("take.2.wav");
    assert_eq!(app.files.export.destination.as_ref(), Some(&suffixed));
    assert!(!app.files.export.is_running() && !app.files.export.overwrite_mix);
    // Late arrival after the picker also requires explicit approval.
    std::fs::write(&suffixed, b"late").unwrap();
    app.start_wav_export(false, ctx.clone());
    assert!(!app.files.export.is_running());
    export_control(&mut app, &ctx, "Choose another file…", false);
    assert_eq!(std::fs::read(mix).unwrap(), b"original");
    assert_eq!(std::fs::read(other).unwrap(), b"some other file");
    assert_eq!(std::fs::read(suffixed).unwrap(), b"late");
}

#[test]
fn export_picker_cancel_exact_path_and_format_changes_keep_consent_scoped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mix.WAV");
    std::fs::write(&path, b"original").unwrap();
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let mut app = DawApp::new();
    app.files.export.open = true;
    app.files.export.start_after_pick = true;
    export_picker_result(&mut app, &ctx, None);
    export_control(&mut app, &ctx, "Choose destination…", true);
    export_picker_result(&mut app, &ctx, Some(path.clone()));
    let export = &mut app.files.export;
    assert!(!export.is_running() && export.overwrite_mix);
    assert_eq!(export.destination.as_ref(), Some(&path));
    export.config.container = Some(ExportFormat::Wav(WavFormat::Float32));
    export.refresh_extension("wav");
    assert!(export.overwrite_mix);
    export.config.container = Some(ExportFormat::Flac24);
    export.refresh_extension("wav");
    assert!(!export.overwrite_mix);
    assert_eq!(export.destination, Some(dir.path().join("mix.flac")));
    assert_eq!(std::fs::read(path).unwrap(), b"original");
}

#[test]
fn export_from_picker_rejects_project_file_even_after_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("source.wav");
    std::fs::write(&path, b"source").unwrap();
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let mut app = DawApp::new();
    app.doc.path = Some(path.clone());
    app.files.export.open = true;
    app.files.export.start_after_pick = true;
    export_picker_result(&mut app, &ctx, Some(path.clone()));
    assert!(matches!(
        app.files.export.state,
        ExportState::Finished(Err(ExportError::ProtectedDestination))
    ));
    assert!(!app.files.export.overwrite_mix);
    export_control(&mut app, &ctx, "Choose another file…", false);
    assert_eq!(std::fs::read(path).unwrap(), b"source");
}

#[test]
fn export_recovery_progress_and_stem_controls_fit_a_compact_window() {
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let mut app = DawApp::new();
    app.files.export.open = true;
    app.files.export.choose_preset(ExportPreset::Mp3);
    app.files.export.ffmpeg_available = Some(false);
    export_control(&mut app, &ctx, "MP3 requires FFmpeg", false);
    export_control(&mut app, &ctx, "Use WAV", true);
    assert!(matches!(
        app.files.export.config.effective_format(),
        ExportFormat::Wav(_)
    ));
    app.files.export.choose_preset(ExportPreset::Stems);
    for _ in 0..15 {
        app.project.add_track("Backing vocal").unwrap();
    }
    export_control(&mut app, &ctx, "Clear", true);
    export_control(&mut app, &ctx, "Select at least one track", false);
    export_control(&mut app, &ctx, "Select all", true);
    assert_eq!(
        app.files.export.stem_selection.len(),
        app.project.tracks.len()
    );
    let dir = tempfile::tempdir().unwrap();
    app.files.export.start_after_pick = true;
    let first = dir
        .path()
        .join(app.files.export.stem_items(&app.project)[0].1.clone());
    std::fs::write(&first, b"original").unwrap();
    export_picker_result(&mut app, &ctx, Some(dir.path().to_owned()));
    export_control(&mut app, &ctx, "Choose another folder…", false);
    export_control(&mut app, &ctx, "Replace existing stems", true);
    assert!(app.files.export.approved_stems.is_some());
    assert_eq!(std::fs::read(first).unwrap(), b"original");

    app.files.export.choose_preset(ExportPreset::Wav);
    app.files.export.destination = Some(dir.path().join("mix.wav"));
    app.files.export.state = ExportState::Finished(Err(ExportError::MissingMedia(
        (0..20)
            .map(|i| daw_engine::MissingMedia {
                path: format!("take-{i}.wav"),
                reason: "unavailable".into(),
                clips: vec![],
            })
            .collect(),
    )));
    for text in [
        "Locate File…",
        "Missing audio:",
        "Retry",
        "Export with silence",
        "Change destination…",
    ] {
        export_control(&mut app, &ctx, text, false);
    }
    app.files.export.state = ExportState::Finished(Err(ExportError::Io(std::io::Error::other(
        "storage unavailable ".repeat(80),
    ))));
    export_control(&mut app, &ctx, "Retry", false);
    let (_tx, rx) = mpsc::channel();
    app.files.export.state = ExportState::Rendering(rx);
    app.files
        .export
        .progress_total
        .store(100, std::sync::atomic::Ordering::Relaxed);
    export_control(&mut app, &ctx, "Cancel", true);
    assert!(
        app.files
            .export
            .cancel
            .load(std::sync::atomic::Ordering::Relaxed)
    );
}

#[test]
fn export_controls_and_tail_estimate_stay_visible_with_many_stems() {
    let mut app = DawApp::new();
    for _ in 0..24 {
        app.project.add_track("Stem").unwrap();
    }
    app.files.export.mode = ExportMode::Stems;
    app.files.export.open = true;
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    for size in [egui::vec2(1340., 880.), egui::vec2(1280., 720.)] {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
        let draw = |app: &mut DawApp| {
            let mut frame = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |_| app.draw_export_dialog(&ctx),
            );
            frame.textures_delta.clear();
            frame.shapes
        };
        for auto in [false, true] {
            app.files.export.config.auto_plugin_tail = auto;
            draw(&mut app);
            let shapes = draw(&mut app);
            let visible: Vec<_> = shapes
                .iter()
                .filter_map(|shape| {
                    let egui::Shape::Text(t) = &shape.shape else {
                        return None;
                    };
                    screen
                        .intersect(shape.clip_rect)
                        .contains_rect(t.visual_bounding_rect())
                        .then(|| t.galley.text())
                })
                .collect();
            assert!(visible.contains(&"Choose folder…"), "{visible:?}");
            assert!(visible.contains(&"Export…"), "{visible:?}");
            let estimate = visible
                .iter()
                .find(|s| s.contains("including tail"))
                .unwrap();
            assert_eq!(estimate.contains("at least "), auto);
        }
    }
}

#[test]
fn export_dialog_asks_for_a_destination_from_the_export_button() {
    let mut app = DawApp::new();
    app.files.export.open = true;
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    ctx.enable_accesskit();
    let draw = |app: &mut DawApp| {
        let mut frame = ctx.run_ui(egui::RawInput::default(), |_| app.draw_export_dialog(&ctx));
        frame.textures_delta.clear();
        frame.platform_output.accesskit_update.unwrap().nodes
    };
    // Allow the window's first sizing pass to finish.
    draw(&mut app);
    let nodes = draw(&mut app);
    assert!(
        nodes
            .iter()
            .any(|(_, n)| n.label() == Some("Choose destination…"))
    );
    // Export is the one primary action: with no destination yet it asks for one.
    assert!(
        nodes
            .iter()
            .any(|(_, n)| n.label() == Some("Export…") && !n.is_disabled())
    );
    // While the picker is open the button waits instead of opening a second one.
    app.files.export.start_after_pick = true;
    let nodes = draw(&mut app);
    assert!(
        nodes
            .iter()
            .any(|(_, n)| n.label() == Some("Export…") && n.is_disabled())
    );
    app.files.export.start_after_pick = false;
    // This frame only displays a destination; use a CI-independent path
    // that fits the label. The next-version test covers long paths.
    let destination = PathBuf::from("Mixes").join("Demo.wav");
    app.files.export.destination = Some(destination.clone());
    let nodes = draw(&mut app);
    assert!(
        nodes
            .iter()
            .any(|(_, n)| n.label() == Some("Export") && !n.is_disabled())
    );
    assert!(
        nodes
            .iter()
            .any(|(_, n)| n.label() == Some("Change destination…"))
    );
    let full_path = destination.to_string_lossy();
    assert!(
        nodes
            .iter()
            .any(|(_, n)| n.label() == Some(&*full_path) || n.value() == Some(&*full_path))
    );
}

#[test]
fn dirty_project_is_preserved_until_the_pending_action_is_saved() {
    let path = std::env::temp_dir().join(format!(
        "overdaw-save-guard-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut app = DawApp::new();
    app.project.name = "Unsaved song".to_owned();
    app.update_dirty_state();

    app.request_project_action(ProjectAction::Close, 0.0);
    assert!(!app.files.closing);
    assert!(matches!(
        app.files.pending_action,
        Some(ProjectAction::Close)
    ));
    app.request_project_action(ProjectAction::New, 0.1);
    assert_eq!(app.project.name, "Unsaved song");
    assert!(matches!(app.files.pending_action, Some(ProjectAction::New)));

    app.finish_save(path.clone(), false, true, 0.2);
    assert_eq!(Project::load_from_file(&path).unwrap().name, "Unsaved song");
    assert_eq!(app.project.name, "Untitled");
    assert!(app.files.pending_action.is_none());
    assert!(!app.edits.is_dirty());
    std::fs::remove_file(path).unwrap();
}

fn drag_master(app: &mut DawApp, volume: f32) {
    app.edits.begin_frame(Some(app.project.clone()));
    app.project.master_volume = volume;
    app.commit_frame_edits(true, false);
    assert!(app.edits.dragging());
}

fn check_save_during_drag(save_as: bool) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("song.overdaw.json");
    let mut app = DawApp::new();
    let original = app.project.master_volume;
    app.files.background_saves = true;
    drag_master(&mut app, 0.3);
    if save_as {
        app.save_project_as(path.clone(), false, false, 0.0);
    } else {
        app.doc.path = Some(path.clone());
        app.run_command(crate::CommandId::Save, &egui::Context::default(), 0.0);
    }
    assert!(app.poll_pending_save(true, 0.1));
    assert_eq!(Project::load_from_file(&path).unwrap().master_volume, 0.3);
    app.commit_frame_edits(false, false); // Release the saved drag.
    assert!(!app.edits.is_dirty());

    app.edit(crate::edit::Sync::NONE, |app| {
        app.project.name = "Mix".into()
    });
    drag_master(&mut app, 0.5);
    app.commit_frame_edits(false, false);
    app.perform_undo(0.2);
    assert_eq!(
        app.project.name, "Mix",
        "Undo should only revert the last drag"
    );
    assert_eq!(app.project.master_volume, 0.3);
    assert!(app.edits.is_dirty());
    app.perform_undo(0.3);
    assert!(
        !app.edits.is_dirty(),
        "Undoing the rename returns to the saved mix"
    );
    app.perform_undo(0.4);
    assert_eq!(app.project.master_volume, original);
    assert!(!app.edits.can_undo());
    app.perform_redo(0.5);
    assert!(!app.edits.is_dirty());
    app.perform_redo(0.6);
    app.perform_redo(0.7);
    assert_eq!(app.project.name, "Mix");
    assert_eq!(app.project.master_volume, 0.5);
}

#[test]
fn save_during_drag_keeps_later_edits_separate() {
    check_save_during_drag(false);
}

#[test]
fn save_as_during_drag_keeps_later_edits_separate() {
    check_save_during_drag(true);
}

#[test]
fn failed_save_during_drag_keeps_the_edit_dirty_and_undoable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("existing.overdaw.json");
    std::fs::write(&path, b"existing").unwrap();
    let mut app = DawApp::new();
    let original = app.project.master_volume;
    drag_master(&mut app, 0.3);
    app.save_project_as(path.clone(), false, false, 0.0);
    app.commit_frame_edits(false, false);
    assert_eq!(std::fs::read(&path).unwrap(), b"existing");
    assert!(app.edits.is_dirty());
    app.perform_undo(0.1);
    assert_eq!(app.project.master_volume, original);
    assert!(!app.edits.is_dirty());
}

#[test]
fn save_during_unchanged_drag_preserves_redo() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = DawApp::new();
    app.edit(crate::edit::Sync::NONE, |app| {
        app.project.name = "Mix".into()
    });
    app.perform_undo(0.0);
    let original = app.project.master_volume;
    drag_master(&mut app, original);
    app.save_project_as(dir.path().join("song.overdaw.json"), false, false, 0.1);
    app.commit_frame_edits(false, false);
    assert!(!app.edits.can_undo());
    app.perform_redo(0.2);
    assert_eq!(app.project.name, "Mix");
}

#[test]
fn background_save_lands_and_keeps_edits_made_while_writing_dirty() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("song.overdaw.json");
    let mut app = DawApp::new();
    app.files.background_saves = true;
    app.project.name = "Written".to_owned();
    app.update_dirty_state();

    app.finish_save(path.clone(), false, false, 0.0);
    // An edit while the file is still being written.
    app.project.name = "Edited during save".to_owned();
    app.poll_pending_save(true, 0.1);

    assert!(!app.save_in_progress());
    assert_eq!(Project::load_from_file(&path).unwrap().name, "Written");
    assert_eq!(app.doc.path.as_deref(), Some(path.as_path()));
    assert!(
        app.edits.is_dirty(),
        "the edit made during the write is unsaved"
    );
    app.project.name = "Written".to_owned();
    app.update_dirty_state();
    assert!(
        !app.edits.is_dirty(),
        "the baseline is the project as written"
    );
}

#[test]
fn repeated_guard_save_cannot_write_the_new_project_to_the_old_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("original.overdaw.json");
    let mut app = DawApp::new();
    app.files.background_saves = true;
    app.doc.path = Some(path.clone());
    app.project.name = "Keep my edits".to_owned();
    app.update_dirty_state();
    app.request_project_action(ProjectAction::New, 0.0);
    app.apply_project_guard_choice("Save", 0.1);

    // Completion runs only when polled, even if the writer already finished.
    assert!(app.guard_save_pending());
    app.apply_project_guard_choice("Save", 0.2);
    assert!(app.guard_save_pending());
    app.poll_pending_save(true, 0.3);

    assert!(!app.save_in_progress());
    assert_eq!(app.project.name, "Untitled");
    assert!(app.doc.path.is_none());
    assert_eq!(
        Project::load_from_file(&path).unwrap().name,
        "Keep my edits"
    );
}

#[test]
fn follow_up_save_aborts_if_draining_the_writer_opens_another_song() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("original.overdaw.json");
    let other = dir.path().join("other.overdaw.json");
    let mut app = DawApp::new();
    app.files.background_saves = true;
    app.project.name = "Other song".to_owned();
    app.project.save_to_file(&other).unwrap();
    app.doc.path = Some(old.clone());
    app.project.name = "Original edits".to_owned();
    app.update_dirty_state();
    app.request_project_action(ProjectAction::Open(other.clone()), 0.0);
    app.apply_project_guard_choice("Save", 0.1);

    // A second request outside the modal must also respect document identity.
    app.save_project_or_pick(false, 0.2);
    app.poll_pending_save(true, 0.3);
    assert_eq!(app.doc.path.as_deref(), Some(other.as_path()));
    assert_eq!(app.project.name, "Other song");
    assert_eq!(
        Project::load_from_file(&old).unwrap().name,
        "Original edits"
    );
}

fn fresh_recovery(path: &Path) -> RecoveryStore {
    RecoveryStore::unlocked(path.to_owned(), None)
}

#[test]
fn recovery_cache_follows_save_as_even_without_another_edit() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("original.overdaw.json");
    let copy = dir.path().join("copy.overdaw.json");
    let snapshot = dir.path().join("session.json");
    let mut app = DawApp::new();
    app.files.recovery = Some(fresh_recovery(&snapshot));
    app.project.name = "Original".to_owned();
    app.save_project_as(original.clone(), false, false, 0.0);

    app.files.background_saves = true;
    app.save_project_as(copy.clone(), false, false, 0.1);
    app.project.name = "Edited copy".to_owned();
    app.update_dirty_state();
    // The recovery writer sees the edit before Save As has picked up
    // its completion, so the snapshot still points at the original.
    assert!(app.write_recovery_now(0.2));
    assert!(app.poll_pending_save(true, 0.3));
    assert!(app.edits.is_dirty());
    app.poll_recovery(0.4);
    assert!(app.reap_recovery_writer(true, 0.5));
    drop(app);

    let mut restored = DawApp::new();
    restored.files.recovery = Some(recovery_with_previous(
        dir.path().join("session-new.json"),
        snapshot.clone(),
    ));
    restored.restore_recovery_snapshot(&snapshot, 1.0);
    assert_eq!(restored.project.name, "Edited copy");
    restored.save_project_or_pick(false, 1.1);
    assert_eq!(Project::load_from_file(&original).unwrap().name, "Original");
    assert_eq!(Project::load_from_file(&copy).unwrap().name, "Edited copy");
}

#[test]
fn recovery_cache_recreates_a_missing_snapshot_without_another_edit() {
    let dir = tempfile::tempdir().unwrap();
    let snapshot = dir.path().join("session.json");
    let mut app = DawApp::new();
    app.files.recovery = Some(fresh_recovery(&snapshot));
    app.project.name = "Unsaved edits".to_owned();
    app.update_dirty_state();
    assert!(app.write_recovery_now(0.0));
    std::fs::remove_file(&snapshot).unwrap();

    assert!(app.write_recovery_now(0.1));
    let saved: RecoverySnapshot =
        serde_json::from_slice(&std::fs::read(&snapshot).unwrap()).unwrap();
    assert_eq!(saved.project.name, "Unsaved edits");
}

#[test]
fn save_during_save_as_uses_the_new_destination() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("original.overdaw.json");
    let new = dir.path().join("copy.overdaw.json");
    let mut app = DawApp::new();
    app.files.background_saves = true;
    app.doc.path = Some(old.clone());
    app.project.name = "Original".to_owned();
    app.project.save_to_file(&old).unwrap();

    app.save_project_as(new.clone(), false, false, 0.0);
    app.project.name = "New version".to_owned();
    app.save_project_or_pick(false, 0.1);
    app.poll_pending_save(true, 0.2);

    assert_eq!(app.doc.path.as_deref(), Some(new.as_path()));
    assert_eq!(Project::load_from_file(&old).unwrap().name, "Original");
    assert_eq!(Project::load_from_file(&new).unwrap().name, "New version");
    assert!(!app.edits.is_dirty());
}

#[test]
fn failed_save_as_does_not_fall_back_to_overwriting_the_original() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("original.overdaw.json");
    let new = dir.path().join("existing.overdaw.json");
    let mut app = DawApp::new();
    app.files.background_saves = true;
    app.doc.path = Some(old.clone());
    app.project.name = "Original".to_owned();
    app.project.save_to_file(&old).unwrap();
    std::fs::write(&new, b"unrelated").unwrap();

    app.project.name = "New version".to_owned();
    app.update_dirty_state();
    app.save_project_as(new.clone(), false, false, 0.0);
    app.save_project_or_pick(false, 0.1);
    app.poll_pending_save(true, 0.2);

    assert_eq!(Project::load_from_file(&old).unwrap().name, "Original");
    assert_eq!(std::fs::read(&new).unwrap(), b"unrelated");
    assert!(app.edits.is_dirty());
}

#[test]
fn background_save_does_not_retarget_a_replacement_project() {
    let dir = tempfile::tempdir().unwrap();
    let old_path = dir.path().join("original.overdaw.json");
    let next_path = dir.path().join("other.overdaw.json");
    let mut app = DawApp::new();
    app.files.background_saves = true;
    app.project.name = "Original".to_owned();
    app.finish_save_with_collection(old_path.clone(), false, false, true, 0.0);

    let mut next = empty_project();
    next.name = "Other".to_owned();
    app.replace_project(next, Some(next_path.clone()), false, 0.1);
    app.poll_pending_save(true, 0.2);

    assert!(!app.save_in_progress());
    assert_eq!(app.doc.path.as_deref(), Some(next_path.as_path()));
    assert_eq!(app.edits.saved().unwrap().name, "Other");
    assert!(!app.edits.is_dirty());
    assert_eq!(Project::load_from_file(&old_path).unwrap().name, "Original");

    app.project.name = "Other, edited".to_owned();
    app.save_project_or_pick(false, 0.3);
    app.poll_pending_save(true, 0.4);
    assert_eq!(
        Project::load_from_file(&next_path).unwrap().name,
        "Other, edited"
    );
    assert_eq!(Project::load_from_file(&old_path).unwrap().name, "Original");
}

#[test]
fn save_before_replacing_project_waits_for_edits_made_during_save() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("song.overdaw.json");
    let mut app = DawApp::new();
    app.files.background_saves = true;
    app.project.name = "First snapshot".to_owned();
    app.update_dirty_state();
    app.request_project_action(ProjectAction::New, 0.0);
    app.finish_save(path.clone(), false, true, 0.1);

    app.project.name = "Last edit".to_owned();
    app.poll_pending_save(true, 0.2);

    assert!(app.edits.is_dirty());
    assert!(matches!(app.files.pending_action, Some(ProjectAction::New)));
    assert_eq!(app.project.name, "Last edit");
    assert_eq!(
        Project::load_from_file(&path).unwrap().name,
        "First snapshot"
    );

    app.apply_project_guard_choice("Save", 0.3);
    app.poll_pending_save(true, 0.4);
    assert!(app.files.pending_action.is_none());
    assert!(app.doc.path.is_none());
    assert_eq!(Project::load_from_file(&path).unwrap().name, "Last edit");
}

#[test]
fn new_project_without_clip_resets_piano_roll_focus_to_arrangement() {
    // Startup already starts clipless projects in Arrangement focus;
    // replacing the project must do the same instead of leaving stale
    // Piano Roll focus swallowing arrangement shortcuts.
    let mut app = DawApp::new();
    app.focus.editor = crate::EditorFocus::PianoRoll;
    assert!(!app.edits.is_dirty());

    app.request_project_action(ProjectAction::New, 0.0);

    assert_eq!(app.project.name, "Untitled", "New was applied (clean)");
    assert_eq!(
        app.focus.editor,
        crate::EditorFocus::Timeline,
        "no clip to edit: Arrangement owns the keys"
    );
}

#[test]
fn replace_project_clears_auto_write_transients() {
    let mut app = DawApp::new();
    let track_id = app.project.tracks[0].id;
    app.timeline.auto_write_mode = crate::timeline::AutoWriteMode::Latch;
    app.project.transport.playing = true;
    app.note_auto_write(track_id, crate::auto_write::AutoLaneKind::Volume, 0.5, 0.0);
    app.auto_write
        .requests
        .push((track_id, crate::auto_write::AutoLaneKind::Volume, 0.5));
    app.project.name = "Guarded song".to_owned();
    assert!(!app.edits.is_dirty());

    // A clean project with a live write session is guarded: New queues
    // instead of silently replacing (which would drop the gesture).
    app.request_project_action(ProjectAction::New, 0.0);
    assert!(
        matches!(app.files.pending_action, Some(ProjectAction::New)),
        "New must queue behind the guard dialog"
    );
    assert!(app.auto_write.writing(), "session survives until a choice");
    assert_eq!(app.project.name, "Guarded song");

    app.apply_project_guard_choice("Discard Changes", 0.1);

    assert!(!app.auto_write.writing(), "stale write session cleared");
    assert!(app.auto_write.requests.is_empty(), "queued write cleared");
}
#[test]
fn guard_save_finalizes_latch_session_into_project() {
    let mut app = DawApp::new();
    app.timeline.auto_write_mode = crate::timeline::AutoWriteMode::Latch;
    app.project.transport.playing = true;
    let track_id = app.project.tracks[0].id;
    app.transport.playhead_tick = 0;
    app.note_auto_write(track_id, crate::auto_write::AutoLaneKind::Volume, 0.5, 0.0);
    app.transport.playhead_tick = 480;
    app.note_auto_write(track_id, crate::auto_write::AutoLaneKind::Volume, 0.6, 0.01);
    assert!(app.auto_write.writing());
    app.request_project_action(ProjectAction::New, 0.02);
    assert!(matches!(app.files.pending_action, Some(ProjectAction::New)));
    // Save finalizes the live write (thins into the lane) before saving.
    app.apply_project_guard_choice("Save", 0.03);
    assert!(!app.auto_write.writing(), "session finalized by Save");
    let lane = &app.project.track(track_id).unwrap().volume_automation;
    assert!(lane.enabled);
    assert!(
        lane.points.iter().any(|p| p.tick == 480 && p.value == 0.6),
        "written lane finalized into project: {:?}",
        lane.points
    );
}
#[test]
fn opening_repaired_project_marks_dirty_and_warns() {
    let mut project = daw_core::Project::demo_4bar();
    let first_id = project.tracks[0].id;
    let second = project.add_track("Second").unwrap();
    project.track_mut(second).unwrap().id = first_id;
    while project.tracks.len() < daw_core::MAX_TRACKS + 2 {
        let mut extra = project.tracks[0].clone();
        extra.id = 100_000 + project.tracks.len() as u64;
        project.tracks.push(extra);
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("repaired.overdaw.json");
    let original = project.to_json_pretty().unwrap();
    std::fs::write(&path, &original).unwrap();

    let mut app = DawApp::new();
    assert!(!app.edits.is_dirty());
    app.apply_project_action(ProjectAction::Open(path.clone()), 0.0);

    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    assert!(
        app.status_messages_for_test()
            .iter()
            .any(|msg| msg.contains(&format!("{}-track limit", daw_core::MAX_TRACKS)))
    );
    assert!(
        app.edits.is_dirty(),
        "repaired load must mark the project dirty"
    );
    assert!(
        app.status_messages_for_test()
            .iter()
            .any(|msg| msg.contains("automatic repairs")),
        "warning status set: {:?}",
        app.status_messages_for_test()
    );
    assert_eq!(app.project.tracks.len(), daw_core::MAX_TRACKS);
}

#[test]
fn sample_drop_does_not_overwrite_a_replaced_plug_in_slot() {
    let mut app = DawApp::new();
    let track = app.project.tracks[0].id;
    let decoder =
        daw_core::DecodedAudio::from_channels(8_000, vec![0.1; 16], vec![0.1; 16], Vec::new());

    // The user swapped the Sampler for a Drum Rack while the decode ran.
    app.project.track_mut(track).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
        plugin_id: daw_plugins::DRUM_RACK_ID.to_owned(),
        state_blob: vec![1, 2, 3].into(),
        ..Default::default()
    });
    app.apply_sampler_sample(
        track,
        daw_engine::clap_host::ClapPluginRole::Instrument,
        std::path::Path::new("kick.wav"),
        &decoder,
        0.0,
    );
    let blob = &app
        .project
        .track(track)
        .unwrap()
        .clap_instrument
        .as_ref()
        .unwrap()
        .state_blob;
    assert_eq!(
        blob.as_ref(),
        &[1, 2, 3],
        "sampler decode must not overwrite a replaced slot"
    );

    // The reverse: a drum-pad decode lands after the slot became a Sampler.
    app.project.track_mut(track).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
        plugin_id: daw_plugins::SAMPLER_ID.to_owned(),
        state_blob: vec![4, 5, 6].into(),
        ..Default::default()
    });
    app.apply_drum_pad_sample(track, 0, std::path::Path::new("snare.wav"), &decoder, 0.0);
    let blob = &app
        .project
        .track(track)
        .unwrap()
        .clap_instrument
        .as_ref()
        .unwrap()
        .state_blob;
    assert_eq!(
        blob.as_ref(),
        &[4, 5, 6],
        "drum-pad decode must not overwrite a replaced slot"
    );
}

#[test]
fn scripted_capture_answers_the_export_picker_and_never_opens_a_dialog() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("walk mix");
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let mut app = DawApp::new();
    let frames = serde_json::json!([{ "pick": out }]).to_string();
    app.capture = Some(crate::capture::Capture::scripted(&frames));
    let mut raw = egui::RawInput::default();
    eframe::App::raw_input_hook(&mut app, &ctx, &mut raw);

    // Export pressed without a destination: the scripted pick answers.
    app.files.export.open = true;
    app.files.export.start_after_pick = true;
    app.files.picker = Some(app.files.export.picker());
    app.run_file_picker(&ctx, &eframe::Frame::_new_kittest(), 0.);
    assert!(
        app.files.active_picker.is_none(),
        "answered in the same pass"
    );
    let wav = dir.path().join("walk mix.wav");
    assert_eq!(
        app.files.export.destination.as_ref(),
        Some(&wav),
        "suffix added"
    );
    assert!(app.files.export.rendering(), "the pick started the export");
    // A libtest executable cannot relaunch itself as the --render-wav
    // worker, so the job ends in an error here. The release-build walk
    // checks the written file; this checks the scripted wiring.
    let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while app.files.export.rendering() {
        assert!(std::time::Instant::now() < end, "export job did not end");
        app.poll_file_jobs(&ctx, 0.1);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    // A second picker has no queued answer: it is cancelled, not shown.
    app.files.picker = Some(FilePicker::OpenProject);
    app.run_file_picker(&ctx, &eframe::Frame::_new_kittest(), 0.2);
    assert!(app.files.active_picker.is_none() && app.files.picker.is_none());
    assert!(!app.files.modal_open());
}

#[test]
fn export_opens_on_the_high_quality_preset_and_notices_a_silent_range() {
    let export = ExportDialog::default();
    assert_eq!(
        export.config.effective_format(),
        ExportFormat::Wav(WavFormat::Pcm24)
    );

    let mut project = crate::demo::starter_demo();
    let song = ExportRange::FullSong.bounds(&project);
    assert!(!range_is_silent(&project, song));
    assert!(range_is_silent(&project, (song.1 * 10, song.1 * 11)));
    project.master_volume = 0.0;
    assert!(range_is_silent(&project, song));
    project.master_volume = 1.0;
    for track in &mut project.tracks {
        track.muted = true;
    }
    assert!(range_is_silent(&project, song));
}

#[test]
fn a_project_named_at_launch_opens_after_the_recovery_prompt_is_answered() {
    let dir = tempfile::tempdir().unwrap();
    let old_path = dir.path().join("session-old.json");
    write_snapshot(&old_path, Project::demo_4bar());
    let song = dir.path().join("Requested.overdaw.json");
    let mut requested = Project::demo_4bar();
    requested.name = "Requested".to_owned();
    requested.save_to_file(&song).unwrap();
    let mut app = DawApp::new();
    app.files.recovery = Some(recovery_with_previous(
        dir.path().join("session-new.json"),
        old_path,
    ));
    app.layout.show_start = true;
    app.open_at_launch(song.clone(), 0.0);
    let ctx = egui::Context::default();
    ctx.run_ui(egui::RawInput::default(), |ui| {
        app.draw_recovery_dialog(ui.ctx(), 0.0);
    })
    .textures_delta
    .clear();
    assert!(
        app.files.open_after_recovery.is_some(),
        "held while the prompt is up"
    );
    app.files.recovery.as_mut().unwrap().discard_previous();
    ctx.run_ui(egui::RawInput::default(), |ui| {
        app.draw_recovery_dialog(ui.ctx(), 0.0);
    })
    .textures_delta
    .clear();
    assert!(app.files.open_after_recovery.is_none());
    assert!(!app.layout.show_start, "the song is not covered");
    assert_eq!(app.doc.path.as_deref(), Some(song.as_path()));
    assert_eq!(app.project.name, "Requested");
}

/// A song at `path` opened by a session, then saved by somebody else.
fn song_changed_behind_a_session(dir: &Path) -> (DawApp, PathBuf) {
    let song = dir.join("Song.overdaw.json");
    let mut original = empty_project();
    original.name = "Original".to_owned();
    original.save_to_file(&song).unwrap();
    let mut app = DawApp::new();
    app.files.recovery = None;
    app.request_project_action(ProjectAction::Open(song.clone()), 0.0);
    assert_eq!(app.project.name, "Original");
    let mut theirs = original;
    theirs.name = "Newer, from the other window".to_owned();
    theirs.save_to_file(&song).unwrap();
    app.project.name = "Mine".to_owned();
    app.update_dirty_state();
    (app, song)
}

#[test]
fn save_asks_before_replacing_a_song_somebody_else_changed() {
    let name = |path: &Path| Project::load_from_file(path).unwrap().name;
    for background in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, song) = song_changed_behind_a_session(dir.path());
        app.files.background_saves = background;
        app.save_project_or_pick(false, 0.1);
        app.poll_pending_save(true, 0.2);
        assert_eq!(name(&song), "Newer, from the other window");
        assert!(app.edits.is_dirty() && app.files.modal_open());

        // Cancel keeps both, and the next Save asks again.
        app.resolve_save_conflict(save::ConflictChoice::Cancel, 0.3);
        assert!(!app.files.modal_open());
        app.save_project_or_pick(false, 0.4);
        app.poll_pending_save(true, 0.5);
        assert!(app.files.modal_open());

        // Replacing keeps the other version beside the song.
        app.resolve_save_conflict(save::ConflictChoice::Replace, 0.6);
        app.poll_pending_save(true, 0.7);
        assert_eq!(name(&song), "Mine");
        assert_eq!(
            name(&dir.path().join("Song (other version).overdaw.json")),
            "Newer, from the other window"
        );
        assert!(!app.edits.is_dirty() && !app.files.modal_open());
        let (status, _) = app.toast_state();
        assert!(status.is_some_and(|text| text.contains("now “Song (other version)")));

        // The song is this session's again: no more questions.
        app.project.name = "Mine, later".to_owned();
        app.update_dirty_state();
        app.save_project_or_pick(false, 0.8);
        app.poll_pending_save(true, 0.9);
        assert_eq!(name(&song), "Mine, later");
    }
}

#[test]
fn closing_with_save_waits_for_the_answer_about_a_changed_song() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, song) = song_changed_behind_a_session(dir.path());
    app.request_project_action(ProjectAction::New, 0.1);
    app.apply_project_guard_choice("Save", 0.2);
    assert_eq!(app.project.name, "Mine", "the project was not replaced yet");
    app.resolve_save_conflict(save::ConflictChoice::SaveAs, 0.3);
    assert!(matches!(
        app.files.picker.take(),
        Some(FilePicker::SaveProject {
            before_action: true
        })
    ));
    let copy = dir.path().join("Mine.overdaw.json");
    app.save_project_as(copy.clone(), false, true, 0.4);
    assert_eq!(Project::load_from_file(&copy).unwrap().name, "Mine");
    assert_eq!(
        Project::load_from_file(&song).unwrap().name,
        "Newer, from the other window"
    );
    assert_ne!(app.project.name, "Mine", "the waiting action went ahead");
}

#[test]
fn partial_export_result_reports_both_gaps_and_latency_and_offers_repair() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = DawApp::new();
    let path = dir.path().join("partial.wav");
    app.files.export.destination = Some(path);
    app.files.export.bound_generation = app.doc.generation;
    let (tx, rx) = mpsc::channel();
    app.files.export.state = ExportState::Rendering(rx);
    tx.send(Ok(ExportSummary {
        frames_written: 48000,
        duration_secs: 1.,
        peak_amplitude: 0.,
        latency_capped: true,
        omissions: vec![
            RenderOmission::Audio(daw_engine::MissingMedia {
                path: "missing-take.wav".into(),
                reason: "File not found".into(),
                clips: vec![],
            }),
            RenderOmission::Plugin {
                track_id: daw_core::MASTER_BUS_ID,
                plugin_id: "sampler".into(),
                reason: "missing sample.wav".into(),
            },
        ],
    }))
    .unwrap();
    let ctx = egui::Context::default();
    app.poll_file_jobs(&ctx, 0.);
    assert!(app.files.export.open && app.files.export.state.has_gaps());
    let status = app.status_messages_for_test();
    assert!(
        status
            .iter()
            .any(|m| m.contains("Exported with gaps") && m.contains("latency compensation"))
    );
    export_control(&mut app, &ctx, "Exported with gaps", false);
    export_control(&mut app, &ctx, "played late", false);
    export_control(&mut app, &ctx, "missing-take.wav", false);
    export_control(&mut app, &ctx, "missing sample.wav", false);
    export_control(&mut app, &ctx, "Review Missing Media…", true);
    assert!(app.files.show_missing_media);
    assert!(
        app.files.export.state.has_gaps(),
        "reviewing sources does not change the file already produced"
    );
    assert!(!app.files.export.overwrite_mix);
}

#[test]
fn partial_export_repair_and_new_complete_render_keep_strict_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = DawApp::new();
    app.project.tracks.clear();
    let track = app.project.add_track("Source").unwrap();
    let source = dir.path().join("missing.wav");
    let id = app
        .project
        .add_audio_clip(track, "Take", source.to_string_lossy(), 0, 480)
        .unwrap();
    let path = dir.path().join("partial.wav");
    let config = ExportConfig {
        tail_secs: 0.,
        dither: false,
        ..Default::default()
    };
    let ctx = egui::Context::default();
    let blocked =
        daw_engine::export_project_to_audio(&app.project, &path, config, Default::default());
    assert!(matches!(blocked, Err(ExportError::MissingMedia(_))));
    assert!(!path.exists());
    let partial = daw_engine::export_project_to_audio(
        &app.project,
        &path,
        config,
        daw_engine::ExportOptions {
            allow_missing_media: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!partial.omissions.is_empty());
    app.files.export.destination = Some(path.clone());
    app.files.export.bound_generation = app.doc.generation;
    let (tx, rx) = mpsc::channel();
    app.files.export.state = ExportState::Rendering(rx);
    tx.send(Ok(partial)).unwrap();
    app.poll_file_jobs(&ctx, 0.);
    let replacement = dir.path().join("restored.wav");
    daw_engine::write_recording_wav(&replacement, 8_000, &[0.; 16000]).unwrap();
    app.relink_audio(source, replacement.clone());
    let limit = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        app.poll_media(1.);
        if Path::new(&app.project.audio_clip(track, id).unwrap().file_path) == replacement {
            break;
        }
        assert!(std::time::Instant::now() < limit);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(
        app.files.export.state.has_gaps(),
        "old output remains partial even when source is repaired"
    );
    // A normal Retry must never reuse explicit permission to skip media or
    // replace a file from the previous render.
    app.start_wav_export(false, ctx.clone());
    assert!(matches!(
        app.files.export.state,
        ExportState::Finished(Err(ExportError::DestinationExists))
    ));
    let full_path = dir.path().join("complete.wav");
    let full =
        daw_engine::export_project_to_audio(&app.project, &full_path, config, Default::default())
            .unwrap();
    assert!(full.omissions.is_empty());
    app.files.export.destination = Some(full_path);
    let (tx, rx) = mpsc::channel();
    app.files.export.state = ExportState::Rendering(rx);
    tx.send(Ok(full)).unwrap();
    app.poll_file_jobs(&ctx, 2.);
    assert!(!app.files.export.state.has_gaps());
    assert!(
        app.status_messages_for_test()
            .iter()
            .all(|m| !m.starts_with("Exported with gaps"))
    );
}

#[test]
fn recovery_preserves_another_writers_same_size_same_time_song_and_allows_a_pure_touch() {
    let dir = tempfile::tempdir().unwrap();
    for content_changed in [true, false] {
        let folder = dir.path().join(if content_changed {
            "new-content"
        } else {
            "touch"
        });
        std::fs::create_dir(&folder).unwrap();
        let song = folder.join("Lantern.overdaw.json");
        let mut original = Project::demo_4bar();
        original.name = "Low Lantern".into();
        original.save_to_file(&song).unwrap();
        let modified = std::fs::metadata(&song).unwrap().modified().unwrap();
        let opened = daw_save::FileStamp::read(&song).unwrap();
        let mut in_memory = original.clone();
        in_memory.name = "My unsaved strings".into();
        let old_path = folder.join("session-crash.json");
        let mut editor = DawApp::new();
        editor.replace_project(in_memory, Some(song.clone()), true, 0.);
        editor.doc.on_disk = Some(opened);
        editor.files.recovery = Some(RecoveryStore::unlocked(old_path.clone(), None));
        // A sync client publishes another edit before autosave, copying its original mtime.
        let before = std::fs::read(&song).unwrap();
        let disk = if content_changed {
            original.name = "Sky Lantern".into();
            original.save_to_file(&song).unwrap();
            let after = std::fs::read(&song).unwrap();
            assert_eq!(after.len(), before.len());
            assert_ne!(after, before);
            after
        } else {
            before
        };
        let touch_time = if content_changed {
            modified
        } else {
            modified + std::time::Duration::from_secs(5)
        };
        std::fs::File::options()
            .write(true)
            .open(&song)
            .unwrap()
            .set_modified(touch_time)
            .unwrap();
        assert!(editor.write_recovery_now(1.));
        let mut restored = DawApp::new();
        restored.files.recovery = Some(recovery_with_previous(
            folder.join("session-next.json"),
            old_path.clone(),
        ));
        restored.restore_recovery_snapshot(&old_path, 0.);
        assert_eq!(restored.project.name, "My unsaved strings");
        assert_eq!(
            restored.doc.path,
            (!content_changed).then_some(song.clone()),
            "only changed contents should force Save As, regardless of mtime"
        );
        assert_eq!(std::fs::read(&song).unwrap(), disk);
    }
}

#[test]
fn pending_save_as_wins_over_a_finished_collection() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _, folder) = collecting_app(dir.path());
    let path = dir.path().join("Moved.overdaw.json");
    let original = folder.join("Song.overdaw.json");
    let orig_bytes = std::fs::read(&original).unwrap();
    let lock = daw_save::save::lock_project_write(&path).unwrap();
    app.save_project_as(path.clone(), false, false, 0.0);
    assert!(app.save_in_progress());
    // The writer cannot finish yet. Collection must not start a second
    // save with the old destination.
    finish_collecting(&mut app);
    assert!(!folder.join("Media/external.wav").exists());
    drop(lock);
    app.poll_pending_save(true, 0.1);
    assert!(path.exists());
    assert_eq!(
        (
            app.doc.path.clone(),
            std::fs::read(&original).unwrap() == orig_bytes
        ),
        (Some(path), true),
        "Save As must keep its destination and original contents"
    );
}

#[test]
fn cancelling_a_second_collection_pass_discards_both_passes() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, track, folder) = collecting_app(dir.path());
    let second = dir.path().join("second.wav");
    std::fs::write(&second, b"more").unwrap();
    app.edit(crate::edit::Sync::NONE, |app| {
        app.project
            .add_audio_clip(track, "Late", second.to_string_lossy(), 1920, 960)
            .unwrap();
    });
    let before = app.project.clone();
    for _ in 0..2000 {
        if app.files.collecting.as_ref().unwrap().copying_finished() {
            app.poll_collecting(0.05);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(folder.join("Media/external.wav").exists());
    assert!(app.collect_progress().is_some());
    assert_eq!(app.project, before);
    app.cancel_collecting();
    finish_collecting(&mut app);
    assert!(
        app.status_messages_for_test()
            .contains(&"Collect All cancelled".into())
    );
    assert_eq!(app.project, before);
    assert_eq!(std::fs::read_dir(folder.join("Media")).unwrap().count(), 0);
}

#[test]
fn stem_selection_and_publication_exclude_vca_faders() {
    let mut app = DawApp::new();
    app.project = Project::demo_4bar();
    let vca = app.project.add_vca_track("Master control").unwrap();
    let lead = app.project.tracks[0].id;
    assert!(app.project.set_track_vca(lead, Some(vca)));
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let export = &mut app.files.export;
    export.choose_preset(ExportPreset::Stems);
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        export.draw_tracks(ui, &app.project);
    });
    output.textures_delta.clear();
    let items = export.stem_items(&app.project);
    assert!(items.iter().any(|(id, _)| *id == lead));
    assert!(!export.stem_selection.contains(&vca));
    export.stem_selection.insert(vca);
    assert_eq!(export.stem_items(&app.project), items);
}
