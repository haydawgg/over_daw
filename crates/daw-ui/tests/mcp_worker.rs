//! Exercise the real executable and its worker entry point without opening a window.
use serde_json::{Value, json};
use std::{fs, process::Command};

#[test]
fn mcp_bounce_worker_renders_mix_and_stems_without_overwriting() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.json");
    let output = dir.path().join("result.json");
    let wav = dir.path().join("mix.wav");
    let project = daw_core::Project::demo_4bar();
    let args = json!({"project":project, "origin":null, "args":{"output_path":wav,"range":"loop"}});
    fs::write(&input, serde_json::to_vec(&args).unwrap()).unwrap();
    let run = || {
        let workspace = tempfile::tempdir_in(dir.path()).unwrap();
        let status = Command::new(env!("CARGO_BIN_EXE_daw-ui"))
            .arg("--mcp-bounce")
            .arg(&input)
            .arg(&output)
            .arg(workspace.path())
            .status()
            .unwrap();
        assert!(status.success());
        serde_json::from_slice::<Result<Value, String>>(&fs::read(&output).unwrap()).unwrap()
    };
    let result = run().unwrap();
    assert!(result["mix"]["peak_amplitude"].as_f64().unwrap() > 0.05);
    assert!(!result["tracks"].as_array().unwrap().is_empty());
    assert_eq!(result["stem_failures"], json!([]));
    assert_eq!(&fs::read(&wav).unwrap()[..4], b"RIFF");
    fs::write(&wav, b"keep").unwrap();
    assert!(run().is_err());
    assert_eq!(fs::read(wav).unwrap(), b"keep");
}

#[test]
fn native_worker_requires_explicit_partial_consent_for_one_missing_take() {
    let dir = tempfile::tempdir().unwrap();
    let mut project = daw_core::Project::demo_4bar();
    project.tracks.clear();
    let track = project.add_track("Lead vocals").unwrap();
    let real = dir.path().join("first.wav");
    let missing = dir.path().join("second.wav");
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 48000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut audio = hound::WavWriter::create(&real, spec).unwrap();
    for i in 0..24000 {
        let sample = ((i as f32 * 440.0 * std::f32::consts::TAU / 48000.).sin() * 12000.) as i16;
        audio.write_sample(sample).unwrap();
        audio.write_sample(sample).unwrap();
    }
    audio.finalize().unwrap();
    project
        .add_audio_clip(track, "Verse 1", real.to_string_lossy(), 0, 960)
        .unwrap();
    project
        .add_audio_clip(track, "Verse 2", missing.to_string_lossy(), 960, 960)
        .unwrap();
    let wav = dir.path().join("output.wav");
    let input = dir.path().join("input.json");
    let result = dir.path().join("result.json");
    let run = |partial: bool| {
        let workspace = tempfile::tempdir_in(dir.path()).unwrap();
        let mut args =
            json!({"output_path":wav,"tail_secs":0,"range":"song","analyze_tracks":true});
        if partial {
            args["allow_missing_media"] = json!(true);
        }
        fs::write(
            &input,
            serde_json::to_vec(&json!({"project":project,"origin":null,"args":args})).unwrap(),
        )
        .unwrap();
        let status = Command::new(env!("CARGO_BIN_EXE_daw-ui"))
            .arg("--mcp-bounce")
            .args([input.as_path(), result.as_path(), workspace.path()])
            .status()
            .unwrap();
        assert!(status.success());
        serde_json::from_slice::<Result<Value, String>>(&fs::read(&result).unwrap()).unwrap()
    };
    let error = run(false).unwrap_err();
    assert!(error.contains("Verse 2") && error.contains("second.wav"));
    assert!(!wav.exists());
    let report = run(true).unwrap();
    assert_eq!(report["partial"], true);
    assert_eq!(report["omissions"][0]["clips"][0]["name"], "Verse 2");
    assert_eq!(report["stem_coverage"]["measured"], 0);
    assert_eq!(report["stem_coverage"]["failed"], 1);
    let out = daw_engine::decode_audio_file(&wav).unwrap();
    let split = project.tempo_map().tick_to_sample(960, 48000) as usize;
    assert!(out.left_slice()[1000..4000].iter().any(|s| s.abs() > 0.01));
    assert!(
        out.left_slice()[split + 1000..split + 4000]
            .iter()
            .all(|s| s.abs() < 1e-5)
    );
    fs::write(&wav, b"keep").unwrap();
    assert!(run(true).is_err());
    assert_eq!(fs::read(wav).unwrap(), b"keep");
}

#[test]
fn comparison_worker_captures_the_verified_stereo_frames_and_refuses_missing_audio() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("stereo.wav");
    let mut source = hound::WavWriter::create(
        &real,
        hound::WavSpec {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .unwrap();
    for i in 0..24_000 {
        source.write_sample(((i % 31) * 70) as i16).unwrap();
        source.write_sample(-(((i % 23) * 83) as i16)).unwrap();
    }
    source.finalize().unwrap();
    let mut song = daw_core::Project::default();
    let track = song.add_track("Stereo take").unwrap();
    song.add_audio_clip(track, "Stereo take", real.to_string_lossy(), 0, 960)
        .unwrap();
    let run = |output: &std::path::Path| {
        let input = dir.path().join("job.json");
        let result = dir.path().join("result.json");
        let job = json!({"project":song,"origin":null,
            "args":{"output_path":output,"capture_frames":[1023,1249]}});
        fs::write(&input, serde_json::to_vec(&job).unwrap()).unwrap();
        let workspace = tempfile::tempdir_in(dir.path()).unwrap();
        assert!(
            Command::new(env!("CARGO_BIN_EXE_daw-ui"))
                .arg("--mcp-compare")
                .args([input.as_path(), result.as_path(), workspace.path()])
                .status()
                .unwrap()
                .success()
        );
        serde_json::from_slice::<Result<Value, String>>(&fs::read(&result).unwrap()).unwrap()
    };
    let path = dir.path().join("guard.wav");
    let report = run(&path).unwrap();
    assert_eq!(report["captured"], true);
    assert_eq!(report["partial"], false);
    assert_eq!(report["latency_capped"], false);
    let mut guard = hound::WavReader::open(&path).unwrap();
    assert_eq!(report["frames"], guard.duration());
    guard.seek(1023).unwrap();
    let expected = guard
        .samples::<i16>()
        .take((1249 - 1023) * 2)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert!(
        expected
            .as_chunks::<2>()
            .0
            .iter()
            .any(|[l, r]| *l > 0 && *r < 0)
    );
    let mut clip = hound::WavReader::open(path.with_extension("preview.wav")).unwrap();
    assert_eq!(
        (
            clip.spec().channels,
            clip.spec().sample_rate,
            clip.duration()
        ),
        (2, 48_000, 1249 - 1023)
    );
    assert_eq!(clip.spec().sample_format, hound::SampleFormat::Float);
    assert!(
        clip.samples::<f32>()
            .map(|v| daw_engine::export::quantize_pcm16(v.unwrap(), 1.0, None))
            .eq(expected)
    );

    fs::rename(&real, dir.path().join("absent.wav")).unwrap();
    let bad = dir.path().join("unverified.wav");
    assert!(run(&bad).unwrap_err().contains("stereo.wav"));
    assert!(!bad.exists() && !bad.with_extension("preview.wav").exists());
}
