use super::*;
use daw_core::{TempoPoint, TimeSignature};
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_wav_path(tag: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!("over_daw_export_{tag}_{nanos}.wav"))
}

fn compressor() -> (LoadedClapPlugin, Box<ClapAudioNode>) {
    LoadedClapPlugin::load_from_path(
        Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
        "org.overdaw.compressor",
        "",
        ClapPluginRole::Effect(0),
        48_000,
        MAX_BLOCK_FRAMES,
        None,
    )
    .unwrap()
}

#[test]
fn offline_mount_preserves_routes_at_command_ring_boundary() {
    let mut project = Project::demo_4bar();
    let destination = project.tracks[0].id;
    let source = project.add_track("Key").unwrap();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    engine.disable_clap_swap_budget();
    let mut plugins = Vec::new();
    let mut offline = OfflineMounts {
        engine: &mut engine,
        channels: &mut channels,
        plugins: &mut plugins,
    };
    // Exercise the real 2048-slot ring boundary without loading a thousand plug-ins.
    for (track_id, free) in [(destination, 1), (daw_core::MASTER_BUS_ID, 0)] {
        while offline.channels.clap_cmd_tx.slots() > free {
            offline
                .channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetSidechain {
                    track_id,
                    role: ClapPluginRole::Effect(0),
                    source_track_id: None,
                })
                .unwrap();
        }
        let (plugin, node) = compressor();
        offline.mount(track_id, Some(source), plugin, node).unwrap();
        offline.engine.render_interleaved_f32(&mut [], 2);
        assert_eq!(offline.engine.test_sidechain_source(track_id, 0), source);
    }
}

#[test]
fn offline_teardown_returns_nodes_to_their_own_instances_out_of_order() {
    let mut project = Project::demo_4bar();
    let first = project.tracks[0].id;
    let second = project.add_track("Second compressor").unwrap();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    engine.disable_clap_swap_budget();
    let mut plugins = Vec::new();
    {
        let mut offline = OfflineMounts {
            engine: &mut engine,
            channels: &mut channels,
            plugins: &mut plugins,
        };
        for track in [first, second] {
            let (plugin, node) = compressor();
            offline.mount(track, None, plugin, node).unwrap();
        }
        // Ordinary nodes; complete a pending detach of the second before
        // cleanup starts with the first. Both owners must be reusable.
        offline
            .channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: second,
                role: ClapPluginRole::Effect(0),
                node: None,
            })
            .unwrap();
    }
    assert!(channels.clap_garbage_rx.pop().is_err());
    for (_, _, owner) in &mut plugins {
        let node = owner.reactivate(48_000, MAX_BLOCK_FRAMES).unwrap();
        owner.deactivate_node(node);
    }
}

#[test]
fn offline_setup_error_deactivates_mounts_before_first_render() {
    let project = Project::demo_4bar();
    let track_id = project.tracks[0].id;
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    engine.disable_clap_swap_budget();
    let capacity = channels.clap_cmd_tx.slots();
    let mut plugins = Vec::new();
    let setup = (|| -> Result<(), ClapHostError> {
        let mut offline = OfflineMounts {
            engine: &mut engine,
            channels: &mut channels,
            plugins: &mut plugins,
        };
        let (plugin, node) = compressor();
        offline.mount(track_id, None, plugin, node).unwrap();
        LoadedClapPlugin::load_from_path(
            Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
            "org.overdaw.missing",
            "",
            ClapPluginRole::Effect(1),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )?;
        Ok(())
    })();
    assert!(setup.is_err());
    assert_eq!(channels.clap_cmd_tx.slots(), capacity);
    assert!(channels.clap_garbage_rx.pop().is_err());
    let plugin = &mut plugins[0].2;
    let fresh = plugin
        .reactivate(48_000, MAX_BLOCK_FRAMES)
        .expect("previous processor was deactivated");
    plugin.deactivate_node(fresh);
}

#[test]
fn plugin_tails_add_up_through_groups_and_returns() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let other = project.add_track("Parallel").unwrap();
    let group = project.add_group_track("Bus").unwrap();
    let ret = project.add_return_track("Verb").unwrap();
    assert!(project.set_output_bus(track, Some(group)));
    project.track_mut(group).unwrap().set_send(ret, 0.5);
    // A 2 s delay into a bus that sends to a 3 s reverb; a parallel 4 s track.
    let own = std::collections::HashMap::from([
        (track, 96_000),
        (group, 0),
        (ret, 144_000),
        (other, 192_000),
    ]);
    assert_eq!(
        serial_tail_frames(&project.tracks, &own, u64::MAX),
        240_000,
        "delay then reverb ring in series"
    );
    assert_eq!(serial_tail_frames(&project.tracks, &own, 200_000), 200_000);
}

#[test]
fn plugin_tails_include_active_automation_only_sends() {
    let mut project = Project::demo_4bar();
    let source = project.tracks[0].id;
    let ret = project.add_return_track("Verb").unwrap();
    let mut lane = daw_core::AutomationLane::default();
    lane.insert_point(0, 0.5);
    project
        .track_mut(source)
        .unwrap()
        .send_automation
        .push(daw_core::SendLane {
            return_id: ret,
            lane,
        });
    let own = std::collections::HashMap::from([(source, 96_000), (ret, 144_000)]);
    assert_eq!(serial_tail_frames(&project.tracks, &own, u64::MAX), 144_000);
    project.track_mut(source).unwrap().send_automation[0]
        .lane
        .enabled = true;
    assert_eq!(serial_tail_frames(&project.tracks, &own, u64::MAX), 240_000);
    assert_eq!(serial_tail_frames(&project.tracks, &own, 200_000), 200_000);
}

#[test]
fn over_budget_project_export_is_refused_not_truncated() {
    // Safe-mode projects (loop expansions past the budgets) must
    // fail export with a clear reason; rendering them would
    // silently truncate loops.
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let extreme = project.add_clip(track, "Extreme", 0, u64::MAX).unwrap();
    project.add_note(track, extreme, 60, 100, 0, 1).unwrap();
    {
        let clip = project.clip_mut(track, extreme).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(1);
    }
    assert!(project.validate_loop_budgets().is_err());
    let destination = temp_wav_path("over_budget");
    let config = ExportConfig {
        sample_rate: 8_000,
        format: WavFormat::Float32,
        range: ExportRange::FullSong,
        tail_secs: 0.0,
        ..Default::default()
    };
    let err = export_project_to_wav(&project, &destination, config).unwrap_err();
    assert!(
        matches!(err, ExportError::LoopBudgetExceeded(_)),
        "expected LoopBudgetExceeded, got {err:?}"
    );
    assert!(
        !destination.exists(),
        "a refused export must not write a partial file"
    );
}

#[test]
fn auto_plugin_tail_extends_export_with_delay_echoes() {
    const SR: u32 = 8_000;
    let mut project = Project::demo_4bar();
    // One beat of music, then let the delay ring out.
    project.transport.loop_region = daw_core::LoopRegion {
        enabled: true,
        start_tick: 0,
        end_tick: u64::from(daw_core::PPQ),
    };
    let delay = || daw_core::ClapPluginConfig {
        bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
        plugin_id: "org.overdaw.delay".to_owned(),
        plugin_name: "OverDAW Delay".to_owned(),
        ..Default::default()
    };
    for track in &mut project.tracks {
        track.clap_effects = vec![delay()];
        // Isolate the plug-in tail: the fallback voices finish before the boundary.
        for clip in &mut track.clips {
            clip.notes.retain(|note| note.start_tick == 0);
            for note in &mut clip.notes {
                note.duration_ticks = u64::from(daw_core::PPQ) / 8;
            }
        }
    }
    let (mut probe, node) = LoadedClapPlugin::load_from_path(
        Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
        "org.overdaw.delay",
        "OverDAW Delay",
        ClapPluginRole::Effect(0),
        SR,
        MAX_BLOCK_FRAMES,
        None,
    )
    .unwrap();
    let expected_tail = u64::from(probe.tail_frames());
    probe.deactivate_node(node);
    assert!(expected_tail > 0);

    let render = |auto_plugin_tail: bool| {
        let destination = temp_wav_path(if auto_plugin_tail {
            "auto_tail_on"
        } else {
            "auto_tail_off"
        });
        let config = ExportConfig {
            sample_rate: SR,
            format: WavFormat::Float32,
            range: ExportRange::LoopRegion,
            tail_secs: 0.0,
            auto_plugin_tail,
            ..Default::default()
        };
        let summary = export_project_to_wav(&project, &destination, config).unwrap();
        let samples: Vec<f32> = hound::WavReader::open(&destination)
            .unwrap()
            .samples::<f32>()
            .map(Result::unwrap)
            .collect();
        std::fs::remove_file(destination).unwrap();
        (summary, samples)
    };
    let (plain, _) = render(false);
    let (auto, samples) = render(true);
    assert!(plain.peak_amplitude > 0.001, "the beat rendered silence");
    assert_eq!(
        auto.frames_written,
        plain.frames_written + expected_tail,
        "auto tail adds exactly the reported plug-in tail"
    );
    // Echoes ring past the song end (skip the first 0.3 s of the tail,
    // where instrument releases could still sound).
    let song_end = plain.frames_written as usize * 2;
    let echoes = &samples[song_end + 2 * (SR as usize * 3 / 10)..];
    let echo_peak = echoes.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
    assert!(
        echo_peak > 1e-3,
        "delay echoes past the song end ({echo_peak})"
    );
}

#[test]
fn native_release_and_serial_delay_survive_an_automatic_freeze() {
    let dir = tempfile::tempdir().unwrap();
    let mut p = Project::demo_4bar();
    p.tracks.truncate(1);
    let track = p.tracks[0].id;
    p.tracks[0].clips.clear();
    p.tracks[0].patch.adsr.release_secs = 2.4;
    let clip = p.add_clip(track, "Reed coda", 0, 960).unwrap();
    p.add_note(track, clip, 62, 104, 550, 410).unwrap();
    p.tracks[0].clap_effects.push(daw_core::ClapPluginConfig {
        bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
        plugin_id: "org.overdaw.delay".to_owned(),
        plugin_name: "Delay".to_owned(),
        ..Default::default()
    });
    let render = |p: &Project, name: &str, tail_secs, auto_plugin_tail| {
        let path = dir.path().join(name);
        let cfg = ExportConfig {
            sample_rate: 8000,
            format: WavFormat::Float32,
            tail_secs,
            auto_plugin_tail,
            ..Default::default()
        };
        export_tracks_to_wav(p, &path, cfg, ExportOptions::default(), &[track]).unwrap();
        hound::WavReader::open(&path)
            .unwrap()
            .samples::<f32>()
            .map(Result::unwrap)
            .collect::<Vec<_>>()
    };
    let auto = render(&p, "freeze.wav", 1.5, true);
    let reference = render(&p, "reference.wav", 7., false);
    assert!(auto.len() < reference.len());
    assert_eq!(auto, reference[..auto.len()]);
    assert!(reference[auto.len()..].iter().all(|s| s.abs() < 0.001));
    assert!(
        auto.len() > 2 * 8000 * 4,
        "sequential instrument + delay tails, not their max"
    );

    p.tracks[0].clap_effects.clear();
    p.tracks[0].clips[0].notes.clear();
    let silent = render(&p, "silent.wav", 0., true);
    assert_eq!(
        silent.len(),
        2 * p.tempo_map().tick_to_sample(960, 8000) as usize
    );
}

#[test]
fn infinite_or_huge_plugin_tails_are_capped_at_max_auto_tail() {
    let max_frames = (MAX_AUTO_TAIL_SECS * 48_000.0).round() as u64;
    for reported in [u32::MAX, CLAP_INFINITE_TAIL, CLAP_INFINITE_TAIL - 1] {
        assert_eq!(plugin_tail_contribution(reported, max_frames), max_frames);
    }
    assert_eq!(plugin_tail_contribution(0, max_frames), 0);
    assert_eq!(plugin_tail_contribution(4_800, max_frames), 4_800);
    // A serial chain saturates at the cap instead of overflowing.
    let chain = [u32::MAX, u32::MAX, 4_800]
        .into_iter()
        .fold(0, |total, tail| add_plugin_tail(total, tail, max_frames));
    assert_eq!(chain, max_frames);
    assert_eq!(add_plugin_tail(4_800, 4_800, max_frames), 9_600);
}

#[test]
fn source_media_cannot_be_replaced_even_through_a_hard_link() {
    let source = temp_wav_path("protected_media");
    let alias = temp_wav_path("protected_alias");
    let original = b"source must stay intact";
    std::fs::write(&source, original).unwrap();
    std::fs::hard_link(&source, &alias).unwrap();
    let mut project = Project::demo_4bar();
    let selected_id = project.tracks[0].id;
    let recording_id = project.add_track("Recording track").unwrap();
    project
        .add_audio_clip(recording_id, "Recording", source.to_string_lossy(), 0, 960)
        .unwrap();
    let config = ExportConfig::default();
    let options = ExportOptions {
        overwrite: true,
        allow_missing_media: true,
        project_path: None,
        progress_done: None,
        progress_total: None,
        progress_rendered: None,
        cancel: None,
        metadata: None,
    };
    for path in [&source, &alias] {
        assert!(matches!(
            export_project_to_wav_with_options(&project, path, config, options),
            Err(ExportError::ProtectedDestination)
        ));
        assert!(matches!(
            export_tracks_to_wav(&project, path, config, options, &[selected_id]),
            Err(ExportError::ProtectedDestination)
        ));
    }
    assert_eq!(std::fs::read(&source).unwrap(), original);
    std::fs::remove_file(alias).unwrap();
    std::fs::remove_file(source).unwrap();
}

#[test]
fn exports_protect_project_relative_sampler_media_and_its_aliases() {
    let dir = tempfile::tempdir().unwrap();
    let project_path = dir.path().join("song.json");
    let samples = dir.path().join("Samples");
    std::fs::create_dir(&samples).unwrap();
    let source = samples.join("kick.wav");
    crate::audio_input::write_recording_wav(&source, 8_000, &[0.25; 800]).unwrap();
    let original = std::fs::read(&source).unwrap();
    let alias = dir.path().join("stem.wav");
    std::fs::hard_link(&source, &alias).unwrap();

    let mut project = Project::demo_4bar();
    let sample = crate::sample_refs::SampleRef::whole("Samples/kick.wav");
    project.tracks[0].clap_instrument = Some(daw_core::ClapPluginConfig {
        bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
        plugin_id: daw_plugins::SAMPLER_ID.to_owned(),
        state_blob: crate::sample_refs::pack_sampler_ref_state(&[], &sample, None).into(),
        ..Default::default()
    });
    let config = ExportConfig {
        sample_rate: 8_000,
        tail_secs: 0.0,
        ..Default::default()
    };
    let options = ExportOptions {
        project_path: Some(&project_path),
        overwrite: true,
        ..Default::default()
    };

    let mix = export_project_to_audio(&project, &source, config, options);
    assert!(
        matches!(mix, Err(ExportError::ProtectedDestination)),
        "{mix:?}"
    );
    let stem = export_tracks_to_audio(&project, &alias, config, options, &[project.tracks[0].id]);
    assert!(
        matches!(stem, Err(ExportError::ProtectedDestination)),
        "{stem:?}"
    );
    assert_eq!(std::fs::read(&source).unwrap(), original);
    assert_eq!(std::fs::read(&alias).unwrap(), original);
    // Only an unsaved project resolves that reference against the CWD.
    let relative = Path::new(&sample.path);
    validate_export_destination(&project, relative, Some(&project_path)).unwrap();
    assert!(matches!(
        validate_export_destination(&project, relative, None),
        Err(ExportError::ProtectedDestination)
    ));
    // Moving a Windows-authored sampler project must not make its actual
    // recording (or another link to it) available as an export destination.
    let legacy = crate::sample_refs::SampleRef::whole(r"Samples\kick.wav");
    project.tracks[0]
        .clap_instrument
        .as_mut()
        .unwrap()
        .state_blob = crate::sample_refs::pack_sampler_ref_state(&[], &legacy, None).into();
    for destination in [&source, &alias] {
        assert!(matches!(
            validate_export_destination(&project, destination, Some(&project_path)),
            Err(ExportError::ProtectedDestination)
        ));
    }
}

#[test]
fn selected_track_export_across_a_tempo_change_matches_neutral_master_dry_solo() {
    let dry_path = temp_wav_path("dry_solo");
    let selected_path = temp_wav_path("selected_track");
    let source_path = temp_wav_path("selected_media");
    let missing_path = temp_wav_path("unselected_media");
    let sample_rate = 8_000;
    let end_tick = 960;
    crate::audio_input::write_recording_wav(&source_path, sample_rate, &[0.15; 8_000]).unwrap();

    let mut project = Project::demo_4bar();
    project.tempo_points.push(TempoPoint {
        tick: 480,
        bpm: 60.0,
    });
    let track = &mut project.tracks[0];
    let selected_id = track.id;
    track.clips[0].length_ticks = end_tick;
    track.muted = true;
    track.volume = 0.5;
    track.pan_automation.enabled = true;
    track.pan_automation.insert_point(0, -0.6);
    track.pan_automation.insert_point(end_tick, 0.4);
    track.clap_effects.push(daw_core::ClapPluginConfig {
        bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
        plugin_id: "org.overdaw.compressor".to_owned(),
        ..Default::default()
    });
    project
        .add_audio_clip(
            selected_id,
            "Take",
            source_path.to_string_lossy(),
            0,
            end_tick,
        )
        .unwrap();

    let other_id = project.add_track("Other track").unwrap();
    project.track_mut(other_id).unwrap().solo = true;
    project
        .add_audio_clip(
            other_id,
            "Missing take",
            missing_path.to_string_lossy(),
            0,
            4 * end_tick,
        )
        .unwrap();
    let return_id = project.add_return_track("Return").unwrap();
    assert!(project.set_send_level(selected_id, return_id, 1.0));
    let return_track = project.track_mut(return_id).unwrap();
    return_track.clap_effects.push(daw_core::ClapPluginConfig {
        bundle_path: missing_path
            .with_extension("clap")
            .to_string_lossy()
            .into_owned(),
        plugin_id: "org.overdaw.test.missing".to_owned(),
        ..Default::default()
    });
    project.master_volume = 0.0;

    let config = ExportConfig {
        sample_rate,
        format: WavFormat::Float32,
        range: ExportRange::FullSong,
        tail_secs: 0.25,
        dither: true,
        normalize_target_lufs: None,
        normalize_peak_ceiling_db: None,
        container: None,
        auto_plugin_tail: false,
    };
    // Only the track is selected: the unselected return (whose plug-in
    // cannot load) and the other soloed track stay out of the stem.
    let selected = export_tracks_to_wav(
        &project,
        &selected_path,
        config,
        ExportOptions::default(),
        &[selected_id],
    )
    .unwrap();

    let track = project.track_mut(selected_id).unwrap();
    track.muted = false;
    track.solo = true;
    track.sends.clear();
    project.track_mut(other_id).unwrap().solo = false;
    project.track_mut(return_id).unwrap().muted = true;
    project.master_volume = 1.0;
    project.transport.loop_region.end_tick = end_tick;
    let dry = export_project_to_wav(
        &project,
        &dry_path,
        ExportConfig {
            range: ExportRange::LoopRegion,
            ..config
        },
    )
    .unwrap();

    assert_eq!(selected.frames_written, 6_000 + 2_000, "{selected:?}");
    assert!(selected.peak_amplitude > 0.01);
    assert_eq!(selected, dry);
    assert_eq!(
        std::fs::read(&selected_path).unwrap(),
        std::fs::read(&dry_path).unwrap()
    );
    for path in [selected_path, dry_path, source_path] {
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn masked_missing_clip_only_blocks_export_when_a_send_reaches_master() {
    let mut p = Project::demo_4bar();
    let t = p.tracks[0].id;
    let bus = p.add_group_track("Muted").unwrap();
    p.add_audio_clip(
        t,
        "Absent",
        temp_wav_path("absent").to_string_lossy(),
        0,
        960,
    )
    .unwrap();
    assert!(p.set_output_bus(t, Some(bus)));
    p.track_mut(bus).unwrap().muted = true;
    let mut cache = AudioBufferCache::default();
    assert!(cache.build_export_schedule(&p, 0, 960).1.is_empty());
    let ret = p.add_return_track("Wet").unwrap();
    assert!(p.set_send_level(t, ret, 0.5));
    assert_eq!(cache.build_export_schedule(&p, 0, 960).1.len(), 1);
}

#[test]
fn reversing_pedal_at_clip_end_does_not_hold_the_next_clip_notes() {
    use daw_core::MidiControlKind as K;
    let dir = tempfile::tempdir().unwrap();
    let mut p = Project::default();
    p.tracks.clear();
    p.transport.bpm = 120.;
    let t = p.add_track("Keys").unwrap();
    let a = p.add_clip(t, "Opening", 0, 3840).unwrap();
    let b = p.add_clip(t, "Answer", 3840, 3840).unwrap();
    for (tick, pitch, dur) in [
        (0, 60, 960),
        (1120, 67, 800),
        (1920, 64, 750),
        (3000, 69, 840),
    ] {
        p.add_note(t, a, pitch, 100, tick, dur).unwrap();
    }
    for tick in [140, 1090, 2130, 3160] {
        p.add_note(t, b, 72, 90, tick, 315).unwrap();
    }
    p.add_control_point(t, a, K::ControlChange(64), 0, 127)
        .unwrap();
    p.add_control_point(t, a, K::ControlChange(64), 1920, 0)
        .unwrap();
    let mut reference = p.clone();
    for n in &mut reference.clip_mut(t, a).unwrap().notes {
        n.start_tick = 3840 - n.end_tick();
    }
    reference.clip_mut(t, a).unwrap().control_events.clear();
    for (tick, value) in [(0, 0), (1920, 127), (3839, 0)] {
        reference
            .add_control_point(t, a, K::ControlChange(64), tick, value)
            .unwrap();
    }
    p.reverse_notes(t, a, &[]);
    let render = |q: &Project, name: &str| {
        let path = dir.path().join(name);
        let cfg = ExportConfig {
            sample_rate: 48000,
            format: WavFormat::Pcm16,
            tail_secs: 0.,
            dither: false,
            ..ExportConfig::default()
        };
        export_project_to_wav(q, &path, cfg).unwrap();
        std::fs::read(path).unwrap()
    };
    assert!(
        render(&p, "reverse.wav") == render(&reference, "reference.wav"),
        "reversing the opening leaked sustain into its independent answer"
    );
}

#[test]
fn trimming_silent_gm_setup_keeps_both_audible_banks_sample_exact() {
    use daw_core::{ClapPluginConfig, MidiControlKind as K};
    let dir = tempfile::tempdir().unwrap();
    let sf = dir.path().join("two-banks.sf2");
    std::fs::write(&sf, include_bytes!("../../tests/fixtures/two-banks.sf2")).unwrap();
    let mut p = Project::default();
    p.tracks.clear();
    p.transport.bpm = 120.;
    let t = p.add_track("Keys").unwrap();
    let c = p.add_clip(t, "Banked", 0, 1600).unwrap();
    p.track_mut(t).unwrap().clap_instrument = Some(ClapPluginConfig {
        bundle_path: daw_core::BUILTIN_CLAP_BUNDLE.into(),
        plugin_id: daw_plugins::GM_PLAYER_ID.into(),
        plugin_name: "GM Player".into(),
        state_blob: daw_plugins::pack_gm_state(&sf.to_string_lossy(), 0, false, 0, 0., 0., 0.)
            .into(),
        ..Default::default()
    });
    for (tick, kind, value, channel) in [
        (0, K::ControlChange(0), 0, Some(0)),
        (0, K::ProgramChange, 0, Some(0)),
        (96, K::ControlChange(0), 1, None),
        (960, K::ProgramChange, 0, Some(0)),
    ] {
        p.add_control_point_with_channel(t, c, kind, tick, value, channel)
            .unwrap();
    }
    for tick in [480, 1100] {
        p.add_note(t, c, 60, 100, tick, 240).unwrap();
    }
    let render = |p: &Project, name: &str| {
        let path = dir.path().join(name);
        let cfg = ExportConfig {
            sample_rate: 48000,
            format: WavFormat::Pcm16,
            tail_secs: 0.,
            dither: false,
            ..ExportConfig::default()
        };
        let summary = export_project_to_wav(p, &path, cfg).unwrap();
        assert!(summary.peak_amplitude > 0.001);
        std::fs::read(path).unwrap()
    };
    let before = render(&p, "before.wav");
    assert!(p.trim_clip_left(t, c, 400));
    let after = render(&p, "trimmed.wav");
    assert!(
        before == after,
        "trimming the silent setup changed the sounding patch"
    );
}

#[test]
fn vca_muted_missing_media_does_not_block_master_or_return_bounce() {
    let dir = tempfile::tempdir().unwrap();
    let mut p = Project::demo_4bar();
    let t = p.add_track("Parked source").unwrap();
    let vca = p.add_vca_track("Parked VCA").unwrap();
    let ret = p.add_return_track("Wet bus").unwrap();
    p.add_audio_clip(
        t,
        "Absent",
        dir.path().join("absent.wav").to_string_lossy(),
        0,
        960,
    )
    .unwrap();
    assert!(p.set_track_vca(t, Some(vca)));
    assert!(p.set_send_level(t, ret, 0.5));
    p.track_mut(t).unwrap().sends[0].pre_fader = true;
    p.track_mut(vca).unwrap().muted = true;
    let cfg = ExportConfig {
        sample_rate: 8000,
        tail_secs: 0.,
        ..ExportConfig::default()
    };
    let mix = dir.path().join("mix.wav");
    let wet = dir.path().join("wet.wav");
    export_project_to_wav(&p, &mix, cfg).expect("VCA mute gates dry and pre-fader sends");
    export_tracks_to_wav(&p, &wet, cfg, ExportOptions::default(), &[ret])
        .expect("muted feeder is not necessary for a return stem");
    let direct = dir.path().join("direct.wav");
    p.track_mut(vca).unwrap().muted = false;
    p.track_mut(t).unwrap().muted = true;
    export_project_to_wav(&p, &direct, cfg).unwrap();
    assert_eq!(std::fs::read(&mix).unwrap(), std::fs::read(direct).unwrap());
    p.track_mut(t).unwrap().muted = false;
    let rejected = dir.path().join("rejected.wav");
    assert!(matches!(
        export_project_to_wav(&p, &rejected, cfg),
        Err(ExportError::MissingMedia(_))
    ));
    assert!(!rejected.exists());
    // A VCA set to zero is NOT a mute: pre-fader sends remain audible.
    p.track_mut(vca).unwrap().volume = 0.;
    assert!(matches!(
        export_project_to_wav(&p, &rejected, cfg),
        Err(ExportError::MissingMedia(_))
    ));
}

#[test]
fn missing_media_requires_explicit_silence_permission() {
    let source = temp_wav_path("missing_source");
    let destination = temp_wav_path("missing_media_choice");
    let mut project = Project::demo_4bar();
    let track = &mut project.tracks[0];
    track.clips.clear();
    project
        .add_audio_clip(
            project.tracks[0].id,
            "Missing",
            source.to_string_lossy(),
            0,
            960,
        )
        .unwrap();
    let config = ExportConfig {
        sample_rate: 8_000,
        range: ExportRange::FullSong,
        tail_secs: 0.0,
        dither: true,
        normalize_target_lufs: None,
        normalize_peak_ceiling_db: None,
        ..ExportConfig::default()
    };

    assert!(matches!(
        export_project_to_wav(&project, &destination, config),
        Err(ExportError::MissingMedia(_))
    ));
    assert!(!destination.exists());
    let summary = export_project_to_wav_with_options(
        &project,
        &destination,
        config,
        ExportOptions {
            allow_missing_media: true,
            ..ExportOptions::default()
        },
    )
    .unwrap();
    assert_eq!(summary.peak_amplitude, 0.0);
    assert!(matches!(
        export_project_to_wav(&project, &destination, config),
        Err(ExportError::DestinationExists)
    ));
    std::fs::remove_file(destination).unwrap();
}

#[test]
fn export_range_across_tempo_changes_matches_the_full_mix() {
    let full = temp_wav_path("held_note_full");
    let range = temp_wav_path("held_note_range");
    let mut project = Project::demo_4bar();
    project.tempo_points = vec![
        TempoPoint {
            tick: 1_920,
            bpm: 60.0,
        },
        TempoPoint {
            tick: 5_760,
            bpm: 120.0,
        },
    ];
    project.transport.loop_region.start_tick = 3840;
    project.transport.loop_region.end_tick = 7680;
    let track = &mut project.tracks[0];
    track.clips[0].notes.clear();
    let track_id = track.id;
    let clip_id = track.clips[0].id;
    project
        .add_note(track_id, clip_id, 60, 100, 0, 8000)
        .unwrap();
    let mut configuration = ExportConfig {
        sample_rate: 8_000,
        format: WavFormat::Float32,
        tail_secs: 0.0,
        dither: true,
        normalize_target_lufs: None,
        normalize_peak_ceiling_db: None,
        auto_plugin_tail: false,
        range: ExportRange::FullSong,
        container: None,
    };
    export_project_to_wav(&project, &full, configuration).unwrap();
    configuration.range = ExportRange::LoopRegion;
    let summary = export_project_to_wav(&project, &range, configuration).unwrap();
    // The range starts 3 seconds into the song and runs for 3 more seconds.
    let start = 24_000 * 2;
    assert_eq!(summary.frames_written, 24_000);
    let count = summary.frames_written as usize * 2;
    let mut full_reader = hound::WavReader::open(&full).unwrap();
    let expected: Vec<_> = full_reader
        .samples::<f32>()
        .skip(start)
        .take(count)
        .map(Result::unwrap)
        .collect();
    let actual: Vec<_> = hound::WavReader::open(&range)
        .unwrap()
        .into_samples::<f32>()
        .map(Result::unwrap)
        .collect();
    assert!(summary.peak_amplitude > 0.01);
    assert_eq!(actual, expected);
    drop(full_reader);
    std::fs::remove_file(full).unwrap();
    std::fs::remove_file(range).unwrap();
}

#[test]
fn export_reports_unavailable_active_clap_before_opening_destination() {
    let mut project = Project::demo_4bar();
    let missing_plugin = temp_wav_path("missing_plugin").with_extension("clap");
    let track = &mut project.tracks[0];
    let track_id = track.id;
    track.clap_instrument = Some(daw_core::ClapPluginConfig {
        bundle_path: missing_plugin.to_string_lossy().into_owned(),
        plugin_id: "org.overdaw.test.missing".to_owned(),
        ..Default::default()
    });
    let destination = temp_wav_path("active_plugin_error");
    let config = ExportConfig {
        sample_rate: 8_000,
        tail_secs: 0.0,
        dither: true,
        normalize_target_lufs: None,
        normalize_peak_ceiling_db: None,
        ..Default::default()
    };

    assert!(matches!(
        export_project_to_wav(&project, &destination, config),
        Err(ExportError::Clap { track_id: id, source: ClapHostError::EntryLoad(_), .. })
            if id == track_id
    ));
    assert!(!destination.exists());

    project.tracks[0].clap_instrument.as_mut().unwrap().bypassed = true;
    let result = export_project_to_wav(&project, &destination, config).unwrap();
    std::fs::remove_file(destination).unwrap();
    assert!(result.peak_amplitude > 0.0);
}

#[test]
fn export_renders_builtin_instruments_and_effects() {
    let mut project = Project::demo_4bar();
    for track in &mut project.tracks {
        track.clap_instrument = Some(daw_core::ClapPluginConfig {
            bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
            plugin_id: "org.overdaw.fm-keys".to_owned(),
            plugin_name: "OverDAW FM Keys".to_owned(),
            ..Default::default()
        });
        track.clap_effects = vec![
            daw_core::ClapPluginConfig {
                bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
                plugin_id: "org.overdaw.compressor".to_owned(),
                ..Default::default()
            },
            daw_core::ClapPluginConfig {
                bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
                plugin_id: "org.overdaw.chorus".to_owned(),
                ..Default::default()
            },
        ];
    }
    let destination = temp_wav_path("builtin_plugins");
    let config = ExportConfig {
        sample_rate: 8_000,
        tail_secs: 0.5,
        dither: true,
        normalize_target_lufs: None,
        normalize_peak_ceiling_db: None,
        ..Default::default()
    };
    let summary = export_project_to_wav(&project, &destination, config).unwrap();
    std::fs::remove_file(destination).unwrap();
    assert!(summary.peak_amplitude > 0.01, "built-ins rendered silence");
}

#[test]
fn plugin_parameter_automation_drives_builtin_effects_in_export() {
    let render = |automate: bool| {
        let mut project = Project::demo_4bar();
        let track = &mut project.tracks[0];
        track.clap_effects = vec![daw_core::ClapPluginConfig {
            bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
            plugin_id: "org.overdaw.compressor".to_owned(),
            ..Default::default()
        }];
        if automate {
            // Makeup (0..24 dB) held at its maximum.
            let mut lane = daw_core::AutomationLane {
                enabled: true,
                points: Vec::new(),
            };
            lane.insert_point(0, 1.0);
            track.param_automation.push(daw_core::ParamLane {
                plugin_uid: 0,
                slot: 1,
                param_id: 5,
                name: "Makeup".to_owned(),
                min: 0.0,
                max: 24.0,
                stepped: false,
                lane,
            });
        }
        let destination = temp_wav_path(if automate {
            "param_auto_on"
        } else {
            "param_auto_off"
        });
        let config = ExportConfig {
            sample_rate: 8_000,
            tail_secs: 0.0,
            dither: true,
            normalize_target_lufs: None,
            normalize_peak_ceiling_db: None,
            ..Default::default()
        };
        let summary = export_project_to_wav(&project, &destination, config).unwrap();
        std::fs::remove_file(destination).unwrap();
        summary.peak_amplitude
    };
    let (plain, boosted) = (render(false), render(true));
    assert!(plain > 0.001, "rendered silence");
    assert!(
        boosted > plain * 2.0,
        "automated makeup gain is applied ({plain} -> {boosted})"
    );
}

#[test]
fn export_project_to_wav_writes_valid_pcm16_and_float32_files() {
    let mut project = Project::demo_4bar();
    // Keep test fast with a 1-bar loop export.
    project.transport.loop_region =
        daw_core::LoopRegion::bars(0, 1, TimeSignature::FOUR_FOUR, true);

    // 1. 16-bit PCM export.
    let pcm_path = temp_wav_path("pcm16");
    let pcm_cfg = ExportConfig {
        sample_rate: 44_100,
        format: WavFormat::Pcm16,
        range: ExportRange::LoopRegion,
        tail_secs: 0.25,
        dither: true,
        normalize_target_lufs: None,
        normalize_peak_ceiling_db: None,
        container: None,
        auto_plugin_tail: false,
    };
    let pcm_summary =
        export_project_to_wav(&project, &pcm_path, pcm_cfg).expect("PCM16 export failed");
    // 1 bar at 120 BPM @ 44.1 kHz = 88,200 frames + 0.25 s (11,025 frames) = 99,225 frames.
    assert_eq!(pcm_summary.frames_written, 88_200 + 11_025);
    assert!(pcm_summary.peak_amplitude > 0.05);

    {
        let mut reader = hound::WavReader::open(&pcm_path).expect("open PCM16 WAV");
        let spec = reader.spec();
        assert_eq!(spec.channels, 2);
        assert_eq!(spec.sample_rate, 44_100);
        assert_eq!(spec.bits_per_sample, 16);
        assert_eq!(spec.sample_format, hound::SampleFormat::Int);
        let samples: Vec<i16> = reader.samples::<i16>().map(|s| s.unwrap()).collect();
        assert_eq!(samples.len() as u64, pcm_summary.frames_written * 2);
        assert!(samples.iter().any(|&s| s.abs() > 500));
    }
    let _ = std::fs::remove_file(&pcm_path);

    // 2. 32-bit Float export (FullSong = 4 bars at 48 kHz + 0.5 s tail).
    let f32_path = temp_wav_path("float32");
    let f32_cfg = ExportConfig {
        sample_rate: 48_000,
        format: WavFormat::Float32,
        range: ExportRange::FullSong,
        tail_secs: 0.5,
        dither: true,
        normalize_target_lufs: None,
        normalize_peak_ceiling_db: None,
        container: None,
        auto_plugin_tail: false,
    };
    let f32_summary =
        export_project_to_wav(&project, &f32_path, f32_cfg).expect("Float32 export failed");
    assert!(!f32_summary.latency_capped, "normal project is not capped");
    assert_eq!(f32_summary.frames_written, 384_000 + 24_000);
    assert!(f32_summary.peak_amplitude > 0.05);

    {
        let mut reader = hound::WavReader::open(&f32_path).expect("open Float32 WAV");
        let spec = reader.spec();
        assert_eq!(spec.channels, 2);
        assert_eq!(spec.sample_rate, 48_000);
        assert_eq!(spec.bits_per_sample, 32);
        assert_eq!(spec.sample_format, hound::SampleFormat::Float);
        let samples: Vec<f32> = reader.samples::<f32>().map(|s| s.unwrap()).collect();
        assert_eq!(samples.len() as u64, f32_summary.frames_written * 2);
        assert!(samples.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        assert!(samples.iter().any(|&s| s.abs() > 0.05));
    }
    let _ = std::fs::remove_file(&f32_path);
}

#[test]
fn export_project_to_wav_renders_project_containing_only_audio_clip() {
    let src_path = temp_wav_path("source_tone");
    let export_path = temp_wav_path("audio_clip_bounce");
    {
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 44_100,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&src_path, spec).unwrap();
        for i in 0..44_100_usize {
            let s = ((i as f32) * 440.0 * core::f32::consts::TAU / 44_100.0).sin() * 0.6;
            let sample = (s * f32::from(i16::MAX)).round() as i16;
            writer.write_sample(sample).unwrap();
            writer.write_sample(sample).unwrap();
        }
        writer.finalize().unwrap();
    }

    let mut project = Project::demo_4bar();
    project.tracks[0].clips.clear(); // No MIDI notes at all!
    let t1 = project.tracks[0].id;
    project
        .add_audio_clip(
            t1,
            "Tone",
            src_path.to_string_lossy().into_owned(),
            0,
            1_920,
        )
        .unwrap();

    let cfg = ExportConfig {
        sample_rate: 48_000,
        format: WavFormat::Float32,
        range: ExportRange::FullSong,
        tail_secs: 0.1,
        dither: true,
        normalize_target_lufs: None,
        normalize_peak_ceiling_db: None,
        container: None,
        auto_plugin_tail: false,
    };
    let summary = export_project_to_wav(&project, &export_path, cfg).unwrap();
    // 1,920 ticks (2 beats @ 120 BPM) = 1.0 s (48,000) + 0.1 s tail (4,800) = 52,800 frames.
    assert_eq!(summary.frames_written, 48_000 + 4_800);
    assert!(summary.peak_amplitude > 0.1);

    let mut reader = hound::WavReader::open(&export_path).unwrap();
    let samples: Vec<f32> = reader.samples::<f32>().map(|s| s.unwrap()).collect();
    assert_eq!(samples.len() as u64, summary.frames_written * 2);
    assert!(samples.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
    assert!(samples.iter().any(|&s| s.abs() > 0.1));

    let _ = std::fs::remove_file(&src_path);
    let _ = std::fs::remove_file(&export_path);
}

#[test]
fn default_export_renders_full_nine_bar_song_when_loop_is_off() {
    let mut project = Project::demo_4bar();
    let t1 = project.tracks[0].id;
    let bar = project.transport.time_signature.ticks_per_bar();
    project.transport.loop_region.enabled = false;
    project.transport.loop_region.start_tick = 0;
    project.transport.loop_region.end_tick = 4 * bar;
    let outro = project.add_clip(t1, "Outro", 8 * bar, bar).unwrap();
    project.add_note(t1, outro, 67, 110, 0, bar / 2).unwrap();

    let cfg = ExportConfig::default();
    assert_eq!(cfg.range, ExportRange::FullSong);
    assert_eq!(cfg.range.bounds(&project), (0, 9 * bar));

    let export_path = std::env::temp_dir().join("overdaw_test_9bar_default_export.wav");
    let summary = export_project_to_wav(
        &project,
        &export_path,
        ExportConfig {
            tail_secs: 0.25,
            dither: true,
            normalize_target_lufs: None,
            normalize_peak_ceiling_db: None,
            ..cfg
        },
    )
    .unwrap();
    // 9 bars @ 120 BPM (2.0 s per bar) = 18.0 s + 0.25 s tail = 18.25 s.
    let expected_frames = (18.25 * f64::from(cfg.sample_rate)).round() as u64;
    assert_eq!(summary.frames_written, expected_frames);
    let _ = std::fs::remove_file(&export_path);
}

#[test]
fn master_limiter_bounds_full_mix_peak_and_stems_bypass_it() {
    let mut project = Project::demo_4bar();
    project.master_effects = vec![daw_core::ClapPluginConfig {
        bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
        plugin_id: "org.overdaw.limiter".to_owned(),
        plugin_name: "OverDAW Limiter".to_owned(),
        ..Default::default()
    }];
    let config = ExportConfig {
        sample_rate: 48_000,
        tail_secs: 0.0,
        dither: true,
        normalize_target_lufs: None,
        normalize_peak_ceiling_db: None,
        ..ExportConfig::default()
    };
    let path = temp_wav_path("master_limiter");
    let summary = export_project_to_wav_with_options(
        &project,
        &path,
        config,
        ExportOptions {
            overwrite: true,
            ..ExportOptions::default()
        },
    )
    .unwrap();
    // 4 bars at 120 BPM = 8 s at 48 kHz; the lookahead is compensated
    // exactly, so the frame count is unaffected by the master insert.
    assert_eq!(summary.frames_written, 384_000);
    assert!(
        summary.peak_amplitude <= 10.0_f32.powf(-0.3 / 20.0) + 1e-4,
        "peak {} past the limiter ceiling",
        summary.peak_amplitude
    );
    let _ = std::fs::remove_file(&path);

    // Stem/track renders bypass the master bus entirely and still succeed.
    let stem_path = temp_wav_path("master_limiter_stem");
    let track_id = project.tracks[0].id;
    let stem = export_tracks_to_wav(
        &project,
        &stem_path,
        config,
        ExportOptions {
            overwrite: true,
            ..ExportOptions::default()
        },
        &[track_id],
    )
    .unwrap();
    assert_eq!(stem.frames_written, 384_000);
    let _ = std::fs::remove_file(&stem_path);
}

fn check_hardware_direct_export(pair: u8) {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    assert!(project.set_hardware_output(track, Some(pair)));
    project.transport.loop_region =
        daw_core::LoopRegion::bars(0, 1, project.transport.time_signature, true);
    let config = ExportConfig {
        sample_rate: 48_000,
        format: WavFormat::Float32,
        range: ExportRange::LoopRegion,
        tail_secs: 0.0,
        dither: false,
        normalize_target_lufs: None,
        normalize_peak_ceiling_db: None,
        container: None,
        auto_plugin_tail: false,
    };
    let options = ExportOptions {
        overwrite: true,
        ..ExportOptions::default()
    };
    let main_path = temp_wav_path("hardware_main");
    let main = export_project_to_wav_with_options(&project, &main_path, config, options).unwrap();
    assert!(
        main.peak_amplitude < 1e-4,
        "main stereo export must not fold hardware-direct pairs into Master: {}",
        main.peak_amplitude
    );
    let _ = std::fs::remove_file(&main_path);

    let track_path = temp_wav_path("hardware_track");
    let stem = export_tracks_to_wav(&project, &track_path, config, options, &[track]).unwrap();
    assert!(
        stem.peak_amplitude > 0.01,
        "track render must tap the hardware-direct track: {}",
        stem.peak_amplitude
    );
    let _ = std::fs::remove_file(&track_path);

    // The monitor track remains a valid source for its return. Keep the
    // send but ensure the chosen hardware pair cannot add a second dry copy.
    let ret = project.add_return_track("Reflection").unwrap();
    assert!(project.set_send_level(track, ret, 0.5));
    let wet_path = temp_wav_path("hardware_return");
    let wet = export_project_to_wav_with_options(&project, &wet_path, config, options).unwrap();
    assert!(wet.peak_amplitude > 0.001);
    if pair != 1 {
        assert!(project.set_hardware_output(track, Some(1)));
    }
    let control_path = temp_wav_path("hardware_return_control");
    export_project_to_wav_with_options(&project, &control_path, config, options).unwrap();
    let samples = |path: &Path| {
        hound::WavReader::open(path)
            .unwrap()
            .samples::<f32>()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    assert_eq!(samples(&wet_path), samples(&control_path));
    let _ = std::fs::remove_file(&wet_path);
    let _ = std::fs::remove_file(&control_path);
}

#[test]
fn hardware_direct_tracks_are_excluded_from_main_mix_but_render_as_tracks() {
    check_hardware_direct_export(1);
}

#[test]
fn first_hardware_pair_is_monitor_only_in_master_export() {
    check_hardware_direct_export(0);
}

#[test]
fn stem_loop_renders_each_track_to_its_own_file() {
    let mut project = Project::demo_4bar();
    let lead = project.tracks[0].id;
    let bass = project.add_track("Bass").unwrap();
    let bar = project.transport.time_signature.ticks_per_bar();
    let clip = project.add_clip(bass, "Bass", 0, bar).unwrap();
    project.add_note(bass, clip, 36, 110, 0, bar / 2).unwrap();
    let config = ExportConfig {
        sample_rate: 48_000,
        tail_secs: 0.0,
        dither: true,
        normalize_target_lufs: None,
        normalize_peak_ceiling_db: None,
        ..ExportConfig::default()
    };
    let mut decoded = Vec::new();
    for (index, track_id) in [lead, bass].into_iter().enumerate() {
        let path = temp_wav_path(&format!("stem_{index}"));
        let summary = export_tracks_to_wav(
            &project,
            &path,
            config,
            ExportOptions {
                overwrite: true,
                ..ExportOptions::default()
            },
            &[track_id],
        )
        .unwrap();
        assert!(summary.frames_written > 0);
        let audio = crate::decode_audio_file(&path).unwrap();
        assert!(
            audio.peaks.iter().any(|(l, r)| *l > 0.01 || *r > 0.01),
            "stem {index} silent"
        );
        decoded.push(audio.left_slice().to_vec());
        let _ = std::fs::remove_file(&path);
    }
    assert_ne!(decoded[0], decoded[1], "stems carry independent content");
}

#[test]
fn pcm24_export_has_valid_header_and_samples() {
    let mut project = Project::demo_4bar();
    project.transport.loop_region =
        daw_core::LoopRegion::bars(0, 1, TimeSignature::FOUR_FOUR, true);
    let path = temp_wav_path("pcm24");
    let cfg = ExportConfig {
        format: WavFormat::Pcm24,
        range: ExportRange::LoopRegion,
        tail_secs: 0.0,
        ..ExportConfig::default()
    };
    let summary = export_project_to_wav(&project, &path, cfg).unwrap();
    assert!(summary.peak_amplitude > 0.05);
    let mut reader = hound::WavReader::open(&path).unwrap();
    let spec = reader.spec();
    assert_eq!(spec.bits_per_sample, 24);
    assert_eq!(spec.sample_format, hound::SampleFormat::Int);
    let samples: Vec<i32> = reader.samples::<i32>().map(|s| s.unwrap()).collect();
    assert_eq!(samples.len() as u64, summary.frames_written * 2);
    assert!(samples.iter().any(|&s| s.abs() > 100_000));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn tpdf_dither_lifts_silence_above_the_quantization_floor() {
    // Undithered silence stays exactly zero.
    assert!(
        (0..1_000).all(|_| quantize_pcm16(0.0, 1.0, None) == 0),
        "undithered silence must stay at zero"
    );
    // TPDF-dithered silence produces ±1 LSB noise.
    let mut dither = TpdfDither::default();
    let noisy = (0..10_000)
        .filter(|_| quantize_pcm16(0.0, 1.0, Some(&mut dither)) != 0)
        .count();
    assert!(noisy > 500, "expected dither noise, got {noisy}/10000");
    // 24-bit quantization scales cleanly.
    assert_eq!(quantize_pcm24(0.5, 1.0), 4_194_304);
    assert_eq!(quantize_pcm24(-1.0, 1.0), -8_388_607);
}

#[test]
fn normalization_gain_caps_lufs_gain_at_peak_ceiling() {
    // Regression test (audit #17 / test #2): with both targets set,
    // the peak ceiling caps the LUFS gain instead of replacing it.
    let mut samples = Vec::new();
    for i in 0..48_000_usize {
        let s = 0.05 * (2.0 * std::f32::consts::PI * 1_000.0 * i as f32 / 48_000.0).sin();
        samples.push(s);
        samples.push(s);
    }
    let mut meter = crate::loudness::LoudnessMeter::new(48_000);
    for pair in samples.as_chunks::<2>().0 {
        meter.push_frame(pair[0], pair[1]);
    }
    let integrated = meter.integrated_lufs();
    let config = ExportConfig {
        normalize_target_lufs: Some(-14.0),
        normalize_peak_ceiling_db: Some(-1.0),
        ..ExportConfig::default()
    };
    let gain = normalization_gain(&samples, 48_000, config);
    let expected = 10f32.powf((-14.0 - integrated) / 20.0);
    let ceiling_only = 10f32.powf(-1.0 / 20.0) / 0.05;
    assert!(
        (gain / expected - 1.0).abs() < 0.2,
        "LUFS gain must be preserved: {gain} vs expected {expected}"
    );
    assert!(
        gain < ceiling_only * 0.9,
        "gain must not be overwritten to the ceiling: {gain} vs ceiling-only {ceiling_only}"
    );
}

#[test]
fn normalization_peak_ceiling_only_boosts_quiet_render_to_ceiling() {
    // Peak-ceiling-only mode sets the gain outright: a 0.1-peak render
    // with a -1 dB ceiling boosts to exactly -1 dBFS.
    let samples = vec![0.1_f32; 960];
    let config = ExportConfig {
        normalize_target_lufs: None,
        normalize_peak_ceiling_db: Some(-1.0),
        ..ExportConfig::default()
    };
    let gain = normalization_gain(&samples, 48_000, config);
    let expected_peak = 10f32.powf(-1.0 / 20.0);
    assert!(
        (0.1 * gain - expected_peak).abs() < 1e-4,
        "peak-normalized to {expected_peak}, got gain {gain}"
    );
}

#[test]
fn soloed_group_export_includes_member_audio_and_clap() {
    let source_path = temp_wav_path("group_member_media");
    let out_path = temp_wav_path("group_solo_export");
    crate::audio_input::write_recording_wav(&source_path, 8_000, &[0.2; 8_000]).unwrap();
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.tracks[0].clips.clear();
    project
        .add_audio_clip(track, "Take", source_path.to_string_lossy(), 0, 960)
        .unwrap();
    project.tracks[0]
        .clap_effects
        .push(daw_core::ClapPluginConfig {
            bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
            plugin_id: "org.overdaw.compressor".to_owned(),
            ..Default::default()
        });
    let group = project.add_group_track("Bus").unwrap();
    assert!(project.set_output_bus(track, Some(group)));
    project.track_mut(group).unwrap().solo = true;
    project.transport.loop_region =
        daw_core::LoopRegion::bars(0, 1, TimeSignature::FOUR_FOUR, true);
    let config = ExportConfig {
        sample_rate: 8_000,
        format: WavFormat::Float32,
        range: ExportRange::LoopRegion,
        tail_secs: 0.0,
        ..ExportConfig::default()
    };
    let summary = export_project_to_wav(&project, &out_path, config).unwrap();
    assert!(
        summary.peak_amplitude > 0.01,
        "soloed group member (audio + CLAP) must render, peak {}",
        summary.peak_amplitude
    );
    let _ = std::fs::remove_file(&source_path);
    let _ = std::fs::remove_file(&out_path);
}

#[test]
fn return_stem_export_is_wet_only_and_audible() {
    let source_path = temp_wav_path("return_feed_media");
    let wet_path = temp_wav_path("return_stem");
    let dry_path = temp_wav_path("feeder_stem");
    crate::audio_input::write_recording_wav(&source_path, 8_000, &[0.2; 8_000]).unwrap();
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.tracks[0].clips.clear();
    project.tracks[0].volume = 1.0;
    project
        .add_audio_clip(track, "Take", source_path.to_string_lossy(), 0, 960)
        .unwrap();
    let ret = project.add_return_track("Return").unwrap();
    assert!(project.set_send_level(track, ret, 0.5));
    let config = ExportConfig {
        sample_rate: 8_000,
        format: WavFormat::Float32,
        range: ExportRange::FullSong,
        tail_secs: 0.0,
        ..ExportConfig::default()
    };
    let options = ExportOptions {
        project_path: None,
        overwrite: true,
        allow_missing_media: true,
        progress_done: None,
        progress_total: None,
        progress_rendered: None,
        cancel: None,
        metadata: None,
    };
    let wet = export_tracks_to_wav(&project, &wet_path, config, options, &[ret]).unwrap();
    let dry = export_tracks_to_wav(&project, &dry_path, config, options, &[track]).unwrap();
    assert!(wet.frames_written > 0);
    assert!(
        wet.peak_amplitude > 0.005,
        "return stem must be audible, peak {}",
        wet.peak_amplitude
    );
    assert!(
        wet.peak_amplitude < dry.peak_amplitude * 0.9,
        "return stem is wet-only (dry muted): wet {} dry {}",
        wet.peak_amplitude,
        dry.peak_amplitude
    );
    for path in [source_path, wet_path, dry_path] {
        let _ = std::fs::remove_file(&path);
    }
}

#[test]
fn return_stem_covers_zero_fader_pre_fader_and_group_feeders() {
    let source_path = temp_wav_path("return_feed_media2");
    crate::audio_input::write_recording_wav(&source_path, 8_000, &[0.2; 8_000]).unwrap();
    let config = ExportConfig {
        sample_rate: 8_000,
        format: WavFormat::Float32,
        range: ExportRange::FullSong,
        tail_secs: 0.0,
        ..ExportConfig::default()
    };
    let options = || ExportOptions {
        project_path: None,
        overwrite: true,
        allow_missing_media: true,
        progress_done: None,
        progress_total: None,
        progress_rendered: None,
        cancel: None,
        metadata: None,
    };
    let base_project = |configure: &dyn Fn(&mut Project, u64, u64)| {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips.clear();
        project.tracks[0].volume = 1.0;
        project
            .add_audio_clip(track, "Take", source_path.to_string_lossy(), 0, 960)
            .unwrap();
        let ret = project.add_return_track("Return").unwrap();
        configure(&mut project, track, ret);
        (project, ret)
    };

    // (a) Zero-fader track with a pre-fader send: still audible wet.
    let (project, ret) = base_project(&|project, track, ret| {
        project.track_mut(track).unwrap().volume = 0.0;
        assert!(project.set_send_level(track, ret, 1.0));
        assert!(project.set_send_pre_fader(track, ret, true));
    });
    let wet_path = temp_wav_path("return_stem_prefader");
    let wet = export_tracks_to_wav(&project, &wet_path, config, options(), &[ret]).unwrap();
    assert!(
        wet.peak_amplitude > 0.005,
        "zero-fader pre-fader feeder must be audible, peak {}",
        wet.peak_amplitude
    );
    let _ = std::fs::remove_file(&wet_path);

    // (d)+(e) Frozen-group-style feeder: the return is fed by a group
    // bus whose member carries the audio. The member must be retained
    // with the group so the wet stem renders its audio.
    let (project, ret) = base_project(&|project, track, ret| {
        let group = project.add_group_track("Bus").unwrap();
        assert!(project.set_output_bus(track, Some(group)));
        assert!(project.set_send_level(group, ret, 0.8));
    });
    let wet_path = temp_wav_path("return_stem_group");
    let wet = export_tracks_to_wav(&project, &wet_path, config, options(), &[ret]).unwrap();
    assert!(
        wet.peak_amplitude > 0.005,
        "group-feeder return stem must retain members and render wet, peak {}",
        wet.peak_amplitude
    );
    let _ = std::fs::remove_file(&wet_path);
    let _ = std::fs::remove_file(&source_path);
}

#[test]
fn return_stem_pulls_feeders_of_nested_returns_and_groups() {
    let source_path = temp_wav_path("nested_return_feed");
    crate::audio_input::write_recording_wav(&source_path, 8_000, &[0.2; 8_000]).unwrap();
    let config = ExportConfig {
        sample_rate: 8_000,
        format: WavFormat::Float32,
        range: ExportRange::FullSong,
        tail_secs: 0.0,
        ..ExportConfig::default()
    };
    let options = ExportOptions {
        overwrite: true,
        allow_missing_media: true,
        ..ExportOptions::default()
    };
    let base_project = || {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips.clear();
        project.tracks[0].volume = 1.0;
        project
            .add_audio_clip(track, "Take", source_path.to_string_lossy(), 0, 960)
            .unwrap();
        (project, track)
    };

    // Track -> Return -> Return: the outer return stem must include the
    // feeder even though it sends to the inner return, not the tapped one.
    let (mut project, track) = base_project();
    let inner = project.add_return_track("Inner").unwrap();
    let outer = project.add_return_track("Outer").unwrap();
    assert!(project.set_send_level(track, inner, 1.0));
    assert!(project.set_output_bus(inner, Some(outer)));
    let path = temp_wav_path("nested_return_stem");
    let summary = export_tracks_to_wav(&project, &path, config, options, &[outer]).unwrap();
    assert!(
        summary.peak_amplitude > 0.005,
        "nested return stem is silent: {}",
        summary.peak_amplitude
    );
    let _ = std::fs::remove_file(&path);

    // Track -> Return -> Group: a group stem includes the return and its
    // feeder, so the return's audio reaches the group.
    let (mut project, track) = base_project();
    let group = project.add_group_track("Bus").unwrap();
    let ret = project.add_return_track("Return").unwrap();
    assert!(project.set_send_level(track, ret, 1.0));
    assert!(project.set_output_bus(ret, Some(group)));
    let path = temp_wav_path("return_into_group_stem");
    let summary = export_tracks_to_wav(&project, &path, config, options, &[group]).unwrap();
    assert!(
        summary.peak_amplitude > 0.005,
        "return-fed group stem is silent: {}",
        summary.peak_amplitude
    );
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&source_path);
}

#[test]
fn return_stem_keeps_muted_feeders_silent() {
    let source_path = temp_wav_path("muted_feeder_media");
    crate::audio_input::write_recording_wav(&source_path, 8_000, &[0.2; 8_000]).unwrap();
    let config = ExportConfig {
        sample_rate: 8_000,
        format: WavFormat::Float32,
        range: ExportRange::FullSong,
        tail_secs: 0.0,
        ..ExportConfig::default()
    };
    let options = ExportOptions {
        overwrite: true,
        allow_missing_media: true,
        ..ExportOptions::default()
    };
    let base_project = || {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips.clear();
        project.tracks[0].volume = 1.0;
        project.tracks[0].muted = true;
        project
            .add_audio_clip(track, "Take", source_path.to_string_lossy(), 0, 960)
            .unwrap();
        (project, track)
    };
    let render = |project: &Project, tap: u64, tag: &str| {
        let path = temp_wav_path(tag);
        let summary = export_tracks_to_wav(project, &path, config, options, &[tap]).unwrap();
        let _ = std::fs::remove_file(&path);
        summary
    };

    // Direct feeder.
    let (mut project, track) = base_project();
    let ret = project.add_return_track("Return").unwrap();
    assert!(project.set_send_level(track, ret, 1.0));
    let summary = render(&project, ret, "muted_feeder_return_stem");
    assert!(
        summary.peak_amplitude < 1e-5,
        "a muted feeder must stay silent in a return stem: {}",
        summary.peak_amplitude
    );

    // Feeder of a nested return pulled in by the tapped outer return.
    let (mut project, track) = base_project();
    let inner = project.add_return_track("Inner").unwrap();
    let outer = project.add_return_track("Outer").unwrap();
    assert!(project.set_send_level(track, inner, 1.0));
    assert!(project.set_output_bus(inner, Some(outer)));
    let summary = render(&project, outer, "muted_nested_feeder_stem");
    assert!(
        summary.peak_amplitude < 1e-5,
        "a muted nested-return feeder must stay silent: {}",
        summary.peak_amplitude
    );

    // Zero static send with an enabled automation lane: the lane still
    // routes the track into the return, so its mute must be preserved.
    let (mut project, track) = base_project();
    let ret = project.add_return_track("Automated return").unwrap();
    let mut lane = daw_core::AutomationLane {
        enabled: true,
        ..Default::default()
    };
    lane.insert_point(0, 1.0);
    project
        .track_mut(track)
        .unwrap()
        .send_automation
        .push(daw_core::SendLane {
            return_id: ret,
            lane,
        });
    let summary = render(&project, ret, "muted_automated_feeder_stem");
    assert!(
        summary.peak_amplitude < 1e-5,
        "a muted automated feeder must stay silent: {}",
        summary.peak_amplitude
    );

    // Muted member of a group that feeds the return.
    let (mut project, track) = base_project();
    let group = project.add_group_track("Bus").unwrap();
    let ret = project.add_return_track("Return").unwrap();
    assert!(project.set_output_bus(track, Some(group)));
    assert!(project.set_send_level(group, ret, 1.0));
    let summary = render(&project, ret, "muted_group_member_stem");
    assert!(
        summary.peak_amplitude < 1e-5,
        "a muted group member must not bleed into a return stem: {}",
        summary.peak_amplitude
    );

    // Muted inner return feeding the tapped outer return.
    let (mut project, track) = base_project();
    project.track_mut(track).unwrap().muted = false;
    let inner = project.add_return_track("Inner").unwrap();
    let outer = project.add_return_track("Outer").unwrap();
    assert!(project.set_send_level(track, inner, 1.0));
    assert!(project.set_output_bus(inner, Some(outer)));
    project.track_mut(inner).unwrap().muted = true;
    let summary = render(&project, outer, "muted_inner_return_stem");
    assert!(
        summary.peak_amplitude < 1e-5,
        "a muted inner return must stay silent in the outer stem: {}",
        summary.peak_amplitude
    );

    // A muted feeder's missing media must not fail the stem: it is not
    // part of the render at all.
    let (mut project, track) = base_project();
    let ret = project.add_return_track("Return").unwrap();
    project.track_mut(track).unwrap().audio_clips[0].file_path = "missing/muted.wav".to_owned();
    assert!(project.set_send_level(track, ret, 1.0));
    let path = temp_wav_path("muted_missing_feeder_stem");
    let summary = export_tracks_to_wav(
        &project,
        &path,
        config,
        ExportOptions {
            overwrite: true,
            allow_missing_media: false,
            ..ExportOptions::default()
        },
        &[ret],
    )
    .expect("a muted feeder's missing media must not fail the stem");
    assert!(summary.peak_amplitude < 1e-5);
    let _ = std::fs::remove_file(&path);

    let _ = std::fs::remove_file(&source_path);
}

#[test]
fn bus_bound_stem_tap_is_aligned_with_latent_return() {
    let source_path = temp_wav_path("bus_tap_alignment_media");
    let mut interleaved = vec![0.0_f32; 16_000];
    interleaved[512] = 0.5;
    interleaved[513] = 0.5;
    crate::audio_input::write_recording_wav(&source_path, 8_000, &interleaved).unwrap();
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.tracks[0].clips.clear();
    project.tracks[0].volume = 1.0;
    project
        .add_audio_clip(track, "Take", source_path.to_string_lossy(), 0, 960)
        .unwrap();
    let group = project.add_group_track("Bus").unwrap();
    assert!(project.set_output_bus(track, Some(group)));
    let ret = project.add_return_track("Latent return").unwrap();
    project.track_mut(ret).unwrap().clap_effects = vec![daw_core::ClapPluginConfig {
        bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
        plugin_id: "org.overdaw.limiter".to_owned(),
        ..Default::default()
    }];
    let path = temp_wav_path("bus_tap_alignment_stem");
    let config = ExportConfig {
        sample_rate: 8_000,
        format: WavFormat::Float32,
        range: ExportRange::FullSong,
        tail_secs: 0.0,
        ..ExportConfig::default()
    };
    let summary = export_tracks_to_wav(
        &project,
        &path,
        config,
        ExportOptions {
            overwrite: true,
            allow_missing_media: true,
            ..ExportOptions::default()
        },
        &[track, ret],
    )
    .unwrap();
    assert!(summary.peak_amplitude > 0.05);
    let audio = crate::decode_audio_file(&path).unwrap();
    let first = audio
        .left_slice()
        .iter()
        .position(|sample| sample.abs() > 0.05)
        .expect("impulse missing from stem");
    assert_eq!(
        first, 256,
        "bus-bound stem tap was not aligned to the return stage"
    );
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&source_path);
}

#[test]
fn master_mono_stem_does_not_fold_the_first_block() {
    let source_path = temp_wav_path("mono_first_block_media");
    let interleaved: Vec<f32> = (0..8_000).flat_map(|_| [0.5_f32, 0.0]).collect();
    crate::audio_input::write_recording_wav(&source_path, 8_000, &interleaved).unwrap();
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.tracks[0].clips.clear();
    project.tracks[0].volume = 1.0;
    project.master_mono = true;
    project
        .add_audio_clip(track, "Take", source_path.to_string_lossy(), 0, 960)
        .unwrap();
    let path = temp_wav_path("mono_first_block_stem");
    let config = ExportConfig {
        sample_rate: 8_000,
        format: WavFormat::Float32,
        range: ExportRange::FullSong,
        tail_secs: 0.0,
        ..ExportConfig::default()
    };
    export_tracks_to_wav(
        &project,
        &path,
        config,
        ExportOptions {
            overwrite: true,
            allow_missing_media: true,
            ..ExportOptions::default()
        },
        &[track],
    )
    .unwrap();
    let audio = crate::decode_audio_file(&path).unwrap();
    assert!(
        audio.left_slice()[80].abs() > 0.05,
        "left channel is missing: {}",
        audio.left_slice()[80]
    );
    assert!(
        audio.right_slice()[80].abs() < 0.01,
        "master mono folded the first stem block: L {} R {}",
        audio.left_slice()[80],
        audio.right_slice()[80]
    );
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&source_path);
}

#[test]
fn master_mono_does_not_fold_track_stems() {
    let source_path = temp_wav_path("mono_stem_media");
    crate::audio_input::write_recording_wav(&source_path, 8_000, &[0.2; 8_000]).unwrap();
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.tracks[0].clips.clear();
    project.master_mono = true;
    project
        .add_audio_clip(track, "Take", source_path.to_string_lossy(), 0, 960)
        .unwrap();
    let out_path = temp_wav_path("mono_stem");
    let config = ExportConfig {
        sample_rate: 8_000,
        format: WavFormat::Float32,
        range: ExportRange::FullSong,
        tail_secs: 0.0,
        ..ExportConfig::default()
    };
    let options = ExportOptions {
        project_path: None,
        overwrite: true,
        allow_missing_media: true,
        progress_done: None,
        progress_total: None,
        progress_rendered: None,
        cancel: None,
        metadata: None,
    };
    export_tracks_to_wav(&project, &out_path, config, options, &[track]).unwrap();
    let audio = crate::decode_audio_file(&out_path).unwrap();
    let (mut l_peak, mut r_peak) = (0.0_f32, 0.0_f32);
    for (l, r) in audio.left_slice().iter().zip(audio.right_slice()) {
        l_peak = l_peak.max(l.abs());
        r_peak = r_peak.max(r.abs());
    }
    assert!(
        l_peak > 0.005 && r_peak > 0.005,
        "stem stays stereo under master mono (L {l_peak} R {r_peak})"
    );
    let _ = std::fs::remove_file(&out_path);
    let _ = std::fs::remove_file(&source_path);
}

#[test]
fn lufs_normalization_lands_within_half_lu_of_target() {
    let mut project = Project::demo_4bar();
    project.transport.loop_region =
        daw_core::LoopRegion::bars(0, 2, TimeSignature::FOUR_FOUR, true);
    let path = temp_wav_path("lufs14");
    let cfg = ExportConfig {
        format: WavFormat::Float32,
        range: ExportRange::LoopRegion,
        tail_secs: 0.0,
        normalize_target_lufs: Some(-14.0),
        ..ExportConfig::default()
    };
    let summary = export_project_to_wav(&project, &path, cfg).unwrap();
    assert!(summary.peak_amplitude <= 10.0_f32.powf(-0.3 / 20.0) + 1e-4);
    let audio = crate::decode_audio_file(&path).unwrap();
    let mut meter = crate::loudness::LoudnessMeter::new(audio.sample_rate);
    for (l, r) in audio.left_slice().iter().zip(audio.right_slice()) {
        meter.push_frame(*l, *r);
    }
    let integrated = meter.integrated_lufs();
    assert!(
        (integrated + 14.0).abs() <= 0.5,
        "normalized loudness {integrated} LUFS, want -14 ±0.5"
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn stem_export_without_consent_never_overwrites_sentinel() {
    // Regression test (audit test #6): stems commit noclobber unless
    // overwrite was confirmed; a sentinel file must survive untouched.
    let project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let path = temp_wav_path("stem_sentinel");
    std::fs::write(&path, b"keep me").unwrap();
    let err = export_tracks_to_wav(
        &project,
        &path,
        ExportConfig::default(),
        ExportOptions {
            overwrite: false,
            ..ExportOptions::default()
        },
        &[track],
    )
    .unwrap_err();
    assert!(
        matches!(err, ExportError::DestinationExists),
        "expected DestinationExists, got {err:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"keep me");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn export_refuses_inactive_take_as_destination() {
    // Regression test (audit test #6): alternate take files are
    // protected destinations just like the active clip file.
    let a = temp_wav_path("take_a");
    let b = temp_wav_path("take_b");
    std::fs::write(&a, b"a").unwrap();
    std::fs::write(&b, b"b").unwrap();
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let clip = project
        .add_audio_clip(track, "T", a.to_string_lossy(), 0, 960)
        .unwrap();
    let ac = project.audio_clip_mut(track, clip).unwrap();
    ac.takes = vec![
        daw_core::AudioTake {
            recording_gaps: Vec::new(),
            recording_errors: 0,
            name: "Take 1".to_owned(),
            file_path: a.to_string_lossy().into_owned(),
            offset_secs: 0.0,
        },
        daw_core::AudioTake {
            recording_gaps: Vec::new(),
            recording_errors: 0,
            name: "Take 2".to_owned(),
            file_path: b.to_string_lossy().into_owned(),
            offset_secs: 0.0,
        },
    ];
    let err = export_project_to_wav_with_options(
        &project,
        &b,
        ExportConfig::default(),
        ExportOptions {
            overwrite: true,
            ..ExportOptions::default()
        },
    )
    .unwrap_err();
    assert!(
        matches!(err, ExportError::ProtectedDestination),
        "expected ProtectedDestination, got {err:?}"
    );
    let _ = std::fs::remove_file(&a);
    let _ = std::fs::remove_file(&b);
}

#[test]
fn group_member_and_group_stems_are_audible() {
    // Regression test (audit P0-7 / test #4): a member stem renders
    // (group absent -> falls back to master) and a group stem renders
    // the member submix.
    let mut project = Project::demo_4bar();
    let member = project.tracks[0].id;
    let group = project.add_group_track("Bus").unwrap();
    assert!(project.set_output_bus(member, Some(group)));
    let options = ExportOptions {
        overwrite: true,
        ..ExportOptions::default()
    };

    let member_path = temp_wav_path("stem_member");
    let summary = export_tracks_to_wav(
        &project,
        &member_path,
        ExportConfig::default(),
        options,
        &[member],
    )
    .unwrap();
    assert!(
        summary.peak_amplitude > 0.01,
        "member stem silent: peak {}",
        summary.peak_amplitude
    );

    let group_path = temp_wav_path("stem_group");
    let summary = export_tracks_to_wav(
        &project,
        &group_path,
        ExportConfig::default(),
        options,
        &[group],
    )
    .unwrap();
    assert!(
        summary.peak_amplitude > 0.01,
        "group stem must be the member submix, peak {}",
        summary.peak_amplitude
    );
    let _ = std::fs::remove_file(&member_path);
    let _ = std::fs::remove_file(&group_path);
}

#[test]
fn offline_export_applies_sidechain_ducking() {
    // Regression test (audit P0-6.2 / test #4): export pushes
    // SetSidechain, so ducking survives offline rendering.
    let build = |with_sidechain: bool| {
        let mut project = Project::demo_4bar();
        let pad = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(pad, project.tracks[0].clips[0].id, 60, 127, 0, 15_360)
            .unwrap();
        project.track_mut(pad).unwrap().volume = 0.25;
        let kick = project.add_track("Kick").unwrap();
        let kclip = project.add_clip(kick, "K", 0, 15_360).unwrap();
        for tick in (0..15_360).step_by(960) {
            project.add_note(kick, kclip, 36, 127, tick, 480).unwrap();
        }
        project.track_mut(kick).unwrap().volume = 1.5;
        project.track_mut(kick).unwrap().patch.gain = 1.0;
        let group = project.add_group_track("Muted Bus").unwrap();
        assert!(project.set_output_bus(kick, Some(group)));
        project.track_mut(group).unwrap().volume = 0.0;
        project
            .track_mut(pad)
            .unwrap()
            .clap_effects
            .push(daw_core::ClapPluginConfig {
                bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
                plugin_id: "org.overdaw.compressor".to_owned(),
                plugin_name: "OverDAW Compressor".to_owned(),
                sidechain_track_id: with_sidechain.then_some(kick),
                ..daw_core::ClapPluginConfig::default()
            });
        project
    };
    let render = |project: &Project, tag: &str| {
        let path = temp_wav_path(tag);
        export_project_to_wav_with_options(
            project,
            &path,
            ExportConfig::default(),
            ExportOptions {
                overwrite: true,
                ..ExportOptions::default()
            },
        )
        .unwrap();
        let audio = crate::decode_audio_file(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        audio
    };
    let ducked = render(&build(true), "duck_sc");
    let plain = render(&build(false), "plain_sc");
    let rms = |audio: &daw_core::DecodedAudio| {
        let region = &audio.left_slice()[6_000..18_000];
        (region.iter().map(|s| f64::from(*s * *s)).sum::<f64>() / region.len() as f64).sqrt()
    };
    assert!(
        rms(&ducked) < rms(&plain) * 0.8,
        "exported sidechain ducking missing: {} vs {}",
        rms(&ducked),
        rms(&plain)
    );
}
#[test]
fn return_stem_does_not_leak_group_dry_mix() {
    // Track A lives in Group G (with Track B) and sends to Return R.
    // Exporting [R] must contain only A's wet send — the group's dry
    // mix (A+B) must not leak in via G being pulled into the render.
    let source_path = temp_wav_path("return_group_leak_media");
    crate::audio_input::write_recording_wav(&source_path, 8_000, &[0.2; 8_000]).unwrap();
    let config = ExportConfig {
        sample_rate: 8_000,
        format: WavFormat::Float32,
        range: ExportRange::FullSong,
        tail_secs: 0.0,
        ..ExportConfig::default()
    };
    let options = || ExportOptions {
        project_path: None,
        overwrite: true,
        allow_missing_media: true,
        progress_done: None,
        progress_total: None,
        progress_rendered: None,
        cancel: None,
        metadata: None,
    };
    let build = |with_group: bool| {
        let mut project = Project::demo_4bar();
        let track_a = project.tracks[0].id;
        project.tracks[0].clips.clear();
        project.tracks[0].volume = 1.0;
        project
            .add_audio_clip(track_a, "Take", source_path.to_string_lossy(), 0, 960)
            .unwrap();
        if with_group {
            let group = project.add_group_track("Bus").unwrap();
            assert!(project.set_output_bus(track_a, Some(group)));
            let track_b = project.add_track("B").unwrap();
            project
                .add_audio_clip(track_b, "Take B", source_path.to_string_lossy(), 0, 960)
                .unwrap();
            assert!(project.set_output_bus(track_b, Some(group)));
            project.track_mut(track_b).unwrap().volume = 1.0;
        }
        let ret = project.add_return_track("Return").unwrap();
        assert!(project.set_send_level(track_a, ret, 1.0));
        (project, ret)
    };
    let (grouped, ret) = build(true);
    let grouped_path = temp_wav_path("return_group_leak_grouped");
    let wet = export_tracks_to_wav(&grouped, &grouped_path, config, options(), &[ret]).unwrap();
    let grouped_audio = crate::decode_audio_file(&grouped_path).unwrap();
    let (isolated, ret) = build(false);
    let isolated_path = temp_wav_path("return_group_leak_isolated");
    let iso = export_tracks_to_wav(&isolated, &isolated_path, config, options(), &[ret]).unwrap();
    let isolated_audio = crate::decode_audio_file(&isolated_path).unwrap();
    assert!(
        wet.peak_amplitude > 0.005,
        "wet stem audible: {}",
        wet.peak_amplitude
    );
    assert_eq!(wet.frames_written, iso.frames_written);
    assert_eq!(
        grouped_audio.left_slice(),
        isolated_audio.left_slice(),
        "group dry mix leaked into the return stem (grouped peak {})",
        wet.peak_amplitude
    );
    assert_eq!(grouped_audio.right_slice(), isolated_audio.right_slice());
    for path in [source_path, grouped_path, isolated_path] {
        let _ = std::fs::remove_file(&path);
    }
}

#[test]
fn track_stem_export_retains_sidechain_source_dry_muted() {
    // Exporting [Pad] alone: the kick sidechain source must be retained
    // (dry-muted) so the compressor still ducks, while the kick itself
    // stays out of the exported WAV.
    let build = |with_sidechain: bool| {
        let mut project = Project::demo_4bar();
        let pad = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(pad, project.tracks[0].clips[0].id, 60, 127, 0, 15_360)
            .unwrap();
        project.track_mut(pad).unwrap().volume = 0.25;
        let kick = project.add_track("Kick").unwrap();
        let kclip = project.add_clip(kick, "K", 0, 15_360).unwrap();
        for tick in (0..15_360).step_by(960) {
            project.add_note(kick, kclip, 36, 127, tick, 480).unwrap();
        }
        project.track_mut(kick).unwrap().volume = 1.5;
        project.track_mut(kick).unwrap().patch.gain = 1.0;
        project
            .track_mut(pad)
            .unwrap()
            .clap_effects
            .push(daw_core::ClapPluginConfig {
                bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
                plugin_id: "org.overdaw.compressor".to_owned(),
                plugin_name: "OverDAW Compressor".to_owned(),
                sidechain_track_id: with_sidechain.then_some(kick),
                ..daw_core::ClapPluginConfig::default()
            });
        (project, pad)
    };
    let render = |project: &Project, pad: u64, tag: &str| {
        let path = temp_wav_path(tag);
        export_tracks_to_wav(
            project,
            &path,
            ExportConfig::default(),
            ExportOptions {
                overwrite: true,
                ..ExportOptions::default()
            },
            &[pad],
        )
        .unwrap();
        let audio = crate::decode_audio_file(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        audio
    };
    let (ducked_project, pad) = build(true);
    let ducked = render(&ducked_project, pad, "stem_sc_ducked");
    let (plain_project, pad) = build(false);
    let plain = render(&plain_project, pad, "stem_sc_plain");
    let rms = |audio: &daw_core::DecodedAudio| {
        let region = &audio.left_slice()[6_000..18_000];
        (region.iter().map(|s| f64::from(*s * *s)).sum::<f64>() / region.len() as f64).sqrt()
    };
    assert!(
        rms(&ducked) < rms(&plain) * 0.8,
        "stem export lost sidechain ducking: {} vs {}",
        rms(&ducked),
        rms(&plain)
    );
    // The kick (volume 1.5) must not itself appear: the ducked stem's
    // peak stays in the pad's range rather than the kick's.
    let peak = |audio: &daw_core::DecodedAudio| {
        audio
            .left_slice()
            .iter()
            .chain(audio.right_slice())
            .fold(0.0_f32, |peak, &s| peak.max(s.abs()))
    };
    assert!(
        peak(&ducked) < peak(&plain) * 1.5,
        "sidechain source leaked into stem: {} vs {}",
        peak(&ducked),
        peak(&plain)
    );
}
#[test]
fn flac_16_and_24_export_round_trip_through_the_decoder() {
    let project = Project::demo_4bar();
    let dir = tempfile::tempdir().unwrap();
    for (format, bits) in [
        (ExportFormat::Flac16, 16_u32),
        (ExportFormat::Flac24, 24_u32),
    ] {
        let path = dir
            .path()
            .join(format!("song-{bits}.{}", format.extension()));
        let config = ExportConfig {
            sample_rate: 48_000,
            container: Some(format),
            range: ExportRange::LoopRegion,
            tail_secs: 0.25,
            dither: true,
            ..ExportConfig::default()
        };
        let summary = export_project_to_audio(
            &project,
            &path,
            config,
            ExportOptions {
                overwrite: true,
                ..ExportOptions::default()
            },
        )
        .unwrap();
        assert!(summary.peak_amplitude > 0.01);
        let decoded = crate::decode_audio_file(&path).unwrap();
        assert_eq!(decoded.sample_rate, 48_000);
        assert_eq!(decoded.left_slice().len() as u64, summary.frames_written);
        let peak = decoded
            .left_slice()
            .iter()
            .chain(decoded.right_slice())
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        assert!(peak > 0.01, "FLAC {bits}-bit audio is audible");
    }
}

#[test]
fn flac_export_refuses_to_clobber_without_overwrite() {
    let project = Project::demo_4bar();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("song.flac");
    let config = ExportConfig {
        sample_rate: 48_000,
        container: Some(ExportFormat::Flac16),
        range: ExportRange::LoopRegion,
        tail_secs: 0.1,
        dither: true,
        ..ExportConfig::default()
    };
    export_project_to_audio(
        &project,
        &path,
        config,
        ExportOptions {
            overwrite: true,
            ..ExportOptions::default()
        },
    )
    .unwrap();
    let before = std::fs::read(&path).unwrap();
    let error =
        export_project_to_audio(&project, &path, config, ExportOptions::default()).unwrap_err();
    assert!(matches!(error, ExportError::DestinationExists));
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn normalized_exports_stream_through_a_temp_stage_and_clean_it_up() {
    let mut project = Project::demo_4bar();
    project.transport.loop_region =
        daw_core::LoopRegion::bars(0, 2, TimeSignature::FOUR_FOUR, true);
    let dir = tempfile::tempdir().unwrap();
    for format in [WavFormat::Pcm16, WavFormat::Pcm24, WavFormat::Float32] {
        let path = dir.path().join(format!("norm_{format:?}.wav"));
        let cfg = ExportConfig {
            format,
            range: ExportRange::LoopRegion,
            tail_secs: 0.0,
            normalize_target_lufs: Some(-16.0),
            ..ExportConfig::default()
        };
        let summary = export_project_to_wav(&project, &path, cfg).unwrap();
        assert!(summary.frames_written > 0);
        let audio = crate::decode_audio_file(&path).unwrap();
        assert_eq!(audio.left_slice().len() as u64, summary.frames_written);
        let mut meter = crate::loudness::LoudnessMeter::new(audio.sample_rate);
        let mut peak = 0.0_f32;
        for (l, r) in audio.left_slice().iter().zip(audio.right_slice()) {
            meter.push_frame(*l, *r);
            peak = peak.max(l.abs()).max(r.abs());
        }
        let integrated = meter.integrated_lufs();
        assert!(
            (integrated + 16.0).abs() <= 0.5,
            "{format:?}: {integrated} LUFS, want -16 ±0.5"
        );
        assert!(
            (peak - summary.peak_amplitude).abs() < 1e-3,
            "{format:?}: reported peak {} vs file {peak}",
            summary.peak_amplitude
        );
    }
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with("norm_"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp stage left behind: {leftovers:?}"
    );
}

#[test]
fn cancelled_normalized_export_leaves_no_destination_or_stage() {
    let mut project = Project::demo_4bar();
    project.transport.loop_region =
        daw_core::LoopRegion::bars(0, 4, TimeSignature::FOUR_FOUR, true);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cancelled.wav");
    let cancel = AtomicBool::new(false);
    let done = AtomicU64::new(0);
    // Cancel once rendering has visibly started.
    let cfg = ExportConfig {
        range: ExportRange::LoopRegion,
        tail_secs: 0.0,
        normalize_peak_ceiling_db: Some(-1.0),
        ..ExportConfig::default()
    };
    let finished = AtomicBool::new(false);
    let err = std::thread::scope(|scope| {
        scope.spawn(|| {
            while done.load(Ordering::Relaxed) == 0 && !finished.load(Ordering::Relaxed) {
                std::thread::yield_now();
            }
            cancel.store(true, Ordering::Relaxed);
        });
        let result = export_project_to_wav_with_options(
            &project,
            &path,
            cfg,
            ExportOptions {
                cancel: Some(&cancel),
                progress_done: Some(&done),
                ..ExportOptions::default()
            },
        );
        finished.store(true, Ordering::Relaxed);
        result
    });
    // Either the cancel landed mid-render, or the render finished first
    // (fast machines); with a cancel the directory must be empty.
    if matches!(err, Err(ExportError::Cancelled)) {
        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name())
            .collect();
        assert!(entries.is_empty(), "left behind: {entries:?}");
    } else {
        assert!(err.is_ok(), "{err:?}");
    }
}

#[test]
fn flac_wav_source_reads_matching_blocks_without_loading_the_song() {
    struct Capture(Vec<i32>);
    impl flacenc::source::Fill for Capture {
        fn fill_interleaved(
            &mut self,
            interleaved: &[i32],
        ) -> Result<(), flacenc::error::SourceError> {
            self.0.extend_from_slice(interleaved);
            Ok(())
        }
        fn fill_le_bytes(&mut self, _: &[u8], _: usize) -> Result<(), flacenc::error::SourceError> {
            unreachable!("the WAV source fills interleaved samples")
        }
    }
    use flacenc::source::Source;
    let dir = tempfile::tempdir().unwrap();
    for bits in [16_u16, 24] {
        let path = dir.path().join(format!("src{bits}.wav"));
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 44_100,
            bits_per_sample: bits,
            sample_format: hound::SampleFormat::Int,
        };
        let frames = 10_000_usize; // not a multiple of the block size
        let expected: Vec<i32> = (0..frames * 2)
            .map(|i| ((i as i32 * 37) % 30_000) - 15_000)
            .collect();
        let mut writer = hound::WavWriter::create(&path, spec).unwrap();
        for &sample in &expected {
            if bits == 16 {
                writer.write_sample(sample as i16).unwrap();
            } else {
                writer.write_sample(sample * 100).unwrap();
            }
        }
        writer.finalize().unwrap();
        let mut reader = hound::WavReader::open(&path).unwrap();
        let mut source = WavFlacSource {
            reader: &mut reader,
            bits: usize::from(bits),
            sample_rate: 44_100,
            block: Vec::new(),
            read_error: None,
            cancel: None,
        };
        assert_eq!(source.len_hint(), Some(frames));
        let mut capture = Capture(Vec::new());
        let mut reads = Vec::new();
        loop {
            let read = source.read_samples(4_096, &mut capture).unwrap();
            reads.push(read);
            if read == 0 {
                break;
            }
        }
        assert_eq!(reads, vec![4_096, 4_096, 1_808, 0]);
        assert!(
            source.block.capacity() <= 4_096 * 2 + 64,
            "one block buffered"
        );
        let want: Vec<i32> = if bits == 16 {
            expected
        } else {
            expected.iter().map(|s| s * 100).collect()
        };
        assert_eq!(capture.0, want, "{bits}-bit samples");
    }
}

#[test]
fn streamed_flac_is_byte_identical_to_the_whole_stream_encoder() {
    use flacenc::component::BitRepr;
    use flacenc::error::Verify;
    let dir = tempfile::tempdir().unwrap();
    for bits in [16_u16, 24] {
        let wav = dir.path().join(format!("in{bits}.wav"));
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: bits,
            sample_format: hound::SampleFormat::Int,
        };
        let frames = 9_000_usize;
        let samples: Vec<i32> = (0..frames * 2)
            .map(|i| {
                let t = i as f32 / 96.0;
                let scale = if bits == 16 { 20_000.0 } else { 5_000_000.0 };
                (t.sin() * scale) as i32
            })
            .collect();
        let mut writer = hound::WavWriter::create(&wav, spec).unwrap();
        for &sample in &samples {
            if bits == 16 {
                writer.write_sample(sample as i16).unwrap();
            } else {
                writer.write_sample(sample).unwrap();
            }
        }
        writer.finalize().unwrap();

        let out = dir.path().join(format!("out{bits}.flac"));
        let mut file = AtomicFile::create(&out).unwrap();
        encode_flac_file(&wav, usize::from(bits), &mut file, None, None).unwrap();
        file.commit(true).unwrap();
        let streamed = std::fs::read(&out).unwrap();

        let encoder = flacenc::config::Encoder::default().into_verified().unwrap();
        let source =
            flacenc::source::MemSource::from_samples(&samples, 2, usize::from(bits), 48_000);
        let mut stream =
            flacenc::encode_with_fixed_block_size(&encoder, source, encoder.block_size).unwrap();
        stream
            .stream_info_mut()
            .set_block_sizes(encoder.block_size, encoder.block_size)
            .unwrap();
        let mut sink = flacenc::bitsink::ByteSink::new();
        stream.write(&mut sink).unwrap();
        assert_eq!(streamed.len(), sink.as_slice().len(), "{bits}-bit length");
        assert!(streamed == sink.as_slice(), "{bits}-bit bytes differ");
    }
}

#[test]
fn flac_short_clip_under_one_block_round_trips() {
    // ~0.01 s at 48 kHz: a few hundred frames, far below one FLAC block.
    let mut project = Project::demo_4bar();
    project.transport.loop_region.start_tick = 0;
    project.transport.loop_region.end_tick = 20;
    let dir = tempfile::tempdir().unwrap();
    for format in [ExportFormat::Flac16, ExportFormat::Flac24] {
        let path = dir.path().join(format!("short.{}", format.extension()));
        let config = ExportConfig {
            sample_rate: 48_000,
            container: Some(format),
            range: ExportRange::LoopRegion,
            tail_secs: 0.0,
            dither: false,
            ..ExportConfig::default()
        };
        let summary = export_project_to_audio(
            &project,
            &path,
            config,
            ExportOptions {
                overwrite: true,
                ..ExportOptions::default()
            },
        )
        .unwrap();
        assert!(
            summary.frames_written > 0 && summary.frames_written < 4096,
            "expected a sub-block export, got {} frames",
            summary.frames_written
        );
        let decoded = crate::decode_audio_file(&path).unwrap();
        assert_eq!(decoded.sample_rate, 48_000);
        assert_eq!(decoded.left_slice().len() as u64, summary.frames_written);
    }
}

#[test]
fn render_encoded_cleans_up_temp_wav_on_error() {
    let mut project = Project::demo_4bar();
    let dir = tempfile::tempdir().unwrap();
    let recording_id = project.add_track("Recording track").unwrap();
    let missing = dir.path().join("does-not-exist.wav");
    project
        .add_audio_clip(recording_id, "Missing", missing.to_string_lossy(), 0, 960)
        .unwrap();
    let path = dir.path().join("song.flac");
    let config = ExportConfig {
        sample_rate: 48_000,
        container: Some(ExportFormat::Flac16),
        range: ExportRange::FullSong,
        tail_secs: 0.0,
        ..ExportConfig::default()
    };
    let result = export_project_to_audio(
        &project,
        &path,
        config,
        ExportOptions {
            overwrite: true,
            allow_missing_media: false,
            ..ExportOptions::default()
        },
    );
    assert!(result.is_err(), "missing media must fail the export");
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".overdaw-export-"))
        .collect();
    assert!(leftovers.is_empty(), "temp WAV leaked: {leftovers:?}");
}

#[test]
fn drum_rack_project_exports_audio() {
    let mut project = Project::demo_4bar();
    project.tracks[0].clips.clear();
    let track = project.tracks[0].id;
    let frames = 48_000;
    let pcm = vec![0.4_f32; frames];
    let state = daw_plugins::update_pad_in_state(
        &[],
        0,
        &daw_plugins::DrumPadMeta {
            name: "Kick".to_owned(),
            sample_rate: 48_000,
            frame_count: frames as u32,
            one_shot: true,
            ..Default::default()
        },
        Some((48_000, &pcm, &pcm)),
    );
    project.track_mut(track).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
        bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
        plugin_id: daw_plugins::DRUM_RACK_ID.to_owned(),
        plugin_name: "OverDAW Drum Rack".to_owned(),
        state_blob: state.into(),
        ..Default::default()
    });
    let clip = project.add_clip(track, "Beat", 0, 1_920).unwrap();
    project
        .add_note(track, clip, daw_plugins::RACK_BASE_KEY, 120, 0, 240)
        .unwrap();
    let path = temp_wav_path("drum_rack_export");
    let summary = export_project_to_wav_with_options(
        &project,
        &path,
        ExportConfig {
            sample_rate: 48_000,
            format: WavFormat::Float32,
            range: ExportRange::LoopRegion,
            tail_secs: 0.1,
            dither: false,
            ..ExportConfig::default()
        },
        ExportOptions {
            overwrite: true,
            ..ExportOptions::default()
        },
    )
    .unwrap();
    assert!(summary.peak_amplitude > 0.01);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn mp3_and_ogg_export_or_report_ffmpeg_missing_cleanly() {
    let project = Project::demo_4bar();
    let dir = tempfile::tempdir().unwrap();
    for (index, format) in [
        ExportFormat::Mp3 { bitrate_kbps: 128 },
        ExportFormat::OggVorbis { quality: 4 },
    ]
    .into_iter()
    .enumerate()
    {
        let path = dir
            .path()
            .join(format!("song-{index}.{}", format.extension()));
        let config = ExportConfig {
            sample_rate: 48_000,
            container: Some(format),
            range: ExportRange::LoopRegion,
            tail_secs: 0.1,
            dither: false,
            ..ExportConfig::default()
        };
        let result = export_project_to_audio(
            &project,
            &path,
            config,
            ExportOptions {
                overwrite: true,
                metadata: Some(&ExportMetadata {
                    title: "OverDAW".to_owned(),
                    artist: "Test".to_owned(),
                    album: String::new(),
                }),
                ..ExportOptions::default()
            },
        );
        if crate::ffmpeg_available() {
            let summary = result.unwrap();
            assert!(summary.peak_amplitude > 0.01);
            let decoded = crate::decode_audio_file(&path).unwrap();
            assert_eq!(decoded.sample_rate, 48_000);
        } else {
            assert!(matches!(result, Err(ExportError::EncoderUnavailable(_))));
            assert!(!path.exists(), "no partial file is left behind");
        }
    }
}

/// Format-3 migration: a legacy project with the master Delay switch on
/// loads with the rack Delay (byte-identical to the plug-in's own preset
/// state) and still echoes after the dry note ends.
#[test]
fn migrated_master_delay_switch_still_echoes() {
    // Legacy switches (format < 3) prepended to an otherwise current
    // project file; the migration runs on any file that carries them.
    let json = Project::demo_4bar().to_json_pretty().unwrap().replacen(
        '{',
        r#"{"master_delay": {"enabled": true, "time_ms": 300.0, "feedback": 0.4, "mix": 0.5},
                "master_reverb": {"enabled": true, "size": 0.6, "damping": 0.45, "mix": 0.2},"#,
        1,
    );
    let migrated = Project::from_json(&json).unwrap();
    assert_eq!(migrated.master_effects.len(), 2, "both switches migrated");
    let blob_params = |blob: &[u8]| -> Vec<(u32, f64)> {
        blob[8..]
            .chunks(12)
            .map(|c| {
                (
                    u32::from_le_bytes(c[..4].try_into().unwrap()),
                    f64::from_le_bytes(c[4..].try_into().unwrap()),
                )
            })
            .collect()
    };
    for cfg in &migrated.master_effects {
        let params = blob_params(&cfg.state_blob);
        assert_eq!(
            Some(cfg.state_blob.to_vec()),
            daw_plugins::preset_state(&cfg.plugin_id, &params),
            "{} blob matches the plug-in's own state format",
            cfg.plugin_id
        );
    }

    let render = |project: &Project, name: &str| {
        let path = std::env::temp_dir().join(format!(
            "overdaw_migrated_delay_{name}_{}.wav",
            std::process::id()
        ));
        let mut project = project.clone();
        // One short note, then silence: anything after it is effect tail.
        let track = project.tracks[0].id;
        let clip = project.tracks[0].clips[0].id;
        project.clip_mut(track, clip).unwrap().notes.clear();
        project.add_note(track, clip, 60, 110, 0, 240).unwrap();
        let config = ExportConfig {
            sample_rate: 16_000,
            format: WavFormat::Float32,
            range: ExportRange::FullSong,
            tail_secs: 0.0,
            ..ExportConfig::default()
        };
        export_project_to_wav_with_options(
            &project,
            &path,
            config,
            ExportOptions {
                overwrite: true,
                ..ExportOptions::default()
            },
        )
        .unwrap();
        let audio = crate::decode_audio_file(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        audio
    };
    let mut dry_project = migrated.clone();
    dry_project.master_effects.clear();
    let wet = render(&migrated, "wet");
    let dry = render(&dry_project, "dry");
    // 0.5-1.5 s: after the 1/8 note (0.125 s at 120 BPM) and its
    // 0.18 s release, so only effect tail remains.
    let tail = |audio: &daw_core::DecodedAudio| {
        audio.left_slice()[8_000..24_000]
            .iter()
            .map(|s| s.abs())
            .fold(0.0_f32, f32::max)
    };
    assert!(tail(&dry) < 1e-3, "dry render is silent after the note");
    assert!(
        tail(&wet) > 0.01,
        "migrated delay/reverb tail: {}",
        tail(&wet)
    );
}

#[test]
fn auto_sampler_trims_only_zero_padding_after_the_requested_floor() {
    assert_sample_instrument_auto_tail(daw_plugins::SAMPLER_ID, |left, right| {
        // MIDI 48 plays an octave below the sampler's root of 60.
        let state = daw_plugins::preset_state(daw_plugins::SAMPLER_ID, &[(5, 1.)]).unwrap();
        daw_plugins::sampler::pack_full_state(&state, 4000, left, right)
    });
}

#[test]
fn auto_drum_rack_long_decay_does_not_pad_a_short_one_shot_with_silence() {
    assert_sample_instrument_auto_tail(daw_plugins::DRUM_RACK_ID, |left, right| {
        // The pad is cross-rate and down an octave. Its conservative 10 s
        // decay report must not force 13.4 s of silence into a short print.
        daw_plugins::update_pad_in_state(
            &[],
            usize::from(48 - daw_plugins::RACK_BASE_KEY),
            &daw_plugins::DrumPadMeta {
                pitch_semitones: -12.,
                decay_secs: 10.,
                ..Default::default()
            },
            Some((4000, left, right)),
        )
    });
}

fn assert_sample_instrument_auto_tail(
    plugin_id: &str,
    build_state: impl FnOnce(&[f32], &[f32]) -> Vec<u8>,
) {
    const SR: u32 = 8000;
    let mut p = Project::demo_4bar();
    p.tracks.truncate(1);
    let track = p.tracks[0].id;
    p.tracks[0].clips.clear();
    let clip = p.add_clip(track, "Late stereo tap", 0, 960).unwrap();
    p.add_note(track, clip, 48, 110, 900, 50).unwrap();
    // The second tap is on the right only and follows a genuinely silent span.
    let mut right = vec![0.; 2000];
    right[100..200].fill(0.2);
    right[1450..1500].fill(0.1);
    p.tracks[0].clap_instrument = Some(daw_core::ClapPluginConfig {
        bundle_path: crate::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
        plugin_id: plugin_id.to_owned(),
        state_blob: build_state(&vec![0.; 2000], &right).into(),
        ..Default::default()
    });
    let dir = tempfile::tempdir().unwrap();
    let render = |name: &str, tail_secs, auto_plugin_tail, normalize: bool, dither: bool| {
        let path = dir.path().join(format!("{normalize}_{dither}_{name}"));
        let config = ExportConfig {
            sample_rate: SR,
            tail_secs,
            auto_plugin_tail,
            dither,
            format: if dither {
                WavFormat::Pcm16
            } else {
                WavFormat::Float32
            },
            normalize_peak_ceiling_db: normalize.then_some(-1.),
            ..Default::default()
        };
        let sum = export_project_to_wav(&p, &path, config).unwrap();
        let mut r = hound::WavReader::open(&path).unwrap();
        assert_eq!(sum.frames_written, u64::from(r.duration()));
        let pcm: Vec<u32> = if dither {
            r.samples::<i16>()
                .map(|s| u32::from(s.unwrap() as u16))
                .collect()
        } else {
            r.samples::<f32>().map(|s| s.unwrap().to_bits()).collect()
        };
        pcm
    };
    for (normalize, dither) in [(false, false), (true, false), (false, true)] {
        let automatic = render("auto.wav", 0., true, normalize, dither);
        let reference = render("manual.wav", 2., false, normalize, dither);
        assert!(automatic.len() < reference.len());
        assert_eq!(
            automatic,
            reference[..automatic.len()],
            "late tap and its silent lead-in survive, including deterministic dither"
        );
        if !dither {
            assert!(
                reference[automatic.len()..]
                    .iter()
                    .all(|b| f32::from_bits(*b) == 0.)
            );
            let song = p.tempo_map().tick_to_sample(960, SR) as usize;
            assert!(
                automatic[song.saturating_add(3000) * 2..]
                    .iter()
                    .any(|b| f32::from_bits(*b).abs() > 0.01)
            );
        }
        // A long requested tail remains intentional, even after the voice ends.
        let requested = render("floor.wav", 2., true, normalize, dither);
        assert_eq!(requested, reference);
    }
}

#[test]
fn silence_suffix_flushes_an_arbitrarily_late_event_on_either_channel() {
    let mut s = SilentSuffix::default();
    assert_eq!(s.split(&[0.; 8], 0, 2), (0, &[0.; 4][..]));
    assert_eq!(s.split(&[0.; 8], 2, 2), (0, &[][..]));
    // Even one exact subnormal right-channel sample is not digital silence.
    let event = [0., f32::from_bits(1), 0., 0.];
    assert_eq!(s.split(&event, 2, 2), (6, &event[..2]));
    assert_eq!(s.pending_frames, 1);
    let signed = [-0.0, 0.0];
    let (flush, kept) = s.split(&signed, 9, 2);
    assert_eq!(flush, 1);
    assert_eq!(kept[0].to_bits(), (-0.0_f32).to_bits());
}
