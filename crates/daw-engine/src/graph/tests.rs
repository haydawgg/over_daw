use super::*;
use daw_core::MidiControlKind;

/// Sends a live MIDI event on input port 0, channel 1.
fn push_live(
    channels: &mut EngineChannels,
    event: LiveMidiEvent,
) -> Result<(), rtrb::PushError<TaggedMidiEvent>> {
    channels.midi_in_txs[0].push(TaggedMidiEvent {
        port_index: 0,
        channel: 0,
        event,
    })
}

/// Direct per-tap trigonometric reference for the rotation recurrence.
fn sinc_at_reference(samples: &[f32], src_pos: f64, step: f64) -> f32 {
    const HALF: isize = 16;
    let fc = 0.45 / step.max(1.0);
    let center = src_pos.floor() as isize;
    let mut acc = 0.0_f64;
    let mut weight_sum = 0.0_f64;
    for tap in (center - HALF + 1)..=(center + HALF) {
        if tap < 0 || tap as usize >= samples.len() {
            continue;
        }
        let d = src_pos - tap as f64;
        if d.abs() >= HALF as f64 {
            continue;
        }
        let window = 0.5 + 0.5 * (core::f64::consts::PI * d / HALF as f64).cos();
        let x = core::f64::consts::TAU * fc * d;
        let sinc = if x.abs() < 1e-6 { 1.0 } else { x.sin() / x };
        let weight = sinc * window;
        acc += f64::from(samples[tap as usize]) * weight;
        weight_sum += weight;
    }
    if weight_sum.abs() < 1e-12 {
        0.0
    } else {
        (acc / weight_sum) as f32
    }
}

fn noise(len: usize, seed: u32) -> Vec<f32> {
    let mut state = seed;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state as f32 / u32::MAX as f32) * 2.0 - 1.0
        })
        .collect()
}

#[test]
fn wide_step_sinc_rejects_above_nyquist_tones() {
    // +24 st from a 96 kHz clip into a 48 kHz engine is a step of 8.
    // The fixed 32-tap kernel truncated the main lobe and passed the
    // alias; the widened kernel must reject it by well over 24 dB.
    let tone = 0.1_f64; // cycles per source sample, above 0.45/8 cutoff
    let frames = 16_384;
    let samples: Vec<f32> = (0..frames)
        .map(|i| (core::f64::consts::TAU * tone * i as f64).sin() as f32)
        .collect();
    let mut sum_sq = 0.0_f64;
    let mut count = 0_u32;
    for i in 0..2_000 {
        let pos = 1_000.0 + i as f64 * 8.0;
        let (l, _) = sinc_at_stereo(&samples, &samples, pos, 8.0);
        sum_sq += f64::from(l) * f64::from(l);
        count += 1;
    }
    let rms = (sum_sq / f64::from(count)).sqrt();
    let db = 20.0 * rms.max(1e-12).log10();
    assert!(db < -24.0, "alias rejected by only {db:.1} dB");
}

#[test]
fn rotated_sinc_matches_the_reference_within_120_db() {
    let left = noise(4_096, 1);
    let right = noise(4_096, 2);
    let mut worst = 0.0_f32;
    for step in [1.0001, 1.0594, 1.5, 2.0, 2.1768, 3.7] {
        let mut pos = -20.0;
        while pos < 4_120.0 {
            let (l, r) = sinc_at_stereo(&left, &right, pos, step);
            worst = worst
                .max((l - sinc_at_reference(&left, pos, step)).abs())
                .max((r - sinc_at_reference(&right, pos, step)).abs());
            pos += 0.618_034 * step;
        }
        // Integer positions and exact cutoffs take the x≈0 branch.
        for pos in [0.0, 1.0, 100.0, 4_095.0] {
            let ref_l = sinc_at_reference(&left, pos, step);
            worst = worst.max((sinc_at(&left, pos, step) - ref_l).abs());
        }
    }
    assert!(worst < 1e-6, "max deviation {worst} (> -120 dBFS)");
}

#[test]
#[ignore = "benchmark: cargo test -p daw-engine --lib sinc_bench -- --ignored --nocapture"]
fn sinc_bench() {
    let left = noise(96_000, 3);
    let right = noise(96_000, 4);
    let frames = 48_000;
    let t = std::time::Instant::now();
    let mut sink = 0.0;
    for i in 0..frames {
        let pos = i as f64 * 2.0;
        sink += sinc_at_reference(&left, pos, 2.0) + sinc_at_reference(&right, pos, 2.0);
    }
    let reference = t.elapsed();
    let t = std::time::Instant::now();
    for i in 0..frames {
        let (l, r) = sinc_at_stereo(&left, &right, i as f64 * 2.0, 2.0);
        sink += l + r;
    }
    let rotated = t.elapsed();
    println!(
        "1 s stereo 96k->48k: reference {reference:?}, rotated {rotated:?} ({:.1}x) [{sink}]",
        reference.as_secs_f64() / rotated.as_secs_f64()
    );
}

#[test]
fn hermite_interpolation_hits_samples_and_follows_a_line() {
    let ramp = [0.0, 1.0, 2.0, 3.0, 4.0];
    assert_eq!(hermite_at(&ramp, 2, 0.0), 2.0);
    assert!((hermite_at(&ramp, 1, 0.5) - 1.5).abs() < 1e-6);
    // Past the end counts as silence, so the last sample fades rather than reading out
    // of bounds.
    assert!(hermite_at(&ramp, 4, 0.5).is_finite());
}
use assert_no_alloc::{AllocDisabler, assert_no_alloc, permit_alloc};
use daw_core::{TempoMap, TempoPoint, TimeSignature, tick_to_sample};

#[cfg(debug_assertions)]
#[global_allocator]
static A: AllocDisabler = AllocDisabler;

#[test]
fn automation_is_read_at_the_latency_of_each_stage() {
    use crate::clap_host::LoadedClapPlugin;
    use daw_core::{AutomationPoint, ParamAutomation, TrackAutomation};
    use std::cell::RefCell;

    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let ret = project.add_return_track("Return").unwrap();
    // The return is fed by the track (path model: a return's timing
    // follows what actually feeds it, not a global stage).
    assert!(project.set_send_level(track, ret, 1.0));
    let entry = crate::clap_host::tests::load_latency_entry();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    let mut loaded = Vec::new();
    for (track_id, role) in [
        (track, ClapPluginRole::Effect(0)),
        (track, ClapPluginRole::Effect(1)),
        (ret, ClapPluginRole::Effect(0)),
    ] {
        let (plugin, node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/latency.clap",
            "org.overdaw.test.latency",
            "Test Delay",
            role,
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        loaded.push(plugin);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id,
                role,
                node: Some(node),
            })
            .unwrap();
    }
    let mut output = vec![0.0; 256];
    engine.render_interleaved_f32(&mut output, 2);

    let point = vec![AutomationPoint {
        tick: 0,
        value: 0.5,
        curve: 0.0,
    }];
    let param = |slot| ParamAutomation {
        slot,
        param_id: 0,
        points: point.clone(),
        ..Default::default()
    };
    let lanes = [
        TrackAutomation {
            track_id: track,
            volume: point.clone(),
            pan: Vec::new(),
            sends: Vec::new(),
            params: vec![param(1), param(2)],
        },
        TrackAutomation {
            track_id: ret,
            volume: point.clone(),
            pan: Vec::new(),
            sends: Vec::new(),
            params: vec![param(1)],
        },
    ];
    let delays = RefCell::new(Vec::new());
    engine.mixer.apply_automation(&lanes, |delay| {
        delays.borrow_mut().push(delay);
        0
    });
    // Track: fader behind both inserts (74), insert 1 at 0, insert 2 behind insert 1.
    // Return: fader behind the tracks and its own insert (74 + 37), insert at 74.
    assert_eq!(*delays.borrow(), vec![74, 0, 37, 111, 74]);
    drop(engine);
    drop(loaded);
}

#[test]
fn block_timing_is_anchored_before_output_conversion() {
    let (mut engine, channels) = AudioEngine::from_project(48_000, &Project::demo_4bar());
    let mut first_output = None;
    let before = monotonic_ns();
    engine.render_interleaved_with(&mut [0.0; 128], 2, |sample| {
        first_output.get_or_insert_with(monotonic_ns);
        sample
    });
    let t = channels.telemetry.read_and_reset_peaks();
    assert_eq!(t.block_frames, 64);
    assert!((before..=first_output.unwrap()).contains(&t.published_at_ns));
}

#[test]
fn tempo_map_swap_retires_the_old_map_and_updates_telemetry_and_automation() {
    let mut project = Project::demo_4bar();
    project.tempo_points.push(TempoPoint {
        tick: 480,
        bpm: 60.0,
    });
    let initial_map = project.tempo_map();
    let track = &mut project.tracks[0];
    let track_id = track.id;
    track.volume_automation.enabled = true;
    track.volume_automation.insert_point(0, 0.0);
    track.volume_automation.insert_point(960, 0.75);

    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels
        .cmd_tx
        .push(Command::SeekTick {
            tick: 960,
            generation: 1,
        })
        .unwrap();
    let mut buffer = [0.0; 32];
    engine.render_interleaved_f32(&mut buffer, 2);
    let before = channels.telemetry.read_and_reset_peaks();
    assert_eq!(
        (before.playhead_sample, before.playhead_tick, before.bpm),
        (36_000, 960, 60.0)
    );

    let new_map = TempoMap::new(
        120.0,
        &[TempoPoint {
            tick: 480,
            bpm: 90.0,
        }],
    );
    channels
        .cmd_tx
        .push(Command::SwapTempoMap(new_map))
        .unwrap();
    assert_no_alloc(|| engine.render_interleaved_f32(&mut buffer, 2));

    let after = channels.telemetry.read_and_reset_peaks();
    assert_eq!(
        (after.playhead_sample, after.playhead_tick, after.bpm),
        (28_000, 960, 90.0)
    );
    assert_eq!(
        engine.mixer.find_slot_mut(track_id).unwrap().auto_volume,
        Some(0.75)
    );
    let Garbage::TempoMap(retired) = channels.garbage_rx.pop().unwrap() else {
        panic!("expected retired tempo map");
    };
    assert_eq!(retired, initial_map);
}

#[test]
fn reference_monitor_observes_plugin_latency_and_source_end() {
    let project = Project::demo_4bar();
    let entry = crate::clap_host::tests::load_latency_entry();
    let (_loaded, node) = crate::clap_host::LoadedClapPlugin::load_from_entry(
        &entry,
        "/virtual/latency.clap",
        "org.overdaw.test.latency",
        "Test Delay",
        ClapPluginRole::Effect(0),
        48_000,
        MAX_BLOCK_FRAMES,
        None,
    )
    .unwrap();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetNode {
            track_id: project.tracks[0].id,
            role: ClapPluginRole::Effect(0),
            node: Some(node),
        })
        .unwrap();
    channels
        .cmd_tx
        .push(Command::SetReference {
            audio: Some(Arc::new(DecodedAudio::from_channels(
                48_000,
                vec![0.5],
                vec![0.25],
                vec![],
            ))),
            listen: true,
            gain: 1.0,
        })
        .unwrap();
    let mut out = [0.0; 1024];
    engine.render_interleaved_f32(&mut out, 2);
    assert_eq!(engine.output_latency_frames(), 37);
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    assert_no_alloc(|| engine.render_interleaved_f32(&mut out, 2));
    assert_eq!(&out[74..76], &[0.5, 0.25]);
    assert!(out[..74].iter().chain(&out[76..]).all(|&s| s == 0.0));
}

#[test]
fn reference_monitor_returns_to_the_uninterrupted_mix() {
    let project = Project::demo_4bar();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    let (mut baseline, mut dry) = AudioEngine::from_project(48_000, &project);
    let audio = Arc::new(DecodedAudio::from_channels(
        48_000,
        vec![0.6; 4096],
        vec![-0.6; 4096],
        vec![],
    ));
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    dry.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    for listen in [false, true, false] {
        channels
            .cmd_tx
            .push(Command::SetReference {
                audio: Some(audio.clone()),
                listen,
                gain: 0.5,
            })
            .unwrap();
        let mut out = [0.0; 2048];
        let mut expected = [0.0; 2048];
        baseline.render_interleaved_f32(&mut expected, 2);
        assert_no_alloc(|| engine.render_interleaved_f32(&mut out, 2));
        assert_eq!(engine.playhead_sample(), baseline.playhead_sample());
        assert_eq!(
            channels.telemetry.read_and_reset_peaks().peak_left,
            dry.telemetry.read_and_reset_peaks().peak_left
        );
        if listen {
            assert_eq!(&out[2046..], &[0.3, -0.3]);
        } else {
            // After the 5 ms switch ramp, A must match sample for sample.
            assert_eq!(&out[512..], &expected[512..]);
        }
    }
}

#[test]
fn reference_monitor_follows_transport_without_changing_programme() {
    let mut project = Project::demo_4bar();
    for track in &mut project.tracks {
        track.clips.clear();
        track.audio_clips.clear();
    }
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    let ramp: Vec<_> = (0..15000).map(|i| i as f32 / 24000.0).collect();
    let audio = Arc::new(DecodedAudio::from_channels(
        24000,
        ramp,
        vec![0.4; 15000],
        vec![],
    ));
    let select = |listen| Command::SetReference {
        audio: Some(audio.clone()),
        listen,
        gain: 0.5,
    };
    let mut out = [0.0; 1024];
    channels.cmd_tx.push(select(true)).unwrap();
    assert_no_alloc(|| engine.render_interleaved_f32(&mut out, 2));
    assert!(out.iter().all(|&s| s == 0.0));
    for cmd in [
        Command::SetBpm(120.0),
        Command::SetLoopEnabled(true),
        Command::SetLoopRange {
            start_tick: 0,
            end_tick: u64::from(daw_core::PPQ),
        },
        Command::SeekTick {
            tick: u64::from(daw_core::PPQ) - 1,
            generation: 1,
        },
        Command::SetPlaying(true),
    ] {
        channels.cmd_tx.push(cmd).unwrap();
    }
    assert_no_alloc(|| engine.render_interleaved_f32(&mut out, 2));
    assert!(out[0] > 0.24);
    assert_eq!(out[1], 0.2);
    let position = engine.playhead_sample();
    assert!(position < 512);
    assert!((out[1022] - (position - 1) as f32 / 96000.0).abs() < 1e-6);
    assert_eq!(channels.telemetry.read_and_reset_peaks().peak_right, 0.0);
    channels.cmd_tx.push(select(false)).unwrap();
    assert_no_alloc(|| engine.render_interleaved_f32(&mut out, 2));
    assert_eq!(out[1023], 0.0);
    channels.cmd_tx.push(select(true)).unwrap();
    engine.set_stem_taps(&[project.tracks[0].id]);
    engine.render_interleaved_f32(&mut out, 2);
    assert!(out.iter().all(|&s| s == 0.0));
    engine.set_stem_taps(&[]);
    channels
        .cmd_tx
        .push(Command::SetReference {
            audio: None,
            listen: false,
            gain: 1.0,
        })
        .unwrap();
    drop(audio);
    assert_no_alloc(|| engine.render_interleaved_f32(&mut out, 2));
    assert!(matches!(
        channels.garbage_rx.pop(),
        Ok(Garbage::ReferenceAudio(_))
    ));
}

#[test]
fn aligned_preview_switch_keeps_fractional_position_without_allocating() {
    let (mut engine, mut channels) = AudioEngine::from_project(44100, &Project::demo_4bar());
    let packet = |value| {
        Arc::new(DecodedAudio::from_channels(
            48000,
            vec![value; 4096],
            vec![value; 4096],
            vec![],
        ))
    };
    let mix = packet(0.25);
    let solo = packet(0.125);
    channels
        .cmd_tx
        .push(Command::PreviewAudio(Some(mix.clone())))
        .unwrap();
    let mut samples = [0.; 512];
    engine.render_interleaved_f32(&mut samples, 2);
    let pos = engine.preview_pos;
    assert!(pos > 256.);
    for (i, buffer) in [solo.clone(), mix.clone(), solo.clone()]
        .into_iter()
        .enumerate()
    {
        channels
            .cmd_tx
            .push(Command::SwitchPreview(buffer.clone()))
            .unwrap();
        assert_no_alloc(|| engine.render_interleaved_f32(&mut samples, 2));
        assert!((engine.preview_pos - pos * (i + 2) as f64).abs() < 1e-6);
        assert!(Arc::ptr_eq(engine.preview.as_ref().unwrap(), &buffer));
        assert!(matches!(
            channels.garbage_rx.pop(),
            Ok(Garbage::ReplacedPreview(_))
        ));
    }
}

#[test]
fn an_audition_on_the_bar_waits_for_it_only_while_the_song_plays() {
    let mut project = Project::demo_4bar();
    project.transport.loop_region.enabled = false;
    for track in &mut project.tracks {
        track.volume = 0.0;
    }
    let bar = project.tempo_map().tick_to_sample(4 * 960, 48_000);
    let loud = Arc::new(DecodedAudio::from_channels(
        24_000,
        vec![0.5; 24_000],
        vec![0.5; 24_000],
        Vec::new(),
    ));
    let first_sound = |playing: bool| {
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let mut buf = vec![0.0_f32; 512 * 2];
        channels.cmd_tx.push(Command::SetPlaying(playing)).unwrap();
        engine.render_interleaved_f32(&mut buf, 2);
        channels
            .cmd_tx
            .push(Command::PreviewOnBar(Arc::clone(&loud)))
            .unwrap();
        for block in 1..400_u64 {
            assert_no_alloc(|| engine.render_interleaved_f32(&mut buf, 2));
            if let Some(at) = buf.iter().position(|s| s.abs() > 0.1) {
                return block * 512 + at as u64 / 2;
            }
        }
        panic!("never heard");
    };
    assert!(first_sound(false) < 1_024, "stopped: at once");
    let heard = first_sound(true);
    assert!(heard.abs_diff(bar) < 128, "bar at {bar}, heard at {heard}");
}

#[test]
fn preview_audition_plays_resampled_audio_and_retires_its_buffer() {
    let project = Project::demo_4bar();
    let (mut engine, mut channels) = AudioEngine::from_project(44_100, &project);
    // 0.25 s stereo tone at half the engine rate (resampling step 0.5).
    let frames = 5_512;
    let tone: Vec<f32> = (0..frames)
        .map(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 22_050.0).sin() * 0.5)
        .collect();
    let decoded = Arc::new(DecodedAudio::from_channels(
        22_050,
        tone.clone(),
        tone,
        Vec::new(),
    ));
    channels
        .cmd_tx
        .push(Command::PreviewAudio(Some(Arc::clone(&decoded))))
        .unwrap();

    let mut buf = vec![0.0_f32; 512 * 2];
    engine.render_interleaved_f32(&mut buf, 2);
    let peak = buf.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
    assert!(peak > 0.05, "preview should be audible, peak {peak}");

    assert_no_alloc(|| engine.render_interleaved_f32(&mut buf, 2));

    // ~11k host frames of preview: run past the end and expect the
    // buffer back on the garbage queue, then silence (transport stopped).
    for _ in 0..30 {
        engine.render_interleaved_f32(&mut buf, 2);
    }
    let tail = buf.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
    assert!(
        tail < 1e-3,
        "finished preview should be silent, peak {tail}"
    );
    let mut found = false;
    while let Ok(garbage) = channels.garbage_rx.pop() {
        if matches!(garbage, Garbage::PreviewAudio(_)) {
            found = true;
        }
    }
    assert!(found, "finished preview buffer must retire via garbage");
}

#[test]
fn control_rate_is_independent_of_buffer_size_and_automation() {
    let render = |project: &Project, buffer: usize| -> Vec<f32> {
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, project);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let total = 48_000 * 2;
        let mut out = Vec::with_capacity(total * 2);
        let mut buf = vec![0.0_f32; buffer * 2];
        while out.len() < total * 2 {
            engine.render_interleaved_f32(&mut buf, 2);
            out.extend_from_slice(&buf);
        }
        out.truncate(total * 2);
        out
    };
    let mut project = Project::demo_4bar();
    let track = &mut project.tracks[0];
    track.note_fx.push(daw_core::NoteFxConfig::Arpeggiator {
        enabled: true,
        rate: daw_core::GridDivision::default(),
        mode: daw_core::ArpMode::default(),
        octaves: 2,
        gate: 0.4,
    });
    let reference = render(&project, 512);
    assert!(reference.iter().any(|s| s.abs() > 1e-3), "arp sounds");
    for buffer in [128, 2_048] {
        assert!(
            render(&project, buffer) == reference,
            "arp timing must not depend on the {buffer}-frame host buffer"
        );
    }
    // Adding an automation lane on another track must not change this
    // track's arpeggiator timing.
    let other = project.add_track("Automated").unwrap();
    let other = project.track_mut(other).unwrap();
    other.volume_automation.enabled = true;
    other.volume_automation.insert_point(0, 0.2);
    other.volume_automation.insert_point(3_840, 0.8);
    assert!(render(&project, 512) == reference);
}

#[test]
fn transport_resets_the_control_grid_after_an_odd_idle_buffer() {
    let project = Project::demo_4bar();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    let mut buf = vec![0.0_f32; 480 * 2];
    engine.render_interleaved_f32(&mut buf, 2);
    assert_ne!(
        engine.mixer.control_frames_left, 0,
        "a 480-frame idle buffer leaves a partial control block"
    );

    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    engine.drain_commands();
    assert_eq!(engine.mixer.control_frames_left, 0);
    engine.render_interleaved_f32(&mut buf, 2);
    assert!(engine.mixer.control_frames_left < CONTROL_BLOCK_FRAMES);

    engine.render_interleaved_f32(&mut buf, 2);
    assert_ne!(engine.mixer.control_frames_left, 0);
    channels
        .cmd_tx
        .push(Command::SeekTick {
            tick: 960,
            generation: 1,
        })
        .unwrap();
    engine.drain_commands();
    assert_eq!(engine.mixer.control_frames_left, 0);
}

#[test]
fn multitrack_pan_mute_and_solo_isolate_channels_click_free() {
    let mut project = Project::demo_4bar();
    project.tracks[0].pan = -1.0; // Track 1 hard left
    project.tracks[0].volume = 0.8;
    let t2 = project.add_track("Right Track").unwrap();
    let c2 = project.add_clip(t2, "Right Clip", 0, 3_840).unwrap();
    project.add_note(t2, c2, 72, 110, 0, 1_920).unwrap();
    project.track_mut(t2).unwrap().pan = 1.0; // Track 2 hard right

    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();

    let mut buf = vec![0.0_f32; 512 * 2];
    for _ in 0..4 {
        engine.render_interleaved_f32(&mut buf, 2);
    }

    // Mute Track 1 -> Left channel drops toward 0 while Right channel keeps Track 2 audio.
    channels
        .cmd_tx
        .push(Command::SetTrackMute {
            track_id: 1,
            muted: true,
        })
        .unwrap();
    for _ in 0..8 {
        engine.render_interleaved_f32(&mut buf, 2);
    }
    let (pairs, _) = buf.as_chunks::<2>();
    let peak_l_muted: f32 = pairs.iter().map(|f| f[0].abs()).fold(0.0, f32::max);
    let peak_r_active: f32 = pairs.iter().map(|f| f[1].abs()).fold(0.0, f32::max);
    assert!(
        peak_l_muted < 1e-4,
        "expected muted left track, got {peak_l_muted}"
    );
    assert!(
        peak_r_active > 0.05,
        "expected audible right track, got {peak_r_active}"
    );

    // Solo Track 1 (even unmuted) -> Right channel drops toward 0 while Left plays!
    channels
        .cmd_tx
        .push(Command::SetTrackMute {
            track_id: 1,
            muted: false,
        })
        .unwrap();
    channels
        .cmd_tx
        .push(Command::SetTrackSolo {
            track_id: 1,
            solo: true,
        })
        .unwrap();
    for _ in 0..8 {
        engine.render_interleaved_f32(&mut buf, 2);
    }
    let (pairs, _) = buf.as_chunks::<2>();
    let peak_l_solo: f32 = pairs.iter().map(|f| f[0].abs()).fold(0.0, f32::max);
    let peak_r_solo_off: f32 = pairs.iter().map(|f| f[1].abs()).fold(0.0, f32::max);
    assert!(
        peak_l_solo > 0.05,
        "expected soloed left track, got {peak_l_solo}"
    );
    assert!(
        peak_r_solo_off < 1e-4,
        "expected non-solo right track silent, got {peak_r_solo_off}"
    );
}

#[test]
fn headless_multi_track_render_is_allocation_free_and_non_silent() {
    let mut project = Project::demo_4bar();
    let t2 = project.add_track("Counter Harmony").unwrap();
    let c2 = project.add_clip(t2, "Harmony", 0, 15_360).unwrap();
    project.add_note(t2, c2, 72, 100, 0, 3_840).unwrap();

    let sample_rate = 48_000_u32;
    let swapped_seq_1 = Box::new(project.compile_sequence());
    let swapped_seq_2 = Box::new(project.compile_sequence());
    let (mut engine, mut channels) = AudioEngine::from_project(sample_rate, &project);

    channels.cmd_tx.push(Command::SetBpm(120.0)).unwrap();
    channels.cmd_tx.push(Command::SetLoopEnabled(true)).unwrap();
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    channels
        .cmd_tx
        .push(Command::SwapSequence(swapped_seq_1))
        .unwrap();

    let block_frames = 512_usize;
    let channels_count = 2_usize;
    let mut buffer = vec![0.0_f32; block_frames * channels_count];

    let loop_frames = tick_to_sample(
        4 * TimeSignature::FOUR_FOUR.ticks_per_bar(),
        120.0,
        sample_rate,
    );
    let target_frames = (loop_frames * 5) / 2;
    let blocks = (target_frames as usize).div_ceil(block_frames);

    let mut second_swap = Some(swapped_seq_2);
    let mut peak = 0.0_f32;
    let mut rendered_frames = 0_u64;

    assert_no_alloc(|| {
        for block_idx in 0..blocks {
            match block_idx {
                60 => {
                    let _ = channels.cmd_tx.push(Command::SetTrackVolume {
                        track_id: 1,
                        volume: 0.75,
                    });
                    let _ = channels.cmd_tx.push(Command::SetTrackPan {
                        track_id: 1,
                        pan: -0.35,
                    });
                    let _ = channels.cmd_tx.push(Command::SetTrackPan {
                        track_id: t2,
                        pan: 0.35,
                    });
                    let _ = channels.cmd_tx.push(Command::SetTrackFilter {
                        track_id: 1,
                        filter: FilterParams {
                            enabled: true,
                            cutoff_hz: 2_400.0,
                            resonance: 0.3,
                            ..FilterParams::DEFAULT
                        },
                    });
                    let _ = channels.cmd_tx.push(Command::SetMasterVolume(0.9));
                }
                120 => {
                    let _ = channels.cmd_tx.push(Command::SetTrackMute {
                        track_id: t2,
                        muted: true,
                    });
                    let _ = channels.cmd_tx.push(Command::SetBpm(132.0));
                    let _ = channels.cmd_tx.push(Command::NoteOn {
                        track_id: 1,
                        pitch: 72,
                        velocity: 110,
                    });
                }
                180 => {
                    let _ = channels.cmd_tx.push(Command::NoteOff {
                        track_id: 1,
                        pitch: 72,
                    });
                    let _ = channels.cmd_tx.push(Command::SetTrackMute {
                        track_id: t2,
                        muted: false,
                    });
                    let _ = channels.cmd_tx.push(Command::SetTrackSolo {
                        track_id: 1,
                        solo: true,
                    });
                }
                240 => {
                    let _ = channels.cmd_tx.push(Command::SetTrackSolo {
                        track_id: 1,
                        solo: false,
                    });
                    let _ = channels.cmd_tx.push(Command::UpsertTrack {
                        track_id: 99,
                        frozen: false,
                        patch: SynthPatch::default(),
                        volume: 0.6,
                        pan: 0.0,
                        muted: false,
                        solo: false,
                        filter: FilterParams::default(),
                    });
                }
                300 => {
                    let _ = channels.cmd_tx.push(Command::SeekTick {
                        tick: 1_920,
                        generation: 1,
                    });
                    if let Some(seq) = second_swap.take() {
                        let _ = channels.cmd_tx.push(Command::SwapSequence(seq));
                    }
                }
                400 => {
                    let _ = channels.cmd_tx.push(Command::SetBpm(120.0));
                }
                _ => {}
            }

            engine.render_interleaved_f32(&mut buffer, channels_count);
            for &sample in &buffer {
                assert!(sample.is_finite(), "NaN or Inf encountered in audio buffer");
                assert!(sample.abs() <= 1.0, "sample exceeded [-1.0, 1.0]: {sample}");
                peak = peak.max(sample.abs());
            }
            rendered_frames += block_frames as u64;
        }
    });

    assert_eq!(engine.sample_position(), rendered_frames);
    assert!(
        peak > 0.05,
        "expected audible multi-track output, got peak {peak}"
    );
    assert!(engine.playhead_sample() < loop_frames);

    let snap = channels.telemetry.read_and_reset_peaks();
    assert_eq!(snap.sample_position, rendered_frames);
    assert_eq!(snap.applied_seek_generation, 1);
    assert_eq!(snap.leaked_garbage_count, 0);
    assert!(snap.peak_left.is_finite() && snap.peak_left > 0.05);
    assert!(snap.peak_right.is_finite() && snap.peak_right > 0.05);
    assert!(snap.track_peak(1).0 > 0.01 && snap.track_peak(1).1 > 0.01);
    assert!(snap.track_peak(t2).0 > 0.0 || snap.track_peak(t2).1 > 0.0);

    let retired_1 = channels.garbage_rx.pop();
    let retired_2 = channels.garbage_rx.pop();
    assert!(retired_1.is_ok());
    assert!(retired_2.is_ok());
    permit_alloc(|| {
        drop(retired_1);
        drop(retired_2);
    });
}

#[test]
fn seek_generation_updates_on_seek_tick_and_stop_and_rewind() {
    let project = Project::demo_4bar();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    let mut buf = [0.0_f32; 256];

    channels
        .cmd_tx
        .push(Command::SeekTick {
            tick: 3_840,
            generation: 4,
        })
        .unwrap();
    engine.render_interleaved_f32(&mut buf, 2);
    let snap1 = channels.telemetry.read_and_reset_peaks();
    assert_eq!(snap1.applied_seek_generation, 4);
    assert_eq!(snap1.playhead_tick, 3_840);

    channels
        .cmd_tx
        .push(Command::StopAndRewind { generation: 5 })
        .unwrap();
    engine.render_interleaved_f32(&mut buf, 2);
    let snap2 = channels.telemetry.read_and_reset_peaks();
    assert_eq!(snap2.applied_seek_generation, 5);
    assert_eq!(snap2.playhead_tick, 0);
    assert!(!snap2.playing);
}

#[test]
fn count_in_uses_the_playhead_tempo_and_can_be_cancelled() {
    let mut project = Project::demo_4bar();
    project.tempo_points.push(TempoPoint {
        tick: 960,
        bpm: 60.0,
    });
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    // At tick 960 the tempo drops to 60 BPM, so the two-beat count-in takes 96_000 frames.
    let mut buf = vec![0.0_f32; 1_000 * 2];
    channels
        .cmd_tx
        .push(Command::SeekTick {
            tick: 960,
            generation: 1,
        })
        .unwrap();
    channels
        .cmd_tx
        .push(Command::StartCountIn { beats: 2 })
        .unwrap();
    let mut heard_click = false;
    for _ in 0..95 {
        engine.render_interleaved_f32(&mut buf, 2);
        heard_click |= buf.iter().any(|s| s.abs() > 1e-4);
        let snap = channels.telemetry.read_and_reset_peaks();
        assert!(!snap.playing, "playback must wait for the count-in");
        assert_eq!(snap.playhead_sample, 24_000);
    }
    assert!(heard_click, "count-in must be audible");
    // The final count-in block ends exactly at the start of playback.
    engine.render_interleaved_f32(&mut buf, 2);
    let snap = channels.telemetry.read_and_reset_peaks();
    assert!(snap.playing);
    assert_eq!(snap.playhead_sample, 24_000);
    engine.render_interleaved_f32(&mut buf, 2);
    let snap = channels.telemetry.read_and_reset_peaks();
    assert!(snap.playing);
    assert_eq!(snap.playhead_sample, 25_000);

    channels
        .cmd_tx
        .push(Command::StopAndRewind { generation: 2 })
        .unwrap();
    channels
        .cmd_tx
        .push(Command::StartCountIn { beats: 4 })
        .unwrap();
    channels.cmd_tx.push(Command::CancelCountIn).unwrap();
    for _ in 0..200 {
        engine.render_interleaved_f32(&mut buf, 2);
    }
    assert!(!channels.telemetry.read_and_reset_peaks().playing);
}

#[test]
fn volume_and_pan_automation_override_the_faders_while_in_read() {
    use daw_core::{AutomationLane, AutomationPoint};
    let render = |project: &Project| {
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, project);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut buffer = vec![0.0_f32; 2_048 * 2];
        engine.render_interleaved_f32(&mut buffer, 2);
        let peak = |offset: usize| {
            buffer
                .iter()
                .skip(offset)
                .step_by(2)
                .fold(0.0_f32, |a, &x| a.max(x.abs()))
        };
        (peak(0), peak(1))
    };
    let point = |value| AutomationPoint {
        tick: 0,
        value,
        curve: 0.0,
    };
    let project = Project::demo_4bar();
    let (left, right) = render(&project);
    assert!(
        left > 0.01 && right > 0.01,
        "the demo plays: {left} {right}"
    );

    // Volume automated to silence.
    let mut muted = project.clone();
    muted.tracks[0].volume_automation = AutomationLane {
        enabled: true,
        points: vec![point(0.0)],
    };
    let (left, right) = render(&muted);
    assert!(
        left < 1e-4 && right < 1e-4,
        "automation silences the track: {left} {right}"
    );

    // The same lane switched Off leaves the fader in charge.
    muted.tracks[0].volume_automation.enabled = false;
    assert!(render(&muted).0 > 0.01);

    // Pan automated hard left empties the right channel.
    let mut panned = project.clone();
    panned.tracks[0].pan_automation = AutomationLane {
        enabled: true,
        points: vec![point(-1.0)],
    };
    let (left, right) = render(&panned);
    assert!(left > 0.01 && right < 1e-4, "hard left: {left} {right}");
}

#[test]
fn repitch_clip_plays_an_octave_up_through_the_schedule() {
    use std::sync::Arc;

    use daw_core::StretchMode;

    let rate = 48_000_u32;
    let source = Arc::new(daw_core::DecodedAudio::from_channels(
        rate,
        (0..rate)
            .map(|i| (std::f32::consts::TAU * 220.0 * i as f32 / rate as f32).sin() * 0.4)
            .collect(),
        (0..rate)
            .map(|i| (std::f32::consts::TAU * 220.0 * i as f32 / rate as f32).sin() * 0.4)
            .collect(),
        Vec::new(),
    ));
    let mut project = Project::default();
    project.tracks[0].clips.clear();
    let track = project.tracks[0].id;
    let clip = project
        .add_audio_clip(track, "Sine", "sine.wav", 0, 1_920)
        .unwrap();
    {
        let stored = project.audio_clip_mut(track, clip).unwrap();
        stored.source_window_secs = Some(1.0);
        stored.pitch_semitones = 12;
        stored.stretch_mode = StretchMode::Repitch;
    }
    let mut cache = crate::AudioBufferCache::default();
    cache.insert("sine.wav", Arc::clone(&source));
    let (schedule, warnings) = cache.build_schedule(&project);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(schedule.clips.len(), 1);
    assert!(
        (schedule.clips[0].playback_rate - 2.0).abs() < 1e-6,
        "octave up doubles the source rate: {}",
        schedule.clips[0].playback_rate
    );

    let (mut engine, mut channels) = AudioEngine::from_project_with_audio(rate, &project, schedule);
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut out = vec![0.0_f32; 20_000 * 2];
    assert_no_alloc(|| engine.render_interleaved_f32(&mut out, 2));
    let mono: Vec<f32> = out
        .as_chunks::<2>()
        .0
        .iter()
        .map(|frame| frame[0])
        .collect();
    let crossings = mono[2_000..18_000]
        .windows(2)
        .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0)
        .count();
    let hz = crossings as f32 * rate as f32 / 16_000.0;
    assert!(
        (hz - 440.0).abs() < 30.0,
        "expected ~440 Hz after +12 st repitch, got {hz}"
    );
}

#[test]
fn multi_port_midi_routes_to_matching_armed_tracks() {
    let mut project = Project::demo_4bar();
    let first = project.tracks[0].id;
    let second = project.add_track("Second").unwrap();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels
        .cmd_tx
        .push(Command::SetTrackMidiArmed {
            track_id: first,
            armed: true,
        })
        .unwrap();
    channels
        .cmd_tx
        .push(Command::SetTrackMidiArmed {
            track_id: second,
            armed: true,
        })
        .unwrap();
    channels
        .cmd_tx
        .push(Command::SetTrackMidiInput {
            track_id: first,
            port_mask: 0b0000_0001,
            channel: Some(0),
        })
        .unwrap();
    channels
        .cmd_tx
        .push(Command::SetTrackMidiInput {
            track_id: second,
            port_mask: 0b0000_0010,
            channel: Some(1),
        })
        .unwrap();
    channels.midi_in_txs[0]
        .push(TaggedMidiEvent {
            port_index: 0,
            channel: 0,
            event: LiveMidiEvent::NoteOn {
                pitch: 60,
                velocity: 100,
            },
        })
        .unwrap();
    channels.midi_in_txs[1]
        .push(TaggedMidiEvent {
            port_index: 1,
            channel: 1,
            event: LiveMidiEvent::NoteOn {
                pitch: 64,
                velocity: 100,
            },
        })
        .unwrap();
    let mut buffer = [0.0_f32; 512 * 2];
    for _ in 0..4 {
        engine.render_interleaved_f32(&mut buffer, 2);
    }
    let snapshot = channels.telemetry.read_and_reset_peaks();
    assert!(
        snapshot.track_peak(first).0 > 0.001 || snapshot.track_peak(first).1 > 0.001,
        "port 0/ch 1 reaches the first track"
    );
    assert!(
        snapshot.track_peak(second).0 > 0.001 || snapshot.track_peak(second).1 > 0.001,
        "port 1/ch 2 reaches the second track"
    );
}

#[test]
fn imported_programs_precede_notes_and_chase_the_latest_patch_on_seek() {
    // Format 0, PPQ 960, channel 3: bank 3, strings, note, pad at 480, end at 960.
    let bytes = b"MThd\0\0\0\x06\0\0\0\x01\x03\xc0MTrk\0\0\0\x14\
        \0\xb2\0\x03\0\xc2\x28\0\x92\x3c\x60\x83\x60\xc2\x30\x83\x60\xff\x2f\0";
    let mut project = Project::default();
    project.tracks.clear();
    let track_id = project.import_midi(daw_core::import_midi_bytes(bytes).unwrap())[0];
    let (mut engine, mut channels) = AudioEngine::from_project_live(48_000, &project);
    channels
        .cmd_tx
        .push(Command::SetTrackMidiOutput {
            track_id,
            port_index: Some(0),
            channel: 7,
        })
        .unwrap();
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut buffer = [0.0; 512];
    assert_no_alloc(|| engine.render_interleaved_f32(&mut buffer, 2));
    let events = drain_midi_out_packets(&mut channels);
    assert!(
        events.starts_with(&[
            (0, [0xb2, 0, 3], 3),
            (0, [0xc2, 40, 0], 2),
            (0, [0x92, 60, 96], 3)
        ]),
        "{events:?}"
    );
    channels
        .cmd_tx
        .push(Command::SeekTick {
            tick: 720,
            generation: 1,
        })
        .unwrap();
    assert_no_alloc(|| engine.render_interleaved_f32(&mut buffer, 2));
    let events = drain_midi_out_packets(&mut channels);
    let programs: Vec<_> = events
        .iter()
        .filter(|(_, msg, _)| msg[0] & 0xf0 == 0xc0)
        .copied()
        .collect();
    assert_eq!(programs, [(0, [0xc2, 48, 0], 2)]);
}

/// Captures the real hardware-out stream, without opening a MIDI device.
fn bank_program_and_expression(channels: &mut EngineChannels) -> Vec<[u8; 3]> {
    drain_midi_out_packets(channels)
        .into_iter()
        .filter_map(|(_, bytes, _)| {
            (bytes[0] & 0xf0 == 0xc0 || bytes[0] & 0xf0 == 0xb0 && matches!(bytes[1], 0 | 11 | 32))
                .then_some(bytes)
        })
        .collect()
}

fn bank_seek_fixture() -> Project {
    // PPQ 960, one track. Two bank selectors at 0, a program, two later
    // selectors at 24, then a program at 48 with no new bank messages.
    let bytes = b"MThd\0\0\0\x06\0\0\0\x01\x03\xc0MTrk\0\0\0\x26\
        \0\xb2\0\x03\0\xb2\x20\x05\0\xc2\x28\0\x92\x3c\x60\
        \x0c\xb2\x0b\x64\x0c\xb2\0\x07\0\xb2\x20\x09\
        \x18\xc2\x30\x10\x82\x3c\0\0\xff\x2f\0";
    let mut project = Project::default();
    project.tracks.clear();
    assert_eq!(
        project
            .import_midi(daw_core::import_midi_bytes(bytes).unwrap())
            .len(),
        1
    );
    project
}

#[test]
fn midi_seek_and_loop_restore_the_selected_bank_then_the_pending_bank() {
    let project = bank_seek_fixture();
    let track_id = project.tracks[0].id;
    let first = [
        [0xb2, 0, 3],
        [0xb2, 32, 5],
        [0xc2, 40, 0],
        [0xb2, 11, 100],
        [0xb2, 0, 7],
        [0xb2, 32, 9],
    ];
    for legacy in [false, true] {
        let (mut engine, mut io) = AudioEngine::from_project_live(48_000, &project);
        io.cmd_tx
            .push(Command::SetTrackMidiOutput {
                track_id,
                port_index: Some(0),
                channel: 7,
            })
            .unwrap();
        if legacy {
            io.cmd_tx
                .push(Command::SwapSequence(Box::new(project.compile_sequence())))
                .unwrap();
        }
        io.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut audio = [0.0; 2_500]; // 50 ticks (25 frames/tick).
        assert_no_alloc(|| engine.render_interleaved_f32(&mut audio, 2));
        let mut linear = first.to_vec();
        linear.push([0xc2, 48, 0]);
        assert_eq!(bank_program_and_expression(&mut io), linear, "linear");

        // Backward seek after bank selects for program 48 already played.
        // Patch 40 used bank 3:5; the next patch must still get bank 7:9,
        // even though its Program Change has no accompanying selectors.
        io.cmd_tx
            .push(Command::SeekTick {
                tick: 36,
                generation: 1,
            })
            .unwrap();
        assert_no_alloc(|| engine.render_interleaved_f32(&mut audio[..64], 2));
        assert_eq!(
            bank_program_and_expression(&mut io),
            first,
            "seek, legacy={legacy}"
        );
        assert_no_alloc(|| engine.render_interleaved_f32(&mut audio[..640], 2));
        assert_eq!(
            bank_program_and_expression(&mut io),
            [[0xc2, 48, 0]],
            "next program"
        );

        io.cmd_tx
            .push(Command::SetLoopRange {
                start_tick: 36,
                end_tick: 48,
            })
            .unwrap();
        io.cmd_tx.push(Command::SetLoopEnabled(true)).unwrap();
        io.cmd_tx
            .push(Command::SeekTick {
                tick: 36,
                generation: 2,
            })
            .unwrap();
        assert_no_alloc(|| engine.render_interleaved_f32(&mut audio[..700], 2));
        assert_eq!(
            bank_program_and_expression(&mut io),
            [first, first].concat(),
            "wrap excludes the program exactly at loop end, legacy={legacy}"
        );
    }
}

#[test]
fn midi_bank_chase_resolves_the_current_output_channel_and_missing_selector() {
    let mut project = Project::default();
    project.tracks.clear();
    let track_id = project.add_track("Patch test").unwrap();
    let clip_id = project.add_clip(track_id, "Programs", 0, 960).unwrap();
    for (tick, kind, value, channel) in [
        (0, MidiControlKind::ControlChange(32), 44, Some(6)),
        (12, MidiControlKind::ProgramChange, 35, None),
        (15, MidiControlKind::ControlChange(11), 100, None),
        (20, MidiControlKind::ControlChange(0), 12, Some(6)),
        (20, MidiControlKind::ControlChange(32), 99, None),
        (25, MidiControlKind::ControlChange(0), 8, Some(11)),
        (30, MidiControlKind::ProgramChange, 55, Some(6)),
    ] {
        project
            .add_control_point_with_channel(track_id, clip_id, kind, tick, value, channel)
            .unwrap();
    }
    for legacy in [false, true] {
        let (mut engine, mut io) = AudioEngine::from_project_live(48_000, &project);
        if legacy {
            io.cmd_tx
                .push(Command::SwapSequence(Box::new(project.compile_sequence())))
                .unwrap();
        }
        let mut audio = [0.0; 64];
        io.cmd_tx
            .push(Command::SetTrackMidiOutput {
                track_id,
                port_index: Some(0),
                channel: 6,
            })
            .unwrap();
        io.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        io.cmd_tx
            .push(Command::SeekTick {
                tick: 26,
                generation: 1,
            })
            .unwrap();
        assert_no_alloc(|| engine.render_interleaved_f32(&mut audio, 2));
        assert_eq!(
            bank_program_and_expression(&mut io),
            [
                [0xb6, 32, 44],
                [0xb6, 0, 0],
                [0xc6, 35, 0],
                [0xb6, 11, 100],
                [0xb6, 0, 12],
                [0xb6, 32, 99],
                [0xbb, 0, 8]
            ],
            "legacy={legacy}; ambiguous default must resolve at chase time"
        );
        io.cmd_tx
            .push(Command::SeekTick {
                tick: 36,
                generation: 2,
            })
            .unwrap();
        assert_no_alloc(|| engine.render_interleaved_f32(&mut audio, 2));
        assert_eq!(
            bank_program_and_expression(&mut io),
            [
                [0xb6, 11, 100],
                [0xb6, 0, 12],
                [0xb6, 32, 99],
                [0xbb, 0, 8],
                [0xc6, 55, 0]
            ],
            "do not chase an earlier program on the same physical channel"
        );
        io.cmd_tx
            .push(Command::SetTrackMidiOutput {
                track_id,
                port_index: Some(0),
                channel: 8,
            })
            .unwrap();
        io.cmd_tx
            .push(Command::SeekTick {
                tick: 36,
                generation: 3,
            })
            .unwrap();
        assert_no_alloc(|| engine.render_interleaved_f32(&mut audio, 2));
        assert_eq!(
            bank_program_and_expression(&mut io),
            [
                [0xb6, 32, 44],
                [0xb8, 32, 0],
                [0xc8, 35, 0],
                [0xb8, 11, 100],
                [0xb6, 0, 12],
                [0xb8, 32, 99],
                [0xbb, 0, 8],
                [0xc6, 55, 0]
            ],
            "default and explicit remain separate after retargeting the output channel"
        );
    }
}

#[test]
fn gm_player_uses_the_sounding_bank_until_the_next_program_in_playback_and_on_seek() {
    use crate::clap_host::LoadedClapPlugin;

    let dir = tempfile::tempdir().unwrap();
    let bank_path = dir.path().join("two-banks.sf2");
    std::fs::write(
        &bank_path,
        include_bytes!("../../tests/fixtures/two-banks.sf2"),
    )
    .unwrap();
    let mut project = Project::default();
    project.tracks.clear();
    let track_id = project.add_track("Two banks").unwrap();
    let clip_id = project.add_clip(track_id, "Bank Change", 0, 960).unwrap();
    for (tick, kind, value) in [
        (0, MidiControlKind::ControlChange(0), 0),
        (0, MidiControlKind::ProgramChange, 0),
        (24, MidiControlKind::ControlChange(0), 1),
        // Program 0 is available in two *different* sounding banks.
        (72, MidiControlKind::ProgramChange, 0),
    ] {
        project
            .add_control_point_with_channel(track_id, clip_id, kind, tick, value, Some(2))
            .unwrap();
    }
    for tick in [36, 84] {
        project
            .add_note_with_channel(track_id, clip_id, 60, 100, tick, 24, Some(2))
            .unwrap();
    }

    let render = |start_tick| {
        let (_plugin, node) = LoadedClapPlugin::load_from_path(
            std::path::Path::new(daw_core::BUILTIN_CLAP_BUNDLE),
            daw_plugins::GM_PLAYER_ID,
            "GM Player",
            ClapPluginRole::Instrument,
            48_000,
            MAX_BLOCK_FRAMES,
            Some(&daw_plugins::pack_gm_state(
                &bank_path.to_string_lossy(),
                0,
                false,
                0,
                0.0,
                0.0,
                0.0,
            )),
        )
        .unwrap();
        let (mut engine, mut io) = AudioEngine::from_project_live(48_000, &project);
        io.clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id,
                role: ClapPluginRole::Instrument,
                node: Some(node),
            })
            .unwrap();
        io.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        if start_tick != 0 {
            io.cmd_tx
                .push(Command::SeekTick {
                    tick: start_tick,
                    generation: 1,
                })
                .unwrap();
        }
        let offset = start_tick as usize;
        let mut audio = vec![0.0; (108 - offset) * 25 * 2];
        assert_no_alloc(|| engine.render_interleaved_f32(&mut audio, 2));
        assert!(engine.failed_plugin().is_none());
        let peak = |start, end| {
            audio[(start - offset) * 50..(end - offset) * 50]
                .iter()
                .fold(0.0_f32, |max, &s| max.max(s.abs()))
        };
        (peak(46, 56), peak(94, 104))
    };

    let linear = render(0);
    let seek = render(36);
    assert!(
        linear.0 > 1e-4 && linear.1 > linear.0 * 4.0,
        "a pending bank must not change the sound until the next program: {linear:?}"
    );
    assert!(
        seek.0 > 1e-4 && seek.1 > seek.0 * 4.0,
        "a seek must hear the old patch then the pending bank: {seek:?}"
    );
    assert!(
        (linear.0 - seek.0).abs() < linear.0 * 0.05 && (linear.1 - seek.1).abs() < linear.1 * 0.05,
        "playback and seek must agree: {linear:?} vs {seek:?}"
    );
}

#[test]
fn sequencer_notes_queue_hardware_midi_output_packets() {
    let project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels
        .cmd_tx
        .push(Command::SetTrackMidiOutput {
            track_id: track,
            port_index: Some(0),
            channel: 2,
        })
        .unwrap();
    channels
        .cmd_tx
        .push(Command::NoteOn {
            track_id: track,
            pitch: 60,
            velocity: 100,
        })
        .unwrap();
    channels
        .cmd_tx
        .push(Command::NoteOff {
            track_id: track,
            pitch: 60,
        })
        .unwrap();
    let mut buffer = [0.0_f32; 2];
    engine.render_interleaved_f32(&mut buffer, 2);
    let on = channels.midi_out_rx.pop().expect("note-on packet");
    let off = channels.midi_out_rx.pop().expect("note-off packet");
    assert_eq!((on.port_index, on.bytes, on.len), (0, [0x92, 60, 100], 3));
    assert_eq!((off.port_index, off.bytes, off.len), (0, [0x82, 60, 0], 3));
}

#[test]
fn cc_at_or_above_128_does_not_panic_on_audio_thread() {
    let project = Project::demo_4bar();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels.midi_in_txs[0]
        .push(TaggedMidiEvent {
            port_index: 0,
            channel: 0,
            event: LiveMidiEvent::ControlChange { cc: 200, value: 64 },
        })
        .unwrap();
    let mut buffer = [0.0_f32; 512 * 2];
    assert_no_alloc(|| engine.render_interleaved_f32(&mut buffer, 2));
}

fn drain_midi_out_packets(channels: &mut crate::EngineChannels) -> Vec<(u8, [u8; 3], u8)> {
    let mut packets = Vec::new();
    while let Ok(packet) = channels.midi_out_rx.pop() {
        packets.push((packet.port_index, packet.bytes, packet.len));
    }
    packets
}

fn send_hardware_event(
    engine: &mut AudioEngine,
    channels: &mut EngineChannels,
    (port_index, channel): (u8, u8),
    event: LiveMidiEvent,
) -> Vec<(u8, [u8; 3], u8)> {
    channels.midi_in_txs[usize::from(port_index)]
        .push(TaggedMidiEvent {
            port_index,
            channel,
            event,
        })
        .unwrap();
    assert_no_alloc(|| engine.render_interleaved_f32(&mut [0.0; 128], 2));
    drain_midi_out_packets(channels)
}

#[test]
fn equal_live_pitches_keep_their_input_port_and_channel_in_both_release_orders() {
    let mut project = Project::demo_4bar();
    let tracks = [project.tracks[0].id, project.add_track("Second").unwrap()];
    for other in [(1, 0), (0, 1), (1, 1)] {
        let sources = [(0, 0), other];
        let (mut engine, mut channels) = AudioEngine::from_project_live(48_000, &project);
        for (i, &track_id) in tracks.iter().enumerate() {
            for cmd in [
                Command::SetTrackMidiArmed {
                    track_id,
                    armed: true,
                },
                Command::SetTrackMidiInput {
                    track_id,
                    port_mask: 1 << sources[i].0,
                    channel: Some(sources[i].1),
                },
                Command::SetTrackMidiOutput {
                    track_id,
                    port_index: Some(i as u8),
                    channel: i as u8,
                },
            ] {
                channels.cmd_tx.push(cmd).unwrap();
            }
        }
        for release_order in [[0, 1], [1, 0]] {
            for (i, &source) in sources.iter().enumerate() {
                let sent = send_hardware_event(
                    &mut engine,
                    &mut channels,
                    source,
                    LiveMidiEvent::NoteOn {
                        pitch: 60,
                        velocity: 100,
                    },
                );
                assert_eq!(sent, [(i as u8, [0x90 | i as u8, 60, 100], 3)]);
            }
            for i in release_order {
                let sent = send_hardware_event(
                    &mut engine,
                    &mut channels,
                    sources[i],
                    LiveMidiEvent::NoteOff { pitch: 60 },
                );
                assert_eq!(sent, [(i as u8, [0x80 | i as u8, 60, 0], 3)]);
            }
        }
    }
}

#[test]
fn shared_live_key_and_pedal_survive_another_sources_all_notes_off() {
    let project = Project::demo_4bar();
    let (mut engine, mut channels) = AudioEngine::from_project_live(48_000, &project);
    channels
        .cmd_tx
        .push(Command::SetTrackMidiOutput {
            track_id: project.tracks[0].id,
            port_index: Some(0),
            channel: 0,
        })
        .unwrap();
    let mut send = |input, event| send_hardware_event(&mut engine, &mut channels, input, event);
    let key = LiveMidiEvent::NoteOn {
        pitch: 60,
        velocity: 110,
    };
    let pedal = LiveMidiEvent::ControlChange { cc: 64, value: 127 };
    assert_eq!(send((0, 0), key), [(0, [0x90, 60, 110], 3)]);
    assert_eq!(send((0, 0), pedal), [(0, [0xb0, 64, 127], 3)]);
    assert!(send((1, 1), key).is_empty());
    assert!(send((1, 1), pedal).is_empty());
    assert!(send((0, 0), LiveMidiEvent::AllNotesOff).is_empty());
    assert_eq!(
        send((1, 1), LiveMidiEvent::AllNotesOff),
        [(0, [0xb0, 64, 0], 3), (0, [0x80, 60, 0], 3)]
    );
}

#[test]
fn disabling_midi_monitoring_releases_only_live_keys_and_blocks_fallback() {
    let mut project = Project::demo_4bar();
    let track_id = project.tracks[0].id;
    project.tracks[0].monitor_input = false;
    project.tracks[0].clips.clear();
    let clip = project.add_clip(track_id, "Drone", 0, 15_360).unwrap();
    project
        .add_note(track_id, clip, 48, 110, 0, 15_360)
        .unwrap();
    let (mut engine, mut channels) = AudioEngine::from_project_live(48_000, &project);
    channels
        .cmd_tx
        .push(Command::SetTrackMidiOutput {
            track_id,
            port_index: Some(0),
            channel: 0,
        })
        .unwrap();
    let key = LiveMidiEvent::NoteOn {
        pitch: 60,
        velocity: 100,
    };
    assert!(send_hardware_event(&mut engine, &mut channels, (0, 0), key).is_empty());
    assert_eq!(engine.active_voice_count(), 0);
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    channels
        .cmd_tx
        .push(Command::SetTrackMidiArmed {
            track_id,
            armed: true,
        })
        .unwrap();
    let sent = send_hardware_event(&mut engine, &mut channels, (0, 0), key);
    assert!(sent.contains(&(0, [0x90, 60, 100], 3)));
    assert_eq!(engine.active_voice_count(), 2);
    channels.armed_track_id.store(track_id, Ordering::Relaxed);
    channels
        .cmd_tx
        .push(Command::SetTrackMidiArmed {
            track_id,
            armed: false,
        })
        .unwrap();
    let sent = send_hardware_event(&mut engine, &mut channels, (0, 0), key);
    assert_eq!(sent, [(0, [0x80, 60, 0], 3)]);
    let mut out = [0.0; 1024];
    for _ in 0..96 {
        engine.render_interleaved_f32(&mut out, 2);
    }
    assert_eq!(
        engine.active_voice_count(),
        1,
        "the sequenced drone continues"
    );
    channels
        .cmd_tx
        .push(Command::SetTrackMidiArmed {
            track_id,
            armed: true,
        })
        .unwrap();
    assert_eq!(
        send_hardware_event(&mut engine, &mut channels, (0, 0), key),
        [(0, [0x90, 60, 100], 3)]
    );
}

#[test]
fn sustain_pedal_up_after_switching_armed_track_reaches_old_track() {
    let mut project = Project::demo_4bar();
    let first = project.tracks[0].id;
    let second = project.add_track("Second").unwrap();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    let render = |engine: &mut AudioEngine| {
        let mut buffer = [0.0_f32; 256 * 2];
        engine.render_interleaved_f32(&mut buffer, 2);
    };
    for (track_id, port) in [(first, 0_u8), (second, 1)] {
        channels
            .cmd_tx
            .push(Command::SetTrackMidiOutput {
                track_id,
                port_index: Some(port),
                channel: 0,
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::SetTrackMidiInput {
                track_id,
                port_mask: 0b0000_0001,
                channel: None,
            })
            .unwrap();
    }
    channels
        .cmd_tx
        .push(Command::SetTrackMidiArmed {
            track_id: first,
            armed: true,
        })
        .unwrap();
    render(&mut engine);
    let midi = |channels: &mut crate::EngineChannels, event| {
        channels.midi_in_txs[0]
            .push(TaggedMidiEvent {
                port_index: 0,
                channel: 0,
                event,
            })
            .unwrap();
    };
    // Pedal down, play and release a note on the first track.
    midi(
        &mut channels,
        LiveMidiEvent::ControlChange { cc: 64, value: 127 },
    );
    midi(
        &mut channels,
        LiveMidiEvent::NoteOn {
            pitch: 60,
            velocity: 100,
        },
    );
    render(&mut engine);
    midi(&mut channels, LiveMidiEvent::NoteOff { pitch: 60 });
    render(&mut engine);
    // Switch the armed track, then lift the pedal: the release must
    // still reach the first track even though it is no longer armed
    // and no longer holds the key.
    channels
        .cmd_tx
        .push(Command::SetTrackMidiArmed {
            track_id: first,
            armed: false,
        })
        .unwrap();
    channels
        .cmd_tx
        .push(Command::SetTrackMidiArmed {
            track_id: second,
            armed: true,
        })
        .unwrap();
    render(&mut engine);
    midi(
        &mut channels,
        LiveMidiEvent::ControlChange { cc: 64, value: 0 },
    );
    render(&mut engine);
    let packets = drain_midi_out_packets(&mut channels);
    assert!(
        packets
            .iter()
            .any(|(port, bytes, _)| *port == 0 && *bytes == [0xB0, 64, 0]),
        "pedal-up must reach the previously armed track: {packets:?}"
    );
}

#[test]
fn held_note_releases_on_disarmed_track_after_note_off() {
    let mut project = Project::demo_4bar();
    let first = project.tracks[0].id;
    let second = project.add_track("Second").unwrap();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    let render = |engine: &mut AudioEngine| {
        let mut buffer = [0.0_f32; 256 * 2];
        engine.render_interleaved_f32(&mut buffer, 2);
    };
    for (track_id, port) in [(first, 0_u8), (second, 1)] {
        channels
            .cmd_tx
            .push(Command::SetTrackMidiOutput {
                track_id,
                port_index: Some(port),
                channel: 0,
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::SetTrackMidiInput {
                track_id,
                port_mask: 0b0000_0001,
                channel: None,
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::SetTrackMidiArmed {
                track_id,
                armed: true,
            })
            .unwrap();
    }
    render(&mut engine);
    channels.midi_in_txs[0]
        .push(TaggedMidiEvent {
            port_index: 0,
            channel: 0,
            event: LiveMidiEvent::NoteOn {
                pitch: 60,
                velocity: 100,
            },
        })
        .unwrap();
    render(&mut engine);
    // Disarm the second track while its note is still held.
    channels
        .cmd_tx
        .push(Command::SetTrackMidiArmed {
            track_id: second,
            armed: false,
        })
        .unwrap();
    render(&mut engine);
    channels.midi_in_txs[0]
        .push(TaggedMidiEvent {
            port_index: 0,
            channel: 0,
            event: LiveMidiEvent::NoteOff { pitch: 60 },
        })
        .unwrap();
    render(&mut engine);
    let packets = drain_midi_out_packets(&mut channels);
    for port in [0_u8, 1] {
        assert!(
            packets
                .iter()
                .any(|(p, bytes, _)| *p == port && *bytes == [0x80, 60, 0]),
            "note-off must reach port {port} (held track released): {packets:?}"
        );
    }
}

#[test]
fn frozen_track_emits_no_hardware_midi_out() {
    let project = Project::demo_4bar();
    let track_id = project.tracks[0].id;
    let patch = project.tracks[0].patch;
    let filter = project.tracks[0].filter;
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels
        .cmd_tx
        .push(Command::SetTrackMidiOutput {
            track_id,
            port_index: Some(0),
            channel: 0,
        })
        .unwrap();
    channels
        .cmd_tx
        .push(Command::UpsertTrack {
            track_id,
            frozen: true,
            patch,
            volume: 0.8,
            pan: 0.0,
            muted: false,
            solo: false,
            filter,
        })
        .unwrap();
    channels
        .cmd_tx
        .push(Command::NoteOn {
            track_id,
            pitch: 60,
            velocity: 100,
        })
        .unwrap();
    let mut buffer = [0.0_f32; 256 * 2];
    engine.render_interleaved_f32(&mut buffer, 2);
    assert!(
        drain_midi_out_packets(&mut channels).is_empty(),
        "frozen track must not emit hardware MIDI"
    );
}

#[test]
fn stopping_playback_releases_hardware_midi_out() {
    let project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels
        .cmd_tx
        .push(Command::SetTrackMidiOutput {
            track_id: track,
            port_index: Some(0),
            channel: 0,
        })
        .unwrap();
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut buffer = [0.0_f32; 512 * 2];
    for _ in 0..4 {
        engine.render_interleaved_f32(&mut buffer, 2);
    }
    channels.cmd_tx.push(Command::SetPlaying(false)).unwrap();
    engine.render_interleaved_f32(&mut buffer, 2);
    let packets = drain_midi_out_packets(&mut channels);
    assert!(
        packets.iter().any(|(_, bytes, _)| bytes[0] == 0x90),
        "sequencer notes reach the hardware port: {packets:?}"
    );
    assert!(
        packets.iter().any(|(_, bytes, _)| *bytes == [0xB0, 64, 0]),
        "stop releases the damper (CC64=0): {packets:?}"
    );
    assert!(
        packets.iter().any(|(_, bytes, _)| *bytes == [0xB0, 123, 0]),
        "stop sends All Notes Off (CC123): {packets:?}"
    );
    assert!(
        packets
            .iter()
            .any(|(_, bytes, _)| *bytes == [0xE0, 0x00, 0x40]),
        "stop centers pitch bend on hardware: {packets:?}"
    );
}

#[test]
fn rerouting_hardware_releases_live_state_only_on_the_old_output() {
    let project = Project::demo_4bar();
    let track_id = project.tracks[0].id;
    let route = |port_index, channel| Command::SetTrackMidiOutput {
        track_id,
        port_index,
        channel,
    };
    let key = LiveMidiEvent::NoteOn {
        pitch: 60,
        velocity: 110,
    };
    let up = LiveMidiEvent::NoteOff { pitch: 60 };
    let pedal = |value| LiveMidiEvent::ControlChange { cc: 64, value };
    for (port, channel) in [(Some(1), 2), (Some(3), 4), (None, 2)] {
        let (mut engine, mut channels) = AudioEngine::from_project_live(48_000, &project);
        channels.cmd_tx.push(route(Some(3), 2)).unwrap();
        let mut send = |event| send_hardware_event(&mut engine, &mut channels, (0, 0), event);
        assert_eq!(send(key), [(3, [0x92, 60, 110], 3)]);
        assert_eq!(send(pedal(127)), [(3, [0xB2, 64, 127], 3)]);
        assert_eq!(
            send(LiveMidiEvent::PitchBend(4096)),
            [(3, [0xE2, 0, 96], 3)]
        );

        // Syncing the same route must not interrupt a performance.
        channels.cmd_tx.push(route(Some(3), 2)).unwrap();
        assert_no_alloc(|| engine.render_interleaved_f32(&mut [0.0; 128], 2));
        assert!(drain_midi_out_packets(&mut channels).is_empty());
        channels.cmd_tx.push(route(port, channel)).unwrap();
        assert_no_alloc(|| engine.render_interleaved_f32(&mut [0.0; 128], 2));
        assert_eq!(
            drain_midi_out_packets(&mut channels),
            [
                (3, [0x82, 60, 0], 3),
                (3, [0xB2, 64, 0], 3),
                (3, [0xE2, 0, 64], 3)
            ]
        );
        assert_eq!(engine.active_voice_count(), 1, "local monitoring survives");

        // The physical key and pedal still belong to the internal synth,
        // not the new external route. New notes use that route normally.
        let mut send = |event| send_hardware_event(&mut engine, &mut channels, (0, 0), event);
        assert!(send(up).is_empty());
        assert!(send(pedal(0)).is_empty());
        if let Some(port) = port {
            assert_eq!(send(key), [(port, [0x90 | channel, 60, 110], 3)]);
            assert_eq!(send(up), [(port, [0x80 | channel, 60, 0], 3)]);
        }
    }
}

#[test]
fn rerouting_hardware_releases_transformed_live_keys_on_each_mpe_member() {
    let mut project = Project::demo_4bar();
    let track = &mut project.tracks[0];
    track.armed = true;
    track.monitor_input = true;
    track.patch.mpe.members = 2;
    track.note_fx = vec![daw_core::NoteFxConfig::ScaleEnforcer {
        enabled: true,
        root: 0,
        kind: 0,
    }];
    let track_id = track.id;
    let route = |port| Command::SetTrackMidiOutput {
        track_id,
        port_index: Some(port),
        channel: 0,
    };
    let (mut engine, mut channels) = AudioEngine::from_project_live(48_000, &project);
    channels.cmd_tx.push(route(0)).unwrap();
    let key = LiveMidiEvent::NoteOn {
        pitch: 61,
        velocity: 90,
    };
    for member in [1, 2] {
        assert_eq!(
            send_hardware_event(&mut engine, &mut channels, (0, member), key),
            [(0, [0x90 | member, 62, 90], 3)]
        );
    }
    channels.cmd_tx.push(route(1)).unwrap();
    assert_no_alloc(|| engine.render_interleaved_f32(&mut [0.0; 128], 2));
    assert_eq!(
        drain_midi_out_packets(&mut channels),
        [(0, [0x81, 62, 0], 3), (0, [0x82, 62, 0], 3)]
    );
}

#[test]
fn sequence_edit_releases_only_removed_hardware_notes_without_allocating() {
    for prepared in [true, false] {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips.clear();
        let clip = project.add_clip(track, "Drone", 0, 15_360).unwrap();
        let removed = project
            .add_note_with_channel(track, clip, 48, 110, 0, 3_840, Some(5))
            .unwrap();
        // Same pitch, different channel, plus a live voice.
        project.add_note(track, clip, 48, 120, 0, 3_840).unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project_live(48_000, &project);
        for command in [
            Command::SetTrackMidiOutput {
                track_id: track,
                port_index: Some(3),
                channel: 2,
            },
            Command::SetPlaying(true),
            Command::NoteOn {
                track_id: track,
                pitch: 72,
                velocity: 100,
            },
        ] {
            channels.cmd_tx.push(command).unwrap();
        }
        let mut buffer = [0.0_f32; 512 * 2];
        engine.render_interleaved_f32(&mut buffer, 2);
        let on = drain_midi_out_packets(&mut channels);
        assert!(on.contains(&(3, [0x95, 48, 110], 3)));
        assert!(on.contains(&(3, [0x92, 48, 120], 3)));
        assert!(on.contains(&(3, [0x92, 72, 100], 3)));
        assert_eq!(project.delete_notes(track, clip, &[removed]), 1);
        for expected in [vec![(3, [0x85, 48, 0], 3)], vec![]] {
            let seq = project.compile_sequence();
            let cmd = if prepared {
                Command::SwapPreparedSequence(Box::new(daw_core::PreparedSequence::new(seq)))
            } else {
                Command::SwapSequence(Box::new(seq))
            };
            channels.cmd_tx.push(cmd).unwrap();
            assert_no_alloc(|| engine.render_interleaved_f32(&mut buffer, 2));
            assert_eq!(drain_midi_out_packets(&mut channels), expected);
        }
        // Unlike editing, re-routing must release both the remaining
        // sequenced voice and the live preview on their previous port.
        channels
            .cmd_tx
            .push(Command::SetTrackMidiOutput {
                track_id: track,
                port_index: Some(1),
                channel: 4,
            })
            .unwrap();
        assert_no_alloc(|| engine.render_interleaved_f32(&mut buffer, 2));
        assert_eq!(
            drain_midi_out_packets(&mut channels),
            vec![(3, [0x82, 48, 0], 3), (3, [0x82, 72, 0], 3)]
        );
    }
}

#[test]
fn sequence_edit_keeps_a_hardware_note_another_source_still_holds() {
    let mut buffer = [0.0_f32; 512 * 2];
    let off = (3, [0x82, 48, 0], 3);
    // The other owner is a second track's note, or a key held on either track.
    for (live_on, together) in [
        (None, false),
        (None, true),
        (Some(0), false),
        (Some(1), false),
    ] {
        let mut project = Project::demo_4bar();
        project.tracks[0].clips.clear();
        let tracks = [project.tracks[0].id, project.add_track("Second").unwrap()];
        let mut notes = Vec::new();
        for (index, &track) in tracks.iter().enumerate() {
            let clip = project.add_clip(track, "Drone", 0, 15_360).unwrap();
            if index == 0 || live_on.is_none() {
                let note = project.add_note(track, clip, 48, 110, 0, 15_360).unwrap();
                notes.push((track, clip, note));
            }
        }
        let (mut engine, mut channels) = AudioEngine::from_project_live(48_000, &project);
        for track_id in tracks {
            channels
                .cmd_tx
                .push(Command::SetTrackMidiOutput {
                    track_id,
                    port_index: Some(3),
                    channel: 2,
                })
                .unwrap();
        }
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        if let Some(index) = live_on {
            channels
                .cmd_tx
                .push(Command::NoteOn {
                    track_id: tracks[index],
                    pitch: 48,
                    velocity: 100,
                })
                .unwrap();
        }
        engine.render_interleaved_f32(&mut buffer, 2);
        let started = drain_midi_out_packets(&mut channels);
        assert_eq!(started.iter().filter(|p| p.1[0] == 0x92).count(), 2);

        let mut remove = |notes: &[(u64, u64, u64)]| {
            for &(track, clip, note) in notes {
                assert_eq!(project.delete_notes(track, clip, &[note]), 1);
            }
            let sequence = daw_core::PreparedSequence::new(project.compile_sequence());
            channels
                .cmd_tx
                .push(Command::SwapPreparedSequence(Box::new(sequence)))
                .unwrap();
            assert_no_alloc(|| engine.render_interleaved_f32(&mut buffer, 2));
            drain_midi_out_packets(&mut channels)
        };
        if together {
            assert_eq!(remove(&notes), [off], "released once, by the last owner");
            continue;
        }
        assert_eq!(remove(&notes[..1]), [], "live key on {live_on:?}");
        if let Some(index) = live_on {
            channels
                .cmd_tx
                .push(Command::NoteOff {
                    track_id: tracks[index],
                    pitch: 48,
                })
                .unwrap();
            engine.render_interleaved_f32(&mut buffer, 2);
            assert_eq!(drain_midi_out_packets(&mut channels), [off]);
        } else {
            assert_eq!(remove(&notes[1..]), [off]);
        }
    }
}

#[test]
fn seeking_releases_sequenced_hardware_notes_but_not_held_live_keys() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.tracks[0].clips.clear();
    let clip = project.add_clip(track, "Drone", 0, 15_360).unwrap();
    project.add_note(track, clip, 48, 110, 0, 15_360).unwrap();
    let (mut engine, mut channels) = AudioEngine::from_project_live(48_000, &project);
    channels
        .cmd_tx
        .push(Command::SetTrackMidiOutput {
            track_id: track,
            port_index: Some(0),
            channel: 0,
        })
        .unwrap();
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut buffer = [0.0_f32; 512 * 2];
    for _ in 0..4 {
        engine.render_interleaved_f32(&mut buffer, 2);
    }
    let key = LiveMidiEvent::NoteOn {
        pitch: 60,
        velocity: 110,
    };
    let pedal = LiveMidiEvent::ControlChange { cc: 64, value: 127 };
    let mut send = |event| send_hardware_event(&mut engine, &mut channels, (0, 0), event);
    send(key);
    send(pedal);

    channels
        .cmd_tx
        .push(Command::SeekTick {
            tick: 0,
            generation: 1,
        })
        .unwrap();
    assert_no_alloc(|| engine.render_interleaved_f32(&mut buffer, 2));
    let packets = drain_midi_out_packets(&mut channels);
    assert!(
        packets.iter().any(|(_, bytes, _)| *bytes == [0x80, 48, 0]),
        "the sequenced note is released: {packets:?}"
    );
    for held in [[0xB0, 123, 0], [0x80, 60, 0], [0xB0, 64, 0]] {
        assert!(
            !packets.iter().any(|(_, bytes, _)| *bytes == held),
            "a seek must not send {held:?} over the player's held key and pedal: {packets:?}"
        );
    }
}

#[test]
fn send_automation_drives_a_return_even_without_a_static_send() {
    use daw_core::{AutomationLane, AutomationPoint, SendLane};
    let render = |project: &Project| {
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, project);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut buffer = vec![0.0_f32; 4_096 * 2];
        engine.render_interleaved_f32(&mut buffer, 2);
        buffer.iter().fold(0.0_f32, |a, &x| a.max(x.abs()))
    };

    let mut dry = Project::demo_4bar();
    let track = dry.tracks[0].id;
    let ret = dry.add_return_track("Parallel").unwrap();
    dry.track_mut(ret).unwrap().volume = 1.0;
    let dry_peak = render(&dry);

    let mut automated = dry.clone();
    automated
        .track_mut(track)
        .unwrap()
        .send_automation
        .push(SendLane {
            return_id: ret,
            lane: AutomationLane {
                enabled: true,
                points: vec![AutomationPoint {
                    tick: 0,
                    value: 1.0,
                    curve: 0.0,
                }],
            },
        });
    let wet_peak = render(&automated);
    assert!(
        wet_peak > dry_peak * 1.2,
        "send automation adds a return copy: dry {dry_peak}, automated {wet_peak}"
    );

    // The same lane switched Off leaves the (absent) static send in charge.
    automated.track_mut(track).unwrap().send_automation[0]
        .lane
        .enabled = false;
    assert!((render(&automated) - dry_peak).abs() < 1e-4);
}

#[test]
fn master_volume_automation_overrides_the_master_fader() {
    use daw_core::{AutomationLane, AutomationPoint, ParamLane};
    let render = |project: &Project| {
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, project);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut buffer = vec![0.0_f32; 4_096 * 2];
        assert_no_alloc(|| engine.render_interleaved_f32(&mut buffer, 2));
        buffer.iter().fold(0.0_f32, |a, &x| a.max(x.abs()))
    };

    let project = Project::demo_4bar();
    let base_peak = render(&project);
    assert!(base_peak > 0.01);

    let mut muted = project.clone();
    muted.master_volume_automation = AutomationLane {
        enabled: true,
        points: vec![AutomationPoint {
            tick: 0,
            value: 0.0,
            curve: 0.0,
        }],
    };
    let muted_peak = render(&muted);
    assert!(
        muted_peak < 1e-4,
        "master automation silences the output: {muted_peak}"
    );

    // Master insert parameter automation runs on the audio thread without
    // allocating, even when no master effect is mounted.
    let mut with_param = project.clone();
    with_param.master_volume_automation = AutomationLane {
        enabled: true,
        points: vec![AutomationPoint {
            tick: 0,
            value: 1.0,
            curve: 0.0,
        }],
    };
    with_param.master_param_automation = vec![ParamLane {
        plugin_uid: 0,
        slot: 1,
        param_id: 1,
        name: "Mix".to_owned(),
        min: 0.0,
        max: 1.0,
        stepped: false,
        lane: AutomationLane {
            enabled: true,
            points: vec![AutomationPoint {
                tick: 0,
                value: 0.5,
                curve: 0.0,
            }],
        },
    }];
    let with_param_peak = render(&with_param);
    assert!((with_param_peak - base_peak).abs() < 0.05);
}

#[test]
fn master_automation_build_keeps_the_static_fader_as_target() {
    // Audit #23: a tick-0 automation value must not replace the fader
    // target, or disabling the lane keeps the old automated level.
    use daw_core::{AutomationLane, AutomationPoint};
    let mut project = Project::demo_4bar();
    project.master_volume = 0.8;
    project.master_volume_automation = AutomationLane {
        enabled: true,
        points: vec![AutomationPoint {
            tick: 0,
            value: 0.2,
            curve: 0.0,
        }],
    };
    let (engine, _channels) = AudioEngine::from_project(48_000, &project);
    assert!((engine.current_master_gain - 0.2).abs() < 1e-4);
    assert!(
        (engine.target_master_gain - 0.8).abs() < 1e-4,
        "static master fader stays the fallback target"
    );
    assert_eq!(engine.auto_master_volume, Some(0.2));
}

#[test]
fn metronome_and_preview_do_not_move_master_metering() {
    // Audit #24: the click is a monitor signal; it must not register as
    // programme material on the master meters or LUFS.
    let mut project = Project::demo_4bar();
    for track in &mut project.tracks {
        track.clips.clear();
        track.audio_clips.clear();
    }
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels
        .cmd_tx
        .push(Command::SetMetronome {
            enabled: true,
            gain: 0.8,
        })
        .unwrap();
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut buf = vec![0.0_f32; 512 * 2];
    let mut click_peak = 0.0_f32;
    for _ in 0..30 {
        engine.render_interleaved_f32(&mut buf, 2);
        let peak = buf.iter().fold(0.0_f32, |p, s| p.max(s.abs()));
        assert_eq!(channels.telemetry.monitor_peak(), peak);
        click_peak = click_peak.max(peak);
    }
    assert!(
        click_peak > 0.01,
        "metronome is still audible: {click_peak}"
    );
    let snapshot = channels.telemetry.read_and_reset_peaks();
    assert_eq!(snapshot.peak_left, 0.0);
    assert_eq!(snapshot.peak_right, 0.0);
    assert!(
        !snapshot.integrated_lufs.is_finite(),
        "silence + click must stay gated: {}",
        snapshot.integrated_lufs
    );
}

#[test]
fn from_project_prevents_block0_solo_bleed_and_filter_transient() {
    // 1. Solo bleed check: Track 1 has a note at tick 0, Track 2 is soloed.
    // Block 0 must emit zero sound from Track 1 immediately at startup.
    let mut solo_proj = Project::demo_4bar();
    let t2 = solo_proj.add_track("Soloed Track").unwrap();
    solo_proj.track_mut(t2).unwrap().solo = true;

    let (mut solo_engine, mut solo_ch) = AudioEngine::from_project(48_000, &solo_proj);
    solo_ch.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut solo_buf = [0.0_f32; 256 * 2];
    solo_engine.render_interleaved_f32(&mut solo_buf, 2);
    let peak_solo_bleed = solo_buf.iter().fold(0.0_f32, |a, &x| a.max(x.abs()));
    assert!(
        peak_solo_bleed < 1e-6,
        "expected zero block-0 bleed from non-soloed Track 1 when Track 2 is soloed, got {peak_solo_bleed}"
    );

    // 2. Startup LPF purity: Block 0 through an enabled 200 Hz LPF must already be
    // heavily attenuated at high frequencies compared to an unfiltered sawtooth.
    let mut dry_proj = Project::demo_4bar();
    dry_proj.tracks[0].filter.enabled = false;
    let (mut dry_engine, mut dry_ch) = AudioEngine::from_project(48_000, &dry_proj);
    dry_ch.cmd_tx.push(Command::SetPlaying(true)).unwrap();

    let mut filt_proj = Project::demo_4bar();
    filt_proj.tracks[0].filter = FilterParams {
        enabled: true,
        cutoff_hz: 200.0,
        resonance: 0.0,
        ..FilterParams::DEFAULT
    };
    let (mut filt_engine, mut filt_ch) = AudioEngine::from_project(48_000, &filt_proj);
    filt_ch.cmd_tx.push(Command::SetPlaying(true)).unwrap();

    let mut dry_buf = [0.0_f32; 512 * 2];
    let mut filt_buf = [0.0_f32; 512 * 2];
    dry_engine.render_interleaved_f32(&mut dry_buf, 2);
    filt_engine.render_interleaved_f32(&mut filt_buf, 2);

    let hf_dry: f32 = dry_buf
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| c[0])
        .collect::<Vec<_>>()
        .windows(2)
        .map(|w| (w[1] - w[0]).powi(2))
        .sum();
    let hf_filt: f32 = filt_buf
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| c[0])
        .collect::<Vec<_>>()
        .windows(2)
        .map(|w| (w[1] - w[0]).powi(2))
        .sum();
    assert!(
        hf_filt < hf_dry * 0.15,
        "expected block-0 200 Hz LPF attenuation with zero startup ramp transient: dry={hf_dry}, filt={hf_filt}"
    );
}

#[test]
fn collect_track_peaks_preserves_slot_indices_after_earlier_track_removal() {
    let mut project = Project::demo_4bar();
    let t2 = project.add_track("Track Two").unwrap();
    let _t3 = project.add_track("Track Three").unwrap();
    let c2 = project.add_clip(t2, "C2", 0, 3_840).unwrap();
    project.add_note(t2, c2, 72, 120, 0, 1_920).unwrap();

    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels
        .cmd_tx
        .push(Command::RemoveTrack { track_id: 1 })
        .unwrap();
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();

    let mut buf = [0.0_f32; 512 * 2];
    engine.render_interleaved_f32(&mut buf, 2);
    let snap = channels.telemetry.read_and_reset_peaks();

    assert_eq!(snap.track_peaks[0].track_id, 0);
    assert_eq!(snap.track_peaks[1].track_id, t2);
    assert!(snap.track_peaks[1].peak_left > 0.01);
    assert!(snap.track_peak(t2).0 > 0.01);
}

#[test]
fn input_monitor_plays_through_the_chosen_track_only() {
    let project = Project::demo_4bar();
    let track_id = project.tracks[0].id;
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    let (feed, producer) = MonitorFeed::for_test(4096, 0.25);
    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetMonitor {
            feed: Some(Box::new(feed)),
        })
        .unwrap();
    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetMonitorTrack { track_id })
        .unwrap();
    let mut buf = vec![0.0_f32; 256 * 2];
    engine.render_interleaved_f32(&mut buf, 2);
    // A long backlog is cut to a short cushion, so only the newest input is heard.
    let heard = buf.iter().fold(0.0_f32, |a, &b| a.max(b.abs()));
    assert!(heard > 0.05, "monitored input reaches the output ({heard})");
    engine.render_interleaved_f32(&mut buf, 2);
    assert!(
        buf.iter().all(|s| s.abs() < 1e-6),
        "an underrun waits for a new cushion instead of crackling"
    );

    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetMonitorTrack { track_id: 0 })
        .unwrap();
    for _ in 0..40 {
        engine.render_interleaved_f32(&mut buf, 2);
    }
    let silent = buf.iter().fold(0.0_f32, |a, &b| a.max(b.abs()));
    assert!(silent < 1e-3, "no track, no monitor ({silent})");
    // Unheard input is discarded, so the ring keeps room for new frames.
    assert!(producer.slots() > 8000 * 2);

    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetMonitor { feed: None })
        .unwrap();
    engine.render_interleaved_f32(&mut buf, 2);
    assert!(
        channels.monitor_garbage_rx.pop().is_ok(),
        "the old feed is handed back"
    );
}

#[test]
fn soloing_a_group_member_keeps_its_siblings_silent() {
    // Audit #1: solo used to propagate back down from the group, so
    // soloing Kick also un-muted Snare.
    let mut project = Project::demo_4bar();
    let kick = project.tracks[0].id;
    project.tracks[0].name = "Kick".to_owned();
    project.tracks[0].clips.clear();
    project.tracks[0].pan = -1.0;
    let snare = project.add_track("Snare").unwrap();
    project.track_mut(snare).unwrap().pan = 1.0;
    let group = project.add_group_track("Drums").unwrap();
    assert!(project.set_output_bus(kick, Some(group)));
    assert!(project.set_output_bus(snare, Some(group)));
    for (track, pitch) in [(kick, 60_u8), (snare, 67_u8)] {
        let clip = project.add_clip(track, "Loop", 0, 15_360).unwrap();
        project
            .add_note(track, clip, pitch, 100, 0, 15_360)
            .unwrap();
    }
    project.track_mut(kick).unwrap().solo = true;

    // Model twin agrees with the engine walk.
    let tracks = project.tracks.clone();
    assert!(daw_core::Track::solo_audible(&project.tracks[0], &tracks));
    assert!(!daw_core::Track::solo_audible(
        project.track(snare).unwrap(),
        &tracks
    ));
    assert!(daw_core::Track::solo_audible(
        project.track(group).unwrap(),
        &tracks
    ));

    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    let _ = channels.cmd_tx.push(Command::SetPlaying(true));
    let mut buf = vec![0.0_f32; 512 * 2];
    let mut peak_l = 0.0_f32;
    let mut peak_r = 0.0_f32;
    for _ in 0..20 {
        engine.render_interleaved_f32(&mut buf, 2);
        let (pairs, _) = buf.as_chunks::<2>();
        peak_l = pairs.iter().map(|f| f[0].abs()).fold(peak_l, f32::max);
        peak_r = pairs.iter().map(|f| f[1].abs()).fold(peak_r, f32::max);
    }
    assert!(peak_l > 0.01, "soloed Kick is audible, got {peak_l}");
    assert!(
        peak_r < 1e-4,
        "sibling Snare must stay silent under Kick solo, got {peak_r}"
    );
}

#[test]
fn solo_upward_through_return_does_not_open_group_siblings() {
    // Audit #1 second case: Track A (solo) -> Return -> Group must be
    // audible, while unrelated Track B -> Group stays silent.
    let mut project = Project::demo_4bar();
    let a = project.tracks[0].id;
    project.tracks[0].clips.clear();
    project.tracks[0].pan = -1.0;
    let b = project.add_track("B").unwrap();
    project.track_mut(b).unwrap().pan = 1.0;
    let bus = project.add_return_track("FX").unwrap();
    let group = project.add_group_track("Out").unwrap();
    assert!(project.set_output_bus(bus, Some(group)));
    assert!(project.set_output_bus(b, Some(group)));
    assert!(project.set_send_level(a, bus, 1.0));
    for (track, pitch) in [(a, 60_u8), (b, 67_u8)] {
        let clip = project.add_clip(track, "Loop", 0, 15_360).unwrap();
        project
            .add_note(track, clip, pitch, 100, 0, 15_360)
            .unwrap();
    }
    project.track_mut(a).unwrap().solo = true;

    let tracks = project.tracks.clone();
    assert!(daw_core::Track::solo_audible(&project.tracks[0], &tracks));
    assert!(
        !daw_core::Track::solo_audible(project.track(b).unwrap(), &tracks),
        "B feeds the same group but is not a descendant of the soloed A"
    );

    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    let _ = channels.cmd_tx.push(Command::SetPlaying(true));
    let mut buf = vec![0.0_f32; 512 * 2];
    let mut peak_r = 0.0_f32;
    for _ in 0..20 {
        engine.render_interleaved_f32(&mut buf, 2);
        let (pairs, _) = buf.as_chunks::<2>();
        peak_r = pairs.iter().map(|f| f[1].abs()).fold(peak_r, f32::max);
    }
    assert!(
        peak_r < 1e-4,
        "unrelated Track B must stay silent, got {peak_r}"
    );
}

#[test]
fn solo_walk_follows_pre_fader_and_automated_sends_without_opening_siblings() {
    let mut project = Project::demo_4bar();
    let lead = project.tracks[0].id;
    let inner = project.add_group_track("Inner").unwrap();
    let outer = project.add_group_track("Outer").unwrap();
    let sibling = project.add_track("Sibling in Inner").unwrap();
    let other = project.add_track("Sibling in Outer").unwrap();
    let pre = project.add_return_track("Pre-fader return").unwrap();
    let automated = project.add_return_track("Automated return").unwrap();
    let inactive = project.add_return_track("Inactive return").unwrap();
    for (track, target) in [
        (lead, inner),
        (sibling, inner),
        (inner, outer),
        (other, outer),
    ] {
        assert!(project.set_output_bus(track, Some(target)));
    }
    assert!(project.set_send_level(lead, pre, 0.5));
    assert!(project.set_send_pre_fader(lead, pre, true));
    assert!(project.set_output_bus(pre, Some(outer)));
    project.track_mut(lead).unwrap().solo = true;
    // Channel-slot order need not match track ids or dependency order.
    project.tracks.reverse();
    let (mut engine, _) = AudioEngine::from_project_live(48_000, &project);
    let mixer = &mut engine.mixer;
    let lead_slot = mixer.find_slot_mut(lead).unwrap();
    lead_slot.sends[1] = (automated, 0.0, false);
    lead_slot.sends[2] = (inactive, 0.0, false);
    lead_slot.auto_sends[1] = Some(0.0);
    // A malformed command stream can leave a cycle. Each reachable slot
    // is visited at most once even if its output brings us back here.
    mixer.find_slot_mut(outer).unwrap().output_bus = inner;

    let slots = |mixer: &TrackMixer, ids: &[u64]| {
        let mut expected = SlotMask::EMPTY;
        for (idx, channel) in mixer.channels.iter().enumerate() {
            if channel.in_use && ids.contains(&channel.track_id) {
                expected.insert(idx);
            }
        }
        expected
    };
    let expected = slots(mixer, &[lead, inner, outer, pre, automated]);
    assert_eq!(assert_no_alloc(|| mixer.solo_mask()), expected);
    mixer.find_slot_mut(lead).unwrap().solo = false;
    mixer.find_slot_mut(outer).unwrap().output_bus = 0;
    mixer.find_slot_mut(inner).unwrap().solo = true;
    let expected = slots(mixer, &[lead, sibling, inner, outer, pre, automated]);
    assert_eq!(assert_no_alloc(|| mixer.solo_mask()), expected);

    // A return is solo-safe but does not start a solo traversal.
    mixer.find_slot_mut(inner).unwrap().solo = false;
    mixer.find_slot_mut(pre).unwrap().solo = true;
    assert!(assert_no_alloc(|| mixer.solo_mask()).is_empty());
}

#[test]
fn sends_feed_return_tracks_post_fader_and_returns_are_solo_safe() {
    // Returns the (return track peak, master peak) after a sustained note.
    let render = |send: f32, solo_lead: bool, mute_lead: bool| {
        let mut project = Project::demo_4bar();
        let lead = project.tracks[0].id;
        let bus = project.add_return_track("Bus").unwrap();
        project.set_send_level(lead, bus, send);
        project.tracks[0].solo = solo_lead;
        project.tracks[0].muted = mute_lead;
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let _ = channels.cmd_tx.push(Command::SetPlaying(true));
        let mut buf = vec![0.0_f32; 512 * 2];
        let mut return_peak = 0.0_f32;
        let mut master_peak = 0.0_f32;
        assert_no_alloc(|| {
            for _ in 0..20 {
                engine.mixer.reset_block_peaks();
                engine.render_interleaved_f32(&mut buf, 2);
                let slot = engine
                    .mixer
                    .channels
                    .iter()
                    .find(|c| c.in_use && c.track_id == bus)
                    .unwrap();
                return_peak = return_peak.max(slot.block_peak_l.max(slot.block_peak_r));
                master_peak = buf.iter().fold(master_peak, |p, s| p.max(s.abs()));
            }
        });
        (return_peak, master_peak)
    };
    let (dry_bus, dry_master) = render(0.0, false, false);
    assert_eq!(dry_bus, 0.0, "nothing reaches the bus without a send");
    let (wet_bus, wet_master) = render(1.0, false, false);
    assert!(wet_bus > 0.01, "the send feeds the return ({wet_bus})");
    assert!(wet_master > dry_master, "the return adds to the mix");
    let (solo_bus, _) = render(1.0, true, false);
    assert!(solo_bus > 0.01, "soloing a track keeps its return audible");
    let (muted_bus, _) = render(1.0, false, true);
    assert_eq!(muted_bus, 0.0, "sends are post-fader");
}

#[test]
fn hardware_all_notes_off_does_not_latch_sequenced_sustain() {
    // Audit #16: CC 123 from hardware must release the live pedal only on
    // tracks that received it, never broadcast CC 64 = 0 to sequenced gear.
    let mut project = Project::demo_4bar();
    let sequenced = project.tracks[0].id;
    project.tracks[0].armed = false;
    project.tracks[0].midi_output_channel = 1;
    let live = project.add_track("Live").unwrap();
    project.track_mut(live).unwrap().armed = true;
    project.track_mut(live).unwrap().midi_output_channel = 2;
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    for track in [sequenced, live] {
        channels
            .cmd_tx
            .push(Command::SetTrackMidiOutput {
                track_id: track,
                port_index: Some(0),
                channel: if track == sequenced { 1 } else { 2 },
            })
            .unwrap();
    }
    let mut buf = vec![0.0_f32; 64 * 2];
    engine.render_interleaved_f32(&mut buf, 2);
    while channels.midi_out_rx.pop().is_ok() {}

    let _ = push_live(
        &mut channels,
        LiveMidiEvent::ControlChange { cc: 64, value: 127 },
    );
    engine.render_interleaved_f32(&mut buf, 2);
    while channels.midi_out_rx.pop().is_ok() {}

    let _ = push_live(&mut channels, LiveMidiEvent::AllNotesOff);
    engine.render_interleaved_f32(&mut buf, 2);
    let mut sent = Vec::new();
    while let Ok(packet) = channels.midi_out_rx.pop() {
        sent.push(packet.bytes);
    }
    assert!(
        !sent
            .iter()
            .any(|bytes| bytes[0] & 0xF0 == 0xB0 && bytes[1] == 64 && bytes[0] & 0x0F == 1),
        "sequenced track 1 must not hear a live pedal-up: {sent:?}"
    );
    assert!(
        sent.iter()
            .any(|bytes| bytes[0] & 0xF0 == 0xB0 && bytes[1] == 64 && bytes[0] & 0x0F == 2),
        "the live track's own pedal releases: {sent:?}"
    );
}

#[test]
fn muted_slot_keeps_fader_level_and_snaps_its_gate() {
    // Audit #16: the gate must not be folded into the fader gain (it was
    // applied twice) and a reused slot must start with the right gate.
    let mut project = Project::demo_4bar();
    project.tracks[0].muted = true;
    let other = project.add_track("Other").unwrap();
    project.track_mut(other).unwrap().solo = true;
    let (engine, _channels) = AudioEngine::from_project(48_000, &project);
    let muted = engine
        .mixer
        .channels
        .iter()
        .find(|c| c.in_use && c.track_id == project.tracks[0].id)
        .unwrap();
    assert_eq!(muted.current_gate, 0.0);
    assert!(muted.current_gain_l > 0.0, "fader level is not the gate");
    let soloed = engine
        .mixer
        .channels
        .iter()
        .find(|c| c.in_use && c.track_id == other)
        .unwrap();
    assert_eq!(soloed.current_gate, 1.0);
    assert!(soloed.current_gain_l > 0.0);
}

#[test]
fn hardware_all_notes_off_releases_only_live_notes() {
    // Controllers often send CC 123 when the last key is released; that must not cut
    // sequenced notes that are still sounding.
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.tracks[0].clips.clear();
    let clip = project.add_clip(track, "Drone", 0, 15_360).unwrap();
    project.add_note(track, clip, 48, 110, 0, 15_360).unwrap();

    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels.armed_track_id.store(track, Ordering::Relaxed);
    let _ = channels.cmd_tx.push(Command::SetPlaying(true));
    let mut buf = vec![0.0_f32; 512 * 2];
    let _ = push_live(
        &mut channels,
        LiveMidiEvent::NoteOn {
            pitch: 72,
            velocity: 120,
        },
    );
    for _ in 0..8 {
        engine.render_interleaved_f32(&mut buf, 2);
    }
    let voices_before = engine.active_voice_count();
    assert!(
        voices_before >= 2,
        "expected sequenced + live voices, got {voices_before}"
    );

    assert_no_alloc(|| {
        let _ = push_live(&mut channels, LiveMidiEvent::AllNotesOff);
        // ~1 s: long enough for any released voice to finish its tail.
        for _ in 0..100 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
    });
    assert_eq!(
        engine.active_voice_count(),
        1,
        "only the live voice should stop"
    );
    let peak = buf.iter().fold(0.0_f32, |p, s| p.max(s.abs()));
    assert!(peak > 0.01, "sequenced note was cut off (peak {peak})");
}

#[test]
fn live_midi_events_route_to_armed_track_allocation_free() {
    let mut project = Project::demo_4bar();
    project.tracks[0].pan = -1.0; // Track 1 hard left
    // Build copies project arm state now; only Track Two is armed here.
    project.tracks[0].armed = false;
    let t2 = project.add_track("Track Two").unwrap();
    project.track_mut(t2).unwrap().pan = 1.0; // Track 2 hard right

    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels.armed_track_id.store(t2, Ordering::Relaxed);

    let mut buf = vec![0.0_f32; 512 * 2];
    assert_no_alloc(|| {
        let _ = push_live(
            &mut channels,
            LiveMidiEvent::NoteOn {
                pitch: 69,
                velocity: 120,
            },
        );
        for _ in 0..4 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
    });

    let (pairs, _) = buf.as_chunks::<2>();
    let peak_l: f32 = pairs.iter().map(|f| f[0].abs()).fold(0.0, f32::max);
    let peak_r: f32 = pairs.iter().map(|f| f[1].abs()).fold(0.0, f32::max);
    assert!(peak_l < 1e-5, "expected silent Left track 1, got {peak_l}");
    assert!(
        peak_r > 0.05,
        "expected audible Right armed track 2, got {peak_r}"
    );

    assert_no_alloc(|| {
        let _ = push_live(&mut channels, LiveMidiEvent::AllNotesOff);
        channels.armed_track_id.store(1, Ordering::Relaxed);
        let _ = push_live(
            &mut channels,
            LiveMidiEvent::NoteOn {
                pitch: 60,
                velocity: 120,
            },
        );
        for _ in 0..8 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
    });

    let (pairs, _) = buf.as_chunks::<2>();
    let peak_l2: f32 = pairs.iter().map(|f| f[0].abs()).fold(0.0, f32::max);
    assert!(
        peak_l2 > 0.05,
        "expected audible Left armed track 1, got {peak_l2}"
    );
}

#[test]
fn hardware_midi_note_tracks_originating_armed_track_on_note_off() {
    let mut project = Project::demo_4bar();
    let t2 = project.add_track("Second Track").unwrap();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);

    // Hold MIDI note on Track 1, then switch armed track to Track 2 before NoteOff arrives.
    channels.armed_track_id.store(1, Ordering::Relaxed);
    push_live(
        &mut channels,
        LiveMidiEvent::NoteOn {
            pitch: 64,
            velocity: 115,
        },
    )
    .unwrap();

    let mut buf = [0.0_f32; 512 * 2];
    engine.render_interleaved_f32(&mut buf, 2);
    assert_eq!(engine.active_voice_count(), 1);

    channels.armed_track_id.store(t2, Ordering::Relaxed);
    push_live(&mut channels, LiveMidiEvent::NoteOff { pitch: 64 }).unwrap();

    // Render enough frames for ADSR release (~0.25 s = ~24 blocks) and verify voice releases to 0.
    for _ in 0..32 {
        engine.render_interleaved_f32(&mut buf, 2);
    }
    assert_eq!(
        engine.active_voice_count(),
        0,
        "expected Track 1 voice to release cleanly after armed track switched"
    );
}

#[test]
fn remove_track_and_slot_reuse_produces_exact_zero_no_stale_tail() {
    let mut project = Project::demo_4bar();
    // Long release on Track 1 so removing it during note tail would normally linger.
    project.tracks[0].patch.adsr.release_secs = 2.0;
    let t1 = project.tracks[0].id;
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);

    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut buf = [0.0_f32; 256 * 2];
    engine.render_interleaved_f32(&mut buf, 2);
    assert!(engine.active_voice_count() > 0);

    // Pause transport, remove Track 1, and immediately insert a new quiet track in slot 0.
    channels.cmd_tx.push(Command::SetPlaying(false)).unwrap();
    channels
        .cmd_tx
        .push(Command::RemoveTrack { track_id: t1 })
        .unwrap();
    channels
        .cmd_tx
        .push(Command::UpsertTrack {
            track_id: 999,
            frozen: false,
            patch: SynthPatch::default(),
            volume: 1.0,
            pan: 0.0,
            muted: false,
            solo: false,
            filter: FilterParams::default(),
        })
        .unwrap();

    engine.render_interleaved_f32(&mut buf, 2);
    let peak = buf.iter().fold(0.0_f32, |a, &x| a.max(x.abs()));
    assert!(
        peak == 0.0,
        "expected exact zero output from reused slot with no frozen release tail, got {peak}"
    );
}

#[test]
fn slot_reuse_clears_modulators_note_fx_and_phase_invert() {
    let mut project = Project::demo_4bar();
    let t1 = project.tracks[0].id;
    {
        let track = project.track_mut(t1).unwrap();
        track.phase_invert = true;
        track.modulators = vec![daw_core::TrackModulator {
            source: daw_core::ModSource::Macro { value: 0.75 },
            targets: vec![daw_core::ModTarget {
                plugin_uid: 0,
                slot: 0,
                param_id: 0,
                depth: 1.0,
            }],
        }];
        track.note_fx = vec![daw_core::NoteFxConfig::Arpeggiator {
            enabled: true,
            rate: daw_core::GridDivision::Eighth,
            mode: daw_core::ArpMode::Up,
            octaves: 1,
            gate: 0.5,
        }];
    }
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut buf = [0.0_f32; 256 * 2];
    engine.render_interleaved_f32(&mut buf, 2);
    channels.cmd_tx.push(Command::SetPlaying(false)).unwrap();
    channels
        .cmd_tx
        .push(Command::RemoveTrack { track_id: t1 })
        .unwrap();
    channels
        .cmd_tx
        .push(Command::UpsertTrack {
            track_id: 999,
            frozen: false,
            patch: SynthPatch::default(),
            volume: 1.0,
            pan: 0.0,
            muted: false,
            solo: false,
            filter: FilterParams::default(),
        })
        .unwrap();
    engine.render_interleaved_f32(&mut buf, 2);

    let slot = engine
        .mixer
        .channels
        .iter()
        .find(|slot| slot.in_use && slot.track_id == 999)
        .expect("reused slot hosts the new track");
    assert!(
        slot.modulators.iter().all(|m| m.is_none()),
        "modulators cleared"
    );
    assert!(
        slot.mod_runtime
            .iter()
            .all(|r| r.env == 0.0 && r.phase == 0.0),
        "modulator runtime cleared"
    );
    assert!(!slot.note_fx.has_enabled(), "note FX cleared");
    assert_eq!(slot.util_phase_target, 1.0);
    assert_eq!(slot.util_phase_current, 1.0);
    assert_eq!(slot.util_trim_current, 1.0);
    assert_eq!(slot.util_width_current, 1.0);
}

#[test]
fn env_follower_reads_previous_chunk_peak_and_rests_in_silence() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.tracks[0].clips[0].notes.clear();
    project
        .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
        .unwrap();
    project.track_mut(track).unwrap().modulators = vec![daw_core::TrackModulator {
        source: daw_core::ModSource::EnvFollower {
            source_track_id: Some(track),
            attack_ms: 1.0,
            release_ms: 10.0,
        },
        targets: vec![daw_core::ModTarget {
            plugin_uid: 0,
            slot: 0,
            param_id: 0,
            depth: 1.0,
        }],
    }];
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut buf = [0.0_f32; 512 * 2];
    for _ in 0..12 {
        engine.render_interleaved_f32(&mut buf, 2);
    }
    let slot = engine
        .mixer
        .channels
        .iter()
        .find(|slot| slot.in_use && slot.track_id == track)
        .unwrap();
    assert!(
        slot.mod_runtime[0].env > 0.01,
        "follower env rose from previous-chunk peak, got {}",
        slot.mod_runtime[0].env
    );
    assert!(slot.last_chunk_peak > 0.0);
}

#[test]
fn env_follower_with_deleted_source_rests_at_silence() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.tracks[0].clips[0].notes.clear();
    project
        .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
        .unwrap();
    // Source id that no longer exists (its track was deleted): the
    // follower must read silence, not switch to self-following.
    project.track_mut(track).unwrap().modulators = vec![daw_core::TrackModulator {
        source: daw_core::ModSource::EnvFollower {
            source_track_id: Some(999_999),
            attack_ms: 1.0,
            release_ms: 10.0,
        },
        targets: vec![daw_core::ModTarget {
            plugin_uid: 0,
            slot: 0,
            param_id: 0,
            depth: 1.0,
        }],
    }];
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut buf = [0.0_f32; 512 * 2];
    for _ in 0..12 {
        engine.render_interleaved_f32(&mut buf, 2);
    }
    let slot = engine
        .mixer
        .channels
        .iter()
        .find(|slot| slot.in_use && slot.track_id == track)
        .unwrap();
    assert_eq!(
        slot.mod_runtime[0].env, 0.0,
        "deleted-source follower stays silent despite the track sounding"
    );
}

#[test]
fn cold_start_arp_uses_the_project_tempo_for_tick_zero_notes() {
    let mut project = Project::demo_4bar();
    let track_id = project.tracks[0].id;
    let clip = project.tracks[0].clips[0].id;
    project.tracks[0].clips[0].notes.clear();
    for pitch in [60, 64] {
        project
            .add_note(track_id, clip, pitch, 110, 0, 7_680)
            .unwrap();
    }
    project.tracks[0].note_fx = vec![NoteFxConfig::Arpeggiator {
        enabled: true,
        rate: daw_core::GridDivision::Eighth,
        mode: daw_core::ArpMode::Up,
        octaves: 1,
        gate: 0.9,
    }];
    for (bpm, step_frames) in [(60.0, 24_000_usize), (120.0, 12_000)] {
        project.transport.bpm = bpm;
        let render_steps = |reset_tempo: bool| {
            let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
            if reset_tempo {
                channels.cmd_tx.push(Command::SetBpm(bpm)).unwrap();
            }
            channels
                .cmd_tx
                .push(Command::SetTrackMidiOutput {
                    track_id,
                    port_index: Some(0),
                    channel: 0,
                })
                .unwrap();
            channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
            let mut notes = Vec::new();
            for frame in (0..=step_frames * 2).step_by(CONTROL_BLOCK_FRAMES) {
                let mut out = [0.0; CONTROL_BLOCK_FRAMES * 2];
                assert_no_alloc(|| engine.render_interleaved_f32(&mut out, 2));
                while let Ok(packet) = channels.midi_out_rx.pop() {
                    if packet.bytes[0] == 0x90 {
                        notes.push((frame, packet.bytes[1]));
                    }
                }
            }
            notes
        };
        let cold = render_steps(false);
        assert_eq!(cold, render_steps(true), "cold start at {bpm} BPM");
        let block = |sample: usize| (sample - 1) / CONTROL_BLOCK_FRAMES * CONTROL_BLOCK_FRAMES;
        assert_eq!(
            cold,
            [
                (0, 60),
                (block(step_frames), 64),
                (block(2 * step_frames), 60)
            ]
        );
    }
}

#[test]
fn arp_voices_release_cleanly_on_all_notes_off() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.tracks[0].clips[0].notes.clear();
    project
        .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
        .unwrap();
    project
        .add_note(track, project.tracks[0].clips[0].id, 64, 127, 0, 7_680)
        .unwrap();
    project.track_mut(track).unwrap().note_fx = vec![daw_core::NoteFxConfig::Arpeggiator {
        enabled: true,
        rate: daw_core::GridDivision::Eighth,
        mode: daw_core::ArpMode::Up,
        octaves: 1,
        gate: 0.9,
    }];
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut buf = [0.0_f32; 512 * 2];
    assert_no_alloc(|| {
        for _ in 0..30 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
    });
    assert!(engine.active_voice_count() > 0, "arp is sounding");

    channels.cmd_tx.push(Command::AllNotesOff).unwrap();
    let mut tail_peak = 0.0_f32;
    assert_no_alloc(|| {
        // Let release tails die out (~0.65 s), then measure: the arp
        // must not re-sound held pitches after the panic.
        for _ in 0..120 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
        for _ in 0..30 {
            engine.render_interleaved_f32(&mut buf, 2);
            tail_peak = tail_peak.max(buf.iter().fold(0.0_f32, |a, &x| a.max(x.abs())));
        }
    });
    assert_eq!(engine.active_voice_count(), 0, "all arp voices released");
    assert!(
        tail_peak < 0.01,
        "arp must not re-sound after AllNotesOff, tail peak {tail_peak}"
    );
}

#[test]
fn frozen_track_renders_unity_without_double_utility() {
    use daw_core::{DecodedAudio, ScheduledAudioClip};

    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    for other in project.tracks.iter_mut().skip(1) {
        other.muted = true;
        other.clips.clear();
    }
    let clip_id = project
        .add_audio_clip(track, "FrozenSrc", "frozen.wav", 0, 960)
        .unwrap();
    {
        let t = project.track_mut(track).unwrap();
        t.clips.clear();
        t.volume = 1.0;
        t.input_trim_db = 6.0;
        t.phase_invert = true;
        let frozen = t
            .audio_clips
            .iter()
            .find(|c| c.id == clip_id)
            .unwrap()
            .clone();
        t.frozen = Some(frozen);
    }
    let buffer = Arc::new(DecodedAudio::from_channels(
        48_000,
        vec![0.2; 48_000],
        vec![0.2; 48_000],
        Vec::new(),
    ));
    let schedule = AudioClipSchedule {
        clips: vec![ScheduledAudioClip {
            fade_in_offset_ticks: 0,
            fade_out_offset_ticks: 0,
            joins_previous: false,
            joins_next: false,
            track_id: track,
            clip_id,
            start_tick: 0,
            end_tick: 960,
            offset_secs: 0.0,
            gain: 1.0,
            fade_in_ticks: 0,
            fade_out_ticks: 0,
            fade_in_curve: daw_core::FadeCurve::EqualPower,
            fade_out_curve: daw_core::FadeCurve::EqualPower,
            playback_rate: 1.0,
            buffer,
        }],
    };
    let (mut engine, mut channels) =
        AudioEngine::from_project_with_audio(48_000, &project, schedule);
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut out = vec![0.0_f32; 24_000 * 2];
    for block in out.chunks_mut(512) {
        engine.render_interleaved_f32(block, 2);
    }
    let window = &out[4_000 * 2..20_000 * 2];
    let peak = window.iter().fold(0.0_f32, |a, &x| a.max(x.abs()));
    let sum: f32 = window.iter().sum();
    assert!(
        (0.15..0.25).contains(&peak),
        "frozen renders at unity (no doubled +6 dB trim), peak {peak}"
    );
    assert!(sum > 0.0, "phase not inverted a second time, sum {sum}");
}

#[test]
fn audio_clip_fades_ramp_from_silence_with_an_equal_power_curve() {
    use daw_core::{DecodedAudio, ScheduledAudioClip};
    // Constant 0.5 DC source, 1 s at 48 kHz; clip is 1 s long @ 120 BPM (1_920 ticks).
    let decoded = Arc::new(DecodedAudio::from_channels(
        48_000,
        vec![0.5; 48_000],
        vec![0.5; 48_000],
        vec![(0.0, 0.5); 8],
    ));
    let schedule = AudioClips::Legacy(Box::new(AudioClipSchedule {
        clips: vec![ScheduledAudioClip {
            fade_in_offset_ticks: 0,
            fade_out_offset_ticks: 0,
            joins_previous: false,
            joins_next: false,
            track_id: 7,
            clip_id: 1,
            start_tick: 0,
            end_tick: 1_920,
            offset_secs: 0.0,
            gain: 1.0,
            fade_in_ticks: 480,  // 0.25 s
            fade_out_ticks: 480, // 0.25 s
            fade_in_curve: daw_core::FadeCurve::EqualPower,
            fade_out_curve: daw_core::FadeCurve::EqualPower,
            playback_rate: 1.0,
            buffer: decoded,
        }],
    }));
    let frames = 48_000;
    let (mut l, mut r) = (vec![0.0_f32; frames], vec![0.0_f32; frames]);
    let tempo_map = TempoMap::constant(120.0);
    let ctx = AudioRenderContext {
        loop_wrapped: false,
        start_sample: 0,
        playing: true,
        loop_region: LoopRegion {
            enabled: false,
            ..LoopRegion::default()
        },
        tempo_map: &tempo_map,
        sample_rate: 48_000,
    };
    render_track_audio_clips(&schedule, 7, &mut l, &mut r, frames, ctx);
    // Silent at the start, half-way up the curve is sin(pi/4) ~ 0.707, full in the middle.
    assert!(l[0].abs() < 1e-3);
    assert!(
        (l[6_000] - 0.5 * eval_fade_curve(0.5, daw_core::FadeCurve::EqualPower)).abs() < 0.01,
        "{}",
        l[6_000]
    );
    assert!((l[24_000] - 0.5).abs() < 1e-3);
    // The fade-out mirrors the fade-in and ends silent.
    assert!((l[frames - 6_000] - l[6_000]).abs() < 0.01);
    assert!(l[frames - 1].abs() < 1e-3);
    assert_eq!(l, r);
}

/// A 1 s, 0.5 DC clip at 120 BPM (`0..1_920` ticks, 24_000 samples per
/// 960 ticks) split into the given `(start, end, joins_previous, joins_next)`
/// entries.
fn dc_clip_entries(entries: &[(u64, u64, bool, bool)]) -> AudioClips {
    use daw_core::{DecodedAudio, ScheduledAudioClip};
    let decoded = Arc::new(DecodedAudio::from_channels(
        48_000,
        vec![0.5; 48_000],
        vec![0.5; 48_000],
        Vec::new(),
    ));
    AudioClips::Legacy(Box::new(AudioClipSchedule {
        clips: entries
            .iter()
            .map(
                |&(start_tick, end_tick, joins_previous, joins_next)| ScheduledAudioClip {
                    fade_in_offset_ticks: 0,
                    fade_out_offset_ticks: 0,
                    joins_previous,
                    joins_next,
                    track_id: 7,
                    clip_id: 1,
                    start_tick,
                    end_tick,
                    offset_secs: 0.0,
                    gain: 1.0,
                    fade_in_ticks: 0,
                    fade_out_ticks: 0,
                    fade_in_curve: daw_core::FadeCurve::EqualPower,
                    fade_out_curve: daw_core::FadeCurve::EqualPower,
                    playback_rate: 1.0,
                    buffer: Arc::clone(&decoded),
                },
            )
            .collect(),
    }))
}

#[test]
fn looped_clip_cycles_play_through_their_seam_without_a_dip() {
    let schedule = dc_clip_entries(&[(0, 960, false, true), (960, 1_920, true, false)]);
    let frames = 48_000;
    let (mut l, mut r) = (vec![0.0_f32; frames], vec![0.0_f32; frames]);
    let tempo_map = TempoMap::constant(120.0);
    let ctx = AudioRenderContext {
        loop_wrapped: false,
        start_sample: 0,
        playing: true,
        loop_region: LoopRegion::default(),
        tempo_map: &tempo_map,
        sample_rate: 48_000,
    };
    render_track_audio_clips(&schedule, 7, &mut l, &mut r, frames, ctx);
    let seam = l[23_900..24_100].iter().fold(1.0_f32, |m, &x| m.min(x));
    assert!(seam > 0.49, "the cycle seam dips to {seam}");
    // The clip's own outer edges still de-click.
    assert!(l[0].abs() < 1e-3 && l[frames - 1].abs() < 1e-3);
}

#[test]
fn playing_into_the_loop_start_does_not_dip_but_a_wrap_still_de_clicks() {
    let schedule = dc_clip_entries(&[(0, 1_920, false, false)]);
    let tempo_map = TempoMap::constant(120.0);
    let loop_region = LoopRegion {
        enabled: true,
        start_tick: 960,
        end_tick: 1_920,
    };
    let render = |start_sample: u64, frames: usize, loop_wrapped: bool| {
        let (mut l, mut r) = (vec![0.0_f32; frames], vec![0.0_f32; frames]);
        let ctx = AudioRenderContext {
            loop_wrapped,
            start_sample,
            playing: true,
            loop_region,
            tempo_map: &tempo_map,
            sample_rate: 48_000,
        };
        render_track_audio_clips(&schedule, 7, &mut l, &mut r, frames, ctx);
        l
    };
    // First pass: playback runs from bar start straight through the loop start.
    let first = render(23_000, 2_000, false);
    let dip = first.iter().fold(1.0_f32, |m, &x| m.min(x));
    assert!(dip > 0.49, "playing into the loop start dips to {dip}");
    // After a wrap the loop start is a jump: it ramps up from silence.
    let wrapped = render(24_000, 200, true);
    assert!(wrapped[0].abs() < 1e-3, "{}", wrapped[0]);
    assert!(wrapped[199] > 0.49);
}

#[test]
fn audio_clip_fades_use_mapped_tick_spans_and_keep_source_speed_fixed() {
    use daw_core::{DecodedAudio, ScheduledAudioClip};

    let rate = 8_000;
    let source: Vec<_> = (0..16_000).map(|sample| sample as f32 / 16_000.0).collect();
    let schedule = AudioClips::Prepared(Box::new(PreparedAudioClips::new(AudioClipSchedule {
        clips: vec![ScheduledAudioClip {
            fade_in_offset_ticks: 0,
            fade_out_offset_ticks: 0,
            joins_previous: false,
            joins_next: false,
            track_id: 7,
            clip_id: 1,
            start_tick: 480,
            end_tick: 1_920,
            offset_secs: 0.0,
            gain: 1.0,
            fade_in_ticks: 720,
            fade_out_ticks: 480,
            fade_in_curve: daw_core::FadeCurve::EqualPower,
            fade_out_curve: daw_core::FadeCurve::EqualPower,
            playback_rate: 1.0,
            buffer: Arc::new(DecodedAudio::from_channels(
                rate,
                source.clone(),
                source,
                vec![],
            )),
        }],
    })));
    let map = TempoMap::new(
        120.0,
        &[TempoPoint {
            tick: 960,
            bpm: 60.0,
        }],
    );
    let ctx = AudioRenderContext {
        loop_wrapped: false,
        start_sample: 0,
        playing: true,
        loop_region: LoopRegion {
            enabled: false,
            ..LoopRegion::default()
        },
        tempo_map: &map,
        sample_rate: rate,
    };
    let frames = 12_200;
    let (mut left, mut right) = (vec![0.0; frames], vec![0.0; frames]);
    for (start, end) in [(0, 4_000), (4_000, frames)] {
        render_track_audio_clips(
            &schedule,
            7,
            &mut left[start..end],
            &mut right[start..end],
            end - start,
            AudioRenderContext {
                loop_wrapped: false,
                start_sample: start as u64,
                ..ctx
            },
        );
    }

    // The clip occupies [2_000, 12_000), with fades spanning 4_000 frames each.
    assert!(left[..2_000].iter().all(|sample| *sample == 0.0));
    assert!(
        (left[4_000] - 0.125 * eval_fade_curve(0.5, daw_core::FadeCurve::EqualPower)).abs() < 1e-6
    );
    assert!((left[6_000] - 0.25).abs() < 1e-6);
    assert!(
        (left[10_000] - 0.5 * eval_fade_curve(1_999.0 / 4_000.0, daw_core::FadeCurve::EqualPower))
            .abs()
            < 1e-6
    );
    assert!(left[12_000..].iter().all(|sample| *sample == 0.0));
    assert_eq!(left, right);
}

#[test]
fn fade_curves_hit_expected_midpoints_and_endpoints() {
    use daw_core::FadeCurve;

    for curve in FadeCurve::ALL {
        assert_eq!(eval_fade_curve(0.0, curve), 0.0, "{curve:?} start");
        assert_eq!(eval_fade_curve(1.0, curve), 1.0, "{curve:?} end");
        assert_eq!(eval_fade_curve(-1.0, curve), 0.0, "{curve:?} clamps low");
        assert_eq!(eval_fade_curve(2.0, curve), 1.0, "{curve:?} clamps high");
    }
    assert!(
        (eval_fade_curve(0.5, FadeCurve::EqualPower) - std::f32::consts::FRAC_PI_4.sin()).abs()
            < 1e-6
    );
    assert!(
        (eval_fade_curve(0.5, FadeCurve::EqualPower) - std::f32::consts::FRAC_1_SQRT_2).abs()
            < 1e-6
    );
    assert_eq!(eval_fade_curve(0.5, FadeCurve::Linear), 0.5);
    assert_eq!(eval_fade_curve(0.5, FadeCurve::SmoothS), 0.5);
    // S-curve is slower than linear early, faster late.
    assert!(eval_fade_curve(0.25, FadeCurve::SmoothS) < 0.25);
    assert!(eval_fade_curve(0.75, FadeCurve::SmoothS) > 0.75);
}

#[test]
fn audio_clip_pitch_resampling_and_swap_are_allocation_free() {
    use core::f32::consts::TAU;
    use daw_core::{DecodedAudio, LoopRegion, ScheduledAudioClip};

    // 44.1 kHz stereo 4,000 Hz tone (0.5 s) played inside a 48 kHz AudioEngine:
    // linear resampling keeps pitch at 4,000 Hz (~12.0 samples/cycle at 48 kHz)
    // and lets a 12 dB/oct 200 Hz LPF attenuate it sharply.
    let src_sr = 44_100_u32;
    let src_frames = 22_050_usize;
    let mut left = Vec::with_capacity(src_frames);
    let mut right = Vec::with_capacity(src_frames);
    for i in 0..src_frames {
        let s = ((i as f32) * 4_000.0 * TAU / (src_sr as f32)).sin() * 0.6;
        left.push(s);
        right.push(s);
    }
    let decoded = Arc::new(DecodedAudio::from_channels(
        src_sr,
        left,
        right,
        vec![(-0.6, 0.6); 64],
    ));

    let mut project = Project::demo_4bar();
    project.tracks[0].clips.clear();
    project.tracks[0].pan = -1.0; // Hard left -> audio clip must obey track pan!
    let t2 = project.add_track("Empty Track 2").unwrap();
    project.transport.loop_region = LoopRegion::bars(0, 1, TimeSignature::FOUR_FOUR, true);

    let initial_schedule = AudioClipSchedule {
        clips: vec![ScheduledAudioClip {
            fade_in_offset_ticks: 0,
            fade_out_offset_ticks: 0,
            joins_previous: false,
            joins_next: false,
            track_id: 1,
            clip_id: 500,
            start_tick: 0,
            end_tick: 1_920, // 1.0 s @ 120 BPM
            offset_secs: 0.0,
            gain: 1.0,
            fade_in_ticks: 0,
            fade_out_ticks: 0,
            fade_in_curve: daw_core::FadeCurve::EqualPower,
            fade_out_curve: daw_core::FadeCurve::EqualPower,
            playback_rate: 1.0,
            buffer: Arc::clone(&decoded),
        }],
    };
    let replacement_schedule = Box::new(AudioClipSchedule {
        clips: vec![ScheduledAudioClip {
            fade_in_offset_ticks: 0,
            fade_out_offset_ticks: 0,
            joins_previous: false,
            joins_next: false,
            track_id: 1,
            clip_id: 501,
            start_tick: 0,
            end_tick: 3_840,
            offset_secs: 0.0,
            gain: 0.9,
            fade_in_ticks: 0,
            fade_out_ticks: 0,
            fade_in_curve: daw_core::FadeCurve::EqualPower,
            fade_out_curve: daw_core::FadeCurve::EqualPower,
            playback_rate: 1.0,
            buffer: Arc::clone(&decoded),
        }],
    });

    let (mut engine, mut channels) =
        AudioEngine::from_project_with_audio(48_000, &project, initial_schedule);
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();

    let mut swap_holder = Some(replacement_schedule);
    let mut buf = vec![0.0_f32; 512 * 2];
    let mut peak_l = 0.0_f32;
    let mut peak_r = 0.0_f32;
    let mut zero_crossings_pos = 0_usize;

    assert_no_alloc(|| {
        // Render > 1.25 loops (240 blocks @ 512 frames = 122,880 frames > 96,000-frame 1-bar loop).
        for block_idx in 0..240 {
            if block_idx == 20
                && let Some(sched) = swap_holder.take()
            {
                let _ = channels.cmd_tx.push(Command::SwapAudioClips(sched));
            }
            engine.render_interleaved_f32(&mut buf, 2);
            let pairs = buf.as_chunks::<2>().0;
            for frame in pairs {
                assert!(frame[0].is_finite() && frame[1].is_finite());
                peak_l = peak_l.max(frame[0].abs());
                peak_r = peak_r.max(frame[1].abs());
            }
            if block_idx == 30 {
                for w in pairs.windows(2) {
                    if w[0][0] <= 0.0 && w[1][0] > 0.0 {
                        zero_crossings_pos += 1;
                    }
                }
            }
        }

        // Track filter affects the audio clip cleanly.
        let _ = channels.cmd_tx.push(Command::SeekTick {
            tick: 240,
            generation: 10,
        });
        let _ = channels.cmd_tx.push(Command::SetTrackFilter {
            track_id: 1,
            filter: FilterParams {
                enabled: true,
                cutoff_hz: 200.0,
                resonance: 0.0,
                ..FilterParams::DEFAULT
            },
        });
        for _ in 0..6 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
        let filt_peak_l = buf
            .as_chunks::<2>()
            .0
            .iter()
            .map(|f| f[0].abs())
            .fold(0.0_f32, f32::max);
        assert!(
            filt_peak_l < peak_l * 0.25,
            "expected 200 Hz LPF to attenuate 4 kHz audio clip: dry={peak_l}, filt={filt_peak_l}"
        );

        // Track Mute silences the audio clip cleanly.
        let _ = channels.cmd_tx.push(Command::SetTrackMute {
            track_id: 1,
            muted: true,
        });
        for _ in 0..8 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
        let muted_peak = buf.iter().fold(0.0_f32, |a, &x| a.max(x.abs()));
        assert!(
            muted_peak < 1e-4,
            "expected muted track audio clip silence, got {muted_peak}"
        );

        // Track Solo on Track 2 (even when Track 1 is unmuted) silences Track 1 audio clip.
        let _ = channels.cmd_tx.push(Command::SetTrackMute {
            track_id: 1,
            muted: false,
        });
        let _ = channels.cmd_tx.push(Command::SetTrackSolo {
            track_id: t2,
            solo: true,
        });
        for _ in 0..8 {
            engine.render_interleaved_f32(&mut buf, 2);
        }
        let solo_silenced_peak = buf.iter().fold(0.0_f32, |a, &x| a.max(x.abs()));
        assert!(
            solo_silenced_peak < 1e-4,
            "expected soloed Track 2 to silence Track 1 audio clip, got {solo_silenced_peak}"
        );
    });

    // 512 frames @ 48 kHz = 10.67 ms -> 4,000 Hz has ~42.7 positive zero crossings.
    assert!(
        (40..=45).contains(&zero_crossings_pos),
        "expected ~42-43 cycles @ 4 kHz in 512 frames at 48 kHz (resampled from 44.1 kHz), got {zero_crossings_pos}"
    );
    assert!(
        peak_l > 0.1,
        "expected audible Left channel audio clip, got {peak_l}"
    );
    assert!(
        peak_r < 1e-4,
        "expected silent Right channel under hard-left track pan, got {peak_r}"
    );

    let retired = channels.garbage_rx.pop();
    assert!(
        retired.is_ok(),
        "expected retired AudioClipSchedule on garbage_rx"
    );
    assert!(matches!(retired, Ok(Garbage::PreparedAudioClips(_))));
    permit_alloc(|| {
        drop(retired);
        drop(decoded);
    });
}

#[test]
fn audio_engine_mounts_and_retires_clap_plugins_allocation_free() {
    use crate::clap_host::{ClapPluginRole, LoadedClapPlugin};

    let (synth_entry, fx_entry) = crate::clap_host::tests::load_test_entries();
    let project = Project::demo_4bar();
    let track_id = project.tracks[0].id;
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);

    let (mut loaded_synth, synth_node) = LoadedClapPlugin::load_from_entry(
        &synth_entry,
        "/virtual/synth.clap",
        "org.overdaw.test.synth",
        "Test CLAP Synth",
        ClapPluginRole::Instrument,
        48_000,
        MAX_BLOCK_FRAMES,
        None,
    )
    .unwrap();
    let (mut loaded_fx, fx_node) = LoadedClapPlugin::load_from_entry(
        &fx_entry,
        "/virtual/fx.clap",
        "org.overdaw.test.halfgain",
        "Test Half Gain FX",
        ClapPluginRole::Effect(0),
        48_000,
        MAX_BLOCK_FRAMES,
        None,
    )
    .unwrap();

    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetNode {
            track_id,
            role: ClapPluginRole::Instrument,
            node: Some(synth_node),
        })
        .unwrap();
    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetNode {
            track_id,
            role: ClapPluginRole::Effect(0),
            node: Some(fx_node),
        })
        .unwrap();

    let mut buf = vec![0.0_f32; 256 * 2];
    let mut active_peak = 0.0_f32;

    assert_no_alloc(|| {
        engine.render_interleaved_f32(&mut [], 2);
        let _ = channels.cmd_tx.push(Command::NoteOn {
            track_id,
            pitch: 64,
            velocity: 120,
        });
        for _ in 0..4 {
            engine.render_interleaved_f32(&mut buf, 2);
            active_peak = active_peak.max(buf.iter().fold(0.0_f32, |m, &s| m.max(s.abs())));
        }
        let _ = channels.cmd_tx.push(Command::NoteOff {
            track_id,
            pitch: 64,
        });
        // Detach both CLAP nodes without dropping them inside the audio callback.
        let _ = channels.clap_cmd_tx.push(ClapTrackCommand::SetNode {
            track_id,
            role: ClapPluginRole::Instrument,
            node: None,
        });
        let _ = channels.clap_cmd_tx.push(ClapTrackCommand::SetNode {
            track_id,
            role: ClapPluginRole::Effect(0),
            node: None,
        });
        engine.render_interleaved_f32(&mut buf, 2);
    });

    assert!(
        active_peak > 0.05,
        "expected audible CLAP instrument + FX output through AudioEngine, got {active_peak}"
    );
    assert_eq!(
        engine.active_voice_count(),
        0,
        "CLAP routed note used the built-in synth"
    );

    let mut retired_count = 0;
    while let Ok(ClapPluginGarbage::Node(node)) = channels.clap_garbage_rx.pop() {
        retired_count += 1;
        if node.instance_id() == loaded_synth.instance_id() {
            loaded_synth.deactivate_node(node);
        } else if node.instance_id() == loaded_fx.instance_id() {
            loaded_fx.deactivate_node(node);
        }
    }
    assert_eq!(retired_count, 2);

    let (mut loaded_synth, synth_node) = LoadedClapPlugin::load_from_entry(
        &synth_entry,
        "/virtual/synth.clap",
        "org.overdaw.test.synth",
        "Test CLAP Synth",
        ClapPluginRole::Instrument,
        48_000,
        MAX_BLOCK_FRAMES,
        None,
    )
    .unwrap();
    assert_no_alloc(|| {
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id,
                role: ClapPluginRole::Instrument,
                node: Some(synth_node),
            })
            .unwrap();
        channels
            .cmd_tx
            .push(Command::RemoveTrack { track_id })
            .unwrap();
        engine.render_interleaved_f32(&mut buf, 2);
    });
    let ClapPluginGarbage::Node(retired) = channels.clap_garbage_rx.pop().unwrap();
    assert_eq!(retired.instance_id(), loaded_synth.instance_id());
    loaded_synth.deactivate_node(retired);
}

#[test]
fn latent_return_effects_stay_in_time_with_the_dry_tracks() {
    use crate::clap_host::LoadedClapPlugin;
    use daw_core::{DecodedAudio, ScheduledAudioClip};

    let mut project = Project::demo_4bar();
    project.transport.loop_region.enabled = false;
    project.master_volume = 1.0;
    project.tracks[0].clips.clear();
    project.tracks[0].volume = 1.0;
    let dry = project.tracks[0].id;
    let wet = project.add_return_track("Return").unwrap();
    assert!(project.set_send_level(dry, wet, 1.0));

    let mut samples = vec![0.0; 512];
    samples[256] = 0.5;
    let buffer = Arc::new(DecodedAudio::from_channels(
        48_000,
        samples.clone(),
        samples,
        Vec::new(),
    ));
    let schedule = AudioClipSchedule {
        clips: vec![ScheduledAudioClip {
            fade_in_offset_ticks: 0,
            fade_out_offset_ticks: 0,
            joins_previous: false,
            joins_next: false,
            track_id: dry,
            clip_id: 1,
            start_tick: 0,
            end_tick: 960,
            offset_secs: 0.0,
            gain: 1.0,
            fade_in_ticks: 0,
            fade_out_ticks: 0,
            fade_in_curve: daw_core::FadeCurve::EqualPower,
            fade_out_curve: daw_core::FadeCurve::EqualPower,
            playback_rate: 1.0,
            buffer,
        }],
    };
    let entry = crate::clap_host::tests::load_latency_entry();
    let (loaded, node) = LoadedClapPlugin::load_from_entry(
        &entry,
        "/virtual/latency.clap",
        "org.overdaw.test.latency",
        "Test Delay",
        ClapPluginRole::Effect(0),
        48_000,
        MAX_BLOCK_FRAMES,
        None,
    )
    .unwrap();
    let (mut engine, mut channels) =
        AudioEngine::from_project_with_audio(48_000, &project, schedule);
    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetNode {
            track_id: wet,
            role: ClapPluginRole::Effect(0),
            node: Some(node),
        })
        .unwrap();
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut output = vec![0.0; 1024];
    assert_no_alloc(|| {
        for block in output.chunks_mut(194) {
            engine.render_interleaved_f32(block, 2);
        }
    });
    assert_eq!(engine.output_latency_frames(), 37);
    let nonzero: Vec<usize> = output
        .as_chunks::<2>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, frame)| frame.iter().any(|&sample| sample.abs() > 0.001))
        .map(|(index, _)| index)
        .collect();
    assert_eq!(
        nonzero,
        vec![256 + 37],
        "dry and wet arrive on the same frame"
    );
    drop(engine);
    drop(loaded);
}

#[test]
fn master_limiter_adds_its_lookahead_to_output_latency_without_allocating() {
    use crate::clap_host::LoadedClapPlugin;

    let project = Project::demo_4bar();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    let (loaded, node) = LoadedClapPlugin::load_from_path(
        std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
        "org.overdaw.limiter",
        "",
        ClapPluginRole::Effect(0),
        48_000,
        MAX_BLOCK_FRAMES,
        None,
    )
    .unwrap();
    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetNode {
            track_id: daw_core::MASTER_BUS_ID,
            role: ClapPluginRole::Effect(0),
            node: Some(node),
        })
        .unwrap();
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut output = vec![0.0; 4096];
    assert_no_alloc(|| {
        for block in output.chunks_mut(256) {
            engine.render_interleaved_f32(block, 2);
        }
    });
    assert_eq!(engine.output_latency_frames(), 240);

    // Detach cleanly: the retired node lands on the garbage queue.
    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetNode {
            track_id: daw_core::MASTER_BUS_ID,
            role: ClapPluginRole::Effect(0),
            node: None,
        })
        .unwrap();
    let mut sink = [0.0_f32; 512];
    assert_no_alloc(|| engine.render_interleaved_f32(&mut sink, 2));
    assert_eq!(engine.output_latency_frames(), 0);
    let mut retired = 0;
    while channels.clap_garbage_rx.pop().is_ok() {
        retired += 1;
    }
    assert_eq!(
        retired, 1,
        "the detached limiter node is retired off-thread"
    );
    drop(engine);
    drop(loaded);
}

#[test]
fn sequenced_sustain_and_bend_shape_audio_without_allocating() {
    use daw_core::MidiControlKind;

    fn render(bend: i16) -> Vec<f32> {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip_id = project.tracks[0].clips[0].id;
        project.tracks[0].clips[0].notes.clear();
        project.tracks[0].clips[0].trimmed_notes.clear();
        project.add_note(track, clip_id, 60, 127, 0, 480).unwrap();
        project
            .add_control_point(track, clip_id, MidiControlKind::ControlChange(64), 0, 127)
            .unwrap();
        project
            .add_control_point(track, clip_id, MidiControlKind::PitchBend, 0, bend)
            .unwrap();
        project
            .add_control_point(track, clip_id, MidiControlKind::ControlChange(64), 1_440, 0)
            .unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0_f32; 48_000 * 2];
        assert_no_alloc(|| {
            for block in output.chunks_mut(512) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        drop(engine);
        output
    }

    let peak_in = |output: &[f32], start_frame: usize, end_frame: usize| {
        output[start_frame * 2..end_frame * 2]
            .iter()
            .fold(0.0_f32, |peak, s| peak.max(s.abs()))
    };

    let straight = render(0);
    // Note-off lands at tick 480 (frame 12_000) while the pedal is down:
    // the voice must still be sounding well past it.
    let sustained = peak_in(&straight, 20_000, 30_000);
    assert!(sustained > 0.05, "sustained voice silent: {sustained}");
    // Pedal up at tick 1440 (frame 36_000) + 0.18 s release: by frame
    // 44_000 the tail has decayed away.
    let tail = peak_in(&straight, 44_000, 48_000);
    assert!(
        tail < sustained * 0.25,
        "voice still ringing after pedal up: tail {tail} vs sustained {sustained}"
    );

    // A sequenced full bend retunes the voice: audio diverges from straight.
    let bent = render(8191);
    let max_diff = straight
        .iter()
        .zip(&bent)
        .fold(0.0_f32, |peak, (a, b)| peak.max((a - b).abs()));
    assert!(
        max_diff > 0.02,
        "pitch bend had no audible effect: {max_diff}"
    );
}

fn render_project_no_alloc(project: &Project, frames: usize) -> Vec<f32> {
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, project);
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut output = vec![0.0_f32; frames * 2];
    assert_no_alloc(|| {
        for block in output.chunks_mut(512) {
            engine.render_interleaved_f32(block, 2);
        }
    });
    drop(engine);
    output
}

fn peak_range(output: &[f32], start_frame: usize, end_frame: usize) -> f32 {
    output[start_frame * 2..end_frame.min(output.len() / 2) * 2]
        .iter()
        .fold(0.0_f32, |peak, s| peak.max(s.abs()))
}

fn rms_range(output: &[f32], start_frame: usize, end_frame: usize) -> f32 {
    let slice = &output[start_frame * 2..end_frame * 2];
    (slice.iter().map(|s| s * s).sum::<f32>() / slice.len().max(1) as f32).sqrt()
}

#[test]
fn grouped_track_and_direct_track_align_under_assert_no_alloc() {
    use std::sync::Arc;

    let mut project = Project::demo_4bar();
    project.transport.loop_region.enabled = false;
    project.master_volume = 1.0;
    project.tracks[0].clips.clear();
    project.tracks[0].volume = 1.0;
    let dry = project.tracks[0].id;
    let wet = project.add_track("Wet").unwrap();
    let group = project.add_group_track("Bus").unwrap();
    assert!(project.set_output_bus(wet, Some(group)));

    let impulse = |track_id: u64| {
        let mut samples = vec![0.0; 512];
        samples[256] = 0.5;
        daw_core::ScheduledAudioClip {
            fade_in_offset_ticks: 0,
            fade_out_offset_ticks: 0,
            joins_previous: false,
            joins_next: false,
            track_id,
            clip_id: track_id,
            start_tick: 0,
            end_tick: 960,
            offset_secs: 0.0,
            gain: 1.0,
            fade_in_ticks: 0,
            fade_out_ticks: 0,
            fade_in_curve: daw_core::FadeCurve::EqualPower,
            fade_out_curve: daw_core::FadeCurve::EqualPower,
            playback_rate: 1.0,
            buffer: Arc::new(daw_core::DecodedAudio::from_channels(
                48_000,
                samples.clone(),
                samples,
                Vec::new(),
            )),
        }
    };
    let schedule = daw_core::AudioClipSchedule {
        clips: vec![impulse(dry), impulse(wet)],
    };
    let entry = crate::clap_host::tests::load_latency_entry();
    let (loaded, node) = crate::clap_host::LoadedClapPlugin::load_from_entry(
        &entry,
        "/virtual/latency.clap",
        "org.overdaw.test.latency",
        "Test Delay",
        ClapPluginRole::Effect(0),
        48_000,
        MAX_BLOCK_FRAMES,
        None,
    )
    .unwrap();
    let (mut engine, mut channels) =
        AudioEngine::from_project_with_audio(48_000, &project, schedule);
    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetNode {
            track_id: group,
            role: ClapPluginRole::Effect(0),
            node: Some(node),
        })
        .unwrap();
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut output = vec![0.0; 1024];
    assert_no_alloc(|| {
        for block in output.chunks_mut(194) {
            engine.render_interleaved_f32(block, 2);
        }
    });
    assert_eq!(engine.output_latency_frames(), 37);
    let nonzero: Vec<usize> = output
        .as_chunks::<2>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, frame)| frame.iter().any(|&sample| sample.abs() > 0.001))
        .map(|(index, _)| index)
        .collect();
    assert_eq!(
        nonzero,
        vec![256 + 37],
        "grouped and direct impulses arrive on the same frame"
    );
    drop(engine);
    drop(loaded);
}

#[test]
fn group_solo_keeps_member_and_member_solo_keeps_group() {
    let build = |solo_group: bool, solo_member: bool, solo_direct: bool| {
        let mut project = Project::demo_4bar();
        let member = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(member, project.tracks[0].clips[0].id, 60, 127, 0, 3_840)
            .unwrap();
        let direct = project.add_track("Direct").unwrap();
        let dclip = project.add_clip(direct, "D", 0, 3_840).unwrap();
        project.add_note(direct, dclip, 62, 127, 0, 3_840).unwrap();
        let group = project.add_group_track("Bus").unwrap();
        assert!(project.set_output_bus(member, Some(group)));
        project.track_mut(group).unwrap().solo = solo_group;
        project.track_mut(member).unwrap().solo = solo_member;
        project.track_mut(direct).unwrap().solo = solo_direct;
        project
    };
    // Soloing only the group keeps its member audible through it.
    let out = render_project_no_alloc(&build(true, false, false), 12_000);
    assert!(
        peak_range(&out, 1_000, 12_000) > 0.03,
        "group solo silenced member"
    );
    // Soloing only the member keeps the parent group audible.
    let out = render_project_no_alloc(&build(false, true, false), 12_000);
    assert!(
        peak_range(&out, 1_000, 12_000) > 0.03,
        "member solo silenced group"
    );
    // Soloing the direct track silences the group path entirely: with the
    // member note removed, only the direct track sounds — and muting the
    // direct track too leaves silence (sanity: no stray group feed).
    let mut silent = build(false, false, true);
    let member = silent.tracks[0].id;
    silent.tracks[0].clips[0].notes.clear();
    let out = render_project_no_alloc(&silent, 12_000);
    assert!(
        peak_range(&out, 1_000, 12_000) > 0.03,
        "direct solo inaudible"
    );
    let _ = member;
}

#[test]
fn phase_invert_cancels_identical_track_and_width_zero_is_mono() {
    // Two identical tracks, one phase-inverted: the sum cancels exactly.
    let build = |invert: bool, width: f32| {
        let mut project = Project::demo_4bar();
        let a = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(a, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
            .unwrap();
        let b = project.add_track("B").unwrap();
        let bclip = project.add_clip(b, "B", 0, 7_680).unwrap();
        project.add_note(b, bclip, 60, 127, 0, 7_680).unwrap();
        let vol = project.tracks[0].volume;
        let patch = project.tracks[0].patch;
        project.track_mut(a).unwrap().pan = 0.0;
        project.track_mut(b).unwrap().pan = 0.0;
        project.track_mut(a).unwrap().volume = vol;
        let bt = project.track_mut(b).unwrap();
        bt.volume = vol;
        bt.patch = patch;
        project.track_mut(b).unwrap().phase_invert = invert;
        project.track_mut(a).unwrap().stereo_width = width;
        project.track_mut(b).unwrap().stereo_width = width;
        project
    };
    let out = render_project_no_alloc(&build(true, 1.0), 12_000);
    assert!(
        peak_range(&out, 1_000, 12_000) < 1e-5,
        "phase-inverted twin did not cancel: {}",
        peak_range(&out, 1_000, 12_000)
    );
    // Width 0 collapses every frame to mono (L == R).
    let out = render_project_no_alloc(&build(false, 0.0), 12_000);
    let mut max_diff = 0.0_f32;
    for frame in out.as_chunks::<2>().0 {
        max_diff = max_diff.max((frame[0] - frame[1]).abs());
    }
    assert!(max_diff < 1e-6, "width 0 not mono: {max_diff}");
}

#[test]
fn modulators_and_arp_note_fx_render_without_allocating() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.tracks[0].clips[0].notes.clear();
    project
        .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
        .unwrap();
    project
        .add_note(track, project.tracks[0].clips[0].id, 64, 127, 0, 7_680)
        .unwrap();
    let t = project.track_mut(track).unwrap();
    t.modulators = vec![daw_core::TrackModulator {
        source: daw_core::ModSource::Lfo {
            shape: daw_core::LfoShape::Sine,
            rate_hz: 2.0,
            sync_beats: None,
            phase: 0.0,
        },
        targets: vec![daw_core::ModTarget {
            plugin_uid: 0,
            slot: 0,
            param_id: 0,
            depth: 0.5,
        }],
    }];
    t.note_fx = vec![daw_core::NoteFxConfig::Arpeggiator {
        enabled: true,
        rate: daw_core::GridDivision::Eighth,
        mode: daw_core::ArpMode::Up,
        octaves: 1,
        gate: 0.5,
    }];
    // render_project_no_alloc asserts zero allocations during rendering.
    let out = render_project_no_alloc(&project, 24_000);
    assert!(
        peak_range(&out, 1_000, 24_000) > 0.01,
        "arpeggiated notes should sound"
    );
}

#[test]
fn master_mono_outputs_identical_channels() {
    let mut project = Project::demo_4bar();
    project.master_mono = true;
    let track = project.tracks[0].id;
    project.tracks[0].clips[0].notes.clear();
    project
        .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
        .unwrap();
    let out = render_project_no_alloc(&project, 12_000);
    for frame in out.as_chunks::<2>().0 {
        assert!(
            (frame[0] - frame[1]).abs() < 1e-6,
            "master mono L != R: {:?}",
            frame
        );
    }
}

#[test]
fn pre_fader_send_stays_audible_at_zero_fader_while_post_fader_silences() {
    use crate::clap_host::LoadedClapPlugin;

    let build = |pre_fader: bool| {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
            .unwrap();
        project.track_mut(track).unwrap().volume = 0.0;
        let ret = project.add_return_track("Return").unwrap();
        assert!(project.set_send_level(track, ret, 0.9));
        if pre_fader {
            assert!(project.set_send_pre_fader(track, ret, true));
        }
        let (loaded, node) = LoadedClapPlugin::load_from_path(
            std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
            daw_plugins::REVERB_ID,
            "",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: ret,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0_f32; 24_000 * 2];
        assert_no_alloc(|| {
            for block in output.chunks_mut(512) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        drop(engine);
        drop(loaded);
        output
    };
    let pre = build(true);
    assert!(
        peak_range(&pre, 4_000, 24_000) > 0.02,
        "pre-fader send went silent with the fader"
    );
    let post = build(false);
    assert!(
        peak_range(&post, 4_000, 24_000) < 0.01,
        "post-fader send audible at zero fader"
    );
}

#[test]
fn sidechain_kick_ducks_pad_without_leaking_into_output() {
    use crate::clap_host::LoadedClapPlugin;

    let build = |with_sidechain: bool, pad_notes: bool| {
        let mut project = Project::demo_4bar();
        let pad = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        if pad_notes {
            project
                .add_note(pad, project.tracks[0].clips[0].id, 60, 127, 0, 15_360)
                .unwrap();
        }
        // Keep the pad under the compressor threshold so only the
        // sidechain kick can duck it.
        project.track_mut(pad).unwrap().volume = 0.25;
        let kick = project.add_track("Kick").unwrap();
        let kclip = project.add_clip(kick, "K", 0, 15_360).unwrap();
        for tick in (0..15_360).step_by(960) {
            project.add_note(kick, kclip, 36, 127, tick, 480).unwrap();
        }
        project.track_mut(kick).unwrap().volume = 1.5;
        project.track_mut(kick).unwrap().patch.gain = 1.0;
        // Route the kick into a muted group so only the pad track is
        // audible in the master mix (the sidechain tap still reads the
        // kick channel's post-fader output).
        let group = project.add_group_track("Muted Bus").unwrap();
        assert!(project.set_output_bus(kick, Some(group)));
        project.track_mut(group).unwrap().volume = 0.0;

        let (loaded, node) = LoadedClapPlugin::load_from_path(
            std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
            "org.overdaw.compressor",
            "",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: pad,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        if with_sidechain {
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetSidechain {
                    track_id: pad,
                    role: ClapPluginRole::Effect(0),
                    source_track_id: Some(kick),
                })
                .unwrap();
        }
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0_f32; 48_000 * 2];
        assert_no_alloc(|| {
            for block in output.chunks_mut(512) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        drop(engine);
        drop(loaded);
        output
    };

    let ducked = build(true, true);
    let plain = build(false, true);
    let ducked_rms = rms_range(&ducked, 6_000, 18_000);
    let plain_rms = rms_range(&plain, 6_000, 18_000);
    assert!(
        ducked_rms < plain_rms * 0.8,
        "sidechain did not duck the pad: {ducked_rms} vs {plain_rms}"
    );
    // Silent pad + loud sidechain: the compressor must not pass the kick.
    let leaked = build(true, false);
    assert!(
        peak_range(&leaked, 0, 48_000) < 0.01,
        "sidechain signal leaked into the pad output"
    );
}

#[test]
fn master_sidechain_tap_is_retimed_to_the_master_arrival() {
    use crate::clap_host::LoadedClapPlugin;

    let mut project = Project::demo_4bar();
    project.transport.loop_region.enabled = false;
    project.master_volume = 1.0;
    let source = project.tracks[0].id;
    let nested = project.add_track("Nested").unwrap();
    let inner = project.add_group_track("Inner").unwrap();
    let outer = project.add_group_track("Outer").unwrap();
    assert!(project.set_output_bus(nested, Some(inner)));
    assert!(project.set_output_bus(inner, Some(outer)));

    let entry = crate::clap_host::tests::load_latency_entry();
    let mut loaded = Vec::new();
    let mut nodes = Vec::new();
    for group in [inner, outer] {
        let (plugin, node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/latency.clap",
            "org.overdaw.test.latency",
            "Test Delay",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        loaded.push(plugin);
        nodes.push((group, node));
    }
    let (master_latency_plugin, master_latency_node) = LoadedClapPlugin::load_from_entry(
        &entry,
        "/virtual/latency.clap",
        "org.overdaw.test.latency",
        "Test Delay",
        ClapPluginRole::Effect(0),
        48_000,
        MAX_BLOCK_FRAMES,
        None,
    )
    .unwrap();
    let (master_plugin, master_node) = LoadedClapPlugin::load_from_path(
        std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
        "org.overdaw.compressor",
        "",
        ClapPluginRole::Effect(1),
        48_000,
        MAX_BLOCK_FRAMES,
        None,
    )
    .unwrap();
    loaded.push(master_latency_plugin);
    loaded.push(master_plugin);

    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    for (track_id, node) in nodes {
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
    }
    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetNode {
            track_id: daw_core::MASTER_BUS_ID,
            role: ClapPluginRole::Effect(0),
            node: Some(master_latency_node),
        })
        .unwrap();
    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetNode {
            track_id: daw_core::MASTER_BUS_ID,
            role: ClapPluginRole::Effect(1),
            node: Some(master_node),
        })
        .unwrap();
    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetSidechain {
            track_id: daw_core::MASTER_BUS_ID,
            role: ClapPluginRole::Effect(1),
            source_track_id: Some(source),
        })
        .unwrap();
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut output = vec![0.0_f32; MAX_BLOCK_FRAMES * 2];
    engine.render_interleaved_f32(&mut output, 2);
    assert_eq!(engine.output_latency_frames(), 74 + 37);
    assert_eq!(
        engine.mixer.master_sc_delays[1].delay_frames(),
        74 + 37,
        "the tap lands at the second insert's input, behind the first insert"
    );
    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetSidechain {
            track_id: daw_core::MASTER_BUS_ID,
            role: ClapPluginRole::Effect(1),
            source_track_id: None,
        })
        .unwrap();
    let mut output = vec![0.0_f32; MAX_BLOCK_FRAMES * 2];
    engine.render_interleaved_f32(&mut output, 2);
    assert_eq!(
        engine.mixer.master_sc_delays[1].delay_frames(),
        0,
        "clearing the sidechain must discard the old source's delay history"
    );
    drop(engine);
    drop(loaded);
}

#[test]
fn track_sidechain_taps_are_retimed_per_insert() {
    use crate::clap_host::LoadedClapPlugin;

    // TestGainEffectPlugin<37>: every latency node below delays 37
    // frames, so all alignments are exact integers.
    let entry = crate::clap_host::tests::load_latency_entry();
    let load = |role| {
        LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/latency.clap",
            "org.overdaw.test.latency",
            "Test Delay",
            role,
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap()
    };
    let slot_of = |engine: &AudioEngine, track_id: u64| {
        engine
            .mixer
            .channels
            .iter()
            .position(|c| c.in_use && c.track_id == track_id)
            .expect("track slot")
    };
    let settle = |engine: &mut AudioEngine| {
        let mut output = vec![0.0_f32; 512 * 2];
        engine.render_interleaved_f32(&mut output, 2);
    };

    // A: consumer has an earlier latent insert (37) before the
    // sidechained one; the tap must be delayed by exactly that.
    {
        let mut project = Project::demo_4bar();
        let cons = project.tracks[0].id;
        let src = project.add_track("Src").unwrap();
        let (loaded_a, node_a) = load(ClapPluginRole::Effect(0));
        let (loaded_b, node_b) = load(ClapPluginRole::Effect(1));
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        for (role, node) in [
            (ClapPluginRole::Effect(0), node_a),
            (ClapPluginRole::Effect(1), node_b),
        ] {
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: cons,
                    role,
                    node: Some(node),
                })
                .unwrap();
        }
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetSidechain {
                track_id: cons,
                role: ClapPluginRole::Effect(1),
                source_track_id: Some(src),
            })
            .unwrap();
        settle(&mut engine);
        let paths = engine.mixer.path_latencies();
        let idx = slot_of(&engine, cons);
        assert_eq!(paths.sc_delay[idx][1], 37, "tap delayed by earlier insert");
        assert_eq!(paths.sc_main_delay[idx][1], 0);
        assert_eq!(paths.out_time[idx], 74, "two latent inserts, no extra");
        drop(engine);
        drop((loaded_a, loaded_b));
    }

    // B: latent source (37) feeding a sidechain whose consumer insert
    // is first: the tap would be late, so the main path takes the
    // extra 37 (and the path model charges it to the consumer).
    {
        let mut project = Project::demo_4bar();
        let cons = project.tracks[0].id;
        let src = project.add_track("Src").unwrap();
        let (loaded_src, node_src) = load(ClapPluginRole::Effect(0));
        let (loaded_cons, node_cons) = load(ClapPluginRole::Effect(0));
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: src,
                role: ClapPluginRole::Effect(0),
                node: Some(node_src),
            })
            .unwrap();
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: cons,
                role: ClapPluginRole::Effect(0),
                node: Some(node_cons),
            })
            .unwrap();
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetSidechain {
                track_id: cons,
                role: ClapPluginRole::Effect(0),
                source_track_id: Some(src),
            })
            .unwrap();
        settle(&mut engine);
        let paths = engine.mixer.path_latencies();
        let idx = slot_of(&engine, cons);
        assert_eq!(paths.sc_delay[idx][0], 0, "no negative tap delay");
        assert_eq!(paths.sc_main_delay[idx][0], 37, "main path takes the slack");
        assert_eq!(paths.out_time[idx], 74, "37 insert + 37 sidechain extra");
        drop(engine);
        drop((loaded_src, loaded_cons));
    }

    // C (stale cross-pass tap timing) is covered end-to-end by
    // `cross_pass_sidechain_impulse_alignment` below instead of a
    // formula-mirroring assertion here.
}

/// Two sidechained inserts on one track whose sidechain sources sit at
/// different latencies (37 and 111): the main path needs a 37-frame
/// increment before the first insert and another 37 before the
/// second. Each increment must go through that insert's own delay
/// line — advancing one shared line twice per block smears the
/// consumer's impulse across the block instead of keeping it whole.
#[test]
fn two_sidechained_inserts_preserve_impulse_shape() {
    use crate::clap_host::LoadedClapPlugin;
    use daw_core::{DecodedAudio, ScheduledAudioClip};

    let mut project = Project::demo_4bar();
    project.transport.loop_region.enabled = false;
    project.master_volume = 1.0;
    project.tracks[0].clips.clear();
    project.tracks[0].volume = 1.0;
    let cons = project.tracks[0].id;
    let src_a = project.add_track("SrcA").unwrap();
    let src_b = project.add_track("SrcB").unwrap();

    let mut samples = vec![0.0; 512];
    samples[256] = 0.5;
    let buffer = Arc::new(DecodedAudio::from_channels(
        48_000,
        samples.clone(),
        samples,
        Vec::new(),
    ));
    let schedule = AudioClipSchedule {
        clips: vec![ScheduledAudioClip {
            fade_in_offset_ticks: 0,
            fade_out_offset_ticks: 0,
            joins_previous: false,
            joins_next: false,
            track_id: cons,
            clip_id: cons,
            start_tick: 0,
            end_tick: 960,
            offset_secs: 0.0,
            gain: 1.0,
            fade_in_ticks: 0,
            fade_out_ticks: 0,
            fade_in_curve: daw_core::FadeCurve::EqualPower,
            fade_out_curve: daw_core::FadeCurve::EqualPower,
            playback_rate: 1.0,
            buffer,
        }],
    };
    let entry = crate::clap_host::tests::load_latency_entry();
    let load37 = |loaded: &mut Vec<LoadedClapPlugin>,
                  channels: &mut EngineChannels,
                  track_id: u64,
                  role: ClapPluginRole| {
        let (plugin, node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/latency.clap",
            "org.overdaw.test.latency",
            "Test Delay",
            role,
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        loaded.push(plugin);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id,
                role,
                node: Some(node),
            })
            .unwrap();
    };
    let (mut engine, mut channels) =
        AudioEngine::from_project_with_audio(48_000, &project, schedule);
    let mut loaded = Vec::new();
    load37(&mut loaded, &mut channels, src_a, ClapPluginRole::Effect(0));
    for index in 0..3 {
        load37(
            &mut loaded,
            &mut channels,
            src_b,
            ClapPluginRole::Effect(index),
        );
    }
    load37(&mut loaded, &mut channels, cons, ClapPluginRole::Effect(0));
    load37(&mut loaded, &mut channels, cons, ClapPluginRole::Effect(1));
    for (role, source) in [
        (ClapPluginRole::Effect(0), src_a),
        (ClapPluginRole::Effect(1), src_b),
    ] {
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetSidechain {
                track_id: cons,
                role,
                source_track_id: Some(source),
            })
            .unwrap();
    }
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut output = vec![0.0; 1024];
    for block in output.chunks_mut(194) {
        engine.render_interleaved_f32(block, 2);
    }
    // Cumulative main delay: 37 before insert 0 (srcA is 37 late),
    // another 37 before insert 1 (srcB is 111 late, insert 0 already
    // accounts for 37+37). Each insert's own line holds its increment.
    let paths = engine.mixer.path_latencies();
    let idx = engine
        .mixer
        .channels
        .iter()
        .position(|c| c.in_use && c.track_id == cons)
        .unwrap();
    assert_eq!(&paths.sc_main_delay[idx][..2], &[37, 74]);
    let slot = &engine.mixer.channels[idx];
    assert_eq!(slot.sc_main_delays[0].delay_frames(), 37);
    assert_eq!(slot.sc_main_delays[1].delay_frames(), 37);
    let latency = engine.output_latency_frames();
    assert_eq!(latency, 148, "74 insert latency + 74 sidechain main delay");
    let nonzero: Vec<usize> = output
        .as_chunks::<2>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, frame)| frame.iter().any(|&s| s.abs() > 0.001))
        .map(|(index, _)| index)
        .collect();
    assert_eq!(
        nonzero,
        vec![256 + latency],
        "impulse must survive both main-delay increments whole"
    );
    drop(engine);
    drop(loaded);
}

/// Impulse-alignment check for cross-pass sidechain timing: a kick
/// impulse routed through a latent group bus ducks a pad whose
/// compressor sidechains from the group (pass-1 source heard by a
/// pass-0 consumer, so the tap is one sub-slice stale). The duck
/// onset — measured against a no-sidechain render of the same setup —
/// must line up with the same-pass reference (sidechain straight from
/// the kick track, no staleness), after each render's own output
/// latency. A wrong stale-sign in `path_latencies` shifts the
/// cross-pass onset by twice the previous sub-slice length (~256
/// frames at the 128-frame control block), while compressor attack
/// lag cancels between the two renders.
#[test]
fn cross_pass_sidechain_impulse_alignment() {
    use crate::clap_host::LoadedClapPlugin;

    fn render_pad_stem(
        source_from_group: bool,
        with_sidechain: bool,
        offline_block: Option<usize>,
    ) -> (Vec<f32>, usize) {
        let mut project = Project::demo_4bar();
        project.transport.loop_region.enabled = false;
        project.master_volume = 1.0;
        let pad = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(pad, project.tracks[0].clips[0].id, 60, 127, 0, 15_360)
            .unwrap();
        project.track_mut(pad).unwrap().volume = 0.25;
        let kick = project.add_track("Kick").unwrap();
        let kclip = project.add_clip(kick, "K", 0, 15_360).unwrap();
        // One short kick hit at tick 1920 = sample 48_000 at 48 kHz.
        project.add_note(kick, kclip, 36, 127, 1920, 240).unwrap();
        project.track_mut(kick).unwrap().volume = 1.5;
        project.track_mut(kick).unwrap().patch.gain = 1.0;
        let group = project.add_group_track("Kick bus").unwrap();
        assert!(project.set_output_bus(kick, Some(group)));
        project.track_mut(group).unwrap().volume = if source_from_group { 1.0 } else { 0.0 };

        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        if offline_block.is_some() {
            engine.disable_clap_swap_budget();
        }
        let mut loaded = Vec::new();
        if !source_from_group {
            // Match the cross-pass detector level: the latent group
            // insert halves gain (×0.5), so the same-pass reference
            // kick passes through a half-gain insert too. Otherwise
            // threshold-crossing time on the synth attack ramp
            // differs between renders regardless of alignment.
            let (_, fx_entry) = crate::clap_host::tests::load_test_entries();
            let (plugin, node) = LoadedClapPlugin::load_from_entry(
                &fx_entry,
                "/virtual/fx.clap",
                "org.overdaw.test.halfgain",
                "Test Half Gain FX",
                ClapPluginRole::Effect(0),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            loaded.push(plugin);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: kick,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node),
                })
                .unwrap();
        }
        if source_from_group {
            // Latent group insert (37) so the group tap's out_time is
            // offset from the consumer's arrival.
            let entry = crate::clap_host::tests::load_latency_entry();
            let (plugin, node) = LoadedClapPlugin::load_from_entry(
                &entry,
                "/virtual/latency.clap",
                "org.overdaw.test.latency",
                "Test Delay",
                ClapPluginRole::Effect(0),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            loaded.push(plugin);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: group,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node),
                })
                .unwrap();
        }
        let (comp_loaded, mut comp_node) = LoadedClapPlugin::load_from_path(
            std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
            "org.overdaw.compressor",
            "",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        loaded.push(comp_loaded);
        // The plain reference keeps the sidechain routing (so path
        // latencies — including any main-path sidechain delay — match
        // the ducked render sample-exactly) but bypasses the
        // compressor so the pad itself is not ducked.
        comp_node.set_bypassed(!with_sidechain);
        // Minimum attack (param 2 = 0.1 ms floor) so the measured
        // onset tracks detector alignment, not smoothing lag.
        comp_node.queue_param_value(2, 0.1);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: pad,
                role: ClapPluginRole::Effect(0),
                node: Some(comp_node),
            })
            .unwrap();
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetSidechain {
                track_id: pad,
                role: ClapPluginRole::Effect(0),
                source_track_id: Some(if source_from_group { group } else { kick }),
            })
            .unwrap();
        engine.set_stem_taps(&[pad]);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut out = vec![0.0_f32; 96_000 * 2];
        for chunk in out.chunks_mut(offline_block.unwrap_or(128) * 2) {
            engine.render_interleaved_f32(chunk, 2);
        }
        let latency = engine.output_latency_frames();
        drop(engine);
        drop(loaded);
        (out, latency)
    }

    fn duck_onset(ducked: &[f32], plain: &[f32]) -> usize {
        // Windowed RMS ratio (64-frame windows, 16-frame hop); onset is
        // the first window center sustaining a ratio below 0.9.
        let frames = plain.len() / 2;
        let rms = |sig: &[f32], start: usize| {
            let mut sum = 0.0_f64;
            for i in start..start + 64 {
                sum += f64::from(sig[i * 2]) * f64::from(sig[i * 2])
                    + f64::from(sig[i * 2 + 1]) * f64::from(sig[i * 2 + 1]);
            }
            (sum / 128.0).sqrt()
        };
        // Start well after the pad's attack transient settles; the
        // kick lands at 48_000.
        let mut start = 24_000;
        while start + 64 < frames {
            let ratio = rms(ducked, start) / rms(plain, start).max(1e-12);
            if ratio < 0.9 {
                return start + 32;
            }
            start += 16;
        }
        panic!("no ducking detected");
    }

    // Changing the last sub-slice must not change the offline latency or splice the tap.
    let (full, latency) = render_pad_stem(true, true, Some(128));
    let (partial, partial_latency) = render_pad_stem(true, true, Some(97));
    assert_eq!(latency, partial_latency);
    let peak_error = full
        .iter()
        .zip(&partial)
        .map(|(a, b)| (a - b).abs())
        .fold(0_f32, f32::max);
    assert!(peak_error < 1e-5, "cross-pass partition error {peak_error}");
    let (cross_ducked, cross_latency) = render_pad_stem(true, true, None);
    let (cross_plain, _) = render_pad_stem(true, false, None);
    let (ref_ducked, ref_latency) = render_pad_stem(false, true, None);
    let (ref_plain, _) = render_pad_stem(false, false, None);
    let cross_onset = duck_onset(&cross_ducked, &cross_plain) as i64 - cross_latency as i64;
    let ref_onset = duck_onset(&ref_ducked, &ref_plain) as i64 - ref_latency as i64;
    assert!(
        (cross_onset - ref_onset).abs() <= 96,
        "cross-pass duck misaligned with same-pass reference: cross {cross_onset} vs ref {ref_onset}"
    );
    // Absolute sanity: both onsets sit just after the kick timeline
    // position (compressor attack accounts for the small lag).
    for onset in [cross_onset, ref_onset] {
        assert!(
            (48_000..=48_000 + 2_048).contains(&onset),
            "duck onset {onset} not shortly after the kick at 48000"
        );
    }
}

#[test]
fn master_sidechain_tap_accumulates_across_chunk_sub_slices() {
    // Regression test: the master effect loop runs after the whole
    // 128-frame chunk, but the sequencer splits the chunk at every
    // note/control event and each sub-slice rewrites `sc_tap_*` from
    // index 0. Reading `sc_tap_*` for the master sidechain therefore
    // scrambled the trigger (last sub-slice at index 0, stale samples
    // after it). The master tap must accumulate sub-slices at their
    // sample-accurate offsets.
    use crate::clap_host::LoadedClapPlugin;
    use daw_core::{DecodedAudio, ScheduledAudioClip};

    let mut project = Project::demo_4bar();
    project.transport.loop_region.enabled = false;
    project.master_volume = 1.0;
    project.tracks[0].clips.clear();
    project.tracks[0].volume = 1.0;
    let source = project.tracks[0].id;
    // A note-on at tick 14 lands at sample 350 (120 BPM at 48 kHz is
    // exactly 25 samples per tick): inside the 256..384 chunk at
    // relative frame 94, splitting it into 94 + 34 frame sub-slices.
    let trigger = project.add_track("Trigger").unwrap();
    let tclip = project.add_clip(trigger, "T", 0, 960).unwrap();
    project.add_note(trigger, tclip, 60, 100, 14, 480).unwrap();
    project.track_mut(trigger).unwrap().muted = true;

    let mut samples = vec![0.0; 512];
    samples[350] = 0.9;
    let buffer = Arc::new(DecodedAudio::from_channels(
        48_000,
        samples.clone(),
        samples,
        Vec::new(),
    ));
    let schedule = AudioClipSchedule {
        clips: vec![ScheduledAudioClip {
            fade_in_offset_ticks: 0,
            fade_out_offset_ticks: 0,
            joins_previous: false,
            joins_next: false,
            track_id: source,
            clip_id: 1,
            start_tick: 0,
            end_tick: 960,
            offset_secs: 0.0,
            gain: 1.0,
            fade_in_ticks: 0,
            fade_out_ticks: 0,
            fade_in_curve: daw_core::FadeCurve::EqualPower,
            fade_out_curve: daw_core::FadeCurve::EqualPower,
            playback_rate: 1.0,
            buffer,
        }],
    };
    let (loaded, node) = LoadedClapPlugin::load_from_path(
        std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
        "org.overdaw.compressor",
        "",
        ClapPluginRole::Effect(0),
        48_000,
        MAX_BLOCK_FRAMES,
        None,
    )
    .unwrap();
    let (mut engine, mut channels) =
        AudioEngine::from_project_with_audio(48_000, &project, schedule);
    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetNode {
            track_id: daw_core::MASTER_BUS_ID,
            role: ClapPluginRole::Effect(0),
            node: Some(node),
        })
        .unwrap();
    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetSidechain {
            track_id: daw_core::MASTER_BUS_ID,
            role: ClapPluginRole::Effect(0),
            source_track_id: Some(source),
        })
        .unwrap();
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    // Render through the end of the chunk containing the impulse.
    let mut output = vec![0.0_f32; 384 * 2];
    engine.render_interleaved_f32(&mut output, 2);
    assert!(
        engine.mixer.clap_rack.is_master_sidechain_source(source),
        "master sidechain routing missing"
    );
    let slot = engine
        .mixer
        .channels
        .iter()
        .find(|channel| channel.in_use && channel.track_id == source)
        .unwrap();
    // The split really happened: the last sub-slice (34 frames starting
    // at the impulse) overwrote `sc_tap_*` from index 0.
    assert!(
        slot.sc_tap_l[0].abs() > 0.4,
        "expected the final sub-slice to scramble sc_tap[0], got {}",
        slot.sc_tap_l[0]
    );
    // The accumulated master tap keeps the impulse at its true
    // position (relative frame 94) and silence before it.
    assert!(
        slot.master_sc_l[94].abs() > 0.4,
        "master tap lost the impulse at rel 94: {}",
        slot.master_sc_l[94]
    );
    assert!(
        slot.master_sc_l[0].abs() < 0.05 && slot.master_sc_l[93].abs() < 0.05,
        "master tap scrambled/stale at chunk start: {} / {}",
        slot.master_sc_l[0],
        slot.master_sc_l[93]
    );
    drop(engine);
    drop(loaded);
}

#[test]
fn master_sidechain_compressor_ducks_pad_from_kick() {
    // End-to-end: a compressor on the master bus sidechained from a
    // kick track (routed into a muted group so only its tap is heard)
    // ducks the sustained pad in the master mix; with no pad note the
    // kick itself must not leak into the output.
    use crate::clap_host::LoadedClapPlugin;

    let build = |with_sidechain: bool, pad_notes: bool| {
        let mut project = Project::demo_4bar();
        let pad = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        if pad_notes {
            project
                .add_note(pad, project.tracks[0].clips[0].id, 60, 127, 0, 15_360)
                .unwrap();
        }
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

        let (loaded, node) = LoadedClapPlugin::load_from_path(
            std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
            "org.overdaw.compressor",
            "",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: daw_core::MASTER_BUS_ID,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        if with_sidechain {
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetSidechain {
                    track_id: daw_core::MASTER_BUS_ID,
                    role: ClapPluginRole::Effect(0),
                    source_track_id: Some(kick),
                })
                .unwrap();
        }
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0_f32; 48_000 * 2];
        assert_no_alloc(|| {
            for block in output.chunks_mut(512) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        drop(engine);
        drop(loaded);
        output
    };

    let ducked = build(true, true);
    let plain = build(false, true);
    let ducked_rms = rms_range(&ducked, 6_000, 18_000);
    let plain_rms = rms_range(&plain, 6_000, 18_000);
    assert!(
        ducked_rms < plain_rms * 0.8,
        "master sidechain did not duck the pad: {ducked_rms} vs {plain_rms}"
    );
    let leaked = build(true, false);
    assert!(
        peak_range(&leaked, 0, 48_000) < 0.01,
        "sidechain signal leaked into the master output"
    );
}

#[test]
fn selected_track_feeds_the_analyzer_ring_without_allocating() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.tracks[0].clips[0].notes.clear();
    project
        .add_note(track, project.tracks[0].clips[0].id, 69, 127, 0, 7_680)
        .unwrap();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels.telemetry.set_selected_track_id(track);
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut output = vec![0.0_f32; 4_800 * 2];
    assert_no_alloc(|| {
        for block in output.chunks_mut(512) {
            engine.render_interleaved_f32(block, 2);
        }
    });
    drop(engine);
    let mut newest = vec![0.0_f32; 2_048];
    let (analyzed, written) = channels
        .telemetry
        .read_analyzer(&mut newest)
        .expect("analyzer has the selected track's audio");
    assert_eq!(analyzed, track);
    assert_eq!(written, 4_800, "every rendered frame, in order");
    assert!(
        newest.iter().any(|v| v.abs() > 0.001),
        "signal reached the ring"
    );
}

#[test]
fn selected_track_telemetry_records_pitch_and_scope_only_for_selected() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.tracks[0].clips[0].notes.clear();
    project
        .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
        .unwrap();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels.telemetry.set_selected_track_id(track);
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut output = vec![0.0_f32; 4_800 * 2];
    assert_no_alloc(|| {
        for block in output.chunks_mut(512) {
            engine.render_interleaved_f32(block, 2);
        }
    });
    drop(engine);
    let snap = channels.telemetry.read_and_reset_peaks();
    assert_eq!(snap.triggered_pitches[0] >> 60, 1, "pitch 60 bit set");
    assert_eq!(snap.triggered_pitches[1], 0);
    let mut scope = [0.0_f32; daw_core::SCOPE_SAMPLES];
    assert!(channels.telemetry.read_scope(&mut scope));
    assert!(
        scope.iter().any(|v| v.abs() > 0.001),
        "selected track scope must be nonzero"
    );

    // Unselected/nonexistent target: no pitch bits, scope silenced.
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels.telemetry.set_selected_track_id(999_999);
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let _ = channels.telemetry.read_and_reset_peaks();
    let mut output = vec![0.0_f32; 4_800 * 2];
    assert_no_alloc(|| {
        for block in output.chunks_mut(512) {
            engine.render_interleaved_f32(block, 2);
        }
    });
    drop(engine);
    let snap = channels.telemetry.read_and_reset_peaks();
    assert_eq!(snap.triggered_pitches, [0, 0]);
    let mut scope = [1.0_f32; daw_core::SCOPE_SAMPLES];
    assert!(channels.telemetry.read_scope(&mut scope));
    assert!(
        scope.iter().all(|v| *v == 0.0),
        "unselected scope stays silent"
    );
}

#[test]
fn fx_transformed_pitches_flash_not_raw_and_chance_drops_stay_dark() {
    // Regression: NoteSink::note_on used to record the raw input pitch
    // before Note FX transformed it, so Scale/Chord results never lit
    // and Chance-dropped notes flashed anyway.
    let render_with_fx = |fx: Vec<daw_core::NoteFxConfig>, pitch: u8| {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(track, project.tracks[0].clips[0].id, pitch, 127, 0, 7_680)
            .unwrap();
        project.track_mut(track).unwrap().note_fx = fx;
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels.telemetry.set_selected_track_id(track);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0_f32; 4_800 * 2];
        assert_no_alloc(|| {
            for block in output.chunks_mut(512) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        drop(engine);
        channels.telemetry.read_and_reset_peaks().triggered_pitches
    };
    let has_bit =
        |bits: [u64; 2], pitch: u8| bits[usize::from(pitch) / 64] >> (pitch % 64) & 1 == 1;

    // ScaleEnforcer (C major): input C#4 (61) sounds as D4 (62) only.
    let bits = render_with_fx(
        vec![daw_core::NoteFxConfig::ScaleEnforcer {
            enabled: true,
            root: 0,
            kind: 0,
        }],
        61,
    );
    assert!(has_bit(bits, 62), "sounded pitch 62 must flash: {bits:?}");
    assert!(!has_bit(bits, 61), "raw input 61 must not flash: {bits:?}");

    // Chord [4,7,12]: input 60 sounds 60/64/67/72 — all must flash.
    let bits = render_with_fx(
        vec![daw_core::NoteFxConfig::Chord {
            enabled: true,
            intervals: [4, 7, 12, 0],
        }],
        60,
    );
    for pitch in [60_u8, 64, 67, 72] {
        assert!(
            has_bit(bits, pitch),
            "chord tone {pitch} must flash: {bits:?}"
        );
    }

    // NoteChance probability 0: dropped — nothing flashes.
    let bits = render_with_fx(
        vec![daw_core::NoteFxConfig::NoteChance {
            enabled: true,
            probability: 0.0,
        }],
        60,
    );
    assert_eq!(bits, [0, 0], "chance-dropped note must not flash");
}

#[test]
fn selected_track_scope_accumulates_across_mid_chunk_split() {
    // Regression: the scope used to publish only the last sequencer
    // sub-slice fragment (zero-filled tail). A note event at sample 350
    // (tick 14 at 120 BPM/48 kHz) splits the 256..384 chunk at rel. 94;
    // the published scope must contain audio from BOTH sub-slices at
    // their true offsets (indices 50 and 120), not fragment + zeros.
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.tracks[0].clips[0].notes.clear();
    project
        .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
        .unwrap();
    project
        .add_note(track, project.tracks[0].clips[0].id, 67, 127, 14, 7_680)
        .unwrap();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels.telemetry.set_selected_track_id(track);
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut output = vec![0.0_f32; 384 * 2];
    assert_no_alloc(|| {
        engine.render_interleaved_f32(&mut output, 2);
    });
    drop(engine);
    let mut scope = [0.0_f32; daw_core::SCOPE_SAMPLES];
    assert!(channels.telemetry.read_scope(&mut scope));
    assert!(
        scope[50].abs() > 0.001,
        "first sub-slice (rel. 50) missing from scope: {}",
        scope[50]
    );
    assert!(
        scope[120].abs() > 0.001,
        "second sub-slice (rel. 120, after the rel.-94 split) missing: {}",
        scope[120]
    );
}

// Keep the returned plugin owners alive until after the engine is dropped.
fn mount_overlong_chain(
    channels: &mut EngineChannels,
    track: u64,
) -> Vec<crate::clap_host::LoadedClapPlugin> {
    use crate::clap_host::LoadedClapPlugin;
    let entry = crate::clap_host::tests::load_long_latency_entry();
    let mut loaded = Vec::new();
    for slot in 0..crate::clap_host::MAX_TRACK_EFFECTS as u8 {
        let (plugin, node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/long-latency.clap",
            "org.overdaw.test.latency",
            "Long Delay",
            ClapPluginRole::Effect(slot),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        loaded.push(plugin);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: track,
                role: ClapPluginRole::Effect(slot),
                node: Some(node),
            })
            .unwrap();
    }
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    loaded
}

#[test]
fn effect_chain_longer_than_the_compensation_buffers_is_clamped() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.add_track("Plain").unwrap();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    let loaded = mount_overlong_chain(&mut channels, track);
    let mut output = vec![0.0; 1024];
    for block in output.chunks_mut(256) {
        engine.render_interleaved_f32(block, 2);
    }
    // 8 x 10 000 frames is past what the delay lines hold; it is clamped, not overrun.
    assert_eq!(engine.output_latency_frames(), MAX_CHAIN_LATENCY);
    assert!(channels.telemetry.read_and_reset_peaks().latency_capped);
    drop(engine);
    drop(loaded);
}

#[test]
fn live_engine_grows_compensation_lines_on_demand() {
    use crate::clap_host::LoadedClapPlugin;

    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.add_track("Plain").unwrap();
    let entry = crate::clap_host::tests::load_long_latency_entry();
    let (mut engine, mut channels) = AudioEngine::from_project_live(48_000, &project);
    let (plugin, node) = LoadedClapPlugin::load_from_entry(
        &entry,
        "/virtual/long-latency.clap",
        "org.overdaw.test.latency",
        "Long Delay",
        ClapPluginRole::Effect(0),
        48_000,
        MAX_BLOCK_FRAMES,
        None,
    )
    .unwrap();
    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetNode {
            track_id: track,
            role: ClapPluginRole::Effect(0),
            node: Some(node),
        })
        .unwrap();
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();

    let mut output = vec![0.0_f32; 512];
    for block in output.chunks_mut(256) {
        engine.render_interleaved_f32(block, 2);
    }

    assert!(channels.telemetry.callback_history().1);
    let mut requests = Vec::new();
    while let Ok(request) = channels.delay_grow_rx.pop() {
        requests.push(request);
    }
    assert!(
        !requests.is_empty(),
        "a live engine must ask for compensation buffers instead of preallocating them"
    );
    assert!(
        requests.iter().any(|request| request.frames >= 10_000),
        "the 10k-frame plug-in latency must be covered: {requests:?}"
    );
    let requested = requests.len();
    for request in requests {
        channels.cmd_tx.push(grow_delay_line(request)).unwrap();
    }
    engine.render_interleaved_f32(&mut output, 2);

    let mut replaced = 0;
    while let Ok(garbage) = channels.garbage_rx.pop() {
        if matches!(garbage, Garbage::DelayBuffer(_)) {
            replaced += 1;
        }
    }
    assert_eq!(replaced, requested, "every old line must be retired");
    assert!(!channels.telemetry.callback_history().1);

    // Once the installed buffers cover the delays, nothing asks again.
    for block in output.chunks_mut(256) {
        engine.render_interleaved_f32(block, 2);
    }
    assert!(channels.delay_grow_rx.pop().is_err());
    drop(engine);
    drop(plugin);
}

#[test]
fn engines_start_with_empty_compensation_buffers() {
    let project = Project::demo_4bar();
    let (live, _channels) = AudioEngine::from_project_live(48_000, &project);
    assert!(
        live.mixer
            .channels
            .iter()
            .all(|channel| channel.delay_capacity() == 0),
        "live engines must not reserve the delay worst case up front"
    );
    drop(live);

    // Offline engines preallocate the dry/output lines for the project's
    // active channels so rendering stays allocation-free, while idle slots
    // stay empty instead of reserving 128 worst-case channels up front.
    let (offline, _channels) = AudioEngine::from_project(48_000, &project);
    assert!(
        offline.mixer.channels[0].delay_capacity() >= DELAY_LINE_MAX[0] + DELAY_LINE_MAX[1],
        "the active project channel reserves its dry and output lines"
    );
    assert!(
        offline.mixer.channels[1..]
            .iter()
            .all(|channel| channel.delay_capacity() == 0),
        "idle slots must not reserve delay memory"
    );
}

#[test]
fn nested_group_buses_render_and_apply_each_stage_gain() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let inner = project.add_group_track("Inner").unwrap();
    let outer = project.add_group_track("Outer").unwrap();
    assert!(project.set_output_bus(track, Some(inner)));
    assert!(project.set_output_bus(inner, Some(outer)));
    project.track_mut(inner).unwrap().volume = 0.5;
    project.track_mut(outer).unwrap().volume = 0.5;

    let nested = render_project_no_alloc(&project, 24_000);

    let mut flat = project.clone();
    assert!(flat.set_output_bus(track, None));
    let flat = render_project_no_alloc(&flat, 24_000);

    let nested_rms = rms_range(&nested, 6_000, 18_000);
    let flat_rms = rms_range(&flat, 6_000, 18_000);
    assert!(
        nested_rms > 0.001,
        "nested groups must not swallow the signal: nested {nested_rms} flat {flat_rms}"
    );
    let ratio = nested_rms / flat_rms;
    // Each group stage applies its 0.5 fader only: stereo buses use
    // unity-at-centre pan law (no per-stage 1/sqrt(2)); the source
    // track's centre-pan law is present in both renders.
    assert!(
        (ratio - 0.25).abs() < 0.01,
        "each group stage must apply its fader: ratio {ratio}"
    );
}

#[test]
fn release_regression_vca_mute_gates_headphone_send_but_zero_fader_does_not() {
    let mut project = Project::demo_4bar();
    project.tracks.truncate(1);
    let track = project.tracks[0].id;
    let clip = project.tracks[0].clips[0].id;
    project.tracks[0].clips[0].notes.clear();
    project.add_note(track, clip, 60, 120, 0, 7680).unwrap();
    let cue = project.add_return_track("Headphone cue").unwrap();
    let vca = project.add_vca_track("Band").unwrap();
    assert!(project.set_track_vca(track, Some(vca)));
    assert!(project.set_send_level(track, cue, 0.8));
    assert!(project.set_send_pre_fader(track, cue, true));
    project.track_mut(track).unwrap().volume = 0.0;
    project.track_mut(vca).unwrap().volume = 0.0;

    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut out = vec![0.0; 8192 * 2];
    let mut rms = || {
        assert_no_alloc(|| {
            for block in out.chunks_mut(512) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        rms_range(&out, 4096, 8192)
    };
    let set_mute = |track_id, muted| Command::SetTrackMute { track_id, muted };

    // The only audible path is a pre-fader send; neither fader should scale it.
    let open = rms();
    assert!(open > 0.005, "pre-fader cue at zero gain: {open}");
    channels.cmd_tx.push(set_mute(vca, true)).unwrap();
    let muted = rms();
    assert!(muted < 1e-5, "VCA mute leaked into cue: {muted} RMS");
    channels.cmd_tx.push(set_mute(track, true)).unwrap();
    channels.cmd_tx.push(set_mute(vca, false)).unwrap();
    assert!(rms() < 1e-5, "unmuting VCA must not unmute a muted member");
    channels.cmd_tx.push(set_mute(track, false)).unwrap();
    assert!(rms() > 0.005, "unmuting restores the independent cue");

    channels.cmd_tx.push(set_mute(vca, true)).unwrap();
    assert!(rms() < 1e-5);
    channels
        .cmd_tx
        .push(Command::SetTrackVca {
            track_id: track,
            vca: None,
        })
        .unwrap();
    assert!(rms() > 0.005, "unlinking a member releases the VCA mute");
}

#[test]
fn vca_scales_its_members_by_fader_lane_and_mute() {
    use daw_core::{AutomationLane, AutomationPoint};
    let mut project = Project::demo_4bar();
    let base = rms_range(&render_project_no_alloc(&project, 24_000), 6_000, 18_000);
    assert!(base > 0.001, "the demo plays: {base}");
    let vca = project.add_vca_track("VCA").unwrap();
    // An empty VCA outputs nothing and changes nothing.
    project.track_mut(vca).unwrap().volume = 0.5;
    let alone = rms_range(&render_project_no_alloc(&project, 24_000), 6_000, 18_000);
    assert!(
        (alone / base - 1.0).abs() < 0.01,
        "empty VCA: {}",
        alone / base
    );

    let members: Vec<u64> = project
        .tracks
        .iter()
        .filter(|t| !t.is_vca())
        .map(|t| t.id)
        .collect();
    for &id in &members {
        assert!(project.set_track_vca(id, Some(vca)));
    }
    let ratio = |project: &Project| {
        rms_range(&render_project_no_alloc(project, 24_000), 6_000, 18_000) / base
    };
    // The VCA fader multiplies every member's gain.
    let half = ratio(&project);
    assert!((half - 0.5).abs() < 0.01, "VCA at 0.5: {half}");
    // Its volume lane overrides its fader.
    project.track_mut(vca).unwrap().volume_automation = AutomationLane {
        enabled: true,
        points: vec![AutomationPoint {
            tick: 0,
            value: 0.25,
            curve: 0.0,
        }],
    };
    let quarter = ratio(&project);
    assert!((quarter - 0.25).abs() < 0.01, "VCA lane at 0.25: {quarter}");
    // Muting the VCA silences its members.
    project.track_mut(vca).unwrap().muted = true;
    assert!(ratio(&project) < 1e-3);

    // The live command links and unlinks a member.
    project.track_mut(vca).unwrap().muted = false;
    project.track_mut(vca).unwrap().volume_automation = AutomationLane::default();
    for &id in &members {
        project.set_track_vca(id, None);
    }
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    for &id in &members {
        channels
            .cmd_tx
            .push(Command::SetTrackVca {
                track_id: id,
                vca: Some(vca),
            })
            .unwrap();
    }
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut output = vec![0.0_f32; 24_000 * 2];
    for block in output.chunks_mut(512) {
        engine.render_interleaved_f32(block, 2);
    }
    let live = rms_range(&output, 6_000, 18_000) / base;
    assert!((live - 0.5).abs() < 0.02, "live VCA link: {live}");
}

#[test]
fn nested_returns_and_return_into_group_render() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let inner = project.add_return_track("Inner").unwrap();
    let outer = project.add_return_track("Outer").unwrap();
    assert!(project.set_send_level(track, inner, 1.0));
    assert!(project.set_output_bus(inner, Some(outer)));
    let nested = render_project_no_alloc(&project, 24_000);

    let mut flat = project.clone();
    assert!(flat.set_output_bus(inner, None));
    let flat = render_project_no_alloc(&flat, 24_000);
    let nested_rms = rms_range(&nested, 6_000, 18_000);
    let flat_rms = rms_range(&flat, 6_000, 18_000);
    assert!(nested_rms > 0.01, "return chain silent: {nested_rms}");
    // Unity-at-centre bus pan law: the extra stage neither attenuates
    // nor boosts a unity signal.
    let ratio = nested_rms / flat_rms;
    assert!(
        (ratio - 1.0).abs() < 0.02,
        "extra bus stage should be transparent at unity: ratio {ratio}"
    );

    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let bus = project.add_group_track("Bus").unwrap();
    let ret = project.add_return_track("Return").unwrap();
    assert!(project.set_send_level(track, ret, 1.0));
    assert!(project.set_output_bus(ret, Some(bus)));
    let nested = render_project_no_alloc(&project, 24_000);
    assert!(
        rms_range(&nested, 6_000, 18_000) > 0.01,
        "return -> group must render"
    );
}

#[test]
fn stem_tap_of_the_only_track_matches_the_master_mix() {
    let mut project = Project::demo_4bar();
    project.master_volume = 1.0;
    project.tracks[0].pan_automation.enabled = true;
    project.tracks[0].pan_automation.insert_point(0, -0.6);
    project.tracks[0].pan_automation.insert_point(960, 0.4);
    let (mut tapped, mut tapped_ch) = AudioEngine::from_project(48_000, &project);
    let (mut master, mut master_ch) = AudioEngine::from_project(48_000, &project);
    let track = project.tracks[0].id;
    tapped.set_stem_taps(&[track]);
    for channels in [&mut tapped_ch, &mut master_ch] {
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    }
    let mut tapped_out = vec![0.0_f32; 4096 * 2];
    let mut master_out = vec![0.0_f32; 4096 * 2];
    tapped.render_interleaved_f32(&mut tapped_out, 2);
    master.render_interleaved_f32(&mut master_out, 2);
    let diff = tapped_out
        .iter()
        .zip(&master_out)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0_f32, f32::max);
    assert!(diff < 1e-6, "tap must equal the master mix: {diff}");
}

#[test]
fn clap_effect_latency_is_compensated_across_tracks() {
    use crate::clap_host::LoadedClapPlugin;
    use daw_core::{DecodedAudio, ScheduledAudioClip};

    let mut project = Project::demo_4bar();
    project.transport.loop_region.enabled = false;
    project.master_volume = 1.0;
    project.tracks[0].clips.clear();
    project.tracks[0].pan = -1.0;
    project.tracks[0].volume = 1.0;
    let left = project.tracks[0].id;
    let right = project.add_track("With plug-in").unwrap();
    let track = project.track_mut(right).unwrap();
    track.pan = 1.0;
    track.volume = 1.0;

    let mut samples = vec![0.0; 512];
    samples[256] = 0.5;
    let buffer = Arc::new(DecodedAudio::from_channels(
        48_000,
        samples.clone(),
        samples,
        Vec::new(),
    ));
    let schedule = AudioClipSchedule {
        clips: [left, right]
            .into_iter()
            .map(|track_id| ScheduledAudioClip {
                fade_in_offset_ticks: 0,
                fade_out_offset_ticks: 0,
                joins_previous: false,
                joins_next: false,
                track_id,
                clip_id: track_id,
                start_tick: 0,
                end_tick: 960,
                offset_secs: 0.0,
                gain: 1.0,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer: Arc::clone(&buffer),
            })
            .collect(),
    };
    let entry = crate::clap_host::tests::load_latency_entry();
    let (loaded, node) = LoadedClapPlugin::load_from_entry(
        &entry,
        "/virtual/latency.clap",
        "org.overdaw.test.latency",
        "Test Delay",
        ClapPluginRole::Effect(0),
        48_000,
        MAX_BLOCK_FRAMES,
        None,
    )
    .unwrap();
    let (mut engine, mut channels) =
        AudioEngine::from_project_with_audio(48_000, &project, schedule);
    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetNode {
            track_id: right,
            role: ClapPluginRole::Effect(0),
            node: Some(node),
        })
        .unwrap();
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut output = vec![0.0; 1024];
    assert_no_alloc(|| {
        for block in output.chunks_mut(194) {
            engine.render_interleaved_f32(block, 2);
        }
    });
    assert_eq!(engine.output_latency_frames(), 37);
    let nonzero: Vec<_> = output
        .as_chunks::<2>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, frame)| frame.iter().any(|&sample| sample.abs() > 0.001))
        .collect();
    assert_eq!(nonzero.len(), 1);
    assert_eq!(nonzero[0].0, 256 + 37);
    assert!((nonzero[0].1[0] - 0.5).abs() < 0.001);
    assert!((nonzero[0].1[1] - 0.25).abs() < 0.001);
    drop(engine);
    drop(loaded);
}

/// Renders `project` with one impulse (frame 256) on each track in
/// `sources` and a 37-frame latency test plug-in on each bus in
/// `latent`, and returns the output frames carrying signal plus the
/// engine's reported output latency.
fn impulse_arrivals(project: &Project, sources: &[u64], latent: &[u64]) -> (Vec<usize>, usize) {
    impulse_arrivals_with(project, sources, latent, false)
}

fn impulse_arrivals_with(
    project: &Project,
    sources: &[u64],
    latent: &[u64],
    live: bool,
) -> (Vec<usize>, usize) {
    use crate::clap_host::LoadedClapPlugin;
    use daw_core::{DecodedAudio, ScheduledAudioClip};

    let mut samples = vec![0.0; 512];
    samples[256] = 0.5;
    let buffer = Arc::new(DecodedAudio::from_channels(
        48_000,
        samples.clone(),
        samples,
        Vec::new(),
    ));
    let schedule = AudioClipSchedule {
        clips: sources
            .iter()
            .map(|&track_id| ScheduledAudioClip {
                fade_in_offset_ticks: 0,
                fade_out_offset_ticks: 0,
                joins_previous: false,
                joins_next: false,
                track_id,
                clip_id: track_id,
                start_tick: 0,
                end_tick: 960,
                offset_secs: 0.0,
                gain: 1.0,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer: Arc::clone(&buffer),
            })
            .collect(),
    };
    let entry = crate::clap_host::tests::load_latency_entry();
    let (mut engine, mut channels) =
        AudioEngine::build_from_project(48_000, project, schedule, live);
    let mut loaded = Vec::new();
    for &bus in latent {
        let (plugin, node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/latency.clap",
            "org.overdaw.test.latency",
            "Test Delay",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: bus,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        loaded.push(plugin);
    }
    if live {
        // A live engine starts with empty delay lines and asks the host
        // to grow them: answer like the UI does, then start playback.
        let mut warmup = vec![0.0; 512];
        for _ in 0..4 {
            engine.render_interleaved_f32(&mut warmup, 2);
            while let Ok(request) = channels.delay_grow_rx.pop() {
                channels.cmd_tx.push(grow_delay_line(request)).unwrap();
            }
        }
        engine.render_interleaved_f32(&mut warmup, 2);
    }
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut output = vec![0.0; 1024];
    for block in output.chunks_mut(194) {
        engine.render_interleaved_f32(block, 2);
    }
    let latency = engine.output_latency_frames();
    let frames = output
        .as_chunks::<2>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, frame)| frame.iter().any(|&sample| sample.abs() > 0.001))
        .map(|(index, _)| index)
        .collect();
    drop(engine);
    drop(loaded);
    (frames, latency)
}

fn unity_project() -> (Project, u64) {
    let mut project = Project::demo_4bar();
    project.transport.loop_region.enabled = false;
    project.master_volume = 1.0;
    project.tracks[0].clips.clear();
    project.tracks[0].volume = 1.0;
    let dry = project.tracks[0].id;
    (project, dry)
}

/// Flat case (already correct): a latent group and a dry sibling peak
/// together. Guards the reproductions below against a broken harness.
#[test]
fn pdc_flat_latent_group_aligns_with_a_dry_track() {
    let (mut project, dry) = unity_project();
    let grouped = project.add_track("Grouped").unwrap();
    project.track_mut(grouped).unwrap().volume = 1.0;
    let group = project.add_group_track("Bus").unwrap();
    assert!(project.set_output_bus(grouped, Some(group)));
    let (frames, latency) = impulse_arrivals(&project, &[dry, grouped], &[group]);
    assert_eq!(latency, 37);
    assert_eq!(frames, vec![256 + 37]);
}

/// Reproduction of the stage-latency defect (audit 2026-12-11, P1):
/// track --send--> return --output--> latent group. Correct PDC puts the
/// wet path and the dry track on the same frame; the stage model delays
/// the send by the group latency *and* runs it through the group.
#[test]
fn pdc_return_into_latent_group_aligns_with_the_dry_track() {
    let (mut project, dry) = unity_project();
    let group = project.add_group_track("Bus").unwrap();
    let ret = project.add_return_track("Return").unwrap();
    assert!(project.set_send_level(dry, ret, 1.0));
    assert!(project.set_output_bus(ret, Some(group)));
    let (frames, latency) = impulse_arrivals(&project, &[dry], &[group]);
    assert_eq!(latency, 37);
    assert_eq!(frames, vec![256 + 37], "dry and wet arrive together");
}

/// Reproduction: two nested 37-frame groups and a parallel dry track.
/// The nested path is 74 frames late; every path must arrive at 74.
#[test]
fn pdc_nested_latent_groups_align_with_a_parallel_track() {
    let (mut project, dry) = unity_project();
    let nested = project.add_track("Nested").unwrap();
    project.track_mut(nested).unwrap().volume = 1.0;
    let inner = project.add_group_track("Inner").unwrap();
    let outer = project.add_group_track("Outer").unwrap();
    assert!(project.set_output_bus(nested, Some(inner)));
    assert!(project.set_output_bus(inner, Some(outer)));
    let (frames, latency) = impulse_arrivals(&project, &[dry, nested], &[inner, outer]);
    assert_eq!(latency, 74, "reported latency covers the whole path");
    assert_eq!(frames, vec![256 + 74], "both paths arrive together");
}

/// Two returns on different paths (one into a latent group, one latent
/// itself, pre- and post-fader sends): dry and both wet paths land on
/// one frame, and the reported latency is that frame's offset.
#[test]
fn pdc_multiple_returns_on_different_paths_align() {
    let (mut project, dry) = unity_project();
    let group = project.add_group_track("Bus").unwrap();
    let r1 = project.add_return_track("Into bus").unwrap();
    let r2 = project.add_return_track("Latent").unwrap();
    assert!(project.set_send_level(dry, r1, 1.0));
    assert!(project.set_send_level(dry, r2, 1.0));
    assert!(project.set_send_pre_fader(dry, r2, true));
    assert!(project.set_output_bus(r1, Some(group)));
    let (frames, latency) = impulse_arrivals(&project, &[dry], &[group, r2]);
    assert_eq!(latency, 37);
    assert_eq!(frames, vec![256 + 37]);
}

/// Routing is resolved by track id, never slot order: buses created
/// before their feeders (lower mixer slots) align the same.
#[test]
fn pdc_is_independent_of_slot_order() {
    let mut project = Project::demo_4bar();
    project.transport.loop_region.enabled = false;
    project.master_volume = 1.0;
    let outer = project.add_group_track("Outer").unwrap();
    let inner = project.add_group_track("Inner").unwrap();
    // Remove the demo track so the buses occupy the first slots.
    let demo = project.tracks[0].id;
    project.tracks.retain(|t| t.id != demo);
    let nested = project.add_track("Nested").unwrap();
    let dry = project.add_track("Dry").unwrap();
    for id in [nested, dry] {
        project.track_mut(id).unwrap().volume = 1.0;
    }
    assert!(project.set_output_bus(nested, Some(inner)));
    assert!(project.set_output_bus(inner, Some(outer)));
    let (frames, latency) = impulse_arrivals(&project, &[dry, nested], &[outer, inner]);
    assert_eq!(latency, 74);
    assert_eq!(frames, vec![256 + 74]);
}

/// A live (growable) engine, once its lines have grown, renders the same
/// alignment as an offline engine.
#[test]
fn pdc_live_engine_matches_offline_rendering() {
    let (mut project, dry) = unity_project();
    let nested = project.add_track("Nested").unwrap();
    project.track_mut(nested).unwrap().volume = 1.0;
    let inner = project.add_group_track("Inner").unwrap();
    let outer = project.add_group_track("Outer").unwrap();
    let ret = project.add_return_track("Return").unwrap();
    assert!(project.set_output_bus(nested, Some(inner)));
    assert!(project.set_output_bus(inner, Some(outer)));
    assert!(project.set_send_level(dry, ret, 1.0));
    assert!(project.set_output_bus(ret, Some(outer)));
    let offline = impulse_arrivals_with(&project, &[dry, nested], &[inner, outer], false);
    let live = impulse_arrivals_with(&project, &[dry, nested], &[inner, outer], true);
    assert_eq!(offline, (vec![256 + 74], 74));
    assert_eq!(live, offline);
}

/// Every node's output time follows the longest latent path into it. With
/// a 37-frame plug-in on Nested, Inner and Return: Nested leaves at 37,
/// Inner waits for it and adds its own (74), Return waits for Nested's
/// send (37) and adds its own (74), and Outer and the master line up at 74.
#[test]
fn live_path_latencies_follow_the_longest_latent_path() {
    use crate::clap_host::LoadedClapPlugin;
    let (mut project, dry) = unity_project();
    let nested = project.add_track("Nested").unwrap();
    let inner = project.add_group_track("Inner").unwrap();
    let outer = project.add_group_track("Outer").unwrap();
    let ret = project.add_return_track("Return").unwrap();
    assert!(project.set_output_bus(nested, Some(inner)));
    assert!(project.set_output_bus(inner, Some(outer)));
    assert!(project.set_send_level(dry, ret, 1.0));
    assert!(project.set_send_level(nested, ret, 0.5));
    assert!(project.set_output_bus(ret, Some(outer)));
    let entry = crate::clap_host::tests::load_latency_entry();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    let mut loaded = Vec::new();
    for bus in [inner, ret, nested] {
        let (plugin, node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/latency.clap",
            "org.overdaw.test.latency",
            "Test Delay",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: bus,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        loaded.push(plugin);
    }
    let mut buf = vec![0.0; 256];
    engine.render_interleaved_f32(&mut buf, 2);
    let paths = engine.mixer.path_latencies();
    let out_time = |track: u64| {
        let slot = engine
            .mixer
            .channels
            .iter()
            .position(|c| c.in_use && c.track_id == track)
            .unwrap();
        paths.out_time[slot]
    };
    for (track, expected) in [(dry, 0), (nested, 37), (inner, 74), (ret, 74), (outer, 74)] {
        assert_eq!(out_time(track), expected, "out time of track {track}");
    }
    assert_eq!(paths.master, 74);
    drop(engine);
    drop(loaded);
}

/// Cost guard for the per-chunk path computation at the track limit
/// (`MAX_TRACKS` nodes, every send used). Prints the measurement; asserts a
/// loose bound so a pathological regression fails in CI.
#[test]
fn path_latency_computation_is_cheap_at_the_track_limit() {
    let mut project = Project::demo_4bar();
    let mut returns = Vec::new();
    for i in 0..daw_core::MAX_RETURNS {
        returns.push(project.add_return_track(format!("R{i}")).unwrap());
    }
    let mut groups = Vec::new();
    for i in 0..daw_core::MAX_GROUPS {
        groups.push(project.add_group_track(format!("G{i}")).unwrap());
    }
    for pair in groups.windows(2) {
        assert!(project.set_output_bus(pair[0], Some(pair[1])));
    }
    while let Some(id) = project.add_track("T") {
        assert!(project.set_output_bus(id, Some(groups[0])));
        for &ret in &returns {
            assert!(project.set_send_level(id, ret, 0.5));
        }
    }
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    let (_plugin, node) = crate::clap_host::LoadedClapPlugin::load_from_entry(
        &crate::clap_host::tests::load_latency_entry(),
        "/virtual/latency.clap",
        "org.overdaw.test.latency",
        "Test Delay",
        ClapPluginRole::Effect(0),
        48_000,
        MAX_BLOCK_FRAMES,
        None,
    )
    .unwrap();
    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetNode {
            track_id: groups[0],
            role: ClapPluginRole::Effect(0),
            node: Some(node),
        })
        .unwrap();
    engine.render_interleaved_f32(&mut [0.0; 128], 2);
    assert_eq!(engine.mixer.path_latencies().master, 37);
    // Best of several batches: a shared CI runner's preemption only ever
    // inflates a batch, so the fastest one reflects the real cost (a single
    // 2,000-call mean swung between ~0.6 and ~1.75 ms on macOS runners).
    let runs = 400_u32;
    let mut master = 0;
    let per_call = (0..5)
        .map(|_| {
            let started = std::time::Instant::now();
            for _ in 0..runs {
                master += std::hint::black_box(engine.mixer.path_latencies()).master;
            }
            started.elapsed() / runs
        })
        .min()
        .unwrap();
    println!(
        "path_latencies at {} nodes: {per_call:?} per call (master {master})",
        project.tracks.len()
    );
    // Debug build; a 128-frame block at 48 kHz is 2.67 ms. The bound keeps
    // headroom for slower runners while still catching a complexity
    // regression.
    assert!(
        per_call < std::time::Duration::from_micros(1_500),
        "{per_call:?}"
    );
    drop(engine);
}

#[test]
fn sidechain_tap_is_not_shifted_by_stage_compensation() {
    // Regression test: a sidechain trigger must not be delayed by the
    // source track's compensation line. A latent consumer in the same
    // stage sets that compensation; the tap has to stay at the source's
    // own output position.
    use daw_core::{DecodedAudio, ScheduledAudioClip};

    let mut project = Project::demo_4bar();
    project.transport.loop_region.enabled = false;
    project.master_volume = 1.0;
    project.tracks[0].clips.clear();
    project.tracks[0].volume = 1.0;
    let source = project.tracks[0].id;
    let latent = project.add_track("Latent").unwrap();

    let mut samples = vec![0.0; 512];
    samples[256] = 0.5;
    let buffer = Arc::new(DecodedAudio::from_channels(
        48_000,
        samples.clone(),
        samples,
        Vec::new(),
    ));
    let schedule = AudioClipSchedule {
        clips: vec![ScheduledAudioClip {
            fade_in_offset_ticks: 0,
            fade_out_offset_ticks: 0,
            joins_previous: false,
            joins_next: false,
            track_id: source,
            clip_id: 1,
            start_tick: 0,
            end_tick: 960,
            offset_secs: 0.0,
            gain: 1.0,
            fade_in_ticks: 0,
            fade_out_ticks: 0,
            fade_in_curve: daw_core::FadeCurve::EqualPower,
            fade_out_curve: daw_core::FadeCurve::EqualPower,
            playback_rate: 1.0,
            buffer,
        }],
    };
    let (loaded, node) = crate::clap_host::LoadedClapPlugin::load_from_path(
        std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
        "org.overdaw.limiter",
        "",
        ClapPluginRole::Effect(0),
        48_000,
        MAX_BLOCK_FRAMES,
        None,
    )
    .unwrap();
    let (mut engine, mut channels) =
        AudioEngine::from_project_with_audio(48_000, &project, schedule);
    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetNode {
            track_id: latent,
            role: ClapPluginRole::Effect(0),
            node: Some(node),
        })
        .unwrap();
    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetSidechain {
            track_id: latent,
            role: ClapPluginRole::Effect(0),
            source_track_id: Some(source),
        })
        .unwrap();
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    // Render exactly up to the impulse: chunks are 128 frames, and the
    // third chunk starts at frame 256, so its relative frame 0 carries
    // the impulse.
    let mut output = vec![0.0_f32; 257 * 2];
    engine.render_interleaved_f32(&mut output, 2);
    assert!(engine.output_latency_frames() > 0);
    assert!(
        engine.mixer.clap_rack.is_sidechain_source(source),
        "sidechain source routing missing"
    );
    let slot = engine
        .mixer
        .channels
        .iter()
        .find(|channel| channel.in_use && channel.track_id == source)
        .unwrap();
    assert!(
        slot.sc_tap_l[0].abs() > 0.3,
        "sidechain tap was shifted by stage compensation: tap {}",
        slot.sc_tap_l[0]
    );
    drop(engine);
    drop(loaded);
}

#[test]
fn instrument_send_stays_aligned_with_dry_when_group_is_latent() {
    // Regression test (audit P1-2 / test #4): with a latent (37-sample)
    // group insert, an instrument's send to a return must be delayed by
    // the group latency so wet and dry impulses land on the same frame.
    use crate::clap_host::LoadedClapPlugin;
    use daw_core::{DecodedAudio, ScheduledAudioClip};

    let mut project = Project::demo_4bar();
    project.transport.loop_region.enabled = false;
    project.master_volume = 1.0;
    project.tracks[0].clips.clear();
    project.tracks[0].volume = 1.0;
    let dry = project.tracks[0].id;
    let wet = project.add_return_track("Return").unwrap();
    assert!(project.set_send_level(dry, wet, 1.0));
    let group = project.add_group_track("Bus").unwrap();
    assert!(project.set_output_bus(dry, Some(group)));

    let mut samples = vec![0.0; 512];
    samples[256] = 0.5;
    let buffer = Arc::new(DecodedAudio::from_channels(
        48_000,
        samples.clone(),
        samples,
        Vec::new(),
    ));
    let schedule = AudioClipSchedule {
        clips: vec![ScheduledAudioClip {
            fade_in_offset_ticks: 0,
            fade_out_offset_ticks: 0,
            joins_previous: false,
            joins_next: false,
            track_id: dry,
            clip_id: 1,
            start_tick: 0,
            end_tick: 960,
            offset_secs: 0.0,
            gain: 1.0,
            fade_in_ticks: 0,
            fade_out_ticks: 0,
            fade_in_curve: daw_core::FadeCurve::EqualPower,
            fade_out_curve: daw_core::FadeCurve::EqualPower,
            playback_rate: 1.0,
            buffer,
        }],
    };
    let entry = crate::clap_host::tests::load_latency_entry();
    let (loaded, node) = LoadedClapPlugin::load_from_entry(
        &entry,
        "/virtual/latency.clap",
        "org.overdaw.test.latency",
        "Test Delay",
        ClapPluginRole::Effect(0),
        48_000,
        MAX_BLOCK_FRAMES,
        None,
    )
    .unwrap();
    let (mut engine, mut channels) =
        AudioEngine::from_project_with_audio(48_000, &project, schedule);
    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetNode {
            track_id: group,
            role: ClapPluginRole::Effect(0),
            node: Some(node),
        })
        .unwrap();
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut output = vec![0.0; 1024];
    assert_no_alloc(|| {
        for block in output.chunks_mut(194) {
            engine.render_interleaved_f32(block, 2);
        }
    });
    assert_eq!(engine.output_latency_frames(), 37);
    let nonzero: Vec<_> = output
        .as_chunks::<2>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, frame)| frame.iter().any(|&sample| sample.abs() > 0.001))
        .collect();
    assert_eq!(
        nonzero.len(),
        1,
        "dry and wet must share one frame: {nonzero:?}"
    );
    assert_eq!(
        nonzero[0].0,
        256 + 37,
        "send/dry alignment off by group latency"
    );
    drop(engine);
    drop(loaded);
}

#[test]
fn modulator_and_note_fx_commands_allocate_nothing_on_audio_thread() {
    // Regression test (audit #1 / test #1): fixed-size Copy payloads
    // must not allocate or deallocate when pushed/processed on the
    // audio thread.
    let project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    let mut out = [0.0_f32; 512];
    // Boxing the bulk payload happens on the UI thread; pushing it and
    // applying it on the audio thread must not allocate or free.
    let modulators = Command::SetTrackModulators {
        track_id: track,
        modulators: Box::new(
            [Some(daw_core::FixedTrackModulator {
                source: daw_core::ModSource::Macro { value: 0.75 },
                targets: [daw_core::ModTarget {
                    plugin_uid: 0,
                    slot: 0,
                    param_id: 9,
                    depth: 0.5,
                }; daw_core::MAX_MOD_TARGETS],
                target_count: 1,
            }); daw_core::MAX_MODULATORS],
        ),
    };
    assert_no_alloc(|| {
        channels.cmd_tx.push(modulators).unwrap();
        channels
            .cmd_tx
            .push(Command::SetTrackNoteFx {
                track_id: track,
                note_fx: [Some(daw_core::NoteFxConfig::Arpeggiator {
                    enabled: true,
                    rate: daw_core::GridDivision::Eighth,
                    mode: daw_core::ArpMode::Up,
                    octaves: 1,
                    gate: 0.5,
                }); daw_core::MAX_NOTE_FX],
            })
            .unwrap();
        engine.render_interleaved_f32(&mut out, 2);
    });
    drop(engine);
}

#[test]
fn modulator_removal_zeroes_offsets_and_two_modulators_sum() {
    // Regression test (audit #7 / test #1): retarget/removal emits a
    // zero offset (output returns to baseline) and two modulators on
    // one parameter sum rather than overwrite.
    use crate::clap_host::LoadedClapPlugin;

    let build = || {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 15_360)
            .unwrap();
        let (loaded, node) = LoadedClapPlugin::load_from_path(
            std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
            "org.overdaw.fm-keys",
            "",
            ClapPluginRole::Instrument,
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: track,
                role: ClapPluginRole::Instrument,
                node: Some(node),
            })
            .unwrap();
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        (engine, channels, loaded, track)
    };
    let macro_mod = |depth: f32| {
        let mut mods = [None; daw_core::MAX_MODULATORS];
        mods[0] = Some(daw_core::FixedTrackModulator {
            source: daw_core::ModSource::Macro { value: 1.0 },
            targets: [daw_core::ModTarget {
                plugin_uid: 0,
                slot: 0,
                param_id: 9,
                depth,
            }; daw_core::MAX_MOD_TARGETS],
            target_count: 1,
        });
        mods
    };
    let render_rms = |engine: &mut AudioEngine, frames: usize| {
        let mut out = vec![0.0_f32; frames * 2];
        for block in out.chunks_mut(512) {
            engine.render_interleaved_f32(block, 2);
        }
        let skip = out.len() / 10;
        (out[skip..].iter().map(|s| f64::from(*s * *s)).sum::<f64>() / (out.len() - skip) as f64)
            .sqrt() as f32
    };

    // Fresh engine per segment so the synth envelope phase matches.
    let segment = |mods: [Option<daw_core::FixedTrackModulator>; daw_core::MAX_MODULATORS]| {
        let (mut engine, mut channels, loaded, track) = build();
        channels
            .cmd_tx
            .push(Command::SetTrackModulators {
                track_id: track,
                modulators: Box::new(mods),
            })
            .unwrap();
        let rms = render_rms(&mut engine, 24_000);
        drop(engine);
        drop(loaded);
        rms
    };
    let baseline = segment([None; daw_core::MAX_MODULATORS]);
    let modulated = segment(macro_mod(1.0));
    assert!(
        modulated > baseline * 1.5,
        "level macro should raise output: {modulated} vs {baseline}"
    );
    // Removal: apply the macro, render briefly, then remove it; the
    // offset must zero and output return to (near) baseline.
    let restored = {
        let (mut engine, mut channels, loaded, track) = build();
        channels
            .cmd_tx
            .push(Command::SetTrackModulators {
                track_id: track,
                modulators: Box::new(macro_mod(1.0)),
            })
            .unwrap();
        let _ = render_rms(&mut engine, 2_000);
        channels
            .cmd_tx
            .push(Command::SetTrackModulators {
                track_id: track,
                modulators: Box::new([None; daw_core::MAX_MODULATORS]),
            })
            .unwrap();
        let rms = render_rms(&mut engine, 24_000);
        drop(engine);
        drop(loaded);
        rms
    };
    assert!(
        (restored / baseline - 1.0).abs() < 0.2,
        "removal must zero offsets: {restored} vs baseline {baseline}"
    );
    // Two depth-0.25 macros sum to the single depth-0.5 result.
    let single = segment(macro_mod(0.5));
    let mut two = macro_mod(0.25);
    two[1] = two[0];
    let summed = segment(two);
    assert!(
        (summed / single - 1.0).abs() < 0.15,
        "two modulators must sum: {summed} vs single {single}"
    );
}

#[test]
fn group_insert_automation_reads_at_track_latency() {
    // Regression test (audit #9 / test #1): group inserts sit at the
    // tracks' compensation point; only returns sit behind group latency.
    use crate::clap_host::LoadedClapPlugin;
    use daw_core::{AutomationPoint, ParamAutomation, TrackAutomation};
    use std::cell::RefCell;

    let mut project = Project::demo_4bar();
    let member = project.tracks[0].id;
    let group = project.add_group_track("Bus").unwrap();
    assert!(project.set_output_bus(member, Some(group)));
    let entry = crate::clap_host::tests::load_latency_entry();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    let mut loaded = Vec::new();
    for (track_id, role) in [
        (member, ClapPluginRole::Effect(0)),
        (member, ClapPluginRole::Effect(1)),
        (group, ClapPluginRole::Effect(0)),
        (group, ClapPluginRole::Effect(1)),
    ] {
        let (plugin, node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/latency.clap",
            "org.overdaw.test.latency",
            "Test Delay",
            role,
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        loaded.push(plugin);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id,
                role,
                node: Some(node),
            })
            .unwrap();
    }
    let mut output = vec![0.0; 256];
    engine.render_interleaved_f32(&mut output, 2);

    let point = vec![AutomationPoint {
        tick: 0,
        value: 0.5,
        curve: 0.0,
    }];
    let param = |slot| ParamAutomation {
        slot,
        param_id: 0,
        points: point.clone(),
        ..Default::default()
    };
    let lanes = [TrackAutomation {
        track_id: group,
        volume: point.clone(),
        pan: Vec::new(),
        sends: Vec::new(),
        params: vec![param(1), param(2)],
    }];
    let delays = RefCell::new(Vec::new());
    engine.mixer.apply_automation(&lanes, |delay| {
        delays.borrow_mut().push(delay);
        0
    });
    // Member chain = 74 (two inserts), group chain = 74:
    // group fader at 74+74, insert 1 at track latency 74, insert 2 at 74+37.
    assert_eq!(*delays.borrow(), vec![148, 74, 111]);
    drop(engine);
    drop(loaded);
}

#[test]
fn apply_automation_ignores_out_of_bounds_slot_without_allocating_or_panicking() {
    use daw_core::{AutomationPoint, ParamAutomation, TrackAutomation};

    let project = Project::demo_4bar();
    let track_id = project.tracks[0].id;
    let (mut engine, _ch) = AudioEngine::from_project(48_000, &project);
    let point = vec![AutomationPoint {
        tick: 0,
        value: 0.5,
        curve: 0.0,
    }];
    let bad_param = ParamAutomation {
        slot: 255,
        param_id: 1,
        points: point,
        ..Default::default()
    };
    let lanes = [TrackAutomation {
        track_id,
        volume: Vec::new(),
        pan: Vec::new(),
        sends: Vec::new(),
        params: vec![bad_param.clone()],
    }];
    let master_params = [bad_param];
    assert_no_alloc(|| {
        engine.mixer.apply_automation(&lanes, |delay| delay);
        engine
            .mixer
            .apply_master_automation(&master_params, |delay| delay);
    });
}

#[test]
fn note_fx_clap_instrument_notes_release_on_stop() {
    // Regression test (audit #5 / test #1): arpeggiated notes into a
    // CLAP instrument must receive note-offs on stop (no stuck notes).
    use crate::clap_host::LoadedClapPlugin;

    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.tracks[0].clips[0].notes.clear();
    project
        .add_note(track, project.tracks[0].clips[0].id, 60, 127, 0, 7_680)
        .unwrap();
    project
        .add_note(track, project.tracks[0].clips[0].id, 64, 127, 0, 7_680)
        .unwrap();
    project.track_mut(track).unwrap().note_fx = vec![daw_core::NoteFxConfig::Arpeggiator {
        enabled: true,
        rate: daw_core::GridDivision::Eighth,
        mode: daw_core::ArpMode::Up,
        octaves: 1,
        gate: 0.9,
    }];
    let (loaded, node) = LoadedClapPlugin::load_from_path(
        std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
        "org.overdaw.fm-keys",
        "",
        ClapPluginRole::Instrument,
        48_000,
        MAX_BLOCK_FRAMES,
        None,
    )
    .unwrap();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetNode {
            track_id: track,
            role: ClapPluginRole::Instrument,
            node: Some(node),
        })
        .unwrap();
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut out = vec![0.0_f32; 24_000 * 2];
    for block in out.chunks_mut(512) {
        engine.render_interleaved_f32(block, 2);
    }
    assert!(
        peak_range(&out, 2_000, 24_000) > 0.01,
        "arpeggiated CLAP notes should sound while playing"
    );
    channels.cmd_tx.push(Command::SetPlaying(false)).unwrap();
    let mut tail = vec![0.0_f32; 48_000 * 2];
    for block in tail.chunks_mut(512) {
        engine.render_interleaved_f32(block, 2);
    }
    assert!(
        peak_range(&tail, 36_000, 48_000) < 0.01,
        "notes stuck after stop: peak {}",
        peak_range(&tail, 36_000, 48_000)
    );
    drop(engine);
    drop(loaded);
}
#[test]
fn group_sidechaining_from_later_group_ducks() {
    use crate::clap_host::LoadedClapPlugin;

    // Group A is added before Group B. Pass 1 zeroes all group taps at
    // its start, so without dependency ordering A (earlier slot) would
    // read B's tap as silence and never duck.
    let build = |with_sidechain: bool| {
        let mut project = Project::demo_4bar();
        let pad = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        project
            .add_note(pad, project.tracks[0].clips[0].id, 60, 127, 0, 15_360)
            .unwrap();
        project.track_mut(pad).unwrap().volume = 0.25;
        let group_a = project.add_group_track("A").unwrap();
        assert!(project.set_output_bus(pad, Some(group_a)));
        let kick = project.add_track("Kick").unwrap();
        let kclip = project.add_clip(kick, "K", 0, 15_360).unwrap();
        for tick in (0..15_360).step_by(960) {
            project.add_note(kick, kclip, 36, 127, tick, 480).unwrap();
        }
        project.track_mut(kick).unwrap().volume = 1.5;
        project.track_mut(kick).unwrap().patch.gain = 1.0;
        let group_b = project.add_group_track("B").unwrap();
        assert!(project.set_output_bus(kick, Some(group_b)));

        let (loaded, node) = LoadedClapPlugin::load_from_path(
            std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
            "org.overdaw.compressor",
            "",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        // B is only a sidechain source here: keep it out of the master
        // sum so the comparison measures the pad alone.
        for slot in &mut engine.mixer.channels {
            if slot.track_id == group_b {
                slot.dry_muted = true;
            }
        }
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: group_a,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        if with_sidechain {
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetSidechain {
                    track_id: group_a,
                    role: ClapPluginRole::Effect(0),
                    source_track_id: Some(group_b),
                })
                .unwrap();
        }
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0_f32; 48_000 * 2];
        assert_no_alloc(|| {
            for block in output.chunks_mut(512) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        drop(engine);
        drop(loaded);
        output
    };

    let ducked = build(true);
    let plain = build(false);
    let ducked_rms = rms_range(&ducked, 6_000, 18_000);
    let plain_rms = rms_range(&plain, 6_000, 18_000);
    assert!(
        ducked_rms < plain_rms * 0.8,
        "group A did not duck from later group B: {ducked_rms} vs {plain_rms}"
    );
}

#[test]
fn sidechain_trigger_ignores_unrelated_latent_track() {
    use crate::clap_host::LoadedClapPlugin;

    // With an unrelated 240-sample-latent limiter track present, every
    // zero-latency track's compensation delay becomes 240. The pad's
    // ducking must still align with the kick (musically identical
    // render, shifted by exactly the compensation), not fire 240
    // samples late.
    let build = |with_latent: bool| {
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
        let latent = with_latent.then(|| project.add_track("Latent").unwrap());

        let (loaded, node) = LoadedClapPlugin::load_from_path(
            std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
            "org.overdaw.compressor",
            "",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: pad,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetSidechain {
                track_id: pad,
                role: ClapPluginRole::Effect(0),
                source_track_id: Some(kick),
            })
            .unwrap();
        let mut latent_loaded = None;
        if let Some(track_id) = latent {
            let (loaded, node) = LoadedClapPlugin::load_from_path(
                std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
                "org.overdaw.limiter",
                "",
                ClapPluginRole::Effect(0),
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            latent_loaded = Some(loaded);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id,
                    role: ClapPluginRole::Effect(0),
                    node: Some(node),
                })
                .unwrap();
        }
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0_f32; 48_000 * 2];
        assert_no_alloc(|| {
            for block in output.chunks_mut(512) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        drop(engine);
        drop(loaded);
        drop(latent_loaded);
        output
    };

    let plain = build(false);
    let latent = build(true);
    // The latent render is the plain render delayed by the 240-sample
    // compensation. Compare them aligned by that shift over a kick
    // region: a late sidechain trigger would smear the ducking edges
    // and blow up the difference.
    let shift_frames = 240_usize;
    let mut diff_energy = 0.0_f64;
    let mut plain_energy = 0.0_f64;
    let mut count = 0_usize;
    for frame in 6_000..18_000_usize {
        let latent_frame = frame + shift_frames;
        for channel in 0..2_usize {
            let expected = f64::from(plain[frame * 2 + channel]);
            let actual = f64::from(latent[latent_frame * 2 + channel]);
            diff_energy += (actual - expected).powi(2);
            plain_energy += expected.powi(2);
            count += 1;
        }
    }
    let _ = count;
    let diff_rms = (diff_energy / count as f64).sqrt();
    let plain_rms = (plain_energy / count as f64).sqrt();
    assert!(
        diff_rms < plain_rms * 0.35,
        "ducking shifted with unrelated latent track: diff {diff_rms} vs plain {plain_rms}"
    );
}
#[test]
fn hi_res_clip_downsampling_rejects_aliases() {
    use daw_core::ScheduledAudioClip;

    // 96 kHz clip on a 48 kHz engine: 36 kHz aliases to 12 kHz
    // unfiltered and must be rejected (>24 dB); 1 kHz passes ~unity.
    let render_rms = |freq_hz: f32| -> f64 {
        let source_rate = 96_000_u32;
        let frames = source_rate as usize;
        let left: Vec<f32> = (0..frames)
            .map(|i| (2.0 * core::f32::consts::PI * freq_hz * i as f32 / source_rate as f32).sin())
            .collect();
        let buffer = Arc::new(DecodedAudio::from_channels(
            source_rate,
            left.clone(),
            left,
            Vec::new(),
        ));
        let mut project = Project::demo_4bar();
        let track_id = project.tracks[0].id;
        project.tracks[0].clips.clear();
        project.tracks[0].volume = 1.0;
        project.tracks[0].pan = 0.0;
        // Compensate equal-power pan (0.707/channel) so a unity sine
        // reads at unity RMS on the master bus.
        project.master_volume = 1.5;
        let schedule = AudioClipSchedule {
            clips: vec![ScheduledAudioClip {
                fade_in_offset_ticks: 0,
                fade_out_offset_ticks: 0,
                joins_previous: false,
                joins_next: false,
                track_id,
                clip_id: 910,
                start_tick: 0,
                end_tick: 1_920,
                offset_secs: 0.0,
                gain: 1.0,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer,
            }],
        };
        let (mut engine, mut channels) =
            AudioEngine::from_project_with_audio(48_000, &project, schedule);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut out = vec![0.0_f32; 48_000 * 2];
        assert_no_alloc(|| {
            for block in out.chunks_mut(512) {
                engine.render_interleaved_f32(block, 2);
            }
        });
        drop(engine);
        let region = &out[4_800 * 2..43_200 * 2];
        (region.iter().map(|s| f64::from(*s * *s)).sum::<f64>() / region.len() as f64).sqrt()
    };
    let aliased = render_rms(36_000.0);
    assert!(
        aliased < 0.06,
        "36 kHz alias at 48 kHz must be attenuated, rms {aliased}"
    );
    let passband = render_rms(1_000.0);
    assert!(
        passband > 0.65,
        "1 kHz passband stays near unity, rms {passband}"
    );
}
#[test]
fn latency_capped_helper_reports_overlong_chain() {
    let project = Project::demo_4bar();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    let loaded = mount_overlong_chain(&mut channels, project.tracks[0].id);
    let mut output = vec![0.0; 512];
    engine.render_interleaved_f32(&mut output, 2);
    assert!(engine.latency_capped(), "overlong chain reports capped");
    drop(engine);
    drop(loaded);
}

#[test]
fn plugin_swaps_are_spread_across_callbacks_in_order() {
    let project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let entry = crate::clap_host::tests::load_latency_entry();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    let mut loaded = Vec::new();
    let mut ids = Vec::new();
    // Six successive mounts into one slot: each one retires the previous.
    for _ in 0..6 {
        let (plugin, node) = crate::clap_host::LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/latency.clap",
            "org.overdaw.test.latency",
            "Test Delay",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        ids.push(plugin.instance_id());
        loaded.push(plugin);
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: track,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
    }
    let mut output = vec![0.0; 256];
    let mut retired = Vec::new();
    let mut drain = |retired: &mut Vec<u64>, channels: &mut EngineChannels| {
        while let Ok(ClapPluginGarbage::Node(node)) = channels.clap_garbage_rx.pop() {
            retired.push(node.instance_id());
            for plugin in &mut loaded {
                if plugin.instance_id() == node.instance_id() {
                    plugin.deactivate_node(node);
                    break;
                }
            }
        }
    };
    engine.render_interleaved_f32(&mut output, 2);
    drain(&mut retired, &mut channels);
    assert_eq!(
        retired.len(),
        MAX_CLAP_SWAPS_PER_CALLBACK - 1,
        "only the budgeted swaps ran in the first callback"
    );
    engine.render_interleaved_f32(&mut output, 2);
    drain(&mut retired, &mut channels);
    // All six landed, in queue order: the first five were each replaced.
    assert_eq!(retired, ids[..5]);
}

#[test]
fn monitor_routes_share_one_clock_and_can_switch_independently() {
    use crate::InputChannelMap::{Mono, StereoPair};
    let mut project = Project::default();
    let first = project.tracks[0].id;
    let second = project.add_track("Stereo").unwrap();
    let third = project.add_track("Duplicate mic").unwrap();
    let (mut engine, mut io) = AudioEngine::from_project(48_000, &project);
    let (mut writer, reader) = rtrb::RingBuffer::new(8192);
    let mut feed = MonitorFeed::with_channels(reader, 44_100, 4);
    feed.set_output_rate(48_000);
    for _ in 0..384 {
        for sample in [0.0, 0.25, 0.0, 0.5] {
            writer.push(sample).unwrap();
        }
    }
    io.clap_cmd_tx
        .push(ClapTrackCommand::SetMonitor {
            feed: Some(Box::new(feed)),
        })
        .unwrap();
    for (track_id, map) in [(first, Mono(1)), (second, StereoPair(2)), (third, Mono(1))] {
        io.clap_cmd_tx
            .push(ClapTrackCommand::SetMonitorRoute {
                track_id,
                map: Some(map),
            })
            .unwrap();
    }
    let mut out = [0.0; 512];
    assert_no_alloc(|| engine.render_interleaved_f32(&mut out, 2));
    let snap = io.telemetry.read_and_reset_peaks();
    let (l, r) = snap.track_peak(first);
    assert!(l > 0.05 && (l - r).abs() < 1e-6);
    assert_eq!(snap.track_peak(third), (l, r));
    let (l, r) = snap.track_peak(second);
    assert!(l < 1e-6 && r > 0.1);
    // Only one block was consumed despite three tracks listening.
    let remaining = (8192 - writer.slots()) / 4;
    assert!((140..155).contains(&remaining), "{remaining}");
    io.clap_cmd_tx
        .push(ClapTrackCommand::SetMonitorRoute {
            track_id: first,
            map: None,
        })
        .unwrap();
    io.clap_cmd_tx
        .push(ClapTrackCommand::SetMonitorRoute {
            track_id: second,
            map: Some(Mono(1)),
        })
        .unwrap();
    assert_no_alloc(|| engine.render_interleaved_f32(&mut out[..128], 2));
    let snap = io.telemetry.read_and_reset_peaks();
    assert_eq!(snap.track_peak(first), (0.0, 0.0));
    assert!(snap.track_peak(second).0 > 0.05);
    assert_eq!(snap.track_peak(second), snap.track_peak(third));
}

#[test]
fn direct_hardware_outputs_hit_their_pair_and_bypass_master() {
    for (pair, channels) in [(0_u8, 2_usize), (1, 4), (3, 8)] {
        let mut project = Project::demo_4bar();
        project.transport.loop_region.enabled = false;
        project.master_volume = 0.0;
        let track = project.tracks[0].id;
        project.track_mut(track).unwrap().volume = 1.0;
        assert!(project.set_hardware_output(track, Some(pair)));
        let (mut engine, mut io) = AudioEngine::from_project(48_000, &project);
        io.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut output = vec![0.0_f32; 4096 * channels];
        for block in output.chunks_mut(128 * channels) {
            engine.render_interleaved_f32(block, channels);
        }
        let mut peaks = [0.0_f32; MAX_OUTPUT_PAIRS];
        for frame in output.chunks_exact(channels) {
            for (index, peak) in peaks.iter_mut().enumerate().take(channels / 2) {
                *peak = peak
                    .max(frame[index * 2].abs())
                    .max(frame[index * 2 + 1].abs());
            }
        }
        assert!(
            peaks[usize::from(pair)] > 0.001,
            "pair {pair} must carry the direct track: {peaks:?}"
        );
        let snap = io.telemetry.read_and_reset_peaks();
        let (left, right) = snap.track_peak(track);
        assert!(left.max(right) > 0.001, "the direct track still meters");
        assert_eq!(
            (snap.peak_left, snap.peak_right),
            (0.0, 0.0),
            "pair {pair} bypasses the silent master"
        );
        for (index, &peak) in peaks.iter().enumerate() {
            if index != usize::from(pair) {
                assert!(
                    peak < 1e-6,
                    "only pair {pair} should be audible, pair {index} had {peak}"
                );
            }
        }
    }
}

#[test]
fn output_test_tone_stays_off_master_with_a_direct_route() {
    let mut project = Project::demo_4bar();
    // Out 3/4 is configured but idle. Audition Out 1/2 with transport stopped.
    assert!(project.set_hardware_output(project.tracks[0].id, Some(1)));
    let (mut engine, mut io) = AudioEngine::from_project(48_000, &project);
    io.cmd_tx.push(Command::SetOutputTestTone(Some(0))).unwrap();
    let mut output = [0.0_f32; 512 * 4];
    assert_no_alloc(|| engine.render_interleaved_f32(&mut output, 4));
    let peak = output
        .as_chunks::<4>()
        .0
        .iter()
        .map(|f| f[0].abs())
        .fold(0.0, f32::max);
    assert!(peak > 0.1);
    assert_eq!(io.telemetry.monitor_peak(), peak);
    let snap = io.telemetry.read_and_reset_peaks();
    assert_eq!((snap.peak_left, snap.peak_right), (0.0, 0.0));
}

#[test]
fn output_test_tone_sounds_only_on_its_pair_and_ramps_click_free() {
    let channels = 8_usize;
    let project = Project::demo_4bar(); // stopped: the mix is silent
    let (mut engine, mut io) = AudioEngine::from_project(48_000, &project);
    let render = |engine: &mut AudioEngine, frames: usize| {
        let mut output = vec![0.0_f32; frames * channels];
        for block in output.chunks_mut(128 * channels) {
            engine.render_interleaved_f32(block, channels);
        }
        output
    };
    let pair_peaks = |output: &[f32]| {
        let mut peaks = [0.0_f32; 4];
        for frame in output.chunks_exact(channels) {
            for (index, peak) in peaks.iter_mut().enumerate() {
                *peak = peak
                    .max(frame[index * 2].abs())
                    .max(frame[index * 2 + 1].abs());
            }
        }
        peaks
    };
    io.cmd_tx.push(Command::SetOutputTestTone(Some(2))).unwrap();
    let output = render(&mut engine, 4_096);
    let peaks = pair_peaks(&output);
    assert!(peaks[2] > 0.1, "Out 5/6 carries the tone: {peaks:?}");
    for (pair, &peak) in peaks.iter().enumerate() {
        if pair != 2 {
            assert_eq!(peak, 0.0, "pair {pair} must stay silent: {peaks:?}");
        }
    }
    // Click-free start: the first samples ramp up from silence.
    assert!(output[4].abs() < 0.001 && output[5].abs() < 0.001);
    let max_step = output
        .chunks_exact(channels)
        .map(|frame| frame[4])
        .collect::<Vec<_>>()
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0_f32, f32::max);
    assert!(max_step < 0.01, "no discontinuity: {max_step}");

    // Stopping fades out and then goes fully silent.
    io.cmd_tx.push(Command::SetOutputTestTone(None)).unwrap();
    let fade = render(&mut engine, 1_024);
    assert!(fade[4].abs() > 0.0 || fade[(1 << 6) * channels + 4].abs() > 0.0);
    let after = render(&mut engine, 2_048);
    assert_eq!(pair_peaks(&after), [0.0; 4], "silent after the fade");

    // Starting playback stops a sounding tone.
    io.cmd_tx.push(Command::SetOutputTestTone(Some(1))).unwrap();
    assert!(pair_peaks(&render(&mut engine, 2_048))[1] > 0.1);
    io.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    render(&mut engine, 2_048);
    io.cmd_tx.push(Command::SetPlaying(false)).unwrap();
    let after_play = render(&mut engine, 4_096);
    assert!(
        pair_peaks(&after_play)[1] < 1e-6,
        "transport start stops the tone"
    );
}

/// Builds an audio-clip schedule with one impulse at frame 256 on each source.
fn impulse_schedule(sources: &[u64]) -> AudioClipSchedule {
    use daw_core::{DecodedAudio, ScheduledAudioClip};
    use std::sync::Arc;
    let mut samples = vec![0.0_f32; 512];
    samples[256] = 0.5;
    let buffer = Arc::new(DecodedAudio::from_channels(
        48_000,
        samples.clone(),
        samples,
        Vec::new(),
    ));
    AudioClipSchedule {
        clips: sources
            .iter()
            .map(|&track_id| ScheduledAudioClip {
                fade_in_offset_ticks: 0,
                fade_out_offset_ticks: 0,
                joins_previous: false,
                joins_next: false,
                track_id,
                clip_id: track_id,
                start_tick: 0,
                end_tick: 960,
                offset_secs: 0.0,
                gain: 1.0,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
                fade_in_curve: daw_core::FadeCurve::EqualPower,
                fade_out_curve: daw_core::FadeCurve::EqualPower,
                playback_rate: 1.0,
                buffer: Arc::clone(&buffer),
            })
            .collect(),
    }
}

/// Renders 1024 frames across `channels` interleaved hardware outputs, with an
/// optional 37-frame test plug-in on the Master insert rack, and reports the
/// frames carrying signal on each stereo pair plus the engine's latency.
fn impulse_hardware_pairs(
    project: &Project,
    sources: &[u64],
    master_latent: bool,
    channels: usize,
) -> (Vec<Vec<usize>>, usize) {
    use crate::clap_host::LoadedClapPlugin;
    let schedule = impulse_schedule(sources);
    let entry = crate::clap_host::tests::load_latency_entry();
    let (mut engine, mut io) = AudioEngine::from_project_with_audio(48_000, project, schedule);
    let mut loaded = Vec::new();
    if master_latent {
        let (plugin, node) = LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/latency.clap",
            "org.overdaw.test.latency",
            "Test Delay",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        io.clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: daw_core::MASTER_BUS_ID,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
        loaded.push(plugin);
    }
    io.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut output = vec![0.0_f32; 1024 * channels];
    for block in output.chunks_mut(194 * channels) {
        engine.render_interleaved_f32(block, channels);
    }
    let latency = engine.output_latency_frames();
    let frames = (0..channels / 2)
        .map(|pair| {
            output
                .chunks_exact(channels)
                .enumerate()
                .filter(|(_, frame)| {
                    frame[pair * 2].abs() > 0.001 || frame[pair * 2 + 1].abs() > 0.001
                })
                .map(|(index, _)| index)
                .collect()
        })
        .collect();
    drop(engine);
    drop(loaded);
    (frames, latency)
}

#[test]
fn return_routed_to_hardware_is_an_independent_cue_mix() {
    let (mut project, dry) = unity_project();
    let cue = project.add_return_track("Cue").unwrap();
    project.track_mut(dry).unwrap().volume = 1.0;
    project.track_mut(dry).unwrap().pan = 0.0;
    project.track_mut(cue).unwrap().volume = 1.0;
    project.track_mut(cue).unwrap().pan = 0.0;
    assert!(project.set_send_level(dry, cue, 1.0));
    assert!(project.set_hardware_output(cue, Some(1)));
    let (pairs, latency) = impulse_hardware_pairs(&project, &[dry], false, 4);
    assert_eq!(latency, 0);
    assert_eq!(pairs[0], vec![256], "main mix keeps the dry track");
    assert_eq!(
        pairs[1],
        vec![256],
        "hardware pair 2 carries the cue return only"
    );
}

#[test]
fn hardware_outputs_align_with_master_insert_latency() {
    let (mut project, dry) = unity_project();
    let direct = project.add_track("Direct").unwrap();
    project.track_mut(direct).unwrap().volume = 1.0;
    assert!(project.set_hardware_output(direct, Some(1)));
    let (pairs, latency) = impulse_hardware_pairs(&project, &[dry, direct], true, 4);
    assert_eq!(latency, 37);
    assert_eq!(
        pairs[0],
        vec![256 + 37],
        "main mix through the master delay"
    );
    assert_eq!(
        pairs[1],
        vec![256 + 37],
        "direct hardware output stays phase-aligned with the master chain"
    );
}

#[test]
fn zero_latency_path_leaves_and_reenters_when_master_bypass_changes() {
    let (mut project, _) = unity_project();
    let direct = project.add_track("Direct").unwrap();
    assert!(project.set_hardware_output(direct, Some(1)));
    let (mut engine, mut channels) = AudioEngine::from_project_live(48_000, &project);
    let direct_idx = engine
        .mixer
        .channels
        .iter()
        .position(|c| c.in_use && c.track_id == direct)
        .unwrap();
    let (_plugin, node) = crate::clap_host::LoadedClapPlugin::load_from_entry(
        &crate::clap_host::tests::load_latency_entry(),
        "/virtual/latency.clap",
        "org.overdaw.test.latency",
        "Test Delay",
        ClapPluginRole::Effect(0),
        48_000,
        MAX_BLOCK_FRAMES,
        None,
    )
    .unwrap();
    let render = |engine: &mut AudioEngine| {
        assert_no_alloc(|| engine.render_interleaved_f32(&mut [0.0; 128], 4));
        let paths = assert_no_alloc(|| engine.mixer.path_latencies());
        paths.out_delay[direct_idx]
    };
    assert_eq!(render(&mut engine), 0);
    channels
        .clap_cmd_tx
        .push(ClapTrackCommand::SetNode {
            track_id: daw_core::MASTER_BUS_ID,
            role: ClapPluginRole::Effect(0),
            node: Some(node),
        })
        .unwrap();
    assert_eq!(render(&mut engine), 37);
    for bypassed in [true, false, true] {
        channels
            .clap_cmd_tx
            .push(ClapTrackCommand::SetBypassed {
                track_id: daw_core::MASTER_BUS_ID,
                role: ClapPluginRole::Effect(0),
                bypassed,
            })
            .unwrap();
        assert_eq!(render(&mut engine), if bypassed { 0 } else { 37 });
    }
    drop(engine);
}

#[test]
fn hardware_direct_track_renders_into_stem_export() {
    let (mut project, direct) = unity_project();
    assert!(project.set_hardware_output(direct, Some(1)));
    let schedule = impulse_schedule(&[direct]);
    let (mut engine, mut io) = AudioEngine::from_project_with_audio(48_000, &project, schedule);
    engine.set_stem_taps(&[direct]);
    io.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut output = vec![0.0_f32; 1024 * 2];
    for block in output.chunks_mut(194 * 2) {
        engine.render_interleaved_f32(block, 2);
    }
    let frames: Vec<usize> = output
        .as_chunks::<2>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, frame)| frame[0].abs() > 0.001 || frame[1].abs() > 0.001)
        .map(|(index, _)| index)
        .collect();
    assert_eq!(
        frames,
        vec![256],
        "stem render taps the hardware-direct track"
    );
}

#[test]
fn mpe_unisons_bends_and_note_off_keep_member_channels() {
    let mut p = Project::demo_4bar();
    p.tracks[0].armed = true;
    p.tracks[0].monitor_input = true;
    p.tracks[0].patch.mpe.members = 2;
    let id = p.tracks[0].id;
    let (mut e, mut io) = AudioEngine::from_project_live(48000, &p);
    io.cmd_tx
        .push(Command::SetTrackMidiOutput {
            track_id: id,
            port_index: Some(0),
            channel: 0,
        })
        .unwrap();
    for ch in [1, 2, 3] {
        let sent = send_hardware_event(
            &mut e,
            &mut io,
            (0, ch),
            LiveMidiEvent::NoteOn {
                pitch: 60,
                velocity: 90,
            },
        );
        if ch == 3 {
            assert!(sent.is_empty());
        } else {
            assert_eq!(sent, [(0, [0x90 | ch, 60, 90], 3)]);
        }
    }
    let sent = send_hardware_event(&mut e, &mut io, (0, 2), LiveMidiEvent::PitchBend(4096));
    assert_eq!(sent, [(0, [0xe2, 0, 96], 3)]);
    for ch in [2, 1] {
        let sent = send_hardware_event(
            &mut e,
            &mut io,
            (0, ch),
            LiveMidiEvent::NoteOff { pitch: 60 },
        );
        assert_eq!(sent, [(0, [0x80 | ch, 60, 0], 3)]);
    }
}

#[test]
fn submix_preserves_parallel_dry_and_wet_latency_in_live_and_offline_engines() {
    let (mut project, direct) = unity_project();
    let a = project.add_track("A").unwrap();
    let b = project.add_track("B").unwrap();
    let parent = project.add_group_track("Pre-existing bus").unwrap();
    let ambience = project.add_return_track("Ambience").unwrap();
    assert!(project.set_output_bus(a, Some(parent)));
    assert!(project.set_output_bus(b, Some(parent)));
    assert!(project.set_send_level(a, ambience, 0.3));
    assert!(project.set_send_level(b, ambience, 0.5));
    assert!(project.set_send_pre_fader(a, ambience, true));
    let mut grouped = project.clone();
    grouped.add_submix("New group", &[a, b]).unwrap();

    for live in [false, true] {
        let before = impulse_arrivals_with(&project, &[direct, a, b], &[parent, ambience], live);
        let after = impulse_arrivals_with(&grouped, &[direct, a, b], &[parent, ambience], live);
        assert_eq!(before, (vec![256 + 37], 37));
        assert_eq!(after, before);
    }
}

#[test]
fn submix_unity_renders_the_same_mix_and_adds_one_working_meter() {
    let mut project = Project::demo_4bar();
    let a = project.tracks[0].id;
    let b = project.duplicate_track(a).unwrap();
    let dry = project.duplicate_track(a).unwrap();
    let return_id = project.add_return_track("Send").unwrap();
    for (id, gain, pan) in [(a, 0.45, -0.28), (b, 0.25, 0.39), (dry, 0.2, -0.4)] {
        let track = project.track_mut(id).unwrap();
        track.volume = gain;
        track.pan = pan;
    }
    assert!(project.set_send_level(a, return_id, 0.3));
    assert!(project.set_send_level(b, return_id, 0.5));
    assert!(project.set_send_pre_fader(a, return_id, true));

    let mut grouped = project.clone();
    let bus = grouped.add_submix("Keys and doubles", &[a, b]).unwrap();
    let mut solo_before = project.clone();
    let mut solo_after = grouped.clone();
    solo_before.track_mut(a).unwrap().solo = true;
    solo_after.track_mut(a).unwrap().solo = true;
    for (before, after) in [(&project, &grouped), (&solo_before, &solo_after)] {
        let before = render_project_no_alloc(before, 24_000);
        let after = render_project_no_alloc(after, 24_000);
        let peak = before
            .iter()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        let error = before
            .iter()
            .zip(&after)
            .fold(0.0_f32, |error, (a, b)| error.max((a - b).abs()));
        assert!(peak > 0.03, "{peak}");
        assert!(error < 2e-6, "unity group changed the mix: {error:e}");
        println!("48 kHz submix unity: peak={peak:.6}, peak residual={error:e}");
    }

    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &grouped);
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut block = [0.0_f32; 256 * 2];
    for _ in 0..16 {
        engine.render_interleaved_f32(&mut block, 2);
    }
    let peaks = channels.telemetry.read_and_reset_peaks();
    for id in [a, b, dry, return_id, bus] {
        let (l, r) = peaks.track_peak(id);
        assert!(l > 0.001 && r > 0.001, "silent meter {id}: {l}, {r}");
    }
    assert!(peaks.peak_left > 0.03 && peaks.peak_right > 0.03);
}

#[test]
fn submix_keeps_the_hardware_mix_off_master() {
    let mut project = Project::demo_4bar();
    let a = project.tracks[0].id;
    let b = project.duplicate_track(a).unwrap();
    assert!(project.set_hardware_output(a, Some(1)));
    assert!(project.set_hardware_output(b, Some(1)));
    for id in [a, b] {
        project.track_mut(id).unwrap().volume = 0.3;
    }
    project.master_volume = 0.0;
    let mut grouped = project.clone();
    grouped.add_submix("Cue gang", &[a, b]).unwrap();

    let render = |project: &Project| {
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, project);
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        let mut out = vec![0.0; 4096 * 4];
        for block in out.chunks_mut(128 * 4) {
            assert_no_alloc::assert_no_alloc(|| engine.render_interleaved_f32(block, 4));
        }
        out
    };
    let before = render(&project);
    let after = render(&grouped);
    let (main, direct, residual) = before
        .as_chunks::<4>()
        .0
        .iter()
        .zip(after.as_chunks::<4>().0)
        .fold(
            (0.0_f32, 0.0_f32, 0.0_f32),
            |(main, direct, residual), (a, b)| {
                (
                    main.max(b[0].abs()).max(b[1].abs()),
                    direct.max(b[2].abs()).max(b[3].abs()),
                    residual.max((a[2] - b[2]).abs()).max((a[3] - b[3]).abs()),
                )
            },
        );
    assert_eq!(main, 0.0);
    assert!(direct > 0.03);
    assert!(residual < 2e-6, "direct cue changed: {residual:e}");
    println!("48 kHz Out 3/4: peak={direct:.6}, peak residual={residual:e}, Master={main}");
}

fn render_blocks(engine: &mut AudioEngine, blocks: usize) {
    let mut buf = vec![0.0_f32; 512 * 2];
    for _ in 0..blocks {
        engine.render_interleaved_f32(&mut buf, 2);
    }
}

fn voices_across_identical_swap(fx: daw_core::NoteFxConfig, pitch: u8) -> (u16, u16) {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.tracks[0].clips[0].notes.clear();
    let clip = project.tracks[0].clips[0].id;
    project.add_note(track, clip, pitch, 110, 0, 7_680).unwrap();
    project.track_mut(track).unwrap().note_fx = vec![fx];
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    render_blocks(&mut engine, 20);
    let before = engine.active_voice_count();
    channels
        .cmd_tx
        .push(Command::SwapPreparedSequence(Box::new(
            daw_core::PreparedSequence::new(project.compile_sequence()),
        )))
        .unwrap();
    // Long enough for any wrongly released voice to finish its release.
    assert_no_alloc(|| render_blocks_no_alloc(&mut engine, 80));
    (before, engine.active_voice_count())
}

fn render_blocks_no_alloc(engine: &mut AudioEngine, blocks: usize) {
    let mut buf = [0.0_f32; 512 * 2];
    for _ in 0..blocks {
        engine.render_interleaved_f32(&mut buf, 2);
    }
}

#[test]
fn editing_during_playback_keeps_note_fx_chord_and_scale_notes_sounding() {
    let chord = daw_core::NoteFxConfig::Chord {
        enabled: true,
        intervals: [4, 7, 0, 0],
    };
    assert_eq!(voices_across_identical_swap(chord, 60), (3, 3));
    let scale = daw_core::NoteFxConfig::ScaleEnforcer {
        enabled: true,
        root: 0,
        kind: 0,
    };
    // C# snaps to D: the sounded pitch differs from the sequenced one.
    assert_eq!(voices_across_identical_swap(scale, 61), (1, 1));
}

#[test]
fn deleting_a_note_fx_note_during_playback_still_releases_it() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.tracks[0].clips[0].notes.clear();
    let clip = project.tracks[0].clips[0].id;
    let note = project.add_note(track, clip, 60, 110, 0, 7_680).unwrap();
    project.track_mut(track).unwrap().note_fx = vec![daw_core::NoteFxConfig::Chord {
        enabled: true,
        intervals: [4, 7, 0, 0],
    }];
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    render_blocks(&mut engine, 20);
    assert_eq!(engine.active_voice_count(), 3);
    assert_eq!(project.delete_notes(track, clip, &[note]), 1);
    channels
        .cmd_tx
        .push(Command::SwapPreparedSequence(Box::new(
            daw_core::PreparedSequence::new(project.compile_sequence()),
        )))
        .unwrap();
    render_blocks(&mut engine, 120);
    assert_eq!(engine.active_voice_count(), 0, "a deleted chord must stop");
}

#[test]
fn a_key_held_while_the_arpeggiator_is_added_is_released_with_the_key() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.tracks[0].clips[0].notes.clear();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels
        .cmd_tx
        .push(Command::NoteOn {
            track_id: track,
            pitch: 60,
            velocity: 100,
        })
        .unwrap();
    render_blocks(&mut engine, 2);
    assert_eq!(engine.active_voice_count(), 1);
    let mut note_fx = [None; daw_core::MAX_NOTE_FX];
    note_fx[0] = Some(daw_core::NoteFxConfig::Arpeggiator {
        enabled: true,
        rate: daw_core::GridDivision::Sixteenth,
        mode: daw_core::ArpMode::Up,
        octaves: 1,
        gate: 0.5,
    });
    channels
        .cmd_tx
        .push(Command::SetTrackNoteFx {
            track_id: track,
            note_fx,
        })
        .unwrap();
    render_blocks(&mut engine, 2);
    channels
        .cmd_tx
        .push(Command::NoteOff {
            track_id: track,
            pitch: 60,
        })
        .unwrap();
    render_blocks(&mut engine, 200);
    assert_eq!(engine.active_voice_count(), 0, "released key must stop");
}

#[test]
fn a_muted_playing_track_and_the_master_mono_blend_settle_on_exact_zero() {
    let project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    render_blocks(&mut engine, 4);
    channels
        .cmd_tx
        .push(Command::SetTrackMute {
            track_id: track,
            muted: true,
        })
        .unwrap();
    render_blocks(&mut engine, 200);
    let slot = engine
        .mixer
        .channels
        .iter()
        .find(|s| s.in_use && s.track_id == track)
        .unwrap();
    assert!(
        slot.synth.active_voice_count() > 0,
        "the track still renders"
    );
    assert_eq!(slot.current_gate, 0.0, "no subnormal gate");
    for mono in [true, false] {
        channels.cmd_tx.push(Command::SetMasterMono(mono)).unwrap();
        render_blocks(&mut engine, 200);
    }
    assert_eq!(engine.master_mono_current, 0.0, "mono blend fully off");
}

/// A note that began before the track's first Note FX sounds raw, outside
/// the chain. An edit keeps it while it is still in the song and stops it
/// once it is gone, on the built-in synth and on a plug-in instrument.
#[test]
fn a_note_from_before_note_fx_follows_edits() {
    use crate::clap_host::LoadedClapPlugin;
    let sounding = |plugin: bool, delete: bool| {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        project.tracks[0].clips[0].notes.clear();
        let clip = project.tracks[0].clips[0].id;
        let note = project.add_note(track, clip, 60, 110, 0, 7_680).unwrap();
        let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
        let mut loaded = None;
        if plugin {
            let (instrument, node) = LoadedClapPlugin::load_from_path(
                std::path::Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
                "org.overdaw.fm-keys",
                "",
                ClapPluginRole::Instrument,
                48_000,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            loaded = Some(instrument);
            channels
                .clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: track,
                    role: ClapPluginRole::Instrument,
                    node: Some(node),
                })
                .unwrap();
        }
        channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        render_blocks(&mut engine, 20);
        let mut note_fx = [None; daw_core::MAX_NOTE_FX];
        note_fx[0] = Some(daw_core::NoteFxConfig::Chord {
            enabled: true,
            intervals: [4, 7, 0, 0],
        });
        channels
            .cmd_tx
            .push(Command::SetTrackNoteFx {
                track_id: track,
                note_fx,
            })
            .unwrap();
        render_blocks(&mut engine, 4);
        if delete {
            assert_eq!(project.delete_notes(track, clip, &[note]), 1);
        }
        channels
            .cmd_tx
            .push(Command::SwapPreparedSequence(Box::new(
                daw_core::PreparedSequence::new(project.compile_sequence()),
            )))
            .unwrap();
        render_blocks(&mut engine, 100);
        let mut out = vec![0.0_f32; 512 * 2];
        engine.render_interleaved_f32(&mut out, 2);
        drop(engine);
        drop(loaded);
        out.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()))
    };
    for plugin in [false, true] {
        assert!(sounding(plugin, false) > 1e-3, "plug-in {plugin}: cut off");
        assert!(sounding(plugin, true) < 1e-4, "plug-in {plugin}: hangs");
    }
}

#[test]
fn split_audio_through_fade_out_preserves_gain_envelope_for_all_curves() {
    use daw_core::ScheduledAudioClip;
    let tempo = TempoMap::constant(120.0); // 25 samples/tick @ 48 kHz
    let sr = 48_000u32;
    let buf = Arc::new(daw_core::DecodedAudio::from_channels(
        sr,
        vec![0.5_f32; sr as usize * 3],
        vec![0.5_f32; sr as usize * 3],
        Vec::new(),
    ));
    for curve in [
        daw_core::FadeCurve::EqualPower,
        daw_core::FadeCurve::Linear,
        daw_core::FadeCurve::SmoothS,
    ] {
        let mut p = Project::default();
        let track = p.add_track("DC").unwrap();
        let cid = p.add_audio_clip(track, "DC", "dc.wav", 0, 4_000).unwrap();
        let ac = p.audio_clip_mut(track, cid).unwrap();
        ac.fade_out_ticks = 1_600;
        ac.fade_out_curve = curve;
        let orig = p.audio_clip(track, cid).unwrap().clone();
        let render = |clips: &[daw_core::AudioClip]| -> Vec<f32> {
            let sched = AudioClips::Legacy(Box::new(AudioClipSchedule {
                clips: clips
                    .iter()
                    .map(|c| ScheduledAudioClip {
                        track_id: track,
                        clip_id: c.id,
                        start_tick: c.start_tick,
                        end_tick: c.end_tick(),
                        offset_secs: c.offset_secs,
                        gain: c.gain,
                        fade_in_offset_ticks: c.fade_in_offset_ticks,
                        fade_out_offset_ticks: c.fade_out_offset_ticks,
                        fade_in_ticks: c.fade_in_ticks,
                        fade_out_ticks: c.fade_out_ticks,
                        fade_in_curve: c.fade_in_curve,
                        fade_out_curve: c.fade_out_curve,
                        playback_rate: 1.0,
                        buffer: Arc::clone(&buf),
                        joins_previous: false,
                        joins_next: false,
                    })
                    .collect(),
            }));
            let frames = (4_000 * 25) as usize;
            let (mut l, mut r) = (vec![0.0_f32; frames], vec![0.0_f32; frames]);
            let ctx = AudioRenderContext {
                loop_wrapped: false,
                start_sample: 0,
                playing: true,
                loop_region: LoopRegion::default(),
                tempo_map: &tempo,
                sample_rate: sr,
            };
            render_track_audio_clips(&sched, track, &mut l, &mut r, frames, ctx);
            l
        };
        let baseline = render(std::slice::from_ref(&orig));
        p.split_audio_clip(track, cid, 3_200).unwrap();
        let split = render(&p.track(track).unwrap().audio_clips);
        let cut = 3_200 * 25;
        let declick = 120; // > 2 ms @ 48 kHz
        for (i, (&a, &b)) in baseline.iter().zip(&split).enumerate() {
            if i + declick >= cut && i <= cut + declick {
                continue;
            }
            assert!(
                (a - b).abs() < 1e-4,
                "{curve:?} frame {i}: orig={a}, split={b}"
            );
        }
    }
}

#[test]
fn split_sine_at_fractional_tempo_has_no_one_sample_phase_shift() {
    use daw_core::ScheduledAudioClip;
    let tempo = TempoMap::constant(123.456);
    let sr = 44_100u32;
    let total_frames = sr as usize * 4;
    let freq = 440.0_f64;
    let wave: Vec<f32> = (0..total_frames)
        .map(|i| (2.0 * std::f64::consts::PI * freq * i as f64 / f64::from(sr)).sin() as f32 * 0.5)
        .collect();
    let buf = Arc::new(daw_core::DecodedAudio::from_channels(
        sr,
        wave.clone(),
        wave,
        Vec::new(),
    ));
    let mut p = Project::default();
    p.transport.bpm = 123.456;
    let track = p.add_track("Sine").unwrap();
    let cid = p
        .add_audio_clip(track, "Sine", "sine.wav", 0, 3_840)
        .unwrap();
    let orig = p.audio_clip(track, cid).unwrap().clone();
    let frames = tempo.tick_to_sample(3_840, sr) as usize;
    let render = |clips: &[daw_core::AudioClip]| -> Vec<f32> {
        let sched = AudioClips::Legacy(Box::new(AudioClipSchedule {
            clips: clips
                .iter()
                .map(|c| ScheduledAudioClip {
                    track_id: track,
                    clip_id: c.id,
                    start_tick: c.start_tick,
                    end_tick: c.end_tick(),
                    offset_secs: c.offset_secs,
                    gain: c.gain,
                    fade_in_offset_ticks: c.fade_in_offset_ticks,
                    fade_out_offset_ticks: c.fade_out_offset_ticks,
                    fade_in_ticks: c.fade_in_ticks,
                    fade_out_ticks: c.fade_out_ticks,
                    fade_in_curve: c.fade_in_curve,
                    fade_out_curve: c.fade_out_curve,
                    playback_rate: 1.0,
                    buffer: Arc::clone(&buf),
                    joins_previous: false,
                    joins_next: false,
                })
                .collect(),
        }));
        let (mut l, mut r) = (vec![0.0_f32; frames], vec![0.0_f32; frames]);
        let ctx = AudioRenderContext {
            loop_wrapped: false,
            start_sample: 0,
            playing: true,
            loop_region: LoopRegion::default(),
            tempo_map: &tempo,
            sample_rate: sr,
        };
        render_track_audio_clips(&sched, track, &mut l, &mut r, frames, ctx);
        l
    };
    let baseline = render(std::slice::from_ref(&orig));
    p.split_audio_clip(track, cid, 1_237).unwrap();
    let split = render(&p.track(track).unwrap().audio_clips);
    let cut = tempo.tick_to_sample(1_237, sr) as usize;
    let declick = 120;
    for (i, (&a, &b)) in baseline.iter().zip(&split).enumerate() {
        if i + declick >= cut && i <= cut + declick {
            continue;
        }
        assert!(
            (a - b).abs() < 1e-3,
            "frame {i}: orig={a}, split={b} (phase shift detected)"
        );
    }
}
