//! Device-free live graph benchmark. Durations are rendered seconds, not wall time.
//! cargo run --release -p daw-engine --example session_bench -- [--full | --soak | --solo]

#![allow(clippy::unwrap_used)]
use daw_core::{Command, Project};
use daw_engine::{AudioBufferCache, AudioEngine, write_recording_wav};
use std::time::Instant;

const RATE: u32 = 48_000;

fn fixture(count: usize, wet: bool, wav: &str) -> Project {
    let mut project = Project::demo_4bar();
    project.transport.bpm = 120.0;
    let lead = project.tracks[0].id;
    let bus = project.add_group_track("Bus").unwrap();
    let ret = project.add_return_track("Return").unwrap();
    for i in 0..count - 2 {
        let id = if i == 0 {
            lead
        } else if i % 2 == 0 {
            project.duplicate_track(lead).unwrap()
        } else {
            let id = project.add_track("Audio").unwrap();
            project.add_audio_clip(id, "Tone", wav, 0, 15360).unwrap();
            id
        };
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
    project
}

fn run(
    count: usize,
    block: usize,
    wet: bool,
    wav: &str,
    warm: usize,
    seconds: usize,
    passes: usize,
) {
    let mut project = fixture(count, wet, wav);
    let solo = std::env::args().nth(1).as_deref() == Some("--solo");
    project.tracks[0].solo = solo;
    let mut cache = AudioBufferCache::default();
    let (schedule, missing) = cache.build_schedule(&project);
    assert!(missing.is_empty());
    assert_eq!(schedule.clips.len(), (count - 2) / 2);
    let (mut engine, mut io) = AudioEngine::from_project_live(RATE, &project);
    io.cmd_tx
        .push(Command::SwapAudioClips(Box::new(schedule)))
        .unwrap();
    io.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut out = vec![0.0; block * 2];
    let blocks = |secs: usize| (secs * RATE as usize).div_ceil(block);
    for _ in 0..blocks(warm) {
        engine.render_interleaved_f32(&mut out, 2);
    }
    let mut before = io.telemetry.read_and_reset_peaks();
    assert!(before.playing && before.peak_left > 0.0);
    for pass in 1..=passes {
        let mut times = Vec::with_capacity(blocks(seconds));
        for i in 0..blocks(seconds) {
            if wet && i % 64 == 0 {
                io.cmd_tx
                    .push(Command::SetTrackPan {
                        track_id: project.tracks[0].id,
                        pan: if i % 128 == 0 { 0.25 } else { -0.25 },
                    })
                    .unwrap();
            }
            let start = Instant::now();
            engine.render_interleaved_f32(&mut out, 2);
            times.push(start.elapsed().as_nanos() as u64);
            assert!(out.iter().all(|x| x.is_finite()));
        }
        let after = io.telemetry.read_and_reset_peaks();
        assert_eq!(
            after.sample_position - before.sample_position,
            (times.len() * block) as u64
        );
        assert!(after.playing && after.peak_left > 0.0);
        times.sort_unstable();
        let p99 = times[(times.len() * 99).div_ceil(100) - 1];
        println!(
            "{count},{block},{wet},{solo},{pass},{seconds},{},{},{},{},{},{}",
            times.len(),
            times[times.len() / 2],
            p99,
            times.last().unwrap(),
            after.overruns - before.overruns,
            cache.resident_bytes()
        );
        before = after;
    }
}

fn main() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tone.wav");
    let samples: Vec<_> = (0..8 * RATE)
        .flat_map(|i| [(std::f32::consts::TAU * 220.0 * i as f32 / RATE as f32).sin() * 0.1; 2])
        .collect();
    write_recording_wav(&path, RATE, &samples).unwrap();
    let wav = path.to_str().unwrap();
    println!(
        "tracks,frames,wet,solo,pass,seconds,blocks,p50_ns,p99_ns,max_ns,overruns,cache_bytes"
    );
    let mode = std::env::args().nth(1);
    if mode.as_deref() == Some("--solo") {
        run(64, 64, true, wav, 1, 3, 3);
        return;
    }
    if mode.as_deref() == Some("--soak") {
        run(64, 256, true, wav, 30, 600, 1);
        return;
    }
    let (warm, seconds, passes) = match mode.as_deref() {
        Some("--full") => (30, 60, 3),
        None => (1, 3, 1),
        _ => panic!("expected --full, --solo or --soak"),
    };
    for count in [10, 50, 64] {
        for block in [128, 64, 256] {
            for wet in [false, true] {
                run(count, block, wet, wav, warm, seconds, passes);
            }
        }
    }
}
