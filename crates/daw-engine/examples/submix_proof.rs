//! Generate the small submix acceptance fixture with the actual WAV exporter
//! and compare callback work at 48 kHz. No audio device is opened.
//! cargo run --release -p daw-engine --example submix_proof -- <empty-output-dir>

#![allow(clippy::unwrap_used)]
use std::{path::Path, time::Instant};

use daw_core::{Command, Project};
use daw_engine::{
    AudioEngine,
    export::{ExportConfig, WavFormat, export_project_to_wav},
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args_os()
        .nth(1)
        .ok_or("pass an output directory")?;
    let path = Path::new(&path);
    std::fs::create_dir_all(path)?;

    let mut project = Project::demo_4bar();
    let lead = project.tracks[0].id;
    let double = project.duplicate_track(lead).unwrap();
    for (id, pan, volume) in [(lead, -0.35, 0.38), (double, 0.42, 0.24)] {
        let track = project.track_mut(id).unwrap();
        track.pan = pan;
        track.volume = volume;
    }
    let mut grouped = project.clone();
    let bus = grouped.add_submix("Music", &[lead, double]).unwrap();
    let mut lower = grouped.clone();
    lower.track_mut(bus).unwrap().volume = 0.5;
    let config = ExportConfig {
        format: WavFormat::Float32,
        tail_secs: 0.,
        dither: false,
        ..ExportConfig::default()
    };
    let mut results = Vec::new();
    for (name, session) in [
        ("individual", &project),
        ("unity", &grouped),
        ("half", &lower),
    ] {
        let wav = path.join(format!("{name}.wav"));
        export_project_to_wav(session, &wav, config)?;
        let signal: Vec<f32> = hound::WavReader::open(wav)?
            .samples::<f32>()
            .collect::<Result<_, _>>()?;
        let peak = signal.iter().fold(0.0_f32, |m, &s| m.max(s.abs()));
        let rms = (signal.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / signal.len() as f64)
            .sqrt();
        println!(
            "{name}: {} stereo frames, peak={peak:.9}, RMS={rms:.9}",
            signal.len() / 2
        );
        results.push(signal);
    }
    let baseline = &results[0];
    let residual = |signal: &[f32], scale: f32| {
        assert_eq!(signal.len(), baseline.len());
        baseline
            .iter()
            .zip(signal)
            .fold(0.0_f32, |m, (a, b)| m.max((a * scale - b).abs()))
    };
    let unity_error = residual(&results[1], 1.0);
    let half_error = residual(&results[2], 0.5);
    assert!(unity_error < 2e-6, "{unity_error:e}");
    assert!(half_error < 2e-6, "{half_error:e}");
    println!("float sample nulls: unity={unity_error:e}, half={half_error:e}");

    // A synthetic 24-channel session; both topologies render the same notes.
    let mut session = project;
    while session.tracks.len() < 24 {
        let id = session.duplicate_track(lead).unwrap();
        session.track_mut(id).unwrap().volume = 0.025;
    }
    let sources: Vec<_> = session.tracks.iter().take(8).map(|t| t.id).collect();
    let mut submix = session.clone();
    submix.add_submix("Music", &sources).unwrap();
    println!("buffer,configuration,pass,median_ms,p99_ms,max_ms,blocks_over_budget");
    for frames in [64, 128, 256] {
        for (pass, (name, p)) in [
            ("individual", &session),
            ("unity", &submix),
            ("unity", &submix),
            ("individual", &session),
        ]
        .into_iter()
        .enumerate()
        {
            measure(p, name, pass, frames);
        }
    }
    Ok(())
}

fn measure(project: &Project, name: &str, pass: usize, frames: usize) {
    const BLOCKS: usize = 2500;
    let (mut engine, mut channels) = AudioEngine::from_project_live(48_000, project);
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut output = vec![0.; frames * 2];
    let mut ns = Vec::with_capacity(BLOCKS);
    for _ in 0..192 {
        engine.render_interleaved_f32(&mut output, 2);
    }
    for _ in 0..BLOCKS {
        let start = Instant::now();
        engine.render_interleaved_f32(std::hint::black_box(&mut output), 2);
        ns.push(start.elapsed().as_nanos());
    }
    ns.sort_unstable();
    let over = ns
        .iter()
        .filter(|&&n| n > (frames as u128 * 1_000_000_000) / 48_000)
        .count();
    println!(
        "{frames},{name},{pass},{:.5},{:.5},{:.5},{over}",
        ns[BLOCKS / 2] as f64 / 1e6,
        ns[BLOCKS * 99 / 100] as f64 / 1e6,
        ns[BLOCKS - 1] as f64 / 1e6
    );
}
