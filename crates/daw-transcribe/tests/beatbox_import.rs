#![allow(clippy::unwrap_used)]

use daw_transcribe::*;

const RATE: usize = 44100;

fn lesson(sparse: bool) -> AudioBuffer {
    let mut data = vec![0.0; 15 * RATE];
    let mut pulse = |at: f32, hz: f32| {
        for i in 0..RATE / 5 {
            let t = i as f32 / RATE as f32;
            data[(at * RATE as f32) as usize + i] = (t * hz * std::f32::consts::TAU).sin()
                * (-25.0 * t).exp()
                * (400.0 * t).min(1.0)
                * 0.6;
        }
    };
    for (group, hz) in [100., 1500., 8000.].into_iter().enumerate() {
        for i in 0..4 {
            pulse(0.5 + 3.0 * group as f32 + 0.45 * i as f32, hz);
        }
    }
    pulse(10., 100.);
    pulse(if sparse { 11.5 } else { 10.5 }, 1500.);
    pulse(11.8, 8000.);
    AudioBuffer::new(RATE as u32, vec![data])
}

fn settings() -> TranscriptionConfig {
    TranscriptionConfig {
        onset_threshold: 0.35,
        frame_threshold: 0.25,
        min_note_secs: 0.08,
    }
}

#[test]
fn first_hit_before_a_rest_is_part_of_the_performance() {
    let audio = lesson(true);
    let (voice, start) = beatbox::learn(&audio, &settings()).unwrap();
    let all = beatbox::transcribe(&audio, &voice, &settings());
    assert_eq!(all.len(), 15);
    assert!((all[12].start_secs - 10.).abs() < 0.03);
    assert!((start - 10.).abs() < 0.03, "cut begins at {start} seconds");
}

#[test]
fn one_hit_is_a_valid_performance_after_training() {
    let mut audio = lesson(true);
    audio.channels[0].truncate(11 * RATE);
    let (_, start) = beatbox::learn(&audio, &settings()).unwrap();
    assert!((start - 10.).abs() < 0.03);
}

#[test]
fn reported_length_matches_the_post_lesson_audio() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lesson.wav");
    let audio = lesson(false);
    let samples: Vec<_> = audio.channels[0].iter().flat_map(|&s| [s, s]).collect();
    daw_engine::write_recording_wav(&path, audio.sample_rate, &samples).unwrap();
    let mut config = PipelineConfig {
        source: AudioSource::File(path),
        enabled_stems: vec![StemKind::Drums],
        backend: SeparatorBackend::LocalOnnx,
        transcription: settings(),
        audio_staging_dir: Some(dir.path().to_owned()),
        mode: TranscriptionMode::Beatbox(None),
        prune_out_of_key_bleed: false,
    };
    let run = |config: &PipelineConfig| {
        worker::run_pipeline(
            config,
            &stems::HeuristicSeparator,
            &transcribe::SpectralMelodicTranscriber,
            &std::sync::atomic::AtomicBool::new(false),
            &std::sync::mpsc::channel().0,
        )
        .unwrap()
    };
    let result = run(&config);
    let wav = hound::WavReader::open(result.stems[0].audio_stem_path.as_ref().unwrap()).unwrap();
    let actual = wav.duration() as f64 / wav.spec().sample_rate as f64;
    assert!(
        (actual - result.duration_secs).abs() < 0.01,
        "staged {actual}s, reported {}s",
        result.duration_secs
    );

    let (voice, _) = beatbox::learn(&audio, &settings()).unwrap();
    config.mode = TranscriptionMode::Beatbox(Some(voice));
    config.audio_staging_dir = None;
    let known = run(&config);
    assert!((known.duration_secs - audio.duration_secs()).abs() < 0.01);
}
