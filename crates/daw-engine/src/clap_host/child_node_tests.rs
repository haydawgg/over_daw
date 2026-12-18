//! Child-only nodes (no in-process instance) and LV2 hosting end to end.
//!
//! The LV2 tests compile `tests/fixtures/lv2/overdaw_test.c` with the
//! system C compiler and skip when there is none. Like the other isolation
//! tests they need the `overdaw-plugin-host` binary and fail without it.

use super::*;
use crate::clap_host::child_node::spawn_child_node;
use crate::clap_host::tests::wait_for_iso_quanta;

const HOST_REQUIRED: &str = "child-only nodes need the overdaw-plugin-host binary \
     (cargo build -p daw-engine --bin overdaw-plugin-host)";

/// Waits until the parent's worker thread has noticed that the child died.
/// The audio side can flag the node first (missed deadlines), so a slow
/// machine may see `processing_failed` before `child_exited`.
fn wait_for_child_exit(loaded: &LoadedClapPlugin) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !loaded.child_exited() {
        assert!(
            std::time::Instant::now() < deadline,
            "child exit went undetected"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// Feeds `blocks` blocks of `input` through `node`; returns the left and
/// right outputs. Live (ring) nodes are paced so the child keeps up.
fn render(node: &mut ClapAudioNode, input: f32, blocks: usize) -> (Vec<f32>, Vec<f32>) {
    const FRAMES: usize = 64;
    let live = node
        .isolated
        .as_ref()
        .is_some_and(|backend| backend.host_blocks() != u64::MAX);
    // Quanta the child finished before this call.
    let done = node
        .isolated
        .as_ref()
        .map_or(0, |backend| backend.host_blocks());
    let (mut left, mut right) = (Vec::new(), Vec::new());
    for block in 0..blocks {
        let (mut l, mut r) = ([0.0_f32; FRAMES], [0.0_f32; FRAMES]);
        node.process_block(
            &[input; FRAMES],
            &[input; FRAMES],
            &mut l,
            &mut r,
            FRAMES,
            None,
        );
        left.extend_from_slice(&l);
        right.extend_from_slice(&r);
        // Four 64-frame blocks make one 256-frame quantum.
        if live && block % 4 == 3 && !node.processing_failed() {
            wait_for_iso_quanta(node, done + (block / 4 + 1) as u64);
        }
    }
    (left, right)
}

#[test]
fn child_only_instrument_goes_silent_and_reports_a_crash_when_its_child_dies() {
    // The format-agnostic half of LV2 hosting, with a built-in instrument
    // standing in so it runs on every machine.
    let (mut loaded, mut node) = spawn_child_node(
        BUILTIN_BUNDLE_PATH,
        "org.overdaw.fm-keys",
        "",
        ClapPluginRole::Instrument,
        48_000,
        crate::MAX_BLOCK_FRAMES,
        None,
        true,
    )
    .expect(HOST_REQUIRED);
    assert!(node.is_isolated());
    assert!(!loaded.has_editor());
    assert!(
        loaded.param_count() > 0,
        "the descriptor carries the parameters"
    );
    assert_eq!(
        node.latency(),
        512,
        "live child-only latency is plug-in latency (0) plus two 256-frame quanta"
    );

    node.queue_note_on(0, 60, 110, None, Some(1));
    let (left, right) = render(&mut node, 0.0, 64);
    assert!(
        left.iter().chain(&right).any(|s| s.abs() > 1e-3),
        "the child-hosted instrument must sound before the crash"
    );
    assert!(!node.processing_failed());
    assert!(loaded.save_state().is_ok());

    node.isolated.as_ref().unwrap().simulate_exit();
    // The ring may still hold up to two finished quanta. After them the
    // node must be silent, not replay stale audio.
    let (left, right) = render(&mut node, 0.0, 32);
    assert!(
        left[1024..].iter().chain(&right[1024..]).all(|s| *s == 0.0),
        "a crashed instrument is silent"
    );
    assert!(node.processing_failed(), "the node reports the crash");
    wait_for_child_exit(&loaded);
    assert!(loaded.save_state().is_err(), "no state from a dead child");
    assert_eq!(node.latency(), 0, "a crashed node adds no latency");

    let mut rack = ClapPluginRack::new(256);
    rack.swap_node(5, ClapPluginRole::Instrument, Some(node))
        .unwrap();
    assert_eq!(
        rack.first_failed_plugin(),
        Some((5, "org.overdaw.fm-keys".to_owned()))
    );
    let node = rack
        .swap_node(5, ClapPluginRole::Instrument, None)
        .unwrap()
        .unwrap();
    loaded.deactivate_node(node);
}

#[test]
fn child_only_effect_reports_its_parameters_and_saves_offline() {
    let id = "org.overdaw.compressor";
    let (mut loaded, mut node) = spawn_child_node(
        BUILTIN_BUNDLE_PATH,
        id,
        "",
        ClapPluginRole::Effect(0),
        48_000,
        256,
        None,
        false,
    )
    .expect(HOST_REQUIRED);
    assert_eq!(node.latency(), 0, "offline nodes add no transport latency");
    let params = loaded.list_params();
    let param = params
        .first()
        .expect("the compressor has parameters")
        .clone();
    let value = if param.value == param.min_value {
        param.max_value
    } else {
        param.min_value
    };
    node.queue_param_value(param.id, value);
    let (left, _) = render(&mut node, 0.25, 4);
    assert!(left.iter().all(|s| s.is_finite()));
    assert!(!node.processing_failed());
    let saved = loaded
        .save_state_if_dirty()
        .expect("an edit that reached the child marks the state dirty")
        .unwrap();
    assert!(!saved.is_empty());
    assert!(loaded.load_state(&saved).is_err(), "must remount");
    assert!(loaded.reactivate(48_000, 256).is_err());
    loaded.deactivate_node(node);
}

/// Compiles the LV2 test fixture into a temporary bundle. `None` (skip)
/// when this build has no LV2 support or there is no C compiler.
fn lv2_fixture() -> Option<(tempfile::TempDir, PathBuf)> {
    if !cfg!(lv2_host) {
        eprintln!("skipping: built without LV2 support");
        return None;
    }
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lv2");
    let dir = tempfile::tempdir().ok()?;
    let bundle = dir.path().join("lv2").join("overdaw-test.lv2");
    fs::create_dir_all(&bundle).ok()?;
    for file in ["manifest.ttl", "plugins.ttl"] {
        fs::copy(
            fixtures.join("overdaw-test.lv2").join(file),
            bundle.join(file),
        )
        .ok()?;
    }
    let compiler = std::env::var_os("CC").unwrap_or_else(|| "cc".into());
    let build = |source: &str, library: &str| {
        std::process::Command::new(&compiler)
            .args(["-shared", "-fPIC", "-O1", "-o"])
            .arg(bundle.join(library))
            .arg(fixtures.join(source))
            .status()
            .is_ok_and(|status| status.success())
    };
    let built = build("overdaw_test.c", "overdaw_test.so")
        && build("overdaw_test_ui.c", "overdaw_test_ui.so");
    if !built {
        eprintln!("skipping: could not compile the LV2 test plug-in with {compiler:?}");
        return None;
    }
    Some((dir, bundle))
}

const GAIN: &str = "lv2:urn:overdaw:test:gain";
const BEEP: &str = "lv2:urn:overdaw:test:beep";

#[test]
fn lv2_discovery_lists_the_fixture_as_an_instrument_and_an_effect() {
    let Some((dir, bundle)) = lv2_fixture() else {
        return;
    };
    // A specification bundle beside it must not reach the scanner.
    let spec = dir.path().join("lv2").join("atom.lv2");
    fs::create_dir(&spec).unwrap();
    fs::write(
        spec.join("manifest.ttl"),
        "@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n<urn:spec> a lv2:Specification .",
    )
    .unwrap();
    let root = dir.path().join("lv2");
    let bundles = clap_bundle_paths(std::slice::from_ref(&root));
    assert_eq!(bundles, [lexically_normalized(&bundle).unwrap()]);

    let found = scan_clap_plugins_in_checked(&[root]).expect(HOST_REQUIRED);
    let ids: Vec<_> = found.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, [BEEP, GAIN], "sorted by name");
    let beep = &found[0];
    assert!(beep.is_instrument && !beep.is_effect);
    assert_eq!(beep.format_name(), "LV2");
    assert!(beep.default_isolation(), "LV2 always runs in the child");
    let gain = &found[1];
    assert!(gain.is_effect && !gain.is_instrument);
    assert_eq!(gain.vendor.as_deref(), Some("OverDAW tests"));
    assert!(gain.features.iter().any(|f| f == "amplifier"));
    assert!(
        requires_plugin_bridge(&gain.path),
        "the UI labels it always isolated"
    );
}

#[test]
fn lv2_effect_round_trips_audio_parameters_latency_and_state() {
    let Some((_dir, bundle)) = lv2_fixture() else {
        return;
    };
    let bundle = bundle.display().to_string();
    let load = |state: Option<&[u8]>| {
        spawn_child_node(
            &bundle,
            GAIN,
            "",
            ClapPluginRole::Effect(0),
            48_000,
            256,
            state,
            false,
        )
        .expect(HOST_REQUIRED)
    };
    let (mut loaded, mut node) = load(None);
    assert_eq!(loaded.plugin_name, GAIN, "no name given: the ID stands in");
    assert_eq!(node.latency(), 7, "the lv2:latency output is reported");
    let params = loaded.list_params();
    let ids: Vec<_> = params.iter().map(|p| p.id).collect();
    assert_eq!(ids, [0, 6], "input control ports, by port index");
    assert_eq!((params[0].name.as_str(), params[0].value), ("Gain", 1.0));
    assert!(!params[0].is_stepped);
    assert!(params[1].is_stepped, "enumerations are stepped");
    assert_eq!(params[1].display, "Clean", "scale points label values");
    assert_eq!(loaded.format_param_value(6, 1.0).as_deref(), Some("Invert"));
    assert_eq!(loaded.format_param_value(0, 0.5).as_deref(), Some("0.500"));

    let (left, right) = render(&mut node, 0.25, 2);
    assert!(left.iter().chain(&right).all(|s| (s - 0.25).abs() < 1e-6));

    node.queue_param_value(0, 0.5);
    node.queue_param_value(6, 1.0);
    let (left, _) = render(&mut node, 0.25, 2);
    assert!(
        left.iter().all(|s| (s + 0.125).abs() < 1e-6),
        "{:?}",
        &left[..4]
    );
    // Out-of-range values are clamped before they reach the plug-in.
    node.queue_param_value(0, 9.0);
    let (left, _) = render(&mut node, 0.25, 1);
    assert!(left.iter().all(|s| (s + 0.5).abs() < 1e-6));
    node.queue_param_value(0, 0.5);
    render(&mut node, 0.25, 1);

    let saved = loaded.save_state_if_dirty().unwrap().unwrap();
    assert!(saved.starts_with(b"ODLV2"));
    let params = loaded.list_params();
    assert_eq!((params[0].value, params[1].value), (0.5, 1.0));
    assert_eq!(
        params[1].display, "Invert",
        "the save refreshes the controls"
    );
    assert!(
        loaded.load_state(&saved).is_err(),
        "must remount both halves"
    );
    loaded.deactivate_node(node);

    let (mut restored, mut node) = load(Some(&saved));
    let (left, _) = render(&mut node, 0.25, 1);
    assert!(
        left.iter().all(|s| (s + 0.125).abs() < 1e-6),
        "state restores gain and mode"
    );
    assert_eq!(restored.list_params()[0].value, 0.5);
    drop(node);

    // A bypassed child-only effect passes audio through untouched.
    let (_loaded, mut node) = load(Some(&saved));
    node.set_bypassed(true);
    let (left, _) = render(&mut node, 0.25, 1);
    assert!(left.iter().all(|s| *s == 0.25));
}

#[test]
fn lv2_instrument_plays_midi_and_restores_the_state_extension() {
    let Some((_dir, bundle)) = lv2_fixture() else {
        return;
    };
    let bundle = bundle.display().to_string();
    let load = |state: Option<&[u8]>| {
        spawn_child_node(
            &bundle,
            BEEP,
            "Beep",
            ClapPluginRole::Instrument,
            48_000,
            256,
            state,
            false,
        )
        .expect(HOST_REQUIRED)
    };
    assert!(
        matches!(
            spawn_child_node(
                &bundle,
                BEEP,
                "",
                ClapPluginRole::Effect(0),
                48_000,
                256,
                None,
                false
            ),
            Err(ClapHostError::InvalidInput(_))
        ),
        "an instrument without audio inputs cannot be an insert effect"
    );
    let (mut loaded, mut node) = load(None);
    assert_eq!(loaded.plugin_name, "Beep");

    // A note at frame 10 of a 64-frame block, full velocity, level 0.5.
    node.queue_note_on(10, 60, 127, None, Some(3));
    let (left, right) = render(&mut node, 0.0, 1);
    assert!(
        left[..10].iter().all(|s| *s == 0.0),
        "sample-accurate start"
    );
    assert!(
        left[10..]
            .iter()
            .chain(&right[10..])
            .all(|s| (s - 0.5).abs() < 1e-6)
    );
    node.queue_note_off(0, 60, None, Some(3));
    let (left, _) = render(&mut node, 0.0, 1);
    assert!(left.iter().all(|s| *s == 0.0));

    // CC 70 flips a hidden "shape" that only the State extension saves.
    node.queue_control_change(0, 70, 127, None);
    node.queue_param_value(3, 1.0);
    node.queue_note_on(0, 64, 127, None, Some(4));
    let (left, _) = render(&mut node, 0.0, 1);
    assert!(
        left.iter().all(|s| (s + 1.0).abs() < 1e-6),
        "{:?}",
        &left[..4]
    );
    node.queue_note_off(0, 64, None, Some(4));
    render(&mut node, 0.0, 1);
    let saved = loaded.save_state_if_dirty().unwrap().unwrap();
    loaded.deactivate_node(node);

    let (_restored, mut node) = load(Some(&saved));
    node.queue_note_on(0, 60, 127, None, Some(5));
    let (left, _) = render(&mut node, 0.0, 1);
    assert!(
        left.iter().all(|s| (s + 1.0).abs() < 1e-6),
        "level (a port) and shape (State extension) both restore"
    );
    // All notes off reaches the plug-in as CC 123.
    node.queue_all_notes_off();
    let (left, _) = render(&mut node, 0.0, 1);
    assert!(left.iter().all(|s| *s == 0.0));
}

#[test]
fn lv2_instrument_crash_in_live_playback_is_silent_and_reported() {
    let Some((_dir, bundle)) = lv2_fixture() else {
        return;
    };
    let (loaded, mut node) = spawn_child_node(
        &bundle.display().to_string(),
        BEEP,
        "",
        ClapPluginRole::Instrument,
        48_000,
        256,
        None,
        true,
    )
    .expect(HOST_REQUIRED);
    assert_eq!(node.latency(), 512);
    node.queue_note_on(0, 60, 127, None, Some(1));
    let (left, _) = render(&mut node, 0.0, 24);
    assert!(
        left[1024..].iter().all(|s| (s - 0.5).abs() < 1e-6),
        "after the two-quantum delay, the held note sounds"
    );
    node.isolated.as_ref().unwrap().simulate_exit();
    let (left, right) = render(&mut node, 0.0, 32);
    assert!(left[1024..].iter().chain(&right[1024..]).all(|s| *s == 0.0));
    assert!(node.processing_failed());
    wait_for_child_exit(&loaded);
}

#[test]
fn lv2_ids_load_only_from_configured_folders() {
    let Some((_dir, bundle)) = lv2_fixture() else {
        return;
    };
    // The fixture sits in a temporary folder outside every LV2 path.
    let cfg = daw_core::ClapPluginConfig {
        plugin_id: GAIN.to_owned(),
        bundle_path: bundle.display().to_string(),
        ..Default::default()
    };
    let err =
        LoadedClapPlugin::load_configured(&cfg, ClapPluginRole::Effect(0), 48_000, 256, None, None)
            .unwrap_err();
    assert!(matches!(err, ClapHostError::InvalidInput(_)), "{err}");
    assert!(!bundle_path_loads_here(&cfg.bundle_path));
}

/// Loads the first stereo-capable LV2 effect installed on this machine
/// through the public entry point. Skips when there is none.
#[test]
fn installed_lv2_effect_smoke_test() {
    if !cfg!(lv2_host) {
        return;
    }
    let roots: Vec<PathBuf> = default_lv2_search_paths()
        .into_iter()
        .filter(|path| path.is_dir())
        .collect();
    let mut chosen = None;
    for bundle in clap_bundle_paths(&roots).into_iter().take(64) {
        let Ok(plugins) = crate::child_host::scan_lv2_bundle(&bundle) else {
            continue;
        };
        if let Some(plugin) = plugins.into_iter().find(|p| p.is_effect) {
            chosen = Some(plugin);
            break;
        }
    }
    let Some(plugin) = chosen else {
        eprintln!("skipping: no LV2 effect installed");
        return;
    };
    eprintln!("smoke-testing {} ({})", plugin.name, plugin.id);
    let cfg = daw_core::ClapPluginConfig {
        plugin_id: plugin.id.clone(),
        plugin_name: plugin.name.clone(),
        bundle_path: plugin.path.display().to_string(),
        isolated: plugin.default_isolation(),
        ..Default::default()
    };
    let load = |state: Option<&[u8]>| {
        LoadedClapPlugin::load_configured(&cfg, ClapPluginRole::Effect(0), 48_000, 256, state, None)
    };
    let (mut loaded, mut node) = match load(None) {
        Ok(pair) => pair,
        Err(err) => panic!("{} failed to load: {err}", plugin.id),
    };
    let (left, right) = render(&mut node, 0.1, 16);
    assert!(left.iter().chain(&right).all(|s| s.is_finite()));
    assert!(!node.processing_failed());
    let state = loaded.save_state().unwrap();
    loaded.deactivate_node(node);
    let (_reloaded, node) = load(Some(&state)).unwrap();
    assert!(!node.processing_failed());
}

#[cfg(target_os = "linux")]
#[test]
fn third_party_clap_runs_isolated_by_default_on_linux() {
    let plugin = |path: &str| DiscoveredClapPlugin {
        path: PathBuf::from(path),
        id: "com.example.synth".to_owned(),
        name: "Synth".to_owned(),
        vendor: None,
        version: None,
        description: None,
        features: Vec::new(),
        is_instrument: true,
        is_effect: false,
        has_sidechain: false,
    };
    // The helper shows its editor, so nothing is lost by isolating it.
    assert!(plugin("/usr/lib/clap/Synth.clap").default_isolation());
    assert!(!plugin(BUILTIN_BUNDLE_PATH).default_isolation());
}

// Editors open only where the helper has an X11 main loop.
#[cfg(target_os = "linux")]
#[test]
fn lv2_editor_opens_in_the_child_and_its_knob_moves_reach_the_dsp() {
    let Some((_dir, bundle)) = lv2_fixture() else {
        return;
    };
    let (mut loaded, mut node) = spawn_child_node(
        &bundle.display().to_string(),
        GAIN,
        "Gain",
        ClapPluginRole::Effect(0),
        48_000,
        256,
        None,
        true,
    )
    .expect(HOST_REQUIRED);
    if !crate::child_editor::x11_available() {
        assert!(!loaded.has_editor(), "no display, no editor");
        return;
    }
    assert!(loaded.has_editor(), "the fixture declares an X11 UI");
    if loaded.open_editor("OverDAW test — Gain").is_err() {
        eprintln!("skipping: the X server refused the editor window");
        return;
    }
    assert!(loaded.editor_open());
    // The editor hears gain 1.0 and writes back 0.5, as a knob turn.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        render(&mut node, 0.25, 4);
        std::thread::sleep(std::time::Duration::from_millis(10));
        loaded.poll_editor();
        if let Some(Ok(_)) = loaded.save_state_if_dirty()
            && loaded.list_params()[0].value == 0.5
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the editor's edit never reached the DSP (editor open: {})",
            loaded.editor_open()
        );
    }
    let (left, _) = render(&mut node, 0.25, 8);
    assert!(
        left[left.len() - 64..]
            .iter()
            .all(|s| (s - 0.125).abs() < 1e-6),
        "the DSP plays at the editor's gain"
    );
    assert!(loaded.editor_open(), "the window stays open");
    loaded.close_editor();
    render(&mut node, 0.25, 4);
    assert!(!loaded.editor_open());
    loaded.deactivate_node(node);
}

/// Bundles the `vst3_test_gain` example (built by `cargo test`) as a
/// `.vst3`. `None` (skip) when it was not built, as with `cargo test --lib`.
#[cfg(target_os = "linux")]
fn vst3_fixture() -> Option<(tempfile::TempDir, PathBuf)> {
    // The profile folder (target/debug) is an ancestor of the test binary,
    // at a depth that depends on cargo's layout.
    let exe = std::env::current_exe().ok()?;
    let Some(library) = exe
        .ancestors()
        .map(|dir| dir.join("examples/libvst3_test_gain.so"))
        .find(|library| library.exists())
    else {
        eprintln!("skipping: build the vst3_test_gain example first");
        return None;
    };
    let dir = tempfile::tempdir().ok()?;
    let bundle = dir.path().join("vst3").join("OverDAW Test Gain.vst3");
    let binary = bundle
        .join("Contents")
        .join(format!("{}-linux", std::env::consts::ARCH));
    fs::create_dir_all(&binary).ok()?;
    fs::copy(&library, binary.join("OverDAW Test Gain.so")).ok()?;
    Some((dir, bundle))
}

#[cfg(target_os = "linux")]
#[test]
fn vst3_scan_lists_the_fixture_through_the_helper() {
    let Some((_dir, bundle)) = vst3_fixture() else {
        return;
    };
    assert!(is_linux_vst3_bundle(&bundle));
    assert!(
        requires_plugin_bridge(&bundle),
        "VST3 never loads in the DAW"
    );
    let found = crate::child_host::scan_vst3_bundle(&bundle).expect(HOST_REQUIRED);
    assert_eq!(found.len(), 1, "{found:?}");
    let gain = &found[0];
    assert_eq!(gain.id, "vst3:6E33225254224A00AA69301AF318797D");
    assert_eq!(gain.name, "Gain (vst3-rs example plugin)");
    assert!(gain.is_effect && !gain.is_instrument);
    assert_eq!(gain.format_name(), "VST3");
    assert!(gain.default_isolation());

    // A broken bundle fails the scan without taking the DAW with it.
    let broken = bundle.with_file_name("Broken.vst3");
    fs::create_dir_all(broken.join("Contents/x86_64-linux")).unwrap();
    fs::write(
        broken.join("Contents/x86_64-linux/Broken.so"),
        b"not a library",
    )
    .unwrap();
    assert!(crate::child_host::scan_vst3_bundle(&broken).is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn vst3_effect_round_trips_audio_parameters_and_state() {
    let Some((_dir, bundle)) = vst3_fixture() else {
        return;
    };
    const GAIN_ID: &str = "vst3:6E33225254224A00AA69301AF318797D";
    let bundle = bundle.display().to_string();
    for live in [false, true] {
        let load = |state: Option<&[u8]>| {
            spawn_child_node(
                &bundle,
                GAIN_ID,
                "Gain",
                ClapPluginRole::Effect(0),
                48_000,
                256,
                state,
                live,
            )
            .expect(HOST_REQUIRED)
        };
        let (mut loaded, mut node) = load(None);
        let params = loaded.list_params();
        assert_eq!(params.len(), 1, "{params:?}");
        assert_eq!((params[0].id, params[0].value), (0, 1.0));
        assert_eq!((params[0].min_value, params[0].max_value), (0.0, 1.0));
        assert_eq!(
            loaded.has_editor(),
            live && crate::child_editor::x11_available(),
            "the fixture's X11 view, offered when it can be shown"
        );

        // Live transport adds its latency (512 frames) before any output.
        let blocks = 8 + node.latency().div_ceil(64);
        let (left, right) = render(&mut node, 0.25, blocks);
        let tail = |samples: &[f32]| samples[samples.len() - 64..].to_vec();
        assert!(
            tail(&left)
                .iter()
                .chain(&tail(&right))
                .all(|s| (s - 0.25).abs() < 1e-6),
            "unity gain passes audio (live={live}): {:?}",
            &left[..4]
        );
        node.queue_param_value(0, 0.5);
        let (left, _) = render(&mut node, 0.25, blocks);
        assert!(
            tail(&left).iter().all(|s| (s - 0.125).abs() < 1e-6),
            "automation reaches the processor (live={live}): {:?}",
            tail(&left)[..4].to_vec()
        );
        assert!(!node.processing_failed());

        let saved = loaded.save_state_if_dirty().unwrap().unwrap();
        assert!(
            plughost_core::PluginState::from_bytes(&saved).is_ok(),
            "the project keeps the bridge's state format"
        );
        assert_eq!(
            loaded.list_params()[0].value,
            0.5,
            "the save refreshes the controls from the controller"
        );
        // A later change reaches the controller too.
        node.queue_param_value(0, 0.25);
        render(&mut node, 0.25, blocks);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while loaded.list_params()[0].value != 0.25 {
            assert!(
                std::time::Instant::now() < deadline,
                "the controller missed the second change (live={live})"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
            // Each save refreshes the controls from the controller.
            let _ = loaded.save_state();
        }
        loaded.deactivate_node(node);
        let (_restored, mut node) = load(Some(&saved));
        let (left, _) = render(&mut node, 0.25, 4);
        assert!(left.iter().all(|s| s.is_finite()));
        assert!(!node.processing_failed());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn vst3_editor_opens_in_the_child_and_its_run_loop_edits_reach_the_dsp() {
    let Some((_dir, bundle)) = vst3_fixture() else {
        return;
    };
    let (mut loaded, mut node) = spawn_child_node(
        &bundle.display().to_string(),
        "vst3:6E33225254224A00AA69301AF318797D",
        "Gain",
        ClapPluginRole::Effect(0),
        48_000,
        256,
        None,
        true,
    )
    .expect(HOST_REQUIRED);
    if !crate::child_editor::x11_available() {
        assert!(!loaded.has_editor(), "no display, no editor");
        return;
    }
    if loaded.open_editor("OverDAW test — Gain").is_err() {
        eprintln!("skipping: the X server refused the editor window");
        return;
    }
    assert!(loaded.editor_open());
    // The view's run-loop timer turns the gain to 0.5.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let blocks = 4 + node.latency().div_ceil(64);
    loop {
        let (left, _) = render(&mut node, 0.25, blocks);
        loaded.poll_editor();
        if left[left.len() - 64..]
            .iter()
            .all(|s| (s - 0.125).abs() < 1e-6)
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the editor's edit never reached the DSP (editor open: {})",
            loaded.editor_open()
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        loaded.save_state_if_dirty().is_some(),
        "an editor edit marks the plug-in's state dirty"
    );
    assert!(loaded.editor_open(), "the window stays open");
    loaded.close_editor();
    render(&mut node, 0.25, 4);
    assert!(!loaded.editor_open());
    loaded.deactivate_node(node);
}
