//! Compare the live callback (including growable delay lines) with actual WAV bytes.

#![allow(clippy::unwrap_used)]
use std::path::Path;
use std::sync::Arc;

use daw_core::{ClapPluginConfig, Command, DecodedAudio, MASTER_BUS_ID, Project};
use daw_engine::clap_host::{
    BUILTIN_BUNDLE_PATH, ClapPluginRole, ClapTrackCommand, LoadedClapPlugin,
};
use daw_engine::{
    AudioBufferCache, AudioEngine, EngineChannels, ExportConfig, ExportRange, MAX_BLOCK_FRAMES,
    WavFormat, export_project_to_wav, grow_delay_line,
};

const RATE: u32 = 48_000;
const FRAMES: usize = 12_000;
const TAIL: usize = 3_000;
const IMPULSE: usize = 777;

fn effect(id: &str) -> ClapPluginConfig {
    ClapPluginConfig {
        bundle_path: BUILTIN_BUNDLE_PATH.into(),
        plugin_id: id.into(),
        ..Default::default()
    }
}

fn session(dir: &Path, routed: bool) -> Project {
    let mut p = Project::demo_4bar();
    p.transport.loop_region.enabled = false;
    p.transport.bpm = 120.0;
    p.tempo_points.clear();
    p.master_volume = 1.0;
    p.tracks[0].clips.clear();
    let dry = p.tracks[0].id;
    let path = dir.join("source.wav");
    let mut signal = vec![0.0; FRAMES * 2];
    signal[IMPULSE * 2..IMPULSE * 2 + 2].fill(0.125);
    signal[2048 * 2..].fill(0.3125);
    daw_engine::audio_input::write_recording_wav(&path, RATE, &signal).unwrap();
    p.add_audio_clip(dry, "Dry", path.to_string_lossy(), 0, 480)
        .unwrap();
    let t = p.track_mut(dry).unwrap();
    t.volume = 1.0;
    t.pan = 0.0;
    t.volume_automation.enabled = true;
    t.pan_automation.enabled = true;
    for (tick, gain, pan) in [(0, 1.0, 0.0), (128, 1.0, 0.0), (384, 0.5, 0.75)] {
        t.volume_automation.insert_point(tick, gain);
        t.pan_automation.insert_point(tick, pan);
    }
    if routed {
        let wet = p.add_track("Parallel").unwrap();
        p.add_audio_clip(wet, "Copy", path.to_string_lossy(), 0, 480)
            .unwrap();
        let group = p.add_group_track("Lookahead").unwrap();
        let ret = p.add_return_track("Ducked").unwrap();
        assert!(p.set_output_bus(wet, Some(group)));
        assert!(p.set_send_level(wet, ret, 0.5));
        p.track_mut(group)
            .unwrap()
            .clap_effects
            .push(effect("org.overdaw.limiter"));
        let mut comp = effect("org.overdaw.compressor");
        comp.sidechain_track_id = Some(dry);
        p.track_mut(ret).unwrap().clap_effects.push(comp);
        p.master_effects.push(effect("org.overdaw.limiter"));
    }
    p
}

struct Live {
    engine: AudioEngine,
    channels: EngineChannels,
    // The plugin instances must outlive their nodes.
    _plugins: Vec<LoadedClapPlugin>,
}

impl Live {
    fn new(p: &Project) -> Self {
        let mut plugins = Vec::new();
        let (mut engine, mut channels) = AudioEngine::from_project_live(RATE, p);
        let (schedule, missing) = AudioBufferCache::default().build_schedule(p);
        assert!(missing.is_empty());
        channels
            .cmd_tx
            .push(Command::SwapAudioClips(Box::new(schedule)))
            .unwrap();
        for (track_id, effects) in p
            .tracks
            .iter()
            .map(|t| (t.id, &t.clap_effects))
            .chain([(MASTER_BUS_ID, &p.master_effects)])
        {
            for (i, cfg) in effects.iter().enumerate() {
                let role = ClapPluginRole::Effect(i as u8);
                let (plugin, node) = LoadedClapPlugin::load_from_path(
                    Path::new(BUILTIN_BUNDLE_PATH),
                    &cfg.plugin_id,
                    "",
                    role,
                    RATE,
                    MAX_BLOCK_FRAMES,
                    (!cfg.state_blob.is_empty()).then_some(cfg.state_blob.as_ref()),
                )
                .unwrap();
                plugins.push(plugin);
                channels
                    .clap_cmd_tx
                    .push(ClapTrackCommand::SetNode {
                        track_id,
                        role,
                        node: Some(node),
                    })
                    .unwrap();
                if cfg.sidechain_track_id.is_some() {
                    channels
                        .clap_cmd_tx
                        .push(ClapTrackCommand::SetSidechain {
                            track_id,
                            role,
                            source_track_id: cfg.sidechain_track_id,
                        })
                        .unwrap();
                }
            }
        }
        // Service the live host's delay allocations before transport starts.
        for _ in 0..8 {
            engine.render_interleaved_f32(&mut [0.0; 256], 2);
            while let Ok(request) = channels.delay_grow_rx.pop() {
                channels.cmd_tx.push(grow_delay_line(request)).unwrap();
            }
        }
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        Self {
            engine,
            channels,
            _plugins: plugins,
        }
    }

    fn capture(&mut self, frames: usize) -> Vec<f32> {
        let mut out = vec![0.0; frames * 2];
        for block in out.chunks_mut(128 * 2) {
            self.engine.render_interleaved_f32(block, 2);
        }
        out
    }
}

fn export(p: &Project, path: &Path) -> Vec<f32> {
    let config = ExportConfig {
        sample_rate: RATE,
        format: WavFormat::Float32,
        range: ExportRange::FullSong,
        tail_secs: TAIL as f32 / RATE as f32,
        dither: false,
        normalize_target_lufs: None,
        normalize_peak_ceiling_db: None,
        container: None,
        auto_plugin_tail: false,
    };
    export_project_to_wav(p, path, config).unwrap();
    let mut reader = hound::WavReader::open(path).unwrap();
    assert_eq!(reader.spec().sample_rate, RATE);
    assert_eq!(reader.duration() as usize, FRAMES + TAIL);
    reader.samples::<f32>().map(Result::unwrap).collect()
}

#[test]
fn live_matches_float_export_through_parallel_paths_and_tail() {
    for routed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut p = session(dir.path(), routed);
        if routed {
            let ret = p.tracks.iter_mut().find(|t| t.is_return()).unwrap();
            ret.clap_effects.push(effect("org.overdaw.reverb"));
        }
        let mut live = Live::new(&p);
        let latency = live.engine.output_latency_frames();
        assert_eq!(latency, if routed { 480 } else { 0 });
        let mut capture = live.capture(FRAMES);
        live.channels
            .cmd_tx
            .push(Command::SetPlaying(false))
            .unwrap();
        capture.extend(live.capture(TAIL + latency));
        let capture = &capture[latency * 2..];
        let wav = export(&p, &dir.path().join("mix.wav"));
        assert_eq!(capture.len(), wav.len());
        let peak = capture
            .iter()
            .zip(&wav)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max);
        if let Some(i) = capture.iter().zip(&wav).position(|(a, b)| a != b) {
            panic!(
                "routed={routed}, peak residual {peak}, first mismatch at sample {i}: {} vs {}",
                capture[i], wav[i]
            );
        }
        let arrivals: Vec<_> = wav[..2048 * 2]
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, frame)| frame.iter().any(|s| s.abs() > 0.001))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(arrivals, [IMPULSE]);
        if routed {
            assert!(wav[FRAMES * 2..].iter().any(|s| s.abs() > 0.001));
            // A missing sidechain on both paths would also null. Verify that
            // disconnecting the detector measurably changes this fixture.
            let ret = p.tracks.iter_mut().find(|t| t.is_return()).unwrap();
            ret.clap_effects[0].sidechain_track_id = None;
            let unkeyed = export(&p, &dir.path().join("unkeyed.wav"));
            assert!(wav.iter().zip(unkeyed).any(|(a, b)| (a - b).abs() > 0.001));
        }
    }
}

#[test]
fn dry_ramp_starts_on_control_grid_and_remains_smooth() {
    let dir = tempfile::tempdir().unwrap();
    let p = session(dir.path(), false);
    let mut live = Live::new(&p);
    let samples = live.capture(FRAMES);
    // At tick 128 (frame 3200) the ramp is still at unity. The first
    // changed target arrives on the following 128-frame control boundary.
    let start = 3200 + 128;
    let left = |i: usize| samples[i * 2];
    assert_eq!(left(start - 1), left(3000));
    assert!(left(start) < left(start - 1));
    assert!(left(11000) < left(start) * 0.2);
    assert!(samples[22001] > left(11000) * 4.0);
    // At most 0.0001 full scale per frame for this 6400-frame ramp,
    // allowing for the control grid and 10 ms gain smoother.
    for i in 3000..11000 {
        for ch in 0..2 {
            let step = samples[2 * i + ch] - samples[2 * (i - 1) + ch];
            assert!(step.abs() < 0.0001, "frame {i}, channel {ch}: {step}");
        }
    }
}

#[test]
fn reference_is_audible_but_excluded_from_meters_and_wav() {
    let dir = tempfile::tempdir().unwrap();
    let p = session(dir.path(), false);
    let mut live = Live::new(&p);
    live.channels
        .cmd_tx
        .push(Command::SetReference {
            audio: Some(Arc::new(DecodedAudio::from_channels(
                RATE,
                vec![0.5; FRAMES],
                vec![-0.5; FRAMES],
                vec![],
            ))),
            listen: true,
            gain: 1.0,
        })
        .unwrap();
    let heard = live.capture(2048);
    assert_eq!(&heard[2 * IMPULSE..2 * IMPULSE + 2], &[0.5, -0.5]);
    let meters = live.channels.telemetry.read_and_reset_peaks();
    let wav = export(&p, &dir.path().join("reference.wav"));
    let peaks = (wav[2 * IMPULSE], wav[2 * IMPULSE + 1]);
    // Equal-power pan at center. Allow one f32 rounding step for trig.
    for peak in [peaks.0, peaks.1] {
        assert!(
            (peak - 0.125 * std::f32::consts::FRAC_1_SQRT_2).abs() < f32::EPSILON,
            "{peak}"
        );
    }
    assert_eq!((meters.peak_left, meters.peak_right), peaks);
    assert_eq!(meters.track_peak(p.tracks[0].id), peaks);
    assert_eq!(&wav[0..2], &[0.0, 0.0]);
}

#[test]
fn live_bypass_changes_latency_and_seek_realigns_parallel_impulses() {
    let dir = tempfile::tempdir().unwrap();
    let p = session(dir.path(), true);
    let mut live = Live::new(&p);
    let dry = p.tracks[0].id;
    let group = p.tracks.iter().find(|t| t.is_group()).unwrap().id;
    live.capture(4096);
    for (generation, bypassed) in [(1, true), (2, false)] {
        live.channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetBypassed {
                track_id: group,
                role: ClapPluginRole::Effect(0),
                bypassed,
            })
            .unwrap();
        let transition = live.capture(1024);
        assert!(transition.iter().all(|s| s.is_finite() && s.abs() < 1.0));
        let latency = if bypassed { 240 } else { 480 };
        assert_eq!(live.engine.output_latency_frames(), latency);
        live.channels
            .cmd_tx
            .push(Command::SeekTick {
                tick: 0,
                generation,
            })
            .unwrap();
        let out = live.capture(2048);
        let arrivals: Vec<_> = out
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
            .filter(|(i, frame)| *i >= latency && frame.iter().any(|s| s.abs() > 0.001))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(arrivals, [IMPULSE + latency]);
    }
    live.channels
        .cmd_tx
        .push(Command::SetTrackSolo {
            track_id: dry,
            solo: true,
        })
        .unwrap();
    let solo = live.capture(4096);
    // After the gate settles only the dry right channel should remain.
    // Without solo the parallel copy adds over 0.1 full scale here.
    assert!((0.1..0.26).contains(solo.last().unwrap()));
    live.channels
        .cmd_tx
        .push(Command::SetTrackMute {
            track_id: dry,
            muted: true,
        })
        .unwrap();
    let muted = live.capture(5000);
    assert!(muted[9800..].iter().all(|s| s.abs() < 0.001));
}

#[test]
fn master_analyzer_excludes_monitor_click() {
    let mut project = Project::default();
    for t in &mut project.tracks {
        t.clips.clear();
        t.audio_clips.clear();
    }
    let (mut engine, mut channels) = daw_engine::AudioEngine::from_project(48000, &project);
    channels
        .telemetry
        .set_selected_track_id(daw_core::MASTER_BUS_ID);
    channels
        .cmd_tx
        .push(Command::SetMetronome {
            enabled: true,
            gain: 0.8,
        })
        .unwrap();
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut buf = vec![0.0; 4096];
    engine.render_interleaved_f32(&mut buf, 2);
    let mut ring = vec![0.0_f32; 2048];
    let (bus, frames) = channels.telemetry.read_analyzer(&mut ring).unwrap();
    assert_eq!(bus, daw_core::MASTER_BUS_ID);
    assert!(frames > 0);
    let a = ring.iter().fold(0.0_f32, |p, s| p.max(s.abs()));
    let m = channels.telemetry.monitor_peak();
    let snap = channels.telemetry.read_and_reset_peaks();
    println!(
        "master metronome with no clips: meter {:.5}, analyzer {:.5}, monitor {:.5}, frames {}",
        snap.peak_left, a, m, frames
    );
    assert_eq!(snap.peak_left, 0.);
    assert!(m > 0.01);
    assert_eq!(a, 0.0);
}

#[test]
fn export_and_preview_preserve_treble_and_reject_ultrasonic_aliases() {
    use std::f64::consts::TAU;
    let temp = tempfile::tempdir().unwrap();
    for (src, dst) in [(48_000_u32, 48_000_u32), (48_000, 44_100), (96_000, 48_000)] {
        let mut baseline = 1.0;
        let mut prev_base = 1.0;
        for hz in [1000, 10000, 12000, 16000, 40000] {
            if hz >= src / 2 {
                continue;
            }
            let path = temp.path().join(format!("source-{src}-{dst}-{hz}.wav"));
            let samples: Vec<f32> = (0..src / 4)
                .flat_map(|i| {
                    [(0.25 * (TAU * f64::from(i) * f64::from(hz) / f64::from(src)).sin()) as f32; 2]
                })
                .collect();
            daw_engine::write_recording_wav(&path, src, &samples).unwrap();
            let mut p = Project::default();
            p.tracks[0].clips.clear();
            p.transport.bpm = 120.0;
            p.transport.loop_region.enabled = false;
            p.add_audio_clip(p.tracks[0].id, "test", path.to_string_lossy(), 0, 480)
                .unwrap();
            let out_path = temp.path().join(format!("render-{src}-{dst}-{hz}.wav"));
            let config = ExportConfig {
                sample_rate: dst,
                format: WavFormat::Float32,
                range: ExportRange::FullSong,
                tail_secs: 0.,
                dither: false,
                normalize_target_lufs: None,
                normalize_peak_ceiling_db: None,
                container: None,
                auto_plugin_tail: false,
            };
            daw_engine::export_project_to_wav(&p, &out_path, config).unwrap();
            let output = daw_engine::decode_audio_file(&out_path).unwrap();
            let center = (dst / 20) as usize;
            let end = center + (dst / 10) as usize;
            let rms = |v: &[f32]| {
                (v.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>() / v.len() as f64).sqrt()
            };
            let amp = rms(&output.left_slice()[center..end]);
            let (mut engine, mut io) = AudioEngine::from_project(dst, &p);
            io.cmd_tx
                .push(Command::PreviewAudio(Some(
                    daw_engine::decode_audio_file(&path).unwrap(),
                )))
                .unwrap();
            let mut b = vec![0.0; 2 * end];
            engine.render_interleaved_f32(&mut b, 2);
            let prev = rms(&b[2 * center..2 * end]);
            if hz == 1000 {
                baseline = amp;
                prev_base = prev;
            }
            println!(
                "{src} -> {dst}, {hz:5} Hz : WAV {:+.2} dB vs 1k, preview {:+.2} dB vs 1k",
                20.0 * (amp / baseline).log10(),
                20.0 * (prev / prev_base).log10()
            );
            // Use the rendered 1 kHz tone, not the filter formula, as the reference.
            if hz == 1000 {
                assert!(baseline > 0.01 && prev_base > 0.01);
            }
            for relative in [amp / baseline, prev / prev_base] {
                if hz == 40000 {
                    // A 40 kHz sine in a 96 kHz file must not fold back to 8 kHz.
                    assert!(relative < 0.001, "alias: {relative}");
                } else {
                    assert!((0.98..1.02).contains(&relative), "{hz} Hz: {relative}");
                }
            }
        }
    }
}

#[test]
fn dotted_eighth_tracks_host_tempo_in_live_playback_and_the_exported_file() {
    let preset = daw_plugins::host_api::builtin_presets_for(daw_plugins::DELAY_ID)
        .into_iter()
        .find(|p| p.name == "Dotted Eighth")
        .unwrap();
    for (bpm, expected_delay) in [(120., 18_000), (96., 22_500)] {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("pulse.wav");
        let mut p = Project::demo_4bar();
        p.master_volume = 1.;
        p.tracks[0].volume = 1.;
        p.tracks[0].pan = 0.;
        p.transport.bpm = bpm;
        p.transport.loop_region.enabled = false;
        p.tempo_points.clear();
        let mut pulse = vec![0.; RATE as usize * 2];
        pulse[IMPULSE * 2..IMPULSE * 2 + 2].fill(0.25);
        daw_engine::audio_input::write_recording_wav(&source, RATE, &pulse).unwrap();
        let track = p.tracks[0].id;
        p.tracks[0].clips.clear();
        p.add_audio_clip(track, "Impulse", source.to_string_lossy(), 0, 1920)
            .unwrap();
        let mut delay = effect(daw_plugins::DELAY_ID);
        delay.state_blob = daw_plugins::preset_state(&delay.plugin_id, preset.params)
            .unwrap()
            .into();
        p.tracks[0].clap_effects.push(delay);
        let path = dir.path().join("echo.wav");
        export_project_to_wav(
            &p,
            &path,
            ExportConfig {
                sample_rate: RATE,
                format: WavFormat::Float32,
                range: ExportRange::FullSong,
                tail_secs: 0.0,
                dither: false,
                normalize_target_lufs: None,
                normalize_peak_ceiling_db: None,
                container: None,
                auto_plugin_tail: false,
            },
        )
        .unwrap();
        let capture = Live::new(&p).capture(RATE as usize);
        let wav = hound::WavReader::open(path)
            .unwrap()
            .samples::<f32>()
            .take(capture.len())
            .map(Result::unwrap)
            .collect::<Vec<_>>();
        let first_echo = |samples: &[f32]| {
            samples
                .as_chunks::<2>()
                .0
                .iter()
                .enumerate()
                .skip(IMPULSE + 2)
                .find(|(_, frame)| frame.iter().any(|s| s.abs() > 0.001))
                .map(|(i, _)| i - IMPULSE)
        };
        assert_eq!(
            (first_echo(&capture), first_echo(&wav)),
            (Some(expected_delay), Some(expected_delay)),
            "BPM {bpm}"
        );
        assert_eq!(capture.len(), wav.len());
        // The WAV writer clears residuals below -400 dBFS.
        let residual = capture
            .iter()
            .zip(&wav)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f32, f32::max);
        assert!(residual < 1e-18, "BPM {bpm}: live vs export {residual}");
    }
}

/// Compare the old and current Delay on the same 48 kHz callback workload:
/// `cargo test --release -p daw-engine --test live_export delay_budget -- --ignored --nocapture`
#[test]
#[ignore = "wall-clock benchmark, not a CI timing assertion"]
fn delay_budget() {
    use std::time::Instant;
    for frames in [64usize, 128, 256] {
        let mut project = Project::demo_4bar();
        project.transport.loop_region.enabled = true;
        project.transport.bpm = 120.;
        project.tempo_points = vec![daw_core::TempoPoint {
            tick: 7680,
            bpm: 96.,
        }];
        let preset = daw_plugins::host_api::builtin_presets_for(daw_plugins::DELAY_ID)
            .into_iter()
            .find(|p| p.name == "Dotted Eighth")
            .unwrap();
        let mut params = preset.params.to_vec();
        params.push((daw_plugins::host_api::delay::DUCK, 0.8));
        let mut delay = effect(daw_plugins::DELAY_ID);
        delay.state_blob = daw_plugins::preset_state(&delay.plugin_id, &params)
            .unwrap()
            .into();
        project.tracks[0].clap_effects.push(delay);
        let mut live = Live::new(&project);
        let mut block = vec![0.; 2 * frames];
        let mut times = Vec::with_capacity(12000);
        for i in 0..12100 {
            let start = Instant::now();
            live.engine.render_interleaved_f32(&mut block, 2);
            let elapsed = start.elapsed().as_secs_f64() * 1e6;
            if i >= 100 {
                times.push(elapsed);
            }
            std::hint::black_box(&block);
        }
        times.sort_by(f64::total_cmp);
        let deadline = 1e6 * frames as f64 / f64::from(RATE);
        let mean = times.iter().sum::<f64>() / times.len() as f64;
        let late = times.iter().filter(|t| **t > deadline).count();
        println!(
            "{frames} frames, mean {mean:.2}us ({:.2}%), p99 {:.2}us, worst {:.2}us, {late}/12000 late",
            mean * 100. / deadline,
            times[11880],
            times[11999]
        );
    }
}

#[test]
fn older_delay_projects_restore_free_time_and_disable_duck_on_an_edited_instance() {
    let mut state =
        daw_plugins::preset_state(daw_plugins::DELAY_ID, &[(0, 500.), (4, 0.35)]).unwrap();
    // Original five-id ODP1 state, before Sync and Duck were added.
    state.truncate(8 + 5 * 12);
    state[4..8].copy_from_slice(&5_u32.to_le_bytes());
    use daw_plugins::host_api::delay::{DUCK, SYNC, TIME};
    let edited =
        daw_plugins::preset_state(daw_plugins::DELAY_ID, &[(SYNC, 6.), (DUCK, 0.8)]).unwrap();
    let (mut plugin, node) = LoadedClapPlugin::load_from_path(
        Path::new(BUILTIN_BUNDLE_PATH),
        daw_plugins::DELAY_ID,
        "",
        ClapPluginRole::Effect(0),
        RATE,
        MAX_BLOCK_FRAMES,
        Some(&edited),
    )
    .unwrap();
    plugin.deactivate_node(node);
    let canonical = plugin.save_state().unwrap();
    plugin.load_state(&state).unwrap();
    let params = plugin.list_params();
    let read = |id| params.iter().find(|p| p.id == id).unwrap().value;
    assert_eq!((read(TIME), read(SYNC), read(DUCK)), (500., 0., 0.));
    plugin.load_state(&edited).unwrap();
    assert_eq!(plugin.save_state().unwrap(), canonical);
}

/// The same track/return/group/master render must produce the same samples
/// with a local or isolated CLAP, and isolation must actually use helpers.
/// Launch a child test process so CLAP_PATH never affects parallel tests.
#[cfg(target_os = "linux")]
#[test]
fn isolated_clap_export_runs_the_real_bundle_only_in_helpers() {
    const NAME: &str = "isolated_clap_export_runs_the_real_bundle_only_in_helpers";
    let exe = std::env::current_exe().unwrap();
    if let Some(work) = std::env::var_os("OVERDAW_TEST_CLAP_EXPORT_WORK") {
        let work = Path::new(&work);
        let bundle = work.join("test.clap");
        let trace = work.join("init.log");
        let mut song = session(work, true);
        let mut eq = effect("org.overdaw.eq");
        eq.state_blob =
            daw_plugins::preset_state(&eq.plugin_id, &[(daw_plugins::host_api::eq::OUTPUT, -6.0)])
                .unwrap()
                .into();
        song.tracks[0].clap_effects.push(eq);
        let reference = export(&song, &work.join("reference.wav"));
        assert!(reference.iter().any(|s| s.abs() > 0.05));

        // If the control sounds identical without a key, this would not
        // catch an auxiliary input lost at the process boundary.
        let mut unkeyed = song.clone();
        let ret = unkeyed.tracks.iter_mut().find(|t| t.is_return()).unwrap();
        ret.clap_effects[0].sidechain_track_id = None;
        let unkeyed = export(&unkeyed, &work.join("unkeyed.wav"));
        assert!(
            reference
                .iter()
                .zip(unkeyed)
                .any(|(a, b)| (a - b).abs() > 1e-5),
            "the fixture must audibly exercise the sidechain"
        );
        // Four slots use the same bundle: the track EQ, a group limiter,
        // a sidechained return compressor and the master limiter.
        for fx in song
            .tracks
            .iter_mut()
            .flat_map(|t| &mut t.clap_effects)
            .chain(&mut song.master_effects)
        {
            fx.bundle_path = bundle.to_string_lossy().into_owned();
            fx.isolated = true;
        }
        let isolated = export(&song, &work.join("isolated.wav"));
        // Avoid printing tens of thousands of samples on a mismatch.
        let assert_reference = |samples: &[f32]| {
            assert_eq!(samples.len(), reference.len());
            if let Some(i) = samples
                .iter()
                .zip(&reference)
                .position(|(a, b)| a.to_bits() != b.to_bits())
            {
                panic!(
                    "stereo sample {i}: got {}, expected {}",
                    samples[i], reference[i]
                );
            }
        };
        assert_reference(&isolated);
        let pid = std::process::id();
        let read_pids = || {
            std::fs::read_to_string(&trace)
                .unwrap()
                .lines()
                .map(|s| s.parse::<u32>().unwrap())
                .collect::<std::collections::HashSet<_>>()
        };
        let pids = read_pids();
        assert!(
            !pids.contains(&pid),
            "the export process initialized the isolated CLAP"
        );
        assert_eq!(pids.len(), 4, "each mounted slot needs a helper: {pids:?}");

        // The explicitly non-isolated mode stays local.
        std::fs::write(&trace, "").unwrap();
        for fx in song
            .tracks
            .iter_mut()
            .flat_map(|t| &mut t.clap_effects)
            .chain(&mut song.master_effects)
        {
            fx.isolated = false;
        }
        assert_reference(&export(&song, &work.join("local.wav")));
        assert_eq!(read_pids(), std::collections::HashSet::from([pid]));
        return;
    }

    let library = exe
        .ancestors()
        .map(|dir| dir.join("examples/libclap_test_entry.so"))
        .find(|path| path.is_file())
        .expect("build the CLAP fixture: cargo build -p daw-engine --example clap_test_entry");
    let work = tempfile::tempdir().unwrap();
    std::fs::copy(library, work.path().join("test.clap")).unwrap();
    let trace = work.path().join("init.log");
    std::fs::File::create(&trace).unwrap();
    let status = std::process::Command::new(exe)
        .args(["--exact", NAME, "--nocapture"])
        .env("CLAP_PATH", work.path())
        .env("OVERDAW_TEST_CLAP_INIT_LOG", trace)
        .env("OVERDAW_TEST_CLAP_EXPORT_WORK", work.path())
        .status()
        .unwrap();
    assert!(status.success());
}
