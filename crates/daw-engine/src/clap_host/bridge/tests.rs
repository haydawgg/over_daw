use super::*;

fn fixture(name: &str, class: Option<&str>) -> daw_core::ClapPluginConfig {
    let dir = PathBuf::from(
        std::env::var_os("OVERDAW_TEST_BUNDLES").expect("set OVERDAW_TEST_BUNDLES and CLAP_PATH"),
    );
    let plugin = scan_clap_plugins_in(&[dir.join(name)])
        .into_iter()
        .find(|p| class.is_none_or(|id| p.id == id))
        .expect("fixture not found");
    assert!(plugin.default_isolation());
    daw_core::ClapPluginConfig {
        bundle_path: plugin.path.display().to_string(),
        plugin_id: plugin.id,
        plugin_name: plugin.name,
        isolated: true,
        ..Default::default()
    }
}

#[test]
fn scan_finds_single_files_and_treats_bundles_as_one_plugin() {
    let tmp = tempfile::tempdir().unwrap();
    let bundle = tmp.path().join("Vendor").join("Synth.VST3");
    let inner = bundle.join("Contents").join("x86_64-win");
    fs::create_dir_all(&inner).unwrap();
    fs::write(inner.join("Synth.vst3"), []).unwrap();
    let effect = tmp.path().join("Gain.vst3");
    fs::write(&effect, []).unwrap();
    fs::write(tmp.path().join("Other.dll"), []).unwrap();
    let paths = clap_bundle_paths(&[tmp.path().to_owned(), bundle.clone()]);
    assert_eq!(paths.len(), 2);
    assert!(paths.contains(&bundle) && paths.contains(&effect));
    assert!(
        builtin_clap_plugins()
            .iter()
            .all(|p| !p.default_isolation())
    );
}

#[test]
fn bridge_transport_preserves_time_signature_loop_and_pause() {
    use daw_core::{LoopRegion, TempoMap};
    let map = TempoMap::new(120., &[]);
    let ctx = AudioRenderContext {
        loop_wrapped: false,
        start_sample: 48000,
        playing: false,
        loop_region: LoopRegion {
            enabled: true,
            start_tick: 960,
            end_tick: 3840,
        },
        tempo_map: &map,
        sample_rate: 48000,
    };
    let t = super::super::transport_event(
        ctx,
        &SignatureMap::new(
            daw_core::TimeSignature {
                numerator: 3,
                denominator: 4,
            },
            &[],
        ),
    );
    let position = audio::transport_event(&t, 48000.);
    assert_eq!(position.sample_position, 48000);
    assert_eq!(position.tempo, Some(120.));
    assert_eq!(position.time_signature, Some(ph::TimeSignature::new(3, 4)));
    assert_eq!(
        position.loop_region,
        Some(ph::LoopRegion::new(1., 4., 24000, 96000))
    );
    assert_eq!(position.advanced(12000, 48000.).unwrap(), position);
    let mut playing = position;
    playing.playing = true;
    let next = playing.advanced(24000, 48000.).unwrap();
    assert_eq!(next.beat_position, Some(3.));
    assert_eq!(next.bar_position, Some(ph::BarPosition::new(3., 1)));
}

#[test]
#[ignore = "requires the vst3 crate's gain example and the helper"]
fn gain_bridge_live_and_export() {
    let cfg = fixture("Gain.vst3", None);
    assert!(cfg.plugin_id.starts_with("vst3:"));
    for buffer in [None, Some(256)] {
        let (mut loaded, mut node) = LoadedClapPlugin::load_configured(
            &cfg,
            ClapPluginRole::Effect(0),
            48000,
            8192,
            None,
            buffer,
        )
        .unwrap();
        assert!(node.is_isolated());
        assert_eq!(node.latency(), buffer.unwrap_or(0) * 2);
        let param = loaded
            .list_params()
            .into_iter()
            .find(|p| !p.is_readonly)
            .unwrap();
        node.queue_param_value(param.id, 0.25);
        let mut l = [0.; 256];
        let mut r = [0.; 256];
        for _ in 0..if buffer.is_some() { 8 } else { 1 } {
            for n in [80, 176] {
                let render =
                    || node.process_block(&[0.5; 256], &[-0.25; 256], &mut l, &mut r, n, None);
                if buffer.is_some() {
                    assert_no_alloc::assert_no_alloc(render);
                } else {
                    let mut render = render;
                    render();
                }
                assert!(!node.processing_failed());
            }
            if buffer.is_some() {
                std::thread::sleep(Duration::from_millis(12));
            }
        }
        assert!(
            (l[0] - 0.125).abs() < 1e-5 && (r[0] + 0.0625).abs() < 1e-5,
            "{buffer:?} {} {}",
            l[0],
            r[0]
        );
        let state = loaded.save_state().unwrap();
        if buffer.is_some() {
            let MainInstance::Remote(remote) = &mut loaded.instance else {
                unreachable!()
            };
            let (cancel, monitor) = {
                let chain = remote.chain.lock().unwrap();
                (chain.canceller(), chain.helper_monitor())
            };
            cancel.cancel();
            assert!(monitor.wait_for_exit(Duration::from_secs(3)).is_some());
            remote.last_poll = Instant::now() - Duration::from_secs(1);
            loaded.poll_main_thread();
            assert!(loaded.child_exited() && loaded.save_state().is_err());
            node.process_block(&[0.5; 256], &[-0.25; 256], &mut l, &mut r, 256, None);
            assert!(node.processing_failed());
            assert_eq!(l, [0.5; 256]);
            assert_eq!(r, [-0.25; 256]);
        } else {
            for (amount, expected) in [(0.25, 0.25), (0.125, 0.1875), (0., 0.125)] {
                assert!(node.queue_param_mod(param.id, amount));
                node.process_block(&[0.5; 256], &[-0.25; 256], &mut l, &mut r, 256, None);
                assert!((l[0] - expected).abs() < 1e-5);
            }
        }
        loaded.deactivate_node(node);
        drop(loaded);
        let (mut restored, mut node) = LoadedClapPlugin::load_configured(
            &cfg,
            ClapPluginRole::Effect(0),
            48000,
            8192,
            Some(&state),
            None,
        )
        .unwrap();
        node.process_block(&[0.5; 256], &[-0.25; 256], &mut l, &mut r, 256, None);
        assert!((l[0] - 0.125).abs() < 1e-5, "restored {buffer:?} {}", l[0]);
        restored.deactivate_node(node);
        if buffer.is_some() {
            let mut project = daw_core::Project::demo_4bar();
            project.tracks.truncate(1);
            project.tracks[0].volume = 0.3;
            project.master_effects.clear();
            project.tracks[0].clap_effects.clear();
            let dir = tempfile::tempdir().unwrap();
            let render = |project: &daw_core::Project, name: &str| {
                let path = dir.path().join(name);
                let config = crate::ExportConfig {
                    sample_rate: 48000,
                    tail_secs: 0.,
                    normalize_target_lufs: None,
                    normalize_peak_ceiling_db: None,
                    ..Default::default()
                };
                crate::export_project_to_wav(project, &path, config)
                    .unwrap()
                    .peak_amplitude
            };
            let dry = render(&project, "dry.wav");
            assert!(dry > 0.001);
            let mut fx = cfg.clone();
            fx.state_blob = state.into();
            project.tracks[0].clap_effects.push(fx.clone());
            project.master_effects.push(fx);
            let wet = render(&project, "wet.wav");
            assert!((wet / dry - 0.0625).abs() < 0.001, "dry {dry} wet {wet}");
        }
    }
}

#[test]
#[ignore = "requires the standalone OverDAW.clap and the helper"]
fn isolated_clap_instrument_and_state() {
    let cfg = fixture("OverDAW.clap", Some(daw_plugins::DRUMS_ID));
    let (mut loaded, mut node) = LoadedClapPlugin::load_configured(
        &cfg,
        ClapPluginRole::Instrument,
        48000,
        8192,
        None,
        None,
    )
    .unwrap();
    let p = loaded
        .list_params()
        .into_iter()
        .find(|p| !p.is_readonly && !p.is_stepped)
        .unwrap();
    let target = p.min_value + 0.37 * (p.max_value - p.min_value);
    node.queue_param_value(p.id, target);
    node.queue_note_on(17, 36, 110, None, Some(1));
    let mut l = [0.; 512];
    let mut r = [0.; 512];
    node.process_block(&[], &[], &mut l, &mut r, 512, None);
    assert!(!node.processing_failed());
    assert!(l[..17].iter().all(|x| *x == 0.));
    assert!(l[17..].iter().any(|x| x.abs() > 0.001));
    let state = loaded.save_state().unwrap();
    loaded.deactivate_node(node);
    let (mut local, node) = LoadedClapPlugin::load_from_path(
        Path::new(&cfg.bundle_path),
        &cfg.plugin_id,
        &cfg.plugin_name,
        ClapPluginRole::Instrument,
        48000,
        8192,
        Some(&state),
    )
    .unwrap();
    let restored = local
        .list_params()
        .into_iter()
        .find(|v| v.id == p.id)
        .unwrap();
    assert!(
        (restored.value - target).abs() < 1e-4,
        "{restored:?} expected {target}"
    );
    local.deactivate_node(node);
}

#[test]
#[ignore = "requires the vst3 crate's gain example and the helper"]
fn gain_bridge_catches_up_after_falling_behind_without_a_reload() {
    let (mut loaded, mut node) = LoadedClapPlugin::load_configured(
        &fixture("Gain.vst3", None),
        ClapPluginRole::Effect(0),
        48000,
        8192,
        None,
        Some(256),
    )
    .unwrap();
    let resync = |loaded: &LoadedClapPlugin| {
        let MainInstance::Remote(remote) = &loaded.instance else {
            unreachable!()
        };
        let status = remote.chain.lock().unwrap().realtime_status();
        status.is_some_and(|s| s.resync)
    };
    // Every block takes the plug-in 20 ms (SLOW_BLOCK in its source), so the
    // helper runs out of lanes however fast the computer is.
    let (mut l, mut r) = ([0.; 256], [0.; 256]);
    for _ in 0..1000 {
        node.process_block(&[64.; 256], &[64.; 256], &mut l, &mut r, 256, None);
        if resync(&loaded) {
            break;
        }
    }
    assert!(resync(&loaded), "the helper never fell behind");
    let MainInstance::Remote(remote) = &mut loaded.instance else {
        unreachable!()
    };
    remote.last_poll = Instant::now() - Duration::from_secs(1);
    loaded.poll_main_thread();
    assert!(!loaded.child_exited());
    assert!(!resync(&loaded), "the poll resynchronized it");
    assert!(
        !loaded.take_reload_requested(),
        "the delay did not change, so the plug-in must keep running"
    );
    loaded.deactivate_node(node);
}
