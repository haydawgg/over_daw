use super::*;

#[test]
fn rack_cards_share_the_tallest_cards_height() {
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let mut heights = Vec::new();
    for _ in 0..3 {
        heights.clear();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.horizontal_top(|ui| {
                for lines in [1, 6, 2] {
                    let card = rack_card(ui, |ui| {
                        for line in 0..lines {
                            ui.label(format!("row {line}"));
                        }
                    });
                    heights.push(card.response.rect.height());
                }
            });
        })
        .textures_delta
        .clear();
    }
    // Settled: every card matches the six-row card, which keeps its own height.
    assert!(
        heights.iter().all(|h| (h - heights[1]).abs() < 0.5),
        "{heights:?}"
    );
    assert!(heights[1] > 100.0, "{heights:?}");
}

fn compare_config(uid: u64, value: u8) -> ClapPluginConfig {
    ClapPluginConfig {
        uid,
        plugin_id: daw_plugins::COMPRESSOR_ID.to_owned(),
        state_blob: vec![value].into(),
        ..Default::default()
    }
}

#[test]
fn compare_captures_native_changes_before_switching_in_one_step() {
    use daw_engine::clap_host::{BUILTIN_BUNDLE_PATH, LoadedClapPlugin};
    let mut app = DawApp::new();
    let track = app.project.tracks[0].id;
    let role = ClapPluginRole::Effect(0);
    let cfg = ClapPluginConfig {
        bundle_path: BUILTIN_BUNDLE_PATH.to_owned(),
        plugin_id: daw_plugins::COMPRESSOR_ID.to_owned(),
        uid: 80,
        ..Default::default()
    };
    app.project.tracks[0].clap_effects = vec![cfg.clone()];
    app.project.normalize_derived_state();
    let (mut loaded, node) = LoadedClapPlugin::load_from_path(
        std::path::Path::new(BUILTIN_BUNDLE_PATH),
        &cfg.plugin_id,
        "Compressor",
        role,
        48_000,
        256,
        None,
    )
    .unwrap();
    loaded.deactivate_node(node);
    let preset = daw_plugins::host_api::builtin_presets_for(&cfg.plugin_id);
    loaded
        .load_state(&daw_plugins::preset_state(&cfg.plugin_id, preset[0].params).unwrap())
        .unwrap();
    let live = loaded.save_state_clearing_dirty().unwrap();
    let instance_id = loaded.instance_id();
    app.clap.instances.insert(instance_id, loaded);
    app.clap.mounted.insert(
        (track, role),
        crate::MountedClapRecord {
            instance_id,
            config: cfg,
            initial_state: None,
        },
    );
    app.edits.begin_frame(Some(app.project.clone()));
    app.compare_device(track, role, CompareAction::Switch, 0.0);
    assert_eq!(
        &*app.project.device_comparisons[&(track, 80)].inactive,
        live
    );
    assert_eq!(app.edits.undo_len(), 1);
    let restored = app.edits.undo_project(&app.project).unwrap();
    assert_eq!(&*restored.tracks[0].clap_effects[0].state_blob, live);
    assert!(restored.device_comparisons.is_empty());
}

#[test]
fn compare_swaps_live_edits_and_undo_restores_both_sides() {
    let mut app = DawApp::new();
    app.project = daw_core::Project::demo_4bar();
    let track = app.project.tracks[0].id;
    app.project.tracks[0].clap_instrument = Some(compare_config(80, 1));
    app.project.normalize_derived_state();
    let original = app.project.clone();
    let switch = |app: &mut DawApp| {
        app.apply_chain_request(
            track,
            ChainRequest::Compare(ClapPluginRole::Instrument, CompareAction::Switch),
            0.0,
        );
    };
    switch(&mut app);
    assert!(!daw_core::unsaved_change(&original, &app.project));
    assert!(app.project.device_comparisons[&(track, 80)].active_b);
    app.project.tracks[0]
        .clap_instrument
        .as_mut()
        .unwrap()
        .state_blob = vec![2].into();
    let edited_b = app.project.clone();
    switch(&mut app);
    assert_eq!(app.edits.undo_len(), 2);
    assert_eq!(
        app.project.tracks[0].clap_instrument,
        original.tracks[0].clap_instrument
    );
    assert_eq!(app.edits.undo_project(&app.project).unwrap(), edited_b);
    app.project = app.edits.redo_project(&edited_b).unwrap();
    app.project.tracks[0]
        .clap_instrument
        .as_mut()
        .unwrap()
        .state_blob = vec![3].into();
    switch(&mut app);
    assert_eq!(
        app.project.tracks[0].clap_instrument,
        edited_b.tracks[0].clap_instrument
    );
    assert_eq!(
        &*app.project.device_comparisons[&(track, 80)].inactive,
        &[3]
    );
}

#[test]
fn compare_copy_is_undoable_and_only_active_sound_serializes() {
    let mut app = DawApp::new();
    app.project = daw_core::Project::demo_4bar();
    app.project.master_effects = vec![compare_config(80, 1)];
    let key = (daw_core::MASTER_BUS_ID, 80);
    let compare = |app: &mut DawApp, action| {
        app.apply_master_chain_request(
            ChainRequest::Compare(ClapPluginRole::Effect(0), action),
            0.0,
        );
    };
    compare(&mut app, CompareAction::Copy);
    app.project.master_effects[0].state_blob = vec![2].into();
    compare(&mut app, CompareAction::Switch);
    assert_eq!(&*app.project.master_effects[0].state_blob, &[1]);
    let before_copy = app.project.clone();
    compare(&mut app, CompareAction::Copy);
    assert!(app.project.device_comparisons[&key].active_b);
    assert_eq!(&*app.project.device_comparisons[&key].inactive, &[1]);
    assert_eq!(app.edits.undo_project(&app.project).unwrap(), before_copy);
    let loaded: daw_core::Project =
        serde_json::from_slice(&serde_json::to_vec(&before_copy).unwrap()).unwrap();
    assert!(loaded.device_comparisons.is_empty());
    assert_eq!(loaded.master_effects, before_copy.master_effects);
}

#[test]
fn compare_follows_uid_through_reorder_and_rejects_stale_mount() {
    let mut app = DawApp::new();
    app.project = daw_core::Project::demo_4bar();
    let track = app.project.tracks[0].id;
    app.project.tracks[0].clap_effects = vec![compare_config(80, 1), compare_config(81, 2)];
    app.compare_device(track, ClapPluginRole::Effect(0), CompareAction::Switch, 0.0);
    app.project.tracks[0].clap_effects.swap(0, 1);
    app.project.tracks[0].clap_effects[1].state_blob = vec![3].into();
    app.project.normalize_plugin_refs();
    app.compare_device(track, ClapPluginRole::Effect(1), CompareAction::Switch, 0.0);
    assert_eq!(
        app.project.tracks[0].clap_effects,
        [compare_config(81, 2), compare_config(80, 1)]
    );
    let slot = ClapPluginRole::Effect(1);
    app.clap.mounted.insert(
        (track, slot),
        crate::MountedClapRecord {
            instance_id: 888,
            config: compare_config(81, 1),
            initial_state: None,
        },
    );
    let before = app.project.clone();
    app.compare_device(track, slot, CompareAction::Copy, 0.0);
    assert_eq!(app.project, before);
    app.project.tracks[0].clap_effects[1].plugin_id = "replacement".into();
    app.project.normalize_plugin_refs();
    assert!(app.project.device_comparisons.is_empty());
}

#[test]
fn synth_preset_applies_in_exactly_one_undo_step() {
    let mut app = DawApp::new();
    app.project = daw_core::Project::demo_4bar();
    let track_id = app.project.tracks[0].id;
    let before_wave = app.project.track(track_id).unwrap().patch.waveform;
    let before_len = app.edits.undo_len();

    app.apply_chain_request(track_id, ChainRequest::SynthPreset(1), 0.0);

    assert_eq!(
        app.edits.undo_len(),
        before_len + 1,
        "one preset pill is exactly one undo step"
    );
    let track = app.project.track(track_id).unwrap();
    assert_eq!(track.patch.waveform, daw_core::Waveform::Square);
    assert_eq!(track.patch.adsr.sustain_level, 0.35);
    assert!(track.filter.enabled);
    assert_eq!(track.filter.cutoff_hz, 900.0);
    let restored = app.edits.undo_project(&app.project).unwrap();
    assert_eq!(
        restored.track(track_id).unwrap().patch.waveform,
        before_wave,
        "one Undo restores the pre-preset patch"
    );
}

#[test]
fn builtin_clap_preset_applies_in_exactly_one_undo_step() {
    let mut app = DawApp::new();
    app.project = daw_core::Project::demo_4bar();
    let track_id = app.project.tracks[0].id;
    let plugin_id = daw_plugins::COMPRESSOR_ID;
    app.project
        .track_mut(track_id)
        .unwrap()
        .clap_effects
        .push(daw_core::ClapPluginConfig {
            plugin_id: plugin_id.to_owned(),
            ..Default::default()
        });
    let presets = daw_plugins::host_api::builtin_presets_for(plugin_id);
    let preset = &presets[0];
    let expected_blob = daw_plugins::preset_state(plugin_id, preset.params).unwrap();
    let before_len = app.edits.undo_len();

    app.apply_chain_request(
        track_id,
        ChainRequest::BuiltinPreset {
            role: ClapPluginRole::Effect(0),
            params: preset.params,
        },
        0.0,
    );

    assert_eq!(app.edits.undo_len(), before_len + 1);
    let cfg = &app.project.track(track_id).unwrap().clap_effects[0];
    assert_eq!(&cfg.state_blob[..], &expected_blob[..]);
    let restored = app.edits.undo_project(&app.project).unwrap();
    assert!(
        restored.track(track_id).unwrap().clap_effects[0]
            .state_blob
            .is_empty(),
        "one Undo restores the pre-preset state"
    );
}

#[test]
fn eq_handles_round_trip_at_both_sizes() {
    for size in [egui::vec2(210., 92.), egui::vec2(650., 360.)] {
        let rect = egui::Rect::from_min_size(egui::pos2(456., 221.), size);
        for (hz, db) in [(20., -18.), (400., 6.), (2500., -7.), (20000., 18.)] {
            let (x, y) = eq_values(rect, eq_position(rect, hz, db));
            assert!((x / hz - 1.).abs() < 0.00001 && (y - db).abs() < 0.0001);
        }
    }
}
#[test]
fn eq_response_matches_gain_at_band_centers() {
    // Flat EQ is transparent (0 dB everywhere).
    let flat: Vec<ClapParamInfo> = Vec::new();
    for freq in [50.0_f32, 1_000.0, 8_000.0] {
        let db = eq_response_db(&flat, freq, 48_000.0);
        assert!(db.abs() < 0.5, "flat EQ at {freq} Hz: {db} dB");
    }
    // A +6 dB low-mid peak at 400 Hz reads ~+6 dB at its center and
    // ~0 dB far away.
    let param = |id: u32, value: f64| ClapParamInfo {
        id,
        name: String::new(),
        module: String::new(),
        min_value: 0.0,
        max_value: 1.0,
        default_value: 0.0,
        value,
        display: String::new(),
        is_stepped: false,
        is_readonly: false,
    };
    let boosted = vec![param(5, 6.0)];
    let at_center = eq_response_db(&boosted, 400.0, 48_000.0);
    assert!(
        (at_center - 6.0).abs() < 0.5,
        "peak center reads {at_center} dB, want ~6"
    );
    let far = eq_response_db(&boosted, 12_000.0, 48_000.0);
    assert!(far.abs() < 1.5, "far from band reads {far} dB, want ~0");
}

fn app_with_read_param_lane() -> (DawApp, u64) {
    let mut app = DawApp::new();
    app.project = daw_core::Project::demo_4bar();
    let track_id = app.project.tracks[0].id;
    let mut lane = daw_core::AutomationLane {
        enabled: true,
        points: Vec::new(),
    };
    lane.insert_point(0, 0.25);
    app.project
        .track_mut(track_id)
        .unwrap()
        .param_automation
        .push(daw_core::ParamLane {
            plugin_uid: 0,
            slot: 1,
            param_id: 5,
            name: "Makeup".to_owned(),
            min: 0.0,
            max: 24.0,
            stepped: false,
            lane,
        });
    (app, track_id)
}

#[test]
fn device_param_edit_switches_lane_off_and_snapshots_even_without_drag() {
    // Arrow-key edits never set `param_held`; they must still snapshot
    // (undoable) and switch the lane Off in the same step.
    let (mut app, track_id) = app_with_read_param_lane();

    app.apply_device_param_edits(track_id, &[(ClapPluginRole::Effect(0), 5, 12.0)], false);

    let track = app.project.track(track_id).unwrap();
    assert!(
        !track.param_automation[0].lane.enabled,
        "hand edit switches the lane Off"
    );
    assert_eq!(app.edits.undo_len(), 1, "keyboard edit is undoable");
    let restored = app.edits.undo_project(&app.project).unwrap();
    assert!(
        restored.track(track_id).unwrap().param_automation[0]
            .lane
            .enabled,
        "one Undo restores Read"
    );
}

#[test]
fn device_param_edit_keeps_lane_read_while_touch_writing() {
    let (mut app, track_id) = app_with_read_param_lane();
    app.project.transport.playing = true;
    app.timeline.auto_write_mode = crate::timeline::AutoWriteMode::Touch;
    app.note_auto_write(
        track_id,
        crate::auto_write::AutoLaneKind::Param {
            slot: 1,
            param_id: 5,
            min: 0.0,
            max: 24.0,
            stepped: false,
            name: "Makeup".to_owned(),
        },
        0.0,
        0.0,
    );
    assert!(app.auto_write.writing());

    app.apply_device_param_edits(track_id, &[(ClapPluginRole::Effect(0), 5, 12.0)], true);

    assert!(
        app.project.track(track_id).unwrap().param_automation[0]
            .lane
            .enabled,
        "lane stays Read while Touch writes it"
    );

    // Frame-1 Touch: no session exists yet, but mode + playing must
    // still count as writing (the lane must not switch Off under the
    // first drag).
    app.auto_write.discard();
    app.edits.discard_batch();
    app.apply_device_param_edits(track_id, &[(ClapPluginRole::Effect(0), 5, 12.0)], true);
    assert!(
        app.project.track(track_id).unwrap().param_automation[0]
            .lane
            .enabled,
        "frame-1 Touch keeps the lane Read before any session exists"
    );
}
#[test]
fn editor_slot_follows_chain_remove_and_move() {
    let mut app = DawApp::new();
    let track_id = app.project.tracks[0].id;
    app.project.track_mut(track_id).unwrap().clap_effects = vec![
        ClapPluginConfig::default(),
        ClapPluginConfig::default(),
        ClapPluginConfig::default(),
    ];
    // Removing effect 0 shifts the editor from effect 2 to effect 1.
    app.clap.editor_slot = Some((track_id, ClapPluginRole::Effect(2)));
    app.apply_chain_request(track_id, ChainRequest::RemoveEffect(0), 0.0);
    assert_eq!(
        app.clap.editor_slot,
        Some((track_id, ClapPluginRole::Effect(1)))
    );
    // Removing the edited effect itself closes the editor.
    app.apply_chain_request(track_id, ChainRequest::RemoveEffect(1), 0.0);
    assert_eq!(app.clap.editor_slot, None);
    // Moving an effect carries the editor with it.
    app.project.track_mut(track_id).unwrap().clap_effects =
        vec![ClapPluginConfig::default(), ClapPluginConfig::default()];
    app.clap.editor_slot = Some((track_id, ClapPluginRole::Effect(0)));
    app.apply_chain_request(track_id, ChainRequest::MoveEffect(0, 1), 0.0);
    assert_eq!(
        app.clap.editor_slot,
        Some((track_id, ClapPluginRole::Effect(1)))
    );
}
#[test]
fn eq_drag_survives_rendering_second_eq_on_same_track() {
    let drag = Some((7, ClapPluginRole::Effect(0), 1));
    assert_eq!(
        eq_drag_active_handle(drag, 7, ClapPluginRole::Effect(0)),
        Some(1),
        "dragged EQ keeps its handle"
    );
    assert_eq!(
        eq_drag_active_handle(drag, 7, ClapPluginRole::Effect(1)),
        None,
        "second EQ on the same track does not steal the drag"
    );
    assert_eq!(
        eq_drag_active_handle(drag, 8, ClapPluginRole::Effect(0)),
        None,
        "another track never inherits the drag"
    );
}
#[test]
fn mixer_move_preserves_controls_or_refuses_before_removing() {
    use daw_core::{
        ClapPluginConfig, MidiControlSource, MidiLearnSourceKind, MidiLearnTarget, MidiMapping,
        ModSource, ModTarget, ParamLane, TrackModulator,
    };
    let mut app = DawApp::new();
    let src = app.project.tracks[0].id;
    let dst = app.project.add_track("Dest").unwrap();
    let t = app.project.track_mut(src).unwrap();
    t.clap_effects = vec![ClapPluginConfig {
        bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.into(),
        plugin_id: "org.overdaw.eq".to_string(),
        plugin_name: "OverDAW EQ".into(),
        ..Default::default()
    }];
    t.param_automation = vec![ParamLane {
        slot: 1,
        param_id: 1,
        name: "gain".into(),
        min: -12.,
        max: 12.,
        ..Default::default()
    }];
    t.param_automation[0].lane.enabled = true;
    t.param_automation[0].lane.insert_point(0, 0.0);
    t.param_automation[0].lane.insert_point(960, 1.0);
    t.modulators.push(TrackModulator {
        source: ModSource::Macro { value: 0.5 },
        targets: vec![ModTarget {
            slot: 1,
            param_id: 1,
            depth: 0.5,
            plugin_uid: 0,
        }],
    });
    app.project
        .track_mut(dst)
        .unwrap()
        .clap_effects
        .push(daw_engine::clap_host::builtin_return_effect(false));
    app.project.midi_mappings.push(MidiMapping {
        source: MidiControlSource {
            channel: 0,
            kind: MidiLearnSourceKind::Cc(20),
        },
        target: MidiLearnTarget::ClapParam {
            track_id: src,
            slot: 1,
            param_id: 1,
            plugin_uid: 0,
        },
        min: 0.,
        max: 1.,
        invert: false,
    });
    app.project.normalize_plugin_refs();
    let counters = |p: &daw_core::Project| {
        let lanes = p
            .tracks
            .iter()
            .map(|t| t.param_automation.len())
            .sum::<usize>();
        let targets = p
            .tracks
            .iter()
            .flat_map(|t| t.modulators.iter())
            .map(|m| m.targets.len())
            .sum::<usize>();
        (lanes, targets, p.midi_mappings.len())
    };
    assert_eq!(counters(&app.project), (1, 1, 1));
    let original = app.project.clone();
    assert!(!app.apply_fx_drop(src, 0, dst, 0, false));
    assert_eq!(app.project, original);
    assert!(app.apply_fx_drop(src, 0, dst, 0, true));
    assert_eq!(counters(&app.project), (1, 1, 1));
    let source = app.project.track_mut(src).unwrap();
    source.modulators.clear();
    let uid = source.clap_effects[0].uid;
    app.edit(crate::edit::Sync::PLUGINS, |a| {
        a.apply_fx_drop(src, 0, dst, 1, false)
    });
    let p = daw_core::Project::from_json(&app.project.to_json_pretty().unwrap()).unwrap();
    assert_eq!(counters(&p), (1, 0, 1));
    assert!(p.track(src).unwrap().clap_effects.is_empty());
    let moved = &p.track(dst).unwrap().param_automation[0];
    assert_eq!((moved.plugin_uid, moved.slot), (uid, 2));
    assert!(
        matches!(p.midi_mappings[0].target,MidiLearnTarget::ClapParam{track_id,slot:2,plugin_uid,..} if track_id==dst && plugin_uid==uid)
    );
    app.perform_undo(0.1);
    assert_eq!(app.project.track(src).unwrap().clap_effects[0].uid, uid);
}
#[test]
fn mixer_editor_tracks_uid_across_move_undo_and_removal() {
    use crate::ClapPluginRole;
    let mut app = DawApp::new();
    let id = app.project.tracks[0].id;
    let t = app.project.track_mut(id).unwrap();
    t.clap_effects = vec![
        daw_engine::clap_host::builtin_return_effect(false),
        daw_engine::clap_host::builtin_return_effect(true),
    ];
    app.project.normalize_plugin_refs();
    app.clap.editor_slot = Some((id, ClapPluginRole::Effect(0)));
    let first = app.project.track(id).unwrap().clap_effects[0].uid;
    app.edit(crate::edit::Sync::PLUGINS, |a| {
        a.apply_fx_drop(id, 0, id, 1, false)
    });
    assert_eq!(app.clap.editor_slot, Some((id, ClapPluginRole::Effect(1))));
    assert_eq!(first, app.project.track(id).unwrap().clap_effects[1].uid);
    app.perform_undo(0.1);
    assert_eq!(app.clap.editor_slot, Some((id, ClapPluginRole::Effect(0))));
    app.perform_redo(0.2);
    assert_eq!(app.clap.editor_slot, Some((id, ClapPluginRole::Effect(1))));
    assert!(app.apply_fx_remove(id, 0));
    assert_eq!(app.clap.editor_slot, Some((id, ClapPluginRole::Effect(0))));
    assert!(app.apply_fx_remove(id, 0));
    assert!(app.clap.editor_slot.is_none());
}

#[test]
fn macro_bindings_follow_picker_and_removal_after_reload() {
    use daw_core::{
        MidiControlSource, MidiLearnSourceKind, MidiLearnTarget, MidiMapping, ModSource, ModTarget,
        TrackModulator,
    };
    let mut app = DawApp::new();
    let id = app.project.tracks[0].id;
    let t = app.project.track_mut(id).unwrap();
    t.clap_effects = vec![
        daw_engine::clap_host::builtin_return_effect(false),
        daw_engine::clap_host::builtin_return_effect(true),
    ];
    for value in [0.33, 0.66] {
        t.modulators.push(TrackModulator {
            source: ModSource::Macro { value },
            targets: vec![ModTarget {
                slot: 1,
                param_id: 1,
                depth: 0.5,
                plugin_uid: 0,
            }],
        });
    }
    for mod_index in 0..2 {
        app.project.midi_mappings.push(MidiMapping {
            source: MidiControlSource {
                channel: 0,
                kind: MidiLearnSourceKind::Cc(20 + mod_index),
            },
            target: MidiLearnTarget::TrackMacro {
                track_id: id,
                mod_index,
            },
            min: 0.,
            max: 1.,
            invert: false,
        });
    }
    app.project.normalize_plugin_refs();
    let t = app.project.track_mut(id).unwrap();
    let uid = t.clap_effects[1].uid;
    DawApp::bind_mod_target(&mut t.modulators[1].targets[0], 2, 2);
    app.project.normalize_plugin_refs();
    app.edit(crate::edit::Sync::MODULATION, |app| {
        app.remove_modulator(id, 0)
    });
    let p = daw_core::Project::from_json(&app.project.to_json_pretty().unwrap()).unwrap();
    let target = &p.track(id).unwrap().modulators[0].targets[0];
    assert_eq!(
        (target.slot, target.param_id, target.plugin_uid),
        (2, 2, uid)
    );
    assert_eq!(p.midi_mappings.len(), 1);
    assert_eq!(p.midi_mappings[0].source.kind, MidiLearnSourceKind::Cc(21));
    assert!(matches!(
        p.midi_mappings[0].target,
        MidiLearnTarget::TrackMacro { mod_index: 0, .. }
    ));
    app.perform_undo(0.1);
    assert_eq!(app.project.midi_mappings.len(), 2);
}

#[test]
fn eq_handles_move_a_band_only_outside_learn_mode() {
    let params: Vec<_> = [
        (4, "Low-Mid Freq", 100., 3000., 400.),
        (5, "Low-Mid Gain", -18., 18., 0.),
        (6, "Low-Mid Q", 0.3, 8., 1.),
        (7, "High-Mid Freq", 500., 10_000., 2500.),
        (8, "High-Mid Gain", -18., 18., 0.),
        (9, "High-Mid Q", 0.3, 8., 1.),
    ]
    .into_iter()
    .map(|(id, name, min_value, max_value, value)| ClapParamInfo {
        id,
        name: String::from(name),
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
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    for learning in [false, true] {
        for (hz, ids) in [(400., [4, 5, 6]), (2500., [7, 8, 9])] {
            let ctx = egui::Context::default();
            theme::install(&ctx);
            let mut app = DawApp::new();
            app.midi_learn.mode = learning;
            let track = app.project.tracks[0].id;
            let mut edited = Vec::new();
            let mut held = false;
            let mut graph = egui::Rect::NOTHING;
            let mut frame = |app: &mut DawApp, events: Vec<egui::Event>| {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(260., 260.),
                    )),
                    events,
                    ..Default::default()
                };
                let mut output = ctx.run_ui(input, |ui| {
                    // The compact card's graph.
                    graph = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(210., 92.));
                    app.eq_face(
                        ui,
                        track,
                        &params,
                        &mut edited,
                        &mut held,
                        ClapPluginRole::Effect(0),
                    );
                });
                output.textures_delta.clear();
                graph
            };
            let at = eq_position(frame(&mut app, vec![]), hz, 0.);
            frame(&mut app, vec![egui::Event::PointerMoved(at)]);
            let wheel = egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0., 30.),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: egui::Modifiers::NONE,
            };
            frame(&mut app, vec![wheel]);
            frame(&mut app, vec![button(at, true)]);
            let to = at + egui::vec2(14., -9.);
            frame(&mut app, vec![egui::Event::PointerMoved(to)]);
            frame(&mut app, vec![button(to, false)]);
            let mut moved: Vec<u32> = edited.iter().map(|&(_, id, _)| id).collect();
            moved.sort_unstable();
            moved.dedup();
            if learning {
                assert!(moved.is_empty(), "{moved:?}");
                assert!(!held);
                assert!(app.auto_write.requests.is_empty());
            } else {
                assert_eq!(moved, ids);
            }
        }
    }
}
