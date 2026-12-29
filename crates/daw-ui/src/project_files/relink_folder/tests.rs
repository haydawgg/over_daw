use super::*;
use std::time::{Duration, Instant};

fn wait(app: &mut DawApp) {
    let end = Instant::now() + Duration::from_secs(5);
    while matches!(
        app.files.folder_relink,
        Some(FolderRelink(State::Scanning(_) | State::Validating(_)))
    ) {
        app.poll_folder_relink(&egui::Context::default());
        assert!(Instant::now() < end, "folder worker timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
}
fn choose(app: &mut DawApp, folder: &Path, paths: Vec<PathBuf>) {
    app.files.show_missing_media = true;
    app.files.active_picker = Some(ActivePicker {
        request: FilePicker::RelinkFolder {
            generation: app.doc.generation,
            missing: paths,
        },
        future: Box::pin(std::future::ready(Some(folder.to_owned().into()))),
    });
    app.run_file_picker(
        &egui::Context::default(),
        &eframe::Frame::_new_kittest(),
        0.,
    );
    wait(app);
}
fn confirm(app: &mut DawApp) {
    app.confirm_folder_relink();
    wait(app);
}
fn silent(path: &Path) {
    daw_engine::write_recording_wav(path, 8_000, &[0.; 1600]).unwrap();
}
fn setup_clip(app: &mut DawApp, path: &Path) -> (u64, u64) {
    let t = app.project.add_track("Take").unwrap();
    let id = app
        .project
        .add_audio_clip(t, "Source", path.to_string_lossy(), 0, 480)
        .unwrap();
    (t, id)
}
fn slot(app: &mut DawApp, id: &str, state: Vec<u8>) -> u64 {
    let t = app.project.add_track(id).unwrap();
    app.project.track_mut(t).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
        plugin_id: id.into(),
        bundle_path: daw_core::BUILTIN_CLAP_BUNDLE.into(),
        state_blob: state.into(),
        ..Default::default()
    });
    t
}

#[test]
fn folder_relink_takes_sampler_kit_bank_roundtrip_as_one_undo() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("moved");
    let nest = root.join("original recording");
    std::fs::create_dir_all(&nest).unwrap();
    let old = dir.path().join("gone");
    let a = old.join("audio.wav");
    let b = old.join("alternate.wav");
    let f = old.join("bank.sf2");
    for name in ["audio.wav", "alternate.wav"] {
        silent(&nest.join(name));
    }
    std::fs::write(
        root.join("bank.sf2"),
        include_bytes!("../../../../daw-engine/tests/fixtures/two-banks.sf2"),
    )
    .unwrap();
    let mut app = DawApp::new();
    app.project.tracks.clear();
    let (t, c) = setup_clip(&mut app, &a);
    let clip = app.project.audio_clip_mut(t, c).unwrap();
    clip.takes = [&a, &b]
        .into_iter()
        .enumerate()
        .map(|(n, p)| daw_core::AudioTake {
            recording_gaps: Vec::new(),
            recording_errors: 0,
            file_path: p.to_string_lossy().into_owned(),
            name: format!("Take {n}"),
            offset_secs: n as f64 * 0.01,
        })
        .collect();
    clip.active_take = 0;
    let sample = daw_engine::sample_refs::SampleRef::whole(a.to_string_lossy());
    let sampler = slot(
        &mut app,
        daw_plugins::SAMPLER_ID,
        daw_engine::sample_refs::pack_sampler_ref_state(&[], &sample, None),
    );
    let kit = slot(
        &mut app,
        daw_plugins::DRUM_RACK_ID,
        daw_engine::sample_refs::set_pad_sample_ref(
            &[],
            2,
            &daw_plugins::DrumPadMeta::default(),
            sample,
        ),
    );
    let bank = slot(
        &mut app,
        daw_plugins::GM_PLAYER_ID,
        daw_plugins::pack_gm_state(&f.to_string_lossy(), 20, false, 1, 0.25, 0.125, -3.),
    );
    app.project.normalize_plugin_refs();
    let bank_cfg = |p: &Project| {
        p.track(bank)
            .unwrap()
            .clap_instrument
            .as_ref()
            .unwrap()
            .state_blob
            .to_vec()
    };
    let settings = daw_plugins::gm_state_params(&bank_cfg(&app.project));
    let original = reference_kinds(&app.project);
    let undo = app.edits.undo_len();
    choose(&mut app, &root, vec![a, b, f]);
    assert!(matches!(
        app.files.folder_relink,
        Some(FolderRelink(State::Preview(_)))
    ));
    assert_eq!(app.edits.undo_len(), undo);
    assert!(reference_kinds(&app.project) == original);
    confirm(&mut app);
    assert!(app.files.folder_relink.is_none());
    let check = |p: &Project| {
        let clip = p.audio_clip(t, c).unwrap();
        assert_eq!(Path::new(&clip.file_path), nest.join("audio.wav"));
        assert_eq!(
            Path::new(&clip.takes[1].file_path),
            nest.join("alternate.wav")
        );
        assert_eq!((clip.active_take, clip.takes[1].offset_secs), (0, 0.01));
        for id in [sampler, kit] {
            let cfg = p.track(id).unwrap().clap_instrument.as_ref().unwrap();
            assert_eq!(
                daw_engine::sample_refs::sample_ref_paths(&cfg.plugin_id, &cfg.state_blob),
                [nest.join("audio.wav").to_string_lossy().into_owned()]
            );
        }
        assert_eq!(daw_plugins::gm_state_params(&bank_cfg(p)), settings);
        assert_eq!(
            daw_plugins::gm_soundfont_path(&bank_cfg(p)).map(PathBuf::from),
            Some(root.join("bank.sf2"))
        );
    };
    check(&app.project);
    assert_eq!(app.edits.undo_len(), undo + 1);
    app.perform_undo(1.);
    assert!(reference_kinds(&app.project) == original);
    app.perform_redo(2.);
    let song = dir.path().join("restored.overdaw.json");
    app.finish_save(song.clone(), false, false, 3.);
    assert!(app.poll_pending_save(true, 3.));
    app.request_project_action(ProjectAction::Open(song), 4.);
    check(&app.project);
    let config = ExportConfig {
        tail_secs: 0.,
        dither: false,
        ..Default::default()
    };
    let summary = daw_engine::export_project_to_audio(
        &app.project,
        &dir.path().join("restored.wav"),
        config,
        Default::default(),
    )
    .unwrap();
    assert!(summary.omissions.is_empty() && summary.frames_written > 0);
}

#[test]
fn folder_relink_duplicate_candidates_sources_unmatched_cancel_and_selection() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("media");
    let nest = root.join("nested");
    std::fs::create_dir_all(&nest).unwrap();
    for path in [
        root.join("hat.wav"),
        nest.join("hat.wav"),
        root.join("same.wav"),
        root.join("only.wav"),
        root.join("skip.wav"),
    ] {
        silent(&path);
    }
    let targets: Vec<_> = [
        "a/hat.wav",
        "a/same.wav",
        "b/same.wav",
        "a/missing.wav",
        "a/only.wav",
        "a/skip.wav",
    ]
    .iter()
    .map(|p| dir.path().join(p))
    .collect();
    let mut app = DawApp::new();
    for p in &targets {
        setup_clip(&mut app, p);
    }
    let original = reference_kinds(&app.project);
    let undo = app.edits.undo_len();
    choose(&mut app, &root, targets.clone());
    let Some(FolderRelink(State::Preview(p))) = &app.files.folder_relink else {
        panic!("expected preview")
    };
    assert_eq!(
        p.rows
            .iter()
            .filter(|r| r.selected)
            .map(|r| &r.source)
            .collect::<Vec<_>>(),
        vec![&targets[4], &targets[5]]
    );
    assert_eq!(
        p.rows
            .iter()
            .filter(|r| r
                .candidate
                .as_ref()
                .is_err_and(|reason| reason.contains("Ambiguous")))
            .count(),
        3
    );
    app.files.show_missing_media = false;
    app.draw_missing_media(&egui::Context::default());
    assert!(app.files.folder_relink.is_none());
    assert!(reference_kinds(&app.project) == original);
    assert_eq!(app.edits.undo_len(), undo);
    choose(&mut app, &root, targets.clone());
    let Some(FolderRelink(State::Preview(p))) = &mut app.files.folder_relink else {
        panic!("expected preview")
    };
    p.rows
        .iter_mut()
        .find(|r| r.source == targets[5])
        .unwrap()
        .selected = false;
    confirm(&mut app);
    let result = reference_kinds(&app.project);
    assert!(result.contains_key(&root.join("only.wav")) && !result.contains_key(&targets[4]));
    assert!(
        targets
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 4)
            .all(|(_, p)| result.contains_key(p))
    );
}
#[test]
fn folder_relink_late_duplicate_invalid_audio_abort_whole_group() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("media");
    let nest = root.join("nested");
    std::fs::create_dir_all(&nest).unwrap();
    let paths: Vec<_> = ["one.wav", "two.wav"]
        .iter()
        .map(|n| dir.path().join(n))
        .collect();
    let mut app = DawApp::new();
    for p in &paths {
        setup_clip(&mut app, p);
    }
    let original = reference_kinds(&app.project);
    let undo = app.edits.undo_len();
    silent(&root.join("one.wav"));
    std::fs::write(root.join("two.wav"), b"not audio").unwrap();
    choose(&mut app, &root, paths.clone());
    confirm(&mut app);
    assert!(
        matches!(&app.files.folder_relink,Some(FolderRelink(State::Message(m))) if m.contains("validate"))
    );
    assert!(reference_kinds(&app.project) == original);
    silent(&root.join("two.wav"));
    choose(&mut app, &root, paths);
    silent(&nest.join("one.wav"));
    confirm(&mut app);
    assert!(
        matches!(&app.files.folder_relink,Some(FolderRelink(State::Message(m))) if m.contains("changed"))
    );
    assert!(reference_kinds(&app.project) == original);
    assert_eq!(app.edits.undo_len(), undo);
}

#[test]
fn folder_relink_rejects_source_restored_or_candidate_changed_after_validation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("moved");
    std::fs::create_dir(&root).unwrap();
    let source = dir.path().join("take.wav");
    let candidate = root.join("take.wav");
    silent(&candidate);
    let mut app = DawApp::new();
    setup_clip(&mut app, &source);
    let refs = reference_kinds(&app.project);
    let cancel = AtomicBool::new(false);
    let before = app.edits.undo_len();
    let prepared = prepare(
        plan(root.clone(), vec![source.clone()], refs.clone(), &cancel).unwrap(),
        &cancel,
    )
    .unwrap();
    std::fs::write(&candidate, b"changed").unwrap();
    assert!(app.commit_folder_relink(prepared).is_err());
    assert!(reference_kinds(&app.project) == refs);
    silent(&candidate);
    let prepared = prepare(
        plan(root, vec![source.clone()], refs.clone(), &cancel).unwrap(),
        &cancel,
    )
    .unwrap();
    silent(&source);
    assert!(app.commit_folder_relink(prepared).is_err());
    assert!(reference_kinds(&app.project) == refs);
    assert_eq!(app.edits.undo_len(), before);
}
