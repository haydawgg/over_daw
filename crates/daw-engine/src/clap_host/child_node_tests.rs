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
    render_sc(node, input, None, blocks)
}

/// Like [`render`], with a routed sidechain of constant `(left, right)`.
fn render_sc(
    node: &mut ClapAudioNode,
    input: f32,
    sidechain: Option<(f32, f32)>,
    blocks: usize,
) -> (Vec<f32>, Vec<f32>) {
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
        let side = sidechain.map(|(sl, sr)| ([sl; FRAMES], [sr; FRAMES]));
        node.process_block_sc(
            &[input; FRAMES],
            &[input; FRAMES],
            side.as_ref().map(|(sl, sr)| (sl.as_slice(), sr.as_slice())),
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
const ECHO: &str = "lv2:urn:overdaw:test:echo";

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
    assert_eq!(ids, [BEEP, ECHO, GAIN], "sorted by name");
    let beep = &found[0];
    assert!(beep.is_instrument && !beep.is_effect);
    assert_eq!(beep.format_name(), "LV2");
    assert!(beep.default_isolation(), "LV2 always runs in the child");
    let gain = &found[2];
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
    assert_eq!(params[0].display, "1.00 x", "the port's own unit");
    assert_eq!(loaded.format_param_value(0, 0.5).as_deref(), Some("0.50 x"));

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

    // "Hot" mode reports 64 samples: the new latency applies without a reload.
    node.queue_param_value(6, 2.0);
    render(&mut node, 0.25, 1);
    assert_eq!(node.latency(), 64, "a latency change applies at once");
    node.queue_param_value(6, 1.0);
    render(&mut node, 0.25, 1);
    assert_eq!(node.latency(), 7);

    let saved = loaded.save_state_if_dirty().unwrap().unwrap();
    assert!(saved.starts_with(b"ODLV2"));
    let params = loaded.list_params();
    assert_eq!((params[0].value, params[1].value), (0.5, 1.0));
    assert_eq!(
        params[1].display, "Invert",
        "the save refreshes the controls"
    );
    assert_eq!(params[0].display, "0.50 x");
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

    // The isSideChain port is a sidechain, not a third main input: a
    // routed key reaches it (mono, so L and R averaged), an unrouted one is
    // silence.
    let (sidechained, mut node) = load(Some(&saved));
    assert!(sidechained.has_sidechain() && node.has_sidechain());
    let (left, right) = render_sc(&mut node, 0.25, Some((0.5, 0.1)), 2);
    assert!(
        left.iter()
            .chain(&right)
            .all(|s| (s - (-0.125 + 0.3)).abs() < 1e-6),
        "{:?}",
        &left[..4]
    );
    let (left, _) = render(&mut node, 0.25, 1);
    assert!(left.iter().all(|s| (s + 0.125).abs() < 1e-6));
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
    assert_eq!(
        loaded.list_params()[0].display,
        "* 0.5",
        "a unit the LV2 units extension defines"
    );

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
fn lv2_latency_change_in_live_playback_reaches_delay_compensation() {
    let Some((_dir, bundle)) = lv2_fixture() else {
        return;
    };
    let (_loaded, mut node) = spawn_child_node(
        &bundle.display().to_string(),
        GAIN,
        "",
        ClapPluginRole::Effect(0),
        48_000,
        256,
        None,
        true,
    )
    .expect(HOST_REQUIRED);
    assert_eq!(node.latency(), 7 + 512, "plug-in latency plus two quanta");
    node.queue_param_value(6, 2.0);
    // The change comes back with the child's next blocks; allow a few quanta.
    for _ in 0..40 {
        render(&mut node, 0.25, 4);
        if node.latency() != 7 + 512 {
            break;
        }
    }
    assert_eq!(node.latency(), 64 + 512, "no reload is needed");

    // Live playback carries the sidechain to the child too.
    let (left, right) = render_sc(&mut node, 0.25, Some((0.5, 0.5)), 24);
    let tail = left.len() - 256;
    assert!(
        left[tail..]
            .iter()
            .chain(&right[tail..])
            .all(|s| (s - 0.75).abs() < 1e-6),
        "{:?}",
        &left[tail..tail + 4]
    );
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

// Editors open only where the helper has an X11 main loop.
#[cfg(target_os = "linux")]
#[test]
fn lv2_editor_atom_messages_reach_the_dsp_and_its_replies_reach_the_editor() {
    let Some((_dir, bundle)) = lv2_fixture() else {
        return;
    };
    let (mut loaded, mut node) = spawn_child_node(
        &bundle.display().to_string(),
        ECHO,
        "Echo",
        ClapPluginRole::Effect(0),
        48_000,
        256,
        None,
        true,
    )
    .expect(HOST_REQUIRED);
    if !crate::child_editor::x11_available() {
        return;
    }
    let (left, _) = render(&mut node, 0.25, 2);
    assert!(left.iter().all(|&s| s == 0.0), "silent until a message");
    if loaded.open_editor("OverDAW test — Echo").is_err() {
        eprintln!("skipping: the X server refused the editor window");
        return;
    }
    // The editor sends 42 (DC 0.42); the DSP replies 43 on its notify
    // port, only if that port got its rsz:minimumSize; hearing it, the
    // editor sends 44.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut heard = Vec::new();
    loop {
        let (left, right) = render(&mut node, 0.25, 2);
        let level = left[left.len() - 1];
        assert_eq!(level, right[right.len() - 1]);
        if heard.last() != Some(&level) {
            heard.push(level);
        }
        if (level - 0.44).abs() < 1e-6 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        loaded.poll_editor();
        assert!(
            std::time::Instant::now() < deadline,
            "the round trip stalled; levels heard: {heard:?}"
        );
    }
    assert_eq!(heard.len(), 3, "0, then 0.42, then 0.44: {heard:?}");
    assert!((heard[1] - 0.42).abs() < 1e-6, "{heard:?}");
    loaded.close_editor();
    loaded.deactivate_node(node);
}

/// Bundles the `vst3_test_gain` example (built by `cargo test`) as a
/// `.vst3`. `None` (skip) when it was not built, as with `cargo test --lib`.
#[cfg(target_os = "linux")]
const VST3_GAIN: &str = "vst3:6E33225254224A00AA69301AF318797D";
/// The fixture's mono class: it accepts only mono buses.
#[cfg(target_os = "linux")]
const VST3_GAIN_MONO: &str = "vst3:6E33225254224A00AA69301AF318797E";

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
    assert_eq!(found.len(), 2, "{found:?}");
    for (id, name) in [
        (VST3_GAIN, "Gain (vst3-rs example plugin)"),
        (VST3_GAIN_MONO, "Gain Mono (vst3-rs example plugin)"),
    ] {
        let gain = found.iter().find(|p| p.id == id).expect(id);
        assert_eq!(gain.name, name);
        assert!(gain.is_effect && !gain.is_instrument);
        assert_eq!(gain.format_name(), "VST3");
        assert!(gain.default_isolation());
    }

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
    let bundle = bundle.display().to_string();
    for live in [false, true] {
        let load = |state: Option<&[u8]>| {
            spawn_child_node(
                &bundle,
                VST3_GAIN,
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
            params[0].display, "0.0 dB",
            "the plug-in's own text, with its unit"
        );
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

        // A bypass and a stop tell every plug-in to end its notes, this one
        // without an event input too. It must go on processing.
        node.set_bypassed(true);
        render(&mut node, 0.25, blocks);
        node.set_bypassed(false);
        node.queue_all_notes_off();
        let (left, _) = render(&mut node, 0.25, blocks);
        assert!(!node.processing_failed());
        assert!(
            tail(&left).iter().all(|s| (s - 0.125).abs() < 1e-6),
            "still processing (live={live}): {:?}",
            tail(&left)[..4].to_vec()
        );

        // The auxiliary input bus is the sidechain: a routed key is added
        // to the output side by side, an unrouted one is silence.
        assert!(loaded.has_sidechain() && node.has_sidechain());
        let (left, right) = render_sc(&mut node, 0.25, Some((0.5, 0.1)), blocks);
        assert!(
            tail(&left).iter().all(|s| (s - 0.625).abs() < 1e-6)
                && tail(&right).iter().all(|s| (s - 0.225).abs() < 1e-6),
            "the sidechain reaches the aux bus (live={live}): {:?} {:?}",
            tail(&left)[..2].to_vec(),
            tail(&right)[..2].to_vec()
        );
        let (left, _) = render(&mut node, 0.25, blocks);
        assert!(tail(&left).iter().all(|s| (s - 0.125).abs() < 1e-6));

        let saved = loaded.save_state_if_dirty().unwrap().unwrap();
        assert!(
            plughost_core::PluginState::from_bytes(&saved).is_ok(),
            "the project keeps the bridge's state format"
        );
        let params = loaded.list_params();
        assert_eq!(
            params[0].value, 0.5,
            "the save refreshes the controls from the controller"
        );
        assert_eq!(params[0].display, "-6.0 dB", "and their text");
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

/// A genuine VST3 I/O restart that removes its aux bus must not leave this
/// effect in permanent dry passthrough or send four channels to a stereo processor.
#[cfg(target_os = "linux")]
#[test]
fn vst3_io_restart_without_its_aux_keeps_processing_the_main_input() {
    let Some((_dir, bundle)) = vst3_fixture() else {
        return;
    };
    let (mut loaded, mut node) = spawn_child_node(
        &bundle.display().to_string(),
        VST3_GAIN,
        "Gain",
        ClapPluginRole::Effect(0),
        48_000,
        256,
        None,
        true,
    )
    .expect(HOST_REQUIRED);
    let blocks = 8 + node.latency().div_ceil(64);
    let (left, _) = render_sc(&mut node, 0.25, Some((0.5, 0.5)), blocks);
    assert!(
        (left.last().unwrap() - 0.75).abs() < 1e-6,
        "aux heard before restart"
    );
    node.queue_param_value(0, 0.375); // the fixture removes its aux bus
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    loop {
        let (left, right) = render_sc(&mut node, 0.25, Some((0.5, 0.5)), 4);
        assert!(
            !node.processing_failed(),
            "resized layout must reach the audio thread"
        );
        if [left.last(), right.last()]
            .into_iter()
            .all(|sample| sample.is_some_and(|s| (s - 0.09375).abs() < 1e-6))
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "expected processed main-only audio after restart, heard {:?}",
            left.last()
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    loaded.deactivate_node(node);
}

/// A plug-in does not have to combine kLatencyChanged with kIoChanged.
#[cfg(target_os = "linux")]
#[test]
fn vst3_latency_only_restart_reaches_the_live_node() {
    let Some((_dir, bundle)) = vst3_fixture() else {
        return;
    };
    let (mut loaded, mut node) = spawn_child_node(
        &bundle.display().to_string(),
        VST3_GAIN,
        "Gain",
        ClapPluginRole::Effect(0),
        48_000,
        256,
        None,
        true,
    )
    .expect(HOST_REQUIRED);
    let baseline = node.latency();
    node.queue_param_value(0, 0.625); // fixture now reports 64 more frames
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    while node.latency() != baseline + 64 {
        render(&mut node, 0.25, 4);
        assert!(!node.processing_failed());
        assert!(
            std::time::Instant::now() < deadline,
            "latency remained {}",
            node.latency()
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let blocks = 8 + node.latency().div_ceil(64);
    let (left, _) = render_sc(&mut node, 0.25, Some((0.5, 0.5)), blocks);
    assert!(
        (left.last().unwrap() - 0.65625).abs() < 1e-6,
        "the working aux bus survives a latency-only restart"
    );
    loaded.deactivate_node(node);
}

/// A mono-only VST3 (most of LSP's "Mono" plug-ins) gets mono buses: it
/// hears the average of both sides, and both sides play its output.
#[cfg(target_os = "linux")]
#[test]
fn vst3_mono_effect_runs_on_mono_buses_and_restores() {
    let Some((_dir, bundle)) = vst3_fixture() else {
        return;
    };
    let bundle = bundle.display().to_string();
    let load = |state: Option<&[u8]>| {
        spawn_child_node(
            &bundle,
            VST3_GAIN_MONO,
            "Gain Mono",
            ClapPluginRole::Effect(0),
            48_000,
            256,
            state,
            false,
        )
        .expect(HOST_REQUIRED)
    };
    let (mut loaded, mut node) = load(None);
    let (left, right) = render(&mut node, 0.25, 4);
    assert!(left.iter().chain(&right).all(|s| (s - 0.25).abs() < 1e-6));
    node.queue_param_value(0, 0.5);
    let (left, right) = render(&mut node, 0.25, 4);
    let last = left.len() - 64;
    assert!(
        left[last..]
            .iter()
            .chain(&right[last..])
            .all(|s| (s - 0.125).abs() < 1e-6),
        "the gain reaches both sides"
    );
    // A mono aux bus hears the sidechain's two sides averaged.
    assert!(node.has_sidechain());
    let (left, right) = render_sc(&mut node, 0.25, Some((0.5, 0.1)), 4);
    assert!(
        left[last..]
            .iter()
            .chain(&right[last..])
            .all(|s| (s - 0.425).abs() < 1e-6),
        "{:?}",
        &left[last..last + 2]
    );
    // The controller hears the change from the host's main thread; each
    // save refreshes the controls from it.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let state = loop {
        let state = loaded.save_state().unwrap();
        if loaded.list_params()[0].value == 0.5 {
            break state;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the controller missed the change"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    loaded.deactivate_node(node);
    // The fixture refuses a state before setupProcessing, as LSP's crash on
    // one: the restore must come after preparing.
    let (mut restored, mut node) = load(Some(&state));
    assert_eq!(restored.list_params()[0].value, 0.5);
    let (left, _) = render(&mut node, 0.25, 4);
    assert!(
        left.iter().all(|s| (s - 0.125).abs() < 1e-6),
        "{:?}",
        &left[..4]
    );
    restored.deactivate_node(node);
}

#[cfg(target_os = "linux")]
#[test]
fn vst3_editor_opens_in_the_child_and_its_run_loop_edits_reach_the_dsp() {
    let Some((_dir, bundle)) = vst3_fixture() else {
        return;
    };
    let (mut loaded, mut node) = spawn_child_node(
        &bundle.display().to_string(),
        VST3_GAIN,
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

/// Every plug-in installed on this machine, through the app's own load path:
/// load, play (a note for instruments), move a control, save, reload from the
/// saved state, and load again live. Opt-in: `OVERDAW_SWEEP=lsp` limits it to
/// names, IDs or paths containing that text.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "loads every installed plug-in; run with --ignored"]
fn installed_plugins_sweep() {
    use std::sync::Mutex;
    let filter = std::env::var("OVERDAW_SWEEP")
        .unwrap_or_default()
        .to_lowercase();
    let plugins: Vec<DiscoveredClapPlugin> = scan_clap_plugins()
        .into_iter()
        .filter(|p| !is_builtin_bundle(&p.path))
        .filter(|p| {
            filter.is_empty()
                || [&p.name, &p.id, &p.path.display().to_string()]
                    .iter()
                    .any(|s| s.to_lowercase().contains(&filter))
        })
        .collect();
    assert!(!plugins.is_empty(), "no plug-ins installed");
    let mut formats = std::collections::BTreeMap::<&str, usize>::new();
    for p in &plugins {
        *formats.entry(p.format_name()).or_default() += 1;
    }
    eprintln!("sweeping {} plug-ins: {formats:?}", plugins.len());

    let results = Mutex::new(Vec::new());
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(plugin) = plugins.get(i) else { break };
                    let started = std::time::Instant::now();
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        sweep_one(plugin)
                    }))
                    .unwrap_or_else(|panic| {
                        Err(panic
                            .downcast_ref::<String>()
                            .cloned()
                            .or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                            .unwrap_or_else(|| "panicked".into()))
                    });
                    results.lock().unwrap().push((
                        plugin.format_name(),
                        plugin.name.clone(),
                        plugin.id.clone(),
                        started.elapsed(),
                        outcome,
                    ));
                }
            });
        }
    });
    let mut results = results.into_inner().unwrap();
    results.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let mut failed = 0;
    for (format, name, id, took, outcome) in &results {
        match outcome {
            Ok(note) => eprintln!(
                "ok    {format:4} {name} ({:.1}s) {note}",
                took.as_secs_f32()
            ),
            Err(err) => {
                failed += 1;
                eprintln!("FAIL  {format:4} {name} [{id}]: {err}");
            }
        }
    }
    eprintln!("{} of {} passed", results.len() - failed, results.len());
    assert_eq!(failed, 0, "{failed} plug-ins failed; see the FAIL lines");
}

/// Loads as `clap_sync` mounts a plug-in: `load_configured`, then, for an
/// isolated CLAP, moving its audio into `overdaw-plugin-host`.
#[cfg(target_os = "linux")]
fn load_like_the_app(
    cfg: &daw_core::ClapPluginConfig,
    role: ClapPluginRole,
    state: Option<&[u8]>,
    live: Option<usize>,
) -> Result<(LoadedClapPlugin, Box<ClapAudioNode>), String> {
    let (mut loaded, mut node) =
        LoadedClapPlugin::load_configured(cfg, role, 48_000, 1024, state, live)
            .map_err(|err| err.to_string())?;
    if cfg.isolated
        && !node.is_isolated()
        && let Err(err) = node.isolate(
            Path::new(&cfg.bundle_path),
            48_000,
            state.map(<[u8]>::to_vec),
        )
    {
        loaded.deactivate_node(node);
        return Err(format!("isolate: {err}"));
    }
    Ok((loaded, node))
}

#[cfg(target_os = "linux")]
fn sweep_one(plugin: &DiscoveredClapPlugin) -> Result<String, String> {
    let cfg = daw_core::ClapPluginConfig {
        plugin_id: plugin.id.clone(),
        plugin_name: plugin.name.clone(),
        bundle_path: plugin.path.display().to_string(),
        isolated: plugin.default_isolation(),
        ..Default::default()
    };
    let role = if plugin.is_effect {
        ClapPluginRole::Effect(0)
    } else {
        ClapPluginRole::Instrument
    };
    let load = |state: Option<&[u8]>, live: Option<usize>| {
        load_like_the_app(&cfg, role, state, live)
            .map_err(|err| format!("load{}: {err}", if live.is_some() { " (live)" } else { "" }))
    };
    let peak = |l: &[f32], r: &[f32]| l.iter().chain(r).fold(0.0_f32, |m, s| m.max(s.abs()));

    let (mut loaded, mut node) = load(None, None)?;
    if !plugin.is_effect {
        node.queue_note_on(0, 60, 110, None, None);
    }
    // About a quarter second of audio.
    let (l, r) = render(&mut node, if plugin.is_effect { 0.25 } else { 0.0 }, 190);
    if !l.iter().chain(&r).all(|s| s.is_finite()) {
        return Err("output has NaN or infinity".into());
    }
    if node.processing_failed() {
        return Err("processing failed".into());
    }
    let sound = peak(&l, &r);
    // A sampler with no samples loaded is silent by design.
    let empty_sampler = plugin.name.contains("Sampler");
    if !plugin.is_effect && sound < 1e-4 && !empty_sampler {
        return Err(format!("a note played silence (peak {sound})"));
    }

    // Move the first writable control to a value that isn't its default.
    let params = loaded.list_params();
    let moved = params
        .iter()
        .find(|p| !p.is_readonly && p.max_value > p.min_value)
        .map(|p| {
            let span = p.max_value - p.min_value;
            let mut value = p.min_value + span * 0.37;
            if p.is_stepped {
                value = value.round();
                if (value - p.default_value).abs() < 0.5 {
                    value = if value + 1.0 <= p.max_value {
                        value + 1.0
                    } else {
                        p.min_value
                    };
                }
            }
            (p.id, p.name.clone(), value)
        });
    if let Some((id, _, value)) = &moved {
        node.queue_param_value(*id, *value);
        render(&mut node, 0.0, 8);
    }
    let state = loaded.save_state().map_err(|err| format!("save: {err}"))?;
    loaded.deactivate_node(node);
    drop(loaded);

    let (mut restored, mut node) = load(Some(&state), None)?;
    render(&mut node, 0.0, 4);
    if node.processing_failed() {
        return Err("processing failed after restoring".into());
    }
    let mut note = format!(
        "{} params, peak {sound:.3}, state {} B",
        params.len(),
        state.len()
    );
    if let Some((id, name, value)) = moved {
        let back = restored
            .list_params()
            .into_iter()
            .find(|p| p.id == id)
            .map(|p| p.value);
        match back {
            Some(back) if (back - value).abs() <= 1e-3 * (1.0 + value.abs()) => {}
            other => {
                return Err(format!(
                    "control {name:?} set to {value} came back as {other:?}"
                ));
            }
        }
    }
    restored.deactivate_node(node);
    drop(restored);

    let (mut live, mut node) = load(Some(&state), Some(256))?;
    let (l, r) = render(&mut node, 0.0, 64);
    if node.processing_failed() || !l.iter().chain(&r).all(|s| s.is_finite()) {
        return Err("live playback failed".into());
    }
    live.deactivate_node(node);
    note.push_str(", live ok");
    Ok(note)
}

/// Opens the editors of installed plug-ins named in `OVERDAW_EDITORS`
/// (`|`-separated exact names, every format), plays audio while each is up,
/// and, with `OVERDAW_EDITOR_SHOTS=<dir>`, screenshots each window with
/// ImageMagick's `import`. Needs a display.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "opens windows; run with --ignored and OVERDAW_EDITORS set"]
fn installed_editors_open() {
    let names = std::env::var("OVERDAW_EDITORS").unwrap_or_default();
    let names: Vec<&str> = names.split('|').filter(|n| !n.is_empty()).collect();
    assert!(!names.is_empty(), "set OVERDAW_EDITORS");
    assert!(crate::child_editor::x11_available(), "no X display");
    let shots = std::env::var_os("OVERDAW_EDITOR_SHOTS").map(PathBuf::from);
    let mut plugins: Vec<DiscoveredClapPlugin> = scan_clap_plugins()
        .into_iter()
        .filter(|p| names.contains(&p.name.as_str()))
        .collect();
    plugins.sort_by(|a, b| (&a.name, a.format_name()).cmp(&(&b.name, b.format_name())));
    let mut failed = Vec::new();
    for (index, plugin) in plugins.iter().enumerate() {
        let cfg = daw_core::ClapPluginConfig {
            plugin_id: plugin.id.clone(),
            plugin_name: plugin.name.clone(),
            bundle_path: plugin.path.display().to_string(),
            isolated: plugin.default_isolation(),
            ..Default::default()
        };
        let role = if plugin.is_effect {
            ClapPluginRole::Effect(0)
        } else {
            ClapPluginRole::Instrument
        };
        let label = format!("{} {}", plugin.format_name(), plugin.name);
        let (mut loaded, mut node) = match load_like_the_app(&cfg, role, None, Some(256)) {
            Ok(pair) => pair,
            Err(err) => {
                failed.push(format!("{label}: load: {err}"));
                continue;
            }
        };
        if !loaded.has_editor() {
            eprintln!("no editor  {label}");
            failed.push(format!("{label}: reports no editor"));
            loaded.deactivate_node(node);
            continue;
        }
        let title = format!("OverDAW editor check {index}");
        if let Err(err) = loaded.open_editor(&title) {
            failed.push(format!("{label}: open: {err}"));
            loaded.deactivate_node(node);
            continue;
        }
        // Three seconds of playback with the window up.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < until {
            if !plugin.is_effect {
                node.queue_note_on(0, 60, 100, None, None);
            }
            render(&mut node, 0.1, 16);
            loaded.poll_editor();
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        let mut shot = String::new();
        if let Some(dir) = &shots {
            let file = dir.join(format!(
                "{index:02}-{}.png",
                label.replace(|c: char| !c.is_ascii_alphanumeric(), "_")
            ));
            let ok = std::process::Command::new("import")
                .args(["-window", &title])
                .arg(&file)
                .status()
                .is_ok_and(|s| s.success());
            shot = if ok {
                format!(" -> {}", file.display())
            } else {
                " (no screenshot)".into()
            };
        }
        let alive = loaded.editor_open() && !loaded.child_exited() && !node.processing_failed();
        eprintln!(
            "{}  {label}{shot}",
            if alive { "open     " } else { "FAILED   " }
        );
        if !alive {
            failed.push(format!(
                "{label}: editor_open={} child_exited={} processing_failed={}",
                loaded.editor_open(),
                loaded.child_exited(),
                node.processing_failed()
            ));
        }
        loaded.close_editor();
        render(&mut node, 0.1, 8);
        loaded.deactivate_node(node);
    }
    eprintln!("{} editors checked", plugins.len());
    assert!(failed.is_empty(), "{failed:#?}");
}

/// Compiles the CLAP fixture whose latency arrives late and hands its path
/// to `run`. The helper loads CLAP bundles only from the search folders, so
/// `test` runs again in a process of its own with the fixture's folder among
/// them. Skips without a C compiler.
#[cfg(target_os = "linux")]
fn with_late_latency_fixture(test: &str, run: impl FnOnce(&str)) {
    const BUNDLE: &str = "OVERDAW_TEST_LATE_LATENCY_CLAP";
    if let Ok(bundle) = std::env::var(BUNDLE) {
        run(&bundle);
        return;
    }
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/clap/late_latency.c");
    let dir = tempfile::tempdir().unwrap();
    let bundle = dir.path().join("late.clap");
    let compiler = std::env::var_os("CC").unwrap_or_else(|| "cc".into());
    let built = std::process::Command::new(&compiler)
        .args(["-shared", "-fPIC", "-O1", "-o"])
        .arg(&bundle)
        .arg(source)
        .status()
        .is_ok_and(|status| status.success());
    if !built {
        eprintln!("skipping: could not compile the CLAP test plug-in with {compiler:?}");
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &format!("clap_host::child_node_tests::{test}")])
        .env("CLAP_PATH", dir.path())
        .env(BUNDLE, &bundle)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && text.contains("1 passed"),
        "{text}{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The helper restarts the running instance: the new latency reaches the
/// live node, its settings stay, and the DAW never has to load it again
/// (a fresh instance would only ask once more).
#[cfg(target_os = "linux")]
#[test]
fn clap_restart_for_a_late_latency_keeps_the_running_instance() {
    with_late_latency_fixture(
        "clap_restart_for_a_late_latency_keeps_the_running_instance",
        |bundle| {
            let (mut loaded, mut node) = spawn_child_node(
                bundle,
                "org.overdaw.test.late",
                "Late Latency",
                ClapPluginRole::Effect(0),
                48_000,
                256,
                None,
                true,
            )
            .expect(HOST_REQUIRED);
            let ring = node.latency();
            node.queue_param_value(1, 0.5);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
            while node.latency() != ring + 512 {
                render(&mut node, 0.25, 4);
                assert!(!node.processing_failed());
                assert!(
                    std::time::Instant::now() < deadline,
                    "latency remained {}",
                    node.latency()
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            for _ in 0..20 {
                let (left, _) = render(&mut node, 0.25, 4);
                assert!(left.iter().all(|s| s.is_finite()));
                assert!(!loaded.take_reload_requested(), "nothing left to reload");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert_eq!(node.latency(), ring + 512);
            let (left, _) = render(&mut node, 0.25, 32);
            assert!(
                (left.last().unwrap() - 0.125).abs() < 1e-6,
                "the gain set before the restart still applies"
            );
            let state = loaded.save_state().unwrap();
            assert_eq!(state, 0.5_f64.to_le_bytes());
            loaded.deactivate_node(node);
        },
    );
}

/// Other ports than the DAW was told about still need a reload.
#[cfg(target_os = "linux")]
#[test]
fn clap_restart_with_other_ports_asks_for_a_reload() {
    with_late_latency_fixture(
        "clap_restart_with_other_ports_asks_for_a_reload",
        |bundle| {
            let (mut loaded, mut node) = spawn_child_node(
                bundle,
                "org.overdaw.test.late-ports",
                "Late Ports",
                ClapPluginRole::Effect(0),
                48_000,
                256,
                None,
                true,
            )
            .expect(HOST_REQUIRED);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
            while !loaded.take_reload_requested() {
                render(&mut node, 0.25, 4);
                assert!(!node.processing_failed());
                assert!(std::time::Instant::now() < deadline, "no reload request");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            loaded.deactivate_node(node);
        },
    );
}
