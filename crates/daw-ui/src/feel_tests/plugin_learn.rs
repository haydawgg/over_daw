//! Exercise the actual Learn-mode parameter widgets without a native plug-in.
use super::*;
use crate::MountedClapRecord;
use daw_core::{ClapPluginConfig, MidiLearnTarget, ParamLane};
use daw_engine::{ClapParamInfo, clap_host::ClapPluginRole};

#[test]
fn learning_parameters_is_read_only_in_rack_and_editor_until_controller_input() {
    for floating in [false, true] {
        for stepped in [false, true] {
            let mut w = Window::new(2220., 1300.);
            let tid = w.app.project.tracks[0].id;
            let role = ClapPluginRole::Effect(0);
            let cfg = ClapPluginConfig {
                plugin_id: "test.learn".into(),
                plugin_name: "Learn probe".into(),
                bundle_path: "/test/Learn.clap".into(),
                ..Default::default()
            };
            let track = w.app.project.track_mut(tid).unwrap();
            track.clap_effects = vec![cfg];
            let mut lane = daw_core::AutomationLane {
                enabled: true,
                points: Vec::new(),
            };
            lane.insert_point(0, 0.25);
            track.param_automation.push(ParamLane {
                plugin_uid: 0,
                slot: 1,
                param_id: 42,
                name: "Probe".into(),
                min: 0.,
                max: 1.,
                stepped,
                lane,
            });
            w.app.project.normalize_plugin_refs();
            let cfg = w.app.project.tracks[0].clap_effects[0].clone();
            let params = vec![ClapParamInfo {
                id: 42,
                name: "Learn probe value".into(),
                module: String::new(),
                min_value: 0.,
                max_value: 1.,
                default_value: 0.,
                value: 0.,
                display: String::new(),
                is_stepped: stepped,
                is_readonly: false,
            }];
            // Seed both caches like a mounted plug-in without a native bundle.
            w.app.clap.mounted.insert(
                (tid, role),
                MountedClapRecord {
                    instance_id: 678,
                    config: cfg,
                    initial_state: None,
                },
            );
            w.app
                .device_chain
                .param_cache
                .insert(678, (f64::INFINITY, params.clone()));
            w.app.clap.param_cache = Some((678, f64::INFINITY, params.clone()));
            if floating {
                w.app.clap.editor_slot = Some((tid, role));
            } else {
                w.app.bottom_tab = BottomTab::Devices;
            }
            w.app.midi_learn.mode = true;
            w.settle();
            let _engine = crate::edit::tests::attach_engine(&mut w.app);
            let baseline = w.app.project.clone();
            w.app.edits.reset(&baseline, false);
            let kind = if floating && stepped {
                Role::CheckBox
            } else {
                Role::Slider
            };
            let rect = w
                .nodes
                .iter()
                .find(|(text, role, _)| *role == kind && text == "Learn probe value")
                .unwrap_or_else(|| {
                    panic!(
                        "missing {kind:?} (floating={floating}); nodes: {:?}",
                        w.nodes
                    )
                })
                .2;
            let pos = egui::pos2(rect.left() + rect.width() * 0.87, rect.center().y);
            let pending = w
                .app
                .audio
                .engine
                .as_ref()
                .unwrap()
                .clap_cmd_tx
                .pending_count();
            w.click_at(pos);

            assert!(
                matches!(w.app.midi_learn.target, Some(MidiLearnTarget::ClapParam {
                track_id, slot: 1, param_id: 42, ..
            }) if track_id == tid),
                "arm rather than edit: floating={floating}, stepped={stepped}"
            );
            assert_eq!(w.app.project, baseline);
            assert!(w.app.project.tracks[0].param_automation[0].lane.is_active());
            assert!(!w.app.edits.is_dirty());
            assert_eq!(w.app.edits.undo_len(), 0);
            assert_eq!(
                w.app
                    .audio
                    .engine
                    .as_ref()
                    .unwrap()
                    .clap_cmd_tx
                    .pending_count(),
                pending
            );
            assert_eq!(w.app.device_chain.param_cache[&678].1, params);
            assert_eq!(w.app.clap.param_cache.as_ref().unwrap().2, params);
            assert!(w.app.auto_write.requests.is_empty());

            let controller = daw_core::TaggedMidiEvent {
                port_index: 0,
                channel: 0,
                event: daw_core::LiveMidiEvent::ControlChange { cc: 19, value: 95 },
            };
            assert!(
                w.app
                    .handle_hardware_midi_control(&controller, w.time + 0.02)
            );
            assert_eq!(w.app.project.midi_mappings.len(), 1);
            assert_eq!(
                w.app.edits.undo_len(),
                1,
                "mapping created on controller input only"
            );
        }
    }
}

/// A rack window showing one built-in device whose parameters are `params`:
/// `(id, name, min, max, value)`.
fn builtin_rack(
    plugin_id: &str,
    role: ClapPluginRole,
    params: &[(u32, &str, f64, f64, f64)],
) -> (Window, u64) {
    let mut w = Window::new(2220., 1300.);
    let tid = w.app.project.tracks[0].id;
    let cfg = ClapPluginConfig {
        plugin_id: plugin_id.into(),
        plugin_name: "Learn probe".into(),
        bundle_path: daw_core::BUILTIN_CLAP_BUNDLE.into(),
        ..Default::default()
    };
    let track = w.app.project.track_mut(tid).unwrap();
    track.clap_effects.clear();
    if role == ClapPluginRole::Instrument {
        track.clap_instrument = Some(cfg);
    } else {
        track.clap_instrument = None;
        track.clap_effects = vec![cfg];
    }
    w.app.project.normalize_plugin_refs();
    let track = w.app.project.track(tid).unwrap();
    let config = track
        .clap_instrument
        .iter()
        .chain(&track.clap_effects)
        .next()
        .unwrap()
        .clone();
    let params: Vec<_> = params
        .iter()
        .map(|&(id, name, min_value, max_value, value)| ClapParamInfo {
            id,
            name: name.into(),
            module: String::new(),
            min_value,
            max_value,
            default_value: value,
            value,
            display: String::new(),
            is_stepped: false,
            is_readonly: false,
        })
        .collect();
    w.app.clap.mounted.insert(
        (tid, role),
        MountedClapRecord {
            instance_id: 678,
            config,
            initial_state: None,
        },
    );
    w.app
        .device_chain
        .param_cache
        .insert(678, (f64::INFINITY, params));
    w.app.bottom_tab = BottomTab::Devices;
    w.app.midi_learn.mode = true;
    w.settle();
    let project = w.app.project.clone();
    w.app.edits.reset(&project, false);
    (w, tid)
}

fn values(w: &Window) -> Vec<(u32, f64)> {
    let params = &w.app.device_chain.param_cache[&678].1;
    params.iter().map(|p| (p.id, p.value)).collect()
}

fn armed(w: &Window) -> Option<(u64, u8, u32)> {
    match w.app.midi_learn.target {
        Some(MidiLearnTarget::ClapParam {
            track_id,
            slot,
            param_id,
            ..
        }) => Some((track_id, slot, param_id)),
        _ => None,
    }
}

/// Clicks, drags and scrolls at `at`, the ways a control changes its value.
fn work(w: &mut Window, at: egui::Pos2) {
    let press = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    w.step(vec![egui::Event::PointerMoved(at)]);
    w.step(vec![egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0., 30.),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: egui::Modifiers::NONE,
    }]);
    w.step(vec![press(at, true)]);
    let to = at + egui::vec2(14., -9.);
    w.step(vec![egui::Event::PointerMoved(to)]);
    w.step(vec![press(to, false)]);
    w.step(vec![]);
}

const EQ_BANDS: [(u32, &str, f64, f64, f64); 6] = [
    (4, "Low-Mid Freq", 100., 3000., 400.),
    (5, "Low-Mid Gain", -18., 18., 0.),
    (6, "Low-Mid Q", 0.3, 8., 1.),
    (7, "High-Mid Freq", 500., 10_000., 2500.),
    (8, "High-Mid Gain", -18., 18., 0.),
    (9, "High-Mid Q", 0.3, 8., 1.),
];

#[test]
fn learning_offers_every_parameter_of_the_eq_bands() {
    let (mut w, tid) = builtin_rack(daw_plugins::EQ_ID, ClapPluginRole::Effect(0), &EQ_BANDS);
    let baseline = (w.app.project.clone(), values(&w));
    for (id, name, ..) in EQ_BANDS {
        let at = w.find(name).center();
        w.click_at(at);
        assert_eq!(armed(&w), Some((tid, 1, id)), "{name}");
        assert_eq!(values(&w), baseline.1, "{name}");
    }
    assert_eq!(w.app.project, baseline.0);
    assert_eq!(w.app.edits.undo_len(), 0);
    assert!(w.app.auto_write.requests.is_empty());
}

#[test]
fn learning_never_edits_the_drum_rack_or_the_delay_sync() {
    let mut rack = vec![
        (16, "Drive", 0., 1., 0.4),
        (17, "Filter Cutoff", 40., 20_000., 9_000.),
        (18, "Filter Res", 0., 0.9, 0.3),
        (19, "Master Level", -24., 6., -3.),
    ];
    rack.push((0, "Pad 1 Level", -24., 6., 0.));
    let delay = [
        (daw_plugins::host_api::delay::SYNC, "Sync", 0., 8., 3.),
        (daw_plugins::host_api::delay::MIX, "Mix", 0., 1., 0.4),
    ];
    let sync = [(delay[0].0, "Delay sync")];
    let controls: Vec<_> = rack.iter().map(|p| (p.0, p.1)).collect();
    for (plugin, role, slot, params, controls) in [
        (
            daw_plugins::DRUM_RACK_ID,
            ClapPluginRole::Instrument,
            0,
            &rack[..],
            &controls[..],
        ),
        (
            daw_plugins::DELAY_ID,
            ClapPluginRole::Effect(0),
            1,
            &delay[..],
            &sync[..],
        ),
    ] {
        let (mut w, tid) = builtin_rack(plugin, role, params);
        let baseline = (w.app.project.clone(), values(&w));
        for &(id, name) in controls {
            let rect = w
                .nodes
                .iter()
                .find(|(text, kind, _)| {
                    text == name && !matches!(kind, Role::Label | Role::TextRun)
                })
                .unwrap_or_else(|| panic!("no {name} in {:?}", w.nodes))
                .2;
            for x in [0.2, 0.5, 0.8] {
                work(&mut w, rect.lerp_inside(egui::vec2(x, 0.5)));
            }
            w.app.midi_learn.target = None;
            w.click_at(rect.center());
            assert_eq!(armed(&w), Some((tid, slot, id)), "{name}");
            assert_eq!(
                (w.app.project.clone(), values(&w)),
                baseline,
                "{name} was edited"
            );
            assert!(w.app.auto_write.requests.is_empty(), "{name}");
        }
        assert_eq!(w.app.edits.undo_len(), 0);
    }
}
