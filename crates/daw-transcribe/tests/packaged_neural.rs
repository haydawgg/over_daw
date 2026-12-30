//! Checks the neural engine inside an installed or unpacked OverDAW package.
//! `scripts/smoke-neural.py` copies this test beside the packaged app and
//! runs it there, so it finds the runtime and models the way the app does.
#![cfg(feature = "neural")]
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

fn manifest() -> BTreeMap<String, String> {
    // One "key": "value" pair per line; enough to read files and hashes.
    let text = include_str!("../../../packaging/neural/manifest.json");
    let mut file = String::new();
    let mut hashes = BTreeMap::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split('"').collect();
        match parts.get(1) {
            Some(&"file") => file = parts[3].to_owned(),
            Some(&"sha256") if !file.is_empty() => {
                hashes.insert(std::mem::take(&mut file), parts[3].to_owned());
            }
            _ => {}
        }
    }
    hashes
}

#[test]
fn installers_ship_the_model_versions_the_app_accepts() {
    use daw_transcribe::{expression_model, transcribe as t};
    let expected = BTreeMap::from(
        [
            (t::BASIC_PITCH_MODEL_FILE, t::BASIC_PITCH_MODEL_SHA256),
            (t::OAF_DRUMS_MODEL_FILE, t::OAF_DRUMS_MODEL_SHA256),
            expression_model(),
        ]
        .map(|(file, hash)| (file.to_owned(), hash.to_owned())),
    );
    assert_eq!(manifest(), expected);
}

#[cfg(feature = "bundled-neural")]
#[test]
#[ignore = "runs inside a package; see scripts/smoke-neural.py"]
fn packaged_engine_transcribes_notes_drums_and_pitch() {
    use daw_transcribe::{
        AudioSource, PipelineConfig, PipelineProgress, SeparatorBackend, StemKind,
        TranscriptionConfig, TranscriptionMode, neural::bundled_model, stems::file_sha256,
        worker::Quality, worker::spawn_pipeline_with_quality,
    };
    for (file, hash) in manifest() {
        let path = bundled_model(&file).unwrap_or_else(|| panic!("{file} is not in the package"));
        assert_eq!(file_sha256(&path).unwrap(), hash, "{file}");
    }

    const SR: u32 = 44_100;
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, seconds: f32, sample: &dyn Fn(f32) -> f32| {
        let path = dir.path().join(name);
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: SR,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut wav = hound::WavWriter::create(&path, spec).unwrap();
        for i in 0..(seconds * SR as f32) as usize {
            wav.write_sample((sample(i as f32 / SR as f32) * 20_000.) as i16)
                .unwrap();
        }
        wav.finalize().unwrap();
        path
    };
    let pitches = [60_u8, 64, 67, 72];
    let tune = |t: f32| {
        let (note, t) = ((t / 0.6) as usize, t % 0.6);
        let hz = 440. * 2_f32.powf((f32::from(pitches[note.min(3)]) - 69.) / 12.);
        let tone = |h: f32| (std::f32::consts::TAU * hz * h * t).sin() / h;
        (tone(1.) + tone(2.) + tone(3.))
            * 0.5
            * (t / 0.01).min(1.)
            * ((0.5 - t) / 0.05).clamp(0., 1.)
    };
    let kicks = |t: f32| {
        let t = t % 0.5;
        (std::f32::consts::TAU * (50. * t - 3. * (-t * 30.).exp())).sin() * (-t * 12.).exp()
    };
    let melody = write("melody.wav", 2.4, &tune);
    let drums = write("drums.wav", 3., &kicks);

    for (path, mode, quality, engine) in [
        (
            melody.clone(),
            TranscriptionMode::SingleInstrument(StemKind::Piano),
            Quality::Standard,
            "Basic Pitch",
        ),
        // Cross-check adds CREPE's pitch tracking.
        (
            melody,
            TranscriptionMode::Melody,
            Quality::CrossCheck,
            "Basic Pitch",
        ),
        (drums, TranscriptionMode::Drums, Quality::Standard, "OaF"),
    ] {
        let kind = mode.direct_kind().unwrap();
        let (rx, _cancel) = spawn_pipeline_with_quality(
            PipelineConfig {
                source: AudioSource::File(path),
                mode,
                enabled_stems: vec![kind],
                backend: SeparatorBackend::LocalOnnx,
                transcription: TranscriptionConfig::import_defaults(kind),
                audio_staging_dir: None,
                prune_out_of_key_bleed: false,
            },
            quality,
        )
        .unwrap();
        let result = loop {
            match rx.recv().unwrap() {
                PipelineProgress::Ready(result) => break result,
                PipelineProgress::Error(err) => panic!("{err}"),
                PipelineProgress::Cancelled => panic!("cancelled"),
                _ => {}
            }
        };
        println!("{} {:?}", result.transcriber_label, result.warnings);
        assert!(result.transcriber_label.contains(engine));
        assert!(
            !result.transcriber_label.contains("unavailable")
                && !result.warnings.iter().any(|w| w.contains("unavailable")),
            "{:?}",
            result.warnings
        );
        let notes = &result.stems[0].notes;
        if engine == "OaF" {
            assert!(notes.len() >= 5, "{notes:?}");
        } else {
            for pitch in pitches {
                assert!(notes.iter().any(|n| n.pitch == pitch), "{pitch}: {notes:?}");
            }
        }
    }
}
