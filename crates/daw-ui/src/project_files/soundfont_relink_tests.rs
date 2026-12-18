use super::*;
use std::time::{Duration, Instant};

const BANK: &[u8] = include_bytes!("../../../daw-engine/tests/fixtures/two-banks.sf2");

fn add_player(app: &mut DawApp, name: &str, source: &Path, program: u8, bank: u8) -> u64 {
    let id = app.project.add_track(name).unwrap();
    app.project.track_mut(id).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
        bundle_path: daw_core::BUILTIN_CLAP_BUNDLE.into(),
        plugin_id: daw_plugins::GM_PLAYER_ID.into(),
        state_blob: daw_plugins::pack_gm_state(
            &source.to_string_lossy(),
            program,
            false,
            bank,
            0.25,
            0.125,
            -3.0,
        )
        .into(),
        ..Default::default()
    });
    app.project.normalize_plugin_refs();
    id
}

fn blob(project: &Project, id: u64) -> &[u8] {
    &project
        .track(id)
        .unwrap()
        .clap_instrument
        .as_ref()
        .unwrap()
        .state_blob
}

fn bank_path(project: &Project, id: u64) -> PathBuf {
    daw_plugins::gm_soundfont_path(blob(project, id))
        .unwrap()
        .into()
}

// Exercise the same picker completion and media worker that “Locate File…” uses.
fn locate(app: &mut DawApp, previous: &Path, replacement: &Path) {
    app.files.active_picker = Some(ActivePicker {
        request: FilePicker::RelinkAudio(previous.to_owned()),
        future: Box::pin(std::future::ready(Some(replacement.to_owned().into()))),
    });
    app.run_file_picker(
        &egui::Context::default(),
        &eframe::Frame::_new_kittest(),
        0.0,
    );
    let end = Instant::now() + Duration::from_secs(5);
    while app.media_loader.is_loading() {
        app.poll_media(0.0);
        assert!(Instant::now() < end, "media worker did not complete");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn release_regression_locate_shared_soundfont_relinks_once_and_reopens() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("old orchestra.sf2");
    let replacement = dir.path().join("orchestra.sf2");
    std::fs::write(&replacement, BANK).unwrap();
    let mut app = DawApp::new();
    let lead = add_player(&mut app, "Lead", &missing, 0, 1);
    let pad = add_player(&mut app, "Pad", &missing, 20, 0);
    let lead_settings = daw_plugins::gm_state_params(blob(&app.project, lead));
    let pad_settings = daw_plugins::gm_state_params(blob(&app.project, pad));
    let undo_len = app.undo.history.undo_len();

    locate(&mut app, &missing, &replacement);
    for id in [lead, pad] {
        assert_eq!(
            bank_path(&app.project, id),
            replacement,
            "both GM slots use the chosen bank"
        );
    }
    assert_eq!(
        daw_plugins::gm_state_params(blob(&app.project, lead)),
        lead_settings
    );
    assert_eq!(
        daw_plugins::gm_state_params(blob(&app.project, pad)),
        pad_settings
    );
    assert_eq!(app.undo.history.undo_len(), undo_len + 1);
    app.perform_undo(1.0);
    for id in [lead, pad] {
        assert_eq!(bank_path(&app.project, id), missing);
    }
    app.perform_redo(2.0);
    let song = dir.path().join("session.overdaw.json");
    app.finish_save(song.clone(), false, false, 3.0);
    assert!(app.poll_pending_save(true, 3.0));
    let saved = Project::load_from_file(&song).unwrap();
    for id in [lead, pad] {
        assert_eq!(bank_path(&saved, id), Path::new("orchestra.sf2"));
    }
    app.request_project_action(ProjectAction::Open(song), 4.0);
    for id in [lead, pad] {
        assert_eq!(bank_path(&app.project, id), replacement);
    }
}

#[test]
fn release_regression_locate_soundfont_rejects_wav_without_changing_patch() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("orchestra.sf2");
    let wave = dir.path().join("not-a-bank.sf2");
    daw_engine::write_recording_wav(&wave, 8_000, &[0.1; 64]).unwrap();
    let mut app = DawApp::new();
    let lead = add_player(&mut app, "Lead", &missing, 17, 1);
    let before = blob(&app.project, lead).to_vec();
    let undo_len = app.undo.history.undo_len();
    locate(&mut app, &missing, &wave);
    assert_eq!(blob(&app.project, lead), before);
    assert_eq!(app.undo.history.undo_len(), undo_len);
    assert!(
        app.status_messages_for_test()
            .iter()
            .any(|m| m.contains("SoundFont"))
    );
}

#[test]
fn release_regression_locate_restored_soundfont_makes_the_mounted_player_audible() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("returning bank.sf2");
    let mut app = DawApp::new();
    app.project.tracks.clear();
    let track = add_player(&mut app, "Restored GM", &source, 0, 0);
    let mut engine = crate::edit::tests::attach_engine(&mut app);
    app.sync_clap_plugins_at_rate(48_000, None, false);
    engine.render_interleaved_f32(&mut [0.; 512], 2);
    let slot = (track, daw_engine::clap_host::ClapPluginRole::Instrument);
    let id = app.clap.mounted[&slot].instance_id;
    let play = |app: &mut DawApp, engine: &mut daw_engine::AudioEngine| {
        app.send_command(daw_core::Command::NoteOn {
            track_id: track,
            pitch: 60,
            velocity: 110,
        });
        let mut block = [0.0f32; 4096];
        engine.render_interleaved_f32(&mut block, 2);
        let peak = block.iter().fold(0.0f32, |p, v| p.max(v.abs()));
        app.send_command(daw_core::Command::NoteOff {
            track_id: track,
            pitch: 60,
        });
        engine.render_interleaved_f32(&mut block, 2);
        peak
    };
    assert!(
        play(&mut app, &mut engine) < 1e-7,
        "a missing explicit bank must be silent"
    );
    // Change live parameters without editing the cached project state first.
    // Locate must preserve them, not reload the older project snapshot.
    let live = daw_plugins::pack_gm_state(&source.to_string_lossy(), 0, false, 1, 0.375, 0.25, -6.);
    let player = app.clap.instances.get_mut(&id).unwrap();
    player.load_state(&live).unwrap();
    player.mark_dirty();
    let settings = daw_plugins::gm_state_params(&live);
    let before = app.undo.history.undo_len();
    std::fs::write(&source, BANK).unwrap();
    locate(&mut app, &source, &source);
    // Drive the same callback handoff and main-thread reactivation as a
    // desktop frame. No audio device is required for the output assertion.
    for _ in 0..8 {
        engine.render_interleaved_f32(&mut [0.; 512], 2);
        app.drain_clap_garbage();
        app.service_clap_instances_at_rate_with(
            48_000,
            &mut daw_engine::clap_host::ClapAudioNode::isolate,
        );
    }
    assert!(
        play(&mut app, &mut engine) > 1e-5,
        "the existing silent player must now sound"
    );
    assert_eq!(
        daw_plugins::gm_state_params(blob(&app.project, track)),
        settings
    );
    // Reactivation gives the new audio node its own instance ID.
    let active_id = app.clap.mounted[&slot].instance_id;
    let active = app
        .clap
        .instances
        .get_mut(&active_id)
        .unwrap()
        .save_state()
        .unwrap();
    assert_eq!(daw_plugins::gm_state_params(&active), settings);
    assert_eq!(
        app.undo.history.undo_len(),
        before,
        "same path is not an edit"
    );
    assert!(
        app.audio_cache.get_cached(&source).is_none(),
        "SF2 is not PCM"
    );
    assert!(app.audio_cache.cached_failure(&source).is_none());
}
