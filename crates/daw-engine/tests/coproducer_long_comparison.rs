//! The protected comparison worker must use the same capture budget as the
//! desktop audition request, without weakening its exact verification WAV.
use daw_core::{ClapPluginConfig, Project};
use daw_engine::export::{
    ExportConfig, ExportError, ExportOptions, ExportRange, WavFormat, export_comparison,
    export_project_to_wav_with_options, quantize_pcm16,
};
use std::path::Path;

fn project(dir: &Path) -> Project {
    let mut p = Project::demo_4bar();
    p.tracks.clear();
    p.transport.bpm = 60.0;
    p.tempo_points.clear();
    p.master_volume = 0.7;
    let audio = p.add_track("Printed grain").expect("track");
    let wav = dir.join("grain.wav");
    let samples: Vec<f32> = (0..48_000)
        .flat_map(|i| {
            let t = i as f32 / 48_000.0;
            let a = 0.2 * (t * 172.0 * std::f32::consts::TAU).sin() * (1.0 - t);
            [a, a * 0.8]
        })
        .collect();
    daw_engine::audio_input::write_recording_wav(&wav, 48_000, &samples).expect("source");
    for at in [0, 9_600, 19_200, 31_680] {
        p.add_audio_clip(audio, "Grain", wav.to_string_lossy(), at, 960)
            .expect("audio clip");
    }
    p.track_mut(audio)
        .expect("audio track")
        .clap_effects
        .push(ClapPluginConfig {
            bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.into(),
            plugin_id: "org.overdaw.reverb".into(),
            ..Default::default()
        });
    let midi = p.add_track("Reed").expect("track");
    let clip = p.add_clip(midi, "Reed", 0, 32_640).expect("clip");
    for (tick, key) in [(0, 57), (9_600, 62), (19_200, 60), (31_680, 64)] {
        p.add_note_with_channel(midi, clip, key, 80, tick, 720, None)
            .expect("note");
    }
    p
}

fn samples(path: &Path) -> Vec<i16> {
    hound::WavReader::open(path)
        .expect("verification WAV")
        .samples::<i16>()
        .collect::<Result<Vec<_>, _>>()
        .expect("PCM16")
}

#[test]
fn protected_comparison_longer_than_thirty_seconds_matches_full_wav() {
    let dir = tempfile::tempdir().expect("isolated render dir");
    let p = project(dir.path());
    let guard = dir.path().join("guard.wav");
    let [start, end] = [48_000, 33 * 48_000];
    let (summary, excerpt) = export_comparison(&p, &guard, None, [start, end])
        .expect("32-second protected excerpt is within the desktop budget");
    assert!(summary.omissions.is_empty());
    assert!(!summary.latency_capped);
    assert_eq!(excerpt.len() as u64, (end - start) * 2);
    let expected = dir.path().join("independent.wav");
    export_project_to_wav_with_options(
        &p,
        &expected,
        ExportConfig {
            sample_rate: 48_000,
            format: WavFormat::Pcm16,
            range: ExportRange::FullSong,
            tail_secs: 0.5,
            dither: false,
            ..Default::default()
        },
        ExportOptions::default(),
    )
    .expect("independent full render");
    let actual = samples(&guard);
    assert_eq!(actual, samples(&expected));
    assert!(actual.iter().any(|v| *v != 0));
    assert!(
        excerpt
            .iter()
            .zip(&actual[start as usize * 2..end as usize * 2])
            .all(|(s, pcm)| quantize_pcm16(*s, 1.0, None) == *pcm),
        "captured float channels must quantize to the same full-song WAV"
    );
    let invalid = dir.path().join("too-long.wav");
    assert!(matches!(
        export_comparison(&p, &invalid, None, [0, 120 * 48_000 + 1]),
        Err(ExportError::RangeTooLarge)
    ));
    assert!(!invalid.exists());
    let mut missing = p.clone();
    missing.tracks[0].audio_clips[0].file_path =
        dir.path().join("missing.wav").display().to_string();
    let rejected = dir.path().join("missing-output.wav");
    assert!(matches!(
        export_comparison(&missing, &rejected, None, [start, end]),
        Err(ExportError::MissingMedia(_))
    ));
    assert!(!rejected.exists());
}
