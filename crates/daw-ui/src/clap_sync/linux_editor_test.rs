//! Linux integration with the repo's LV2 gain fixture and real child hosts.
//! Set OVERDAW_TEST_EDITOR_X11=1 under Xvfb to require a working native
//! window. Without it we exercise the same two instances with host controls.
//! Point TMPDIR and LV2_PATH at the same private test folder so these
//! ephemeral bundles are inside an allowed search root, just like installed
//! plug-ins. No change to the user's plug-in directories is needed.
use super::*;
use crate::plugin_probe::{PluginProbes, probe_key};
use crate::plugin_worker::ProbeOutcome;
use daw_core::{ClapPluginConfig, Project};
use std::time::{Duration, Instant};

const ID: &str = "lv2:urn:overdaw:test:gain";

fn fixture(dir: &Path) -> std::path::PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../daw-engine/tests/fixtures/lv2");
    let bundle = dir.join("overdaw-test.lv2");
    std::fs::create_dir(&bundle).unwrap();
    for name in ["manifest.ttl", "plugins.ttl"] {
        std::fs::copy(src.join("overdaw-test.lv2").join(name), bundle.join(name)).unwrap();
    }
    for stem in ["overdaw_test", "overdaw_test_ui"] {
        assert!(
            std::process::Command::new(std::env::var_os("CC").unwrap_or_else(|| "cc".into()))
                .args(["-shared", "-fPIC", "-O1", "-o"])
                .arg(bundle.join(format!("{stem}.so")))
                .arg(src.join(format!("{stem}.c")))
                .status()
                .unwrap()
                .success()
        );
    }
    bundle
}

fn sync(app: &mut DawApp, engine: &mut daw_engine::AudioEngine) {
    for _ in 0..8 {
        app.sync_clap_plugins_at_rate(48_000, None, false);
        engine.render_interleaved_f32(&mut [0.; 512], 2);
        app.drain_clap_garbage();
        if !app.clap.mount_backlog {
            return;
        }
    }
    panic!("mount backlog did not drain");
}

fn session(project: Project, bundle: &str) -> (DawApp, daw_engine::AudioEngine) {
    let mut app = DawApp::new();
    app.project = project;
    // Mark this locally compiled fixture as checked, without touching the
    // user's probe cache. Mount and UI still use the actual child executable.
    app.clap.probes = PluginProbes::default();
    let key = format!("{}|isolated=true", probe_key(bundle, ID).unwrap());
    app.clap
        .probes
        .begin_test_probe(key)
        .send(ProbeOutcome::Ok)
        .unwrap();
    app.clap.probes.poll();
    let mut engine = crate::edit::tests::attach_engine(&mut app);
    sync(&mut app, &mut engine);
    (app, engine)
}

fn gain(
    app: &mut DawApp,
    engine: &mut daw_engine::AudioEngine,
    slot: ClapSlot,
    target: f64,
    native: bool,
) {
    let id = app.clap.mounted[&slot].instance_id;
    if native {
        let p = app.clap.instances.get_mut(&id).unwrap();
        assert!(p.has_editor(), "an X11 editor is required for this run");
        p.open_editor("OverDAW reorder fixture").unwrap();
        // Opening the fixture's real GTK-free X11 editor halves the gain.
    } else {
        app.audio
            .engine
            .as_mut()
            .unwrap()
            .clap_cmd_tx
            .send(ClapTrackCommand::SetParam {
                track_id: slot.0,
                role: slot.1,
                param_id: 0,
                value: target,
            });
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        engine.render_interleaved_f32(&mut [0.; 512], 2);
        std::thread::sleep(Duration::from_millis(5));
        let p = app.clap.instances.get_mut(&id).unwrap();
        p.poll_editor();
        if p.save_state().is_ok() && p.list_params()[0].value == target {
            assert!(
                !native || p.editor_open(),
                "the real window must still be open"
            );
            return;
        }
        assert!(
            Instant::now() < deadline,
            "plug-in did not report gain {target}"
        );
    }
}

#[test]
#[ignore = "requires a C compiler and built overdaw-plugin-host; Linux CI also requires Xvfb"]
fn linux_lv2_editor_reorder_and_reopen() {
    let d = tempfile::tempdir().unwrap();
    let bundle = fixture(d.path());
    let path = bundle.to_str().unwrap();
    let native = std::env::var_os("OVERDAW_TEST_EDITOR_X11").is_some();
    let cfg = ClapPluginConfig {
        bundle_path: path.into(),
        plugin_id: ID.into(),
        isolated: true,
        ..Default::default()
    };
    let mut project = Project::demo_4bar();
    let owner = project.tracks[0].id;
    project.tracks[0].clap_effects = vec![cfg.clone(), cfg];
    project.normalize_plugin_refs();
    let [a, b] = [0, 1].map(|i| (owner, ClapPluginRole::Effect(i)));
    let (mut app, mut engine) = session(project, path);
    gain(&mut app, &mut engine, a, 0.5, native);
    gain(&mut app, &mut engine, b, 0.5, native);
    let first = app.clap.mounted[&a].clone();
    let second_id = app.clap.mounted[&b].instance_id;
    app.clap
        .instances
        .get_mut(&second_id)
        .unwrap()
        .close_editor();
    assert!(app.snapshot_all_clap_states_into_project().is_empty());
    assert_eq!(
        app.project.tracks[0].clap_effects[0].state_blob,
        app.project.tracks[0].clap_effects[1].state_blob
    );
    assert!(app.apply_fx_drop(owner, 0, owner, 1, false));
    sync(&mut app, &mut engine);
    assert_ne!(
        app.clap.mounted[&a].instance_id, first.instance_id,
        "old native editor now edits a different plug-in"
    );
    assert_eq!(app.clap.mounted[&b].config.uid, first.config.uid);
    gain(&mut app, &mut engine, b, 0.25, native);
    assert!(app.snapshot_all_clap_states_into_project().is_empty());
    let file = d.path().join("reordered.overdaw");
    app.project.save_to_file(&file).unwrap();
    drop(engine);
    drop(app);

    let (mut reopened, _engine) = session(Project::load_from_file(&file).unwrap(), path);
    for (slot, expected) in [(a, 0.5), (b, 0.25)] {
        let rec = &reopened.clap.mounted[&slot];
        let p = reopened.clap.instances.get_mut(&rec.instance_id).unwrap();
        p.save_state().unwrap();
        assert_eq!(p.list_params()[0].value, expected);
    }
}
