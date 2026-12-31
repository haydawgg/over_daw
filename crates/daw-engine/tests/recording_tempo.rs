//! A song put on the beats of a take still plays the take as it was
//! recorded, live and in the exported file.

#![allow(clippy::unwrap_used)]
use std::path::Path;

use daw_core::{Command, OtherParts, PPQ, Performance, Project};
use daw_engine::{
    AudioBufferCache, AudioEngine, ExportConfig, ExportRange, WavFormat, export_project_to_wav,
};

const RATE: u32 = 48_000;
const SECS: usize = 14;

/// Loud noise: any slip in time, speed or level shows.
fn take(path: &Path, seed: u32) {
    let mut state = seed;
    let signal: Vec<f32> = (0..SECS * RATE as usize * 2)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state as f32 / u32::MAX as f32 - 0.5) * 0.4
        })
        .collect();
    daw_engine::audio_input::write_recording_wav(path, RATE, &signal).unwrap();
}

/// A take that was split and moved apart a little, one on another track that
/// starts later, and notes.
fn song(dir: &Path) -> Project {
    let mut p = Project::demo_4bar();
    p.tracks.clear();
    p.transport.loop_region.enabled = false;
    p.transport.bpm = 113.0;
    p.tempo_points.clear();
    p.master_volume = 1.0;
    let files = ["guitar.wav", "voice.wav"].map(|name| dir.join(name));
    take(&files[0], 0x1234_5678);
    take(&files[1], 0x8765_4321);
    let map = p.tempo_map();
    let guitar = p.add_track("Guitar").unwrap();
    let voice = p.add_track("Voice").unwrap();
    let split = map.seconds_to_tick(5.0);
    let end = map.seconds_to_tick(12.0);
    let file = files[0].to_string_lossy().into_owned();
    p.add_audio_clip(guitar, "Take", file.clone(), 0, split)
        .unwrap();
    let rest = p
        .add_audio_clip(guitar, "Take", file, split, end - split)
        .unwrap();
    p.audio_clip_mut(guitar, rest).unwrap().offset_secs = map.tick_to_seconds(split);
    let late = map.seconds_to_tick(3.3);
    p.add_audio_clip(voice, "Voice", files[1].to_string_lossy(), late, end - late)
        .unwrap();
    for track in &mut p.tracks {
        track.volume = 0.5;
        track.pan = 0.0;
    }
    p
}

fn follow(others: OtherParts) -> Performance {
    let mut t = 0.41;
    let beats = (0..20)
        .map(|i| {
            let at = t;
            t += 0.52 + 0.06 * f64::from(i).sin();
            at
        })
        .collect();
    Performance {
        beats,
        downbeat: 1,
        bar: None,
        slack: 0.0,
        exact: Vec::new(),
        others,
    }
}

fn exported(p: &Project, path: &Path, secs: f64) -> Vec<f32> {
    let config = ExportConfig {
        sample_rate: RATE,
        format: WavFormat::Float32,
        range: ExportRange::FullSong,
        tail_secs: 0.5,
        dither: false,
        normalize_target_lufs: None,
        normalize_peak_ceiling_db: None,
        container: None,
        auto_plugin_tail: false,
    };
    export_project_to_wav(p, path, config).unwrap();
    hound::WavReader::open(path)
        .unwrap()
        .samples::<f32>()
        .take((secs * f64::from(RATE)) as usize * 2)
        .map(Result::unwrap)
        .collect()
}

fn live(p: &Project, frames: usize) -> Vec<f32> {
    let (mut engine, mut channels) = AudioEngine::from_project_live(RATE, p);
    let (schedule, missing) = AudioBufferCache::default().build_schedule(p);
    assert!(missing.is_empty());
    channels
        .cmd_tx
        .push(Command::SwapAudioClips(Box::new(schedule)))
        .unwrap();
    engine.render_interleaved_f32(&mut [0.0; 256], 2);
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut out = vec![0.0; frames * 2];
    // An odd block, as some audio devices ask for.
    for block in out.chunks_mut(441 * 2) {
        engine.render_interleaved_f32(block, 2);
    }
    out
}

fn furthest(a: &[f32], b: &[f32]) -> f32 {
    a.iter()
        .zip(b)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0, f32::max)
}

#[test]
fn recordings_play_the_same_samples_on_the_new_grid() {
    let dir = tempfile::tempdir().unwrap();
    let before = song(dir.path());
    let plan = before.plan_tempo(&follow(OtherParts::OnBars), 0.0).unwrap();
    assert!(plan.points.len() > 5 && plan.shift_secs > 0.1);
    let mut after = before.clone();
    after.apply_tempo_plan(&plan).unwrap();
    let old = exported(&before, &dir.path().join("before.wav"), 11.5);
    let new = exported(
        &after,
        &dir.path().join("after.wav"),
        11.5 + plan.shift_secs,
    );
    let shift = (plan.shift_secs * f64::from(RATE)).round() as usize * 2;
    assert!(new[..shift - 2 * 100].iter().all(|s| s.abs() < 1e-6));
    let count = (11 * RATE as usize) * 2;
    assert!(old[..count].iter().any(|s| s.abs() > 0.1));
    // Each edge has its usual 2 ms fade, which can start a few samples off
    // because clips begin on ticks. Between edges nothing may change at all.
    let edges = [0.0, 3.3, 5.0];
    for (i, (a, b)) in old[..count].iter().zip(&new[shift..]).enumerate() {
        let secs = (i / 2) as f64 / f64::from(RATE);
        let near = edges.iter().any(|edge| (secs - edge).abs() < 0.004);
        let limit = if near { 0.05 } else { 1e-7 };
        assert!((a - b).abs() < limit, "changed at {secs} s: {a} {b}");
    }
}

#[test]
fn a_reopened_song_exports_what_plays() {
    let dir = tempfile::tempdir().unwrap();
    let mut p = song(dir.path());
    let keys = p.add_track("Keys").unwrap();
    let clip = p
        .add_clip(keys, "Notes", 0, u64::from(PPQ) * 4 * 5)
        .unwrap();
    for i in 0..20_u8 {
        let at = u64::from(i) * u64::from(PPQ);
        p.add_note(keys, clip, 60 + i % 5, 100, at, 480).unwrap();
    }
    for others in [OtherParts::OnBars, OtherParts::WithRecording] {
        let mut p = p.clone();
        let plan = p.plan_tempo(&follow(others), 0.0).unwrap();
        p.apply_tempo_plan(&plan).unwrap();
        let file = dir.path().join("song.overdaw.json");
        p.save_to_file(&file).unwrap();
        let reopened = Project::load_from_file(&file).unwrap();
        assert_eq!(reopened.tempo_points, p.tempo_points);
        let first = exported(&p, &dir.path().join(format!("{others:?} a.wav")), 12.0);
        let again = exported(
            &reopened,
            &dir.path().join(format!("{others:?} b.wav")),
            12.0,
        );
        assert_eq!(first, again);
        let played = live(&reopened, 11 * RATE as usize);
        let off = furthest(&first, &played);
        assert!(off < 1e-3, "live and exported differ by {off}");
    }
}
