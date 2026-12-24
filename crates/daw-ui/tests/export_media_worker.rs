//! Check strict/partial exports through the shipped render worker entrypoint.
use daw_core::{BUILTIN_CLAP_BUNDLE, ClapPluginConfig, Project};
use daw_engine::sample_refs::{SampleRef, pack_sampler_ref_state};
use daw_engine::{ExportConfig, ExportSummary};
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};
fn run(dir: &Path, job: Value) -> Value {
    let input = dir.join("input.json");
    let output = dir.join("result.json");
    fs::write(&input, serde_json::to_vec(&job).unwrap()).unwrap();
    assert!(
        Command::new(env!("CARGO_BIN_EXE_daw-ui"))
            .arg("--render-wav")
            .arg(&input)
            .arg(&output)
            .status()
            .unwrap()
            .success()
    );
    serde_json::from_slice(&fs::read(output).unwrap()).unwrap()
}

#[test]
fn export_media_worker_stems_report_omissions_without_publishing_on_strict_failure() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let missing = root.join("missing-take.wav");
    let sample = root.join("missing-sample.wav");
    let mut project = Project::demo_4bar();
    project.tracks.clear();
    let a = project.add_track("One").unwrap();
    let b = project.add_track("Two").unwrap();
    project
        .add_audio_clip(a, "Take", missing.to_string_lossy(), 0, 480)
        .unwrap();
    // A silent source anchors the second stem's range. The plugin's
    // reference is missing even though the timeline source is present.
    let silent = root.join("silent.wav");
    daw_engine::write_recording_wav(&silent, 8_000, &[0.; 16000]).unwrap();
    project
        .add_audio_clip(b, "Silent", silent.to_string_lossy(), 0, 480)
        .unwrap();
    project.track_mut(b).unwrap().clap_instrument = Some(ClapPluginConfig {
        plugin_id: daw_plugins::SAMPLER_ID.into(),
        bundle_path: BUILTIN_CLAP_BUNDLE.into(),
        state_blob: pack_sampler_ref_state(&[], &SampleRef::whole(sample.to_string_lossy()), None)
            .into(),
        ..Default::default()
    });
    project.normalize_plugin_refs();
    let stem_a = root.join("one.wav");
    let stem_b = root.join("two.wav");
    let config = ExportConfig {
        sample_rate: 8000,
        tail_secs: 0.,
        dither: false,
        ..Default::default()
    };
    let mut job = json!({"project":project,"path":stem_a,"origin":null,"config":config,"overwrite":false,"stems":[[a,stem_a],[b,stem_b]],"allow_missing_media":false});
    let strict = run(root, job.clone());
    assert!(
        strict.get("Missing").is_some(),
        "strict worker result: {strict}"
    );
    assert!(!stem_a.exists() && !stem_b.exists());
    // A separate strict attempt at the plug-in-only source must expose
    // the recoverable source warning without pretending the render succeeded.
    let mut plugin_only = job.clone();
    plugin_only["stems"] = json!([[b, stem_b]]);
    let strict = run(root, plugin_only);
    assert!(
        strict.get("MissingPluginMedia").is_some(),
        "strict plugin worker result: {strict}"
    );
    assert!(!stem_b.exists());
    job["allow_missing_media"] = json!(true);
    let result = run(root, job.clone());
    let summary: ExportSummary = serde_json::from_value(result["Finished"].clone())
        .unwrap_or_else(|e| panic!("{e}: {result}"));
    assert!(summary.omissions.iter().any(|o|matches!(o,daw_engine::export::RenderOmission::Audio(m) if m.path==missing.to_string_lossy())));
    assert!(summary.omissions.iter().any(
        |o| matches!(o,daw_engine::export::RenderOmission::Plugin{track_id,..} if *track_id==b)
    ));
    assert!(stem_a.exists() && stem_b.exists());
    // Restore both sources, choose distinct destinations and render with
    // strict permission once more. No omissions may survive the repair.
    for path in [&missing, &sample] {
        fs::copy(&silent, path).unwrap();
    }
    job["stems"] = json!([
        [a, root.join("fixed-one.wav")],
        [b, root.join("fixed-two.wav")]
    ]);
    job["path"] = json!(root.join("fixed-one.wav"));
    job["allow_missing_media"] = json!(false);
    let result = run(root, job);
    let summary: ExportSummary = serde_json::from_value(result["Finished"].clone())
        .unwrap_or_else(|e| panic!("{e}: {result}"));
    assert!(summary.omissions.is_empty());
}
