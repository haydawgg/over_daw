use super::{ChainRequest, ClapPluginConfig, DawApp};

fn test_drum_rack() -> (DawApp, u64) {
    let mut app = DawApp::new();
    let track = app.project.tracks[0].id;
    app.project.track_mut(track).unwrap().clap_instrument = Some(ClapPluginConfig {
        plugin_id: daw_plugins::DRUM_RACK_ID.into(),
        bundle_path: daw_core::BUILTIN_CLAP_BUNDLE.into(),
        ..Default::default()
    });
    app.project.normalize_plugin_refs();
    (app, track)
}

fn collect_pad_decodes(app: &mut DawApp) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        app.poll_media(1.);
        if !app.media_loader.is_loading() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "media decoder timed out"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

fn pad_path(app: &DawApp, track: u64, pad: usize) -> Option<String> {
    let rack = app.project.track(track)?.clap_instrument.as_ref()?;
    daw_engine::sample_refs::pad_sample_ref(&rack.state_blob, pad).map(|sample| sample.path)
}

#[test]
fn drum_pad_decode_respects_cached_choice_clear_and_other_pads() {
    let (mut app, track) = test_drum_rack();
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("first.wav");
    let b = dir.path().join("cached.wav");
    let c = dir.path().join("other-pad.wav");
    for (path, sample) in [(&a, 0.25), (&b, 0.5), (&c, -0.25)] {
        daw_engine::write_recording_wav(path, 8_000, &[sample; 64]).unwrap();
    }
    // Queue real worker decodes; its replies can only edit the project
    // once polled. A cache hit and Clear Pad both run synchronously.
    app.load_drum_pad_sample(track, 0, dir.path().join("stale-missing.wav"), 0.);
    app.load_drum_pad_sample(track, 0, a.clone(), 0.);
    app.load_drum_pad_sample(track, 1, a, 0.);
    app.load_drum_pad_sample(track, 2, c.clone(), 0.);
    app.audio_cache
        .insert(b.clone(), daw_engine::decode_audio_file(&b).unwrap());
    app.load_drum_pad_sample(track, 0, b.clone(), 0.);
    app.apply_chain_request(track, ChainRequest::DrumPadClear(1), 0.);
    let before_poll = app.edits.undo_len();
    collect_pad_decodes(&mut app);
    assert!(
        !app.status_messages_for_test()
            .iter()
            .any(|m| m.contains("stale-missing.wav") && m.contains("Could not load"))
    );
    assert_eq!(
        pad_path(&app, track, 0).as_deref(),
        b.to_str(),
        "cached choice"
    );
    assert_eq!(pad_path(&app, track, 1), None, "cleared pad");
    assert_eq!(
        pad_path(&app, track, 2).as_deref(),
        c.to_str(),
        "independent pad"
    );
    assert_eq!(app.edits.undo_len(), before_poll + 1, "only pad 2 landed");
}

#[test]
fn drum_pad_decode_is_not_applied_to_a_replacement_rack() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("first.wav");
    daw_engine::write_recording_wav(&path, 8_000, &[0.25; 64]).unwrap();
    for reuse_uid in [false, true] {
        let (mut app, track) = test_drum_rack();
        app.load_drum_pad_sample(track, 0, path.clone(), 0.);
        if reuse_uid {
            // Undo/removal invalidates the old instance even if a new rack
            // later occupies the same slot with the same numeric UID.
            let rack = app.project.track_mut(track).unwrap().clap_instrument.take();
            app.sync_project_to_engine(false, None);
            app.project.track_mut(track).unwrap().clap_instrument = rack;
        } else {
            // The live project can already name a different rack before the
            // media reply is polled; it must not inherit the old choice.
            let rack = app
                .project
                .track_mut(track)
                .unwrap()
                .clap_instrument
                .as_mut()
                .unwrap();
            let old_uid = rack.uid;
            rack.uid = 0;
            app.project.normalize_plugin_refs();
            assert_ne!(
                app.project
                    .track(track)
                    .unwrap()
                    .clap_instrument
                    .as_ref()
                    .unwrap()
                    .uid,
                old_uid
            );
        }
        collect_pad_decodes(&mut app);
        assert_eq!(pad_path(&app, track, 0), None, "reuse_uid={reuse_uid}");
        assert_eq!(app.edits.undo_len(), 0);
    }
}

#[test]
fn a_pad_takes_the_next_sample_in_its_folder_as_one_undo_step() {
    let (mut app, track) = test_drum_rack();
    let dir = tempfile::tempdir().unwrap();
    let paths = ["a.wav", "b.wav"].map(|name| dir.path().join(name));
    for path in &paths {
        daw_engine::write_recording_wav(path, 8_000, &[0.25; 64]).unwrap();
    }
    app.swap_pad_sample(track, 0, true, 0.);
    assert_eq!(pad_path(&app, track, 0), None, "nothing to swap yet");
    app.load_drum_pad_sample(track, 0, paths[0].clone(), 0.);
    collect_pad_decodes(&mut app);
    let undo = app.edits.undo_len();
    app.swap_pad_sample(track, 0, true, 0.);
    collect_pad_decodes(&mut app);
    assert_eq!(pad_path(&app, track, 0).as_deref(), paths[1].to_str());
    assert_eq!(app.edits.undo_len(), undo + 1);
}
