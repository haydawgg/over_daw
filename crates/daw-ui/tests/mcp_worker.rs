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
