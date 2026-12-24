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
