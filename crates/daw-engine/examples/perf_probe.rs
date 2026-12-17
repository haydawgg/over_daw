//! Render-time benchmark for the live engine graph, with no audio device.
//! Prints p50/p95/p99 callback times and a hash of the output, so a change can
//! be checked for both speed and bit-identical sound against another build.
//!
//! cargo run --release -p daw-engine --example perf_probe -- <scenario> <tracks> <block> [engine_rate] [clip_rate] [seconds]
//! scenarios: dry | wet | fx | solo | pdc | midi | human | audio | stopped

#![allow(clippy::unwrap_used)]
use daw_core::{Command, Project};
use daw_engine::clap_host::{
    BUILTIN_BUNDLE_PATH, ClapPluginRole, ClapTrackCommand, LoadedClapPlugin,
};
use daw_engine::{
    AudioBufferCache, AudioEngine, MAX_BLOCK_FRAMES, grow_delay_line, write_recording_wav,
};
use std::time::Instant;

fn fixture(count: usize, wet: bool, wav: &str, kind: &str) -> Project {
    let mut project = Project::demo_4bar();
    project.transport.bpm = 120.0;
    let lead = project.tracks[0].id;
    let bus = project.add_group_track("Bus").unwrap();
    let ret = project.add_return_track("Return").unwrap();
    for i in 0..count - 2 {
        let midi = match kind {
            "midi" | "human" => true,
            "audio" => i == 0,
            _ => i % 2 == 0,
        };
        let id = if i == 0 {
            lead
        } else if midi {
            project.duplicate_track(lead).unwrap()
        } else {
            let id = project.add_track("Audio").unwrap();
            project.add_audio_clip(id, "Tone", wav, 0, 15360).unwrap();
            id
        };
        if kind == "audio" && i == 0 {
            project.track_mut(id).unwrap().muted = true;
        }
        let track = project.track_mut(id).unwrap();
        track.volume = 0.02;
        track.filter.enabled = wet;
        if wet && (i == 0 || i % 2 == 1) {
            track.volume_automation.enabled = true;
            track.volume_automation.insert_point(0, 0.02);
            track.volume_automation.insert_point(15360, 0.01);
            assert!(project.set_output_bus(id, Some(bus)));
            assert!(project.set_send_level(id, ret, 0.1));
        }
    }
    assert_eq!(project.tracks.len(), count);
    if kind == "human" {
        // Recorded-feel MIDI: each track's notes land a few ticks off the grid.
        for (k, t) in project.tracks.iter_mut().enumerate() {
            let jitter = (k as u64 * 7) % 29 + 1;
            for clip in &mut t.clips {
                for note in &mut clip.notes {
                    note.start_tick += jitter;
                    note.duration_ticks = note.duration_ticks.saturating_sub(jitter).max(1);
                }
            }
        }
    }
    project
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let scenario = args.get(1).map_or("dry", String::as_str).to_owned();
    let count: usize = args.get(2).map_or(64, |s| s.parse().unwrap());
    let block: usize = args.get(3).map_or(128, |s| s.parse().unwrap());
    let rate: u32 = args.get(4).map_or(48_000, |s| s.parse().unwrap());
    let clip_rate: u32 = args.get(5).map_or(rate, |s| s.parse().unwrap());
    let seconds: usize = args.get(6).map_or(10, |s| s.parse().unwrap());

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tone.wav");
    let samples: Vec<_> = (0..8 * clip_rate)
        .flat_map(|i| {
            [(std::f32::consts::TAU * 220.0 * i as f32 / clip_rate as f32).sin() * 0.1; 2]
        })
        .collect();
    write_recording_wav(&path, clip_rate, &samples).unwrap();
    assert!((3..=daw_core::MAX_TRACKS).contains(&count));
    assert!((1..=MAX_BLOCK_FRAMES).contains(&block));
    assert!(rate > 0 && clip_rate > 0 && seconds > 0);
    let wet = matches!(scenario.as_str(), "wet" | "fx" | "solo" | "pdc");
    let kind = scenario.as_str();
    let mut project = fixture(count, wet, path.to_str().unwrap(), kind);
    if scenario == "solo" {
        project.tracks[0].solo = true;
    }
    let mut cache = AudioBufferCache::default();
    let (schedule, missing) = cache.build_schedule(&project);
    assert!(missing.is_empty());
    let (mut engine, mut io) = AudioEngine::from_project_live(rate, &project);
    io.cmd_tx
        .push(Command::SwapAudioClips(Box::new(schedule)))
        .unwrap();
    let mut out = vec![0.0f32; block * 2];
    let mut keep = Vec::new();
    if scenario == "fx" {
        // EQ + compressor on every non-bus track, reverb on the return.
        let ids: Vec<(u64, bool)> = project
            .tracks
            .iter()
            .map(|t| (t.id, t.name.starts_with("Return")))
            .collect();
        for (track_id, is_return) in ids {
            let plugins: &[&str] = if is_return {
                &["org.overdaw.reverb"]
            } else {
                &["org.overdaw.eq", "org.overdaw.compressor"]
            };
            for (slot, id) in plugins.iter().enumerate() {
                let (loaded, node) = LoadedClapPlugin::load_from_path(
                    std::path::Path::new(BUILTIN_BUNDLE_PATH),
                    id,
                    "",
                    ClapPluginRole::Effect(slot as u8),
                    rate,
                    MAX_BLOCK_FRAMES,
                    None,
                )
                .unwrap();
                keep.push(loaded);
                while io.clap_cmd_tx.is_full() {
                    engine.render_interleaved_f32(&mut out, 2);
                }
                io.clap_cmd_tx
                    .push(ClapTrackCommand::SetNode {
                        track_id,
                        role: ClapPluginRole::Effect(slot as u8),
                        node: Some(node),
                    })
                    .unwrap();
            }
        }
    }
    if scenario == "pdc" {
        // Put the limiter's look-ahead on one group: the other paths and
        // the return have to wait for it instead of taking the zero path.
        let bus = project.tracks.iter().find(|t| t.name == "Bus").unwrap().id;
        let (loaded, node) = LoadedClapPlugin::load_from_path(
            std::path::Path::new(BUILTIN_BUNDLE_PATH),
            "org.overdaw.limiter",
            "",
            ClapPluginRole::Effect(0),
            rate,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        keep.push(loaded);
        io.clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: bus,
                role: ClapPluginRole::Effect(0),
                node: Some(node),
            })
            .unwrap();
    }
    if scenario != "stopped" {
        io.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    }
    let blocks = |secs: usize| (secs * rate as usize).div_ceil(block);
    for _ in 0..blocks(1) {
        engine.render_interleaved_f32(&mut out, 2);
        // Mirror the live host's off-callback delay-buffer growth; it
        // finishes in warmup and is not included in callback timings.
        while !io.cmd_tx.is_full()
            && let Ok(request) = io.delay_grow_rx.pop()
        {
            io.cmd_tx.push(grow_delay_line(request)).unwrap();
        }
        while let Ok(garbage) = io.garbage_rx.pop() {
            drop(garbage);
        }
    }
    let latency = engine.output_latency_frames();
    if scenario == "pdc" {
        assert!(latency > 0, "the PDC control must report nonzero latency");
    }
    let mut times = Vec::with_capacity(blocks(seconds));
    let wall = Instant::now();
    // Bit-exact fingerprint of everything rendered, to compare builds.
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut peak = 0.0_f32;
    for i in 0..blocks(seconds) {
        if wet && i % 64 == 0 {
            let _ = io.cmd_tx.push(Command::SetTrackPan {
                track_id: project.tracks[0].id,
                pan: if i % 128 == 0 { 0.25 } else { -0.25 },
            });
        }
        let start = Instant::now();
        engine.render_interleaved_f32(&mut out, 2);
        times.push(start.elapsed().as_nanos() as u64);
        for sample in &out {
            peak = peak.max(sample.abs());
            hash = (hash ^ u64::from(sample.to_bits())).wrapping_mul(0x100_0000_01b3);
        }
    }
    let total = wall.elapsed().as_secs_f64();
    times.sort_unstable();
    let budget_ns = block as f64 / rate as f64 * 1e9;
    let p50 = times[times.len() / 2];
    let percentile = |p: usize| times[(times.len() * p).div_ceil(100) - 1];
    let late = times.len() - times.partition_point(|&ns| (ns as f64) <= budget_ns);
    println!(
        "{scenario},{count},{block},{rate},{clip_rate},p50_us={:.1},p95_us={:.1},p99_us={:.1},max_us={:.1},late={late}/{},load_p50={:.1}%,realtime_x={:.1},peak={peak:.3},pdc_frames={latency},hash={hash:016x}",
        p50 as f64 / 1e3,
        percentile(95) as f64 / 1e3,
        percentile(99) as f64 / 1e3,
        *times.last().unwrap() as f64 / 1e3,
        times.len(),
        p50 as f64 / budget_ns * 100.0,
        seconds as f64 / total
    );
    project.tracks.clear();
    drop(keep);
}
