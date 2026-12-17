//! Opt-in loopback measurement. Use a dedicated line loop or the private
//! PipeWire test server. No input monitoring, raw samples stay in memory.

#![allow(clippy::unwrap_used)]
use daw_core::{Command, Project};
use daw_engine::{
    AudioHost, AudioInput, AudioOutputOptions, InputChannelMap, recording_to_decoded,
};
use std::{
    sync::atomic::Ordering,
    thread::sleep,
    time::{Duration, Instant},
};

fn main() {
    let mut args = std::env::args().skip(1);
    assert_eq!(
        args.next().as_deref(),
        Some("--loopback"),
        "Connect a dedicated output-to-input loop before using --loopback RATE FRAMES"
    );
    let rate: u32 = args.next().unwrap().parse().unwrap();
    let frames: u32 = args.next().unwrap().parse().unwrap();
    assert!(matches!(rate, 44100 | 48000) && matches!(frames, 64 | 128 | 256));
    let mode = args.next();
    let loaded = match mode.as_deref() {
        Some("--calibrate") => false,
        Some("--loaded") => true,
        None => false,
        _ => panic!("expected --calibrate, --loaded or no additional arguments"),
    };
    let mut project = Project::demo_4bar();
    if loaded {
        // Render the synth and filter workload. Only the post-master
        // preview clicks reach the dedicated loopback input.
        project.master_volume = 0.0;
        project.tracks[0].filter.enabled = true;
        let lead = project.tracks[0].id;
        while project.tracks.len() < 50 {
            project.duplicate_track(lead).unwrap();
        }
    }
    let mut input = AudioInput::start(None, None, InputChannelMap::default()).unwrap();
    let (host, mut ch) = AudioHost::start_with_options(
        None,
        None,
        AudioOutputOptions {
            sample_rate: Some(rate),
            buffer_size: Some(frames),
        },
        &project,
    )
    .unwrap();
    if mode.as_deref() == Some("--calibrate") {
        sleep(Duration::from_millis(500));
        input.discard();
        let mut m = daw_engine::calibration::Measurement::default();
        ch.cmd_tx
            .push(Command::PreviewAudio(Some(
                daw_engine::calibration::signal(host.sample_rate),
            )))
            .unwrap();
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(2200) {
            sleep(Duration::from_millis(16));
            m.drain(&mut input);
        }
        assert_eq!(input.dropped_frames(), 0);
        let ms = m
            .offset_ms(
                input.sample_rate,
                ch.telemetry.preview_started_ns.load(Ordering::Acquire),
            )
            .unwrap();
        println!("{rate}/{frames} estimated recording offset {ms:.2} ms");
        return;
    }
    if loaded {
        ch.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    }
    let mut clicks = vec![0.0; host.sample_rate as usize * 2 * 5];
    for i in 0..100 {
        let start = i * host.sample_rate as usize / 20 * 2;
        clicks[start..start + 32].fill(0.1);
    }
    let buffer = recording_to_decoded(host.sample_rate, &clicks);
    sleep(Duration::from_millis(500));
    let before = ch.telemetry.read_and_reset_peaks();
    assert_eq!(before.playing, loaded);
    input.discard();
    ch.cmd_tx.push(Command::PreviewAudio(Some(buffer))).unwrap();
    let mut captured = Vec::new();
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(5600) {
        sleep(Duration::from_millis(20));
        input.drain_into(&mut captured);
    }
    let after = ch.telemetry.read_and_reset_peaks();
    let mut hits = Vec::new();
    for (frame, pair) in captured.as_chunks::<2>().0.iter().enumerate() {
        if pair[0].abs() > 0.005
            && hits
                .last()
                .is_none_or(|last| frame - last > input.sample_rate as usize / 40)
        {
            hits.push(frame);
        }
    }
    println!(
        "loaded={loaded} requested={rate}/{frames} output={}/{} input={} hits={} overruns={} xruns={} output_errors={} input_errors={} dropped={}",
        host.sample_rate,
        after.block_frames,
        input.sample_rate,
        hits.len(),
        after.overruns - before.overruns,
        host.xruns.load(Ordering::Relaxed),
        host.error_count.load(Ordering::Relaxed),
        input.error_count(),
        input.dropped_frames()
    );
    assert_eq!(hits.len(), 100, "expected 100 distinct clicks");
    // First arrival includes queueing and capture already in flight. Relative
    // timing cancels this unknown fixed offset, not the independent clock drift.
    let error =
        |i: usize| (hits[i] - hits[0]) as i64 - (i as i64 * i64::from(input.sample_rate) / 20);
    let mut residuals: Vec<_> = (0..100).map(|i| error(i).abs()).collect();
    residuals.sort_unstable();
    println!(
        "input frames: first={} absolute residual median={} p95={} max={} signed drift={}",
        hits[0],
        (residuals[49] + residuals[50]) as f64 / 2.0,
        residuals[94],
        residuals[99],
        error(99)
    );
}
