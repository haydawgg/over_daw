//! Confirm audible warp timing, not just clip/anchor positions.
#![allow(clippy::unwrap_used)]

use std::path::Path;

use daw_core::{Command, PPQ, Project, StretchMode, TempoPoint, WarpMarker};
use daw_engine::{
    AudioBufferCache, AudioEngine, ExportConfig, ExportRange, WavFormat,
    audio_input::write_recording_wav, export_project_to_wav,
};

const RATE: u32 = 48_000;

fn write_clicks(path: &Path, frames: usize, onsets: &[usize], channel: usize, hz: f32) {
    let mut samples = vec![0.0; frames * 2];
    for &onset in onsets {
        for (i, frame) in samples[onset * 2..]
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .take(4_800)
            .enumerate()
        {
            let t = i as f32 / RATE as f32;
            frame[channel] = 0.55 * (-t * 70.0).exp() * (std::f32::consts::TAU * hz * t).cos();
        }
    }
    write_recording_wav(path, RATE, &samples).unwrap();
}

#[test]
fn warped_phrase_and_grid_clicks_agree_across_an_interior_tempo_change() {
    let dir = tempfile::tempdir().unwrap();
    let phrase_path = dir.path().join("phrase.wav");
    let grid_path = dir.path().join("grid.wav");
    let beat = u64::from(PPQ);
    let mut p = Project::default();
    p.tracks.clear();
    p.transport.loop_region.enabled = false;
    p.transport.bpm = 120.0;
    let part = p.add_track("Warped phrase").unwrap();
    let grid = p.add_track("Grid reference").unwrap();
    let phrase = p
        .add_audio_clip(
            part,
            "Four accents",
            phrase_path.to_string_lossy(),
            0,
            4 * beat,
        )
        .unwrap();
    let orig = p.tempo_map();
    let clip = p.audio_clip_mut(part, phrase).unwrap();
    clip.set_follow_tempo(true, &orig);
    clip.stretch_mode = StretchMode::Repitch;
    // This neutral pin must not change where the other beats sound.
    clip.warp_markers = vec![WarpMarker {
        source_secs: 1.0,
        offset_ticks: 2 * beat,
    }];
    p.tempo_points.push(TempoPoint {
        tick: beat,
        bpm: 60.0,
    });
    p.add_audio_clip(grid, "Grid", grid_path.to_string_lossy(), 0, 4 * beat)
        .unwrap();
    let map = p.tempo_map();
    let at = |i| map.tick_to_sample(beat * i, RATE) as usize;
    write_clicks(&grid_path, at(4), &[0, at(1), at(2), at(3)], 0, 1_450.0);
    write_clicks(&phrase_path, 96_000, &[0, 24_000, 48_000, 72_000], 1, 430.0);

    let (schedule, missing) = AudioBufferCache::default().build_schedule(&p);
    assert!(missing.is_empty(), "{missing:?}");
    let (mut engine, mut io) = AudioEngine::from_project_with_audio(RATE, &p, schedule);
    io.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut live = vec![0.0; 2 * at(4)];
    for block in live.chunks_mut(256 * 2) {
        engine.render_interleaved_f32(block, 2);
    }

    let wav = dir.path().join("mix.wav");
    let config = ExportConfig {
        sample_rate: RATE,
        format: WavFormat::Float32,
        range: ExportRange::FullSong,
        tail_secs: 0.0,
        dither: false,
        normalize_target_lufs: None,
        normalize_peak_ceiling_db: None,
        container: None,
        auto_plugin_tail: false,
    };
    export_project_to_wav(&p, &wav, config).unwrap();
    let exported: Vec<f32> = hound::WavReader::open(&wav)
        .unwrap()
        .samples::<f32>()
        .map(Result::unwrap)
        .collect();
    if let Some(path) = std::env::var_os("OVERDAW_WARP_TIMING_WAV") {
        std::fs::copy(&wav, path).unwrap();
    }
    assert_eq!(exported.len(), live.len());
    assert!(
        exported
            .iter()
            .zip(&live)
            .all(|(a, b)| (a - b).abs() < 1e-6),
        "export and live callback should agree"
    );
    for (name, out) in [("live", live), ("WAV", exported)] {
        for i in 1..4 {
            let frame = at(i);
            let find_onset = |channel: usize| {
                (frame - 1_200..frame + 15_000)
                    .find(|&f| out[f * 2 + channel].abs() > 0.1)
                    .expect("missing accent")
            };
            assert_eq!(find_onset(0), frame, "{name} reference beat {i}");
            let played = find_onset(1);
            assert!(
                played.abs_diff(frame) <= 2,
                "{name} beat {i}: grid {frame}, warped {played}"
            );
        }
    }
}
