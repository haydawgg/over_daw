//! The real binary end to end, with a scripted stand-in for the model: it
//! pipes tool calls into the server command the runner hands it.
use std::process::Command;
#[cfg(unix)]
use std::{path::Path, time::Instant};

#[cfg(unix)]
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_overdaw-beat-eval");

fn eval(args: &[&str]) -> (bool, String, String) {
    let out = Command::new(BIN).args(args).output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

// The end-to-end run drives a shell pipeline, so it and its helpers are
// Unix-only.
#[cfg(unix)]
fn read(path: &Path) -> Value {
    serde_json::from_str(
        &std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display())),
    )
    .unwrap()
}

#[cfg(unix)]
fn cases(dir: &Path) -> String {
    let path = dir.join("cases.json");
    std::fs::write(
        &path,
        json!({"preamble":"Empty project.","cases":[{"id":"house","prompt":"Make 8 bars of house.",
            "brief":{"genre":"house","min_bars":8,"parts":["drums"]}}]})
        .to_string(),
    )
    .unwrap();
    path.display().to_string()
}

/// A shell command that plays the part of a model making a house beat.
#[cfg(unix)]
fn scripted_agent() -> String {
    let calls = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"set_tempo_meter_loop","arguments":{"bpm":124}}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"create_track","arguments":{"name":"Drums","plugin":"drums"}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"upsert_drum_pattern","arguments":{
            "track":"Drums","bars":1,"looped":true,"clip_length":"8 bars",
            "lanes":{"kick":"X...X...X...X...","clap":"....X.......X...","closed_hat":"x.oxx.oxx.oxx.ox"}}}}),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"beat_report","arguments":{}}}),
    ];
    let lines: Vec<String> = calls.iter().map(|c| format!("'{c}'")).collect();
    format!(
        "printf '%s\\n' {} | {{server}} > replies.jsonl",
        lines.join(" ")
    )
}

#[cfg(unix)]
#[test]
fn run_scores_a_scripted_session_and_compare_and_score_read_it() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("results");
    let cases = cases(dir.path());
    let agent = scripted_agent();
    let (ok, stdout, stderr) = eval(&[
        "run",
        "--cases",
        &cases,
        "--agent-cmd",
        &agent,
        "--out",
        out.to_str().unwrap(),
        "--label",
        "a",
    ]);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("# Beat eval: a"), "{stdout}");

    let run = out.join("a/house/run-1");
    for file in [
        "prompt.txt",
        "mcp.json",
        "agent.log",
        "replies.jsonl",
        "calls.jsonl",
        "session.json",
        "score.json",
        "project.overdaw.json",
        "bounce.wav",
    ] {
        assert!(run.join(file).is_file(), "missing {file}; {stderr}");
    }
    let replies = std::fs::read_to_string(run.join("replies.jsonl")).unwrap();
    assert_eq!(replies.lines().count(), 5);
    assert!(!replies.contains("\"isError\":true"), "{replies}");
    let mcp = read(&run.join("mcp.json"));
    assert_eq!(mcp["mcpServers"]["overdaw"]["args"][0], "serve");

    let card = read(&run.join("score.json"));
    let check = |id: &str| {
        card["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == id)
            .unwrap()
            .clone()
    };
    for id in [
        "tempo",
        "length",
        "parts",
        "groove",
        "checked_work",
        "applied_previews",
        "tool_errors",
        "audible",
    ] {
        let c = check(id);
        assert_eq!(c["earned"], c["max"], "{id}: {c:#}");
    }
    assert_eq!(card["facts"]["bars"], 8);

    let summary = read(&out.join("a/summary.json"));
    assert_eq!(summary["results"][0]["tool_calls"], 4);
    assert_eq!(summary["results"][0]["timed_out"], false);
    assert_eq!(summary["agent"]["kind"], "command");
    let score_a = summary["overall"].as_f64().unwrap();
    assert!(score_a > 50., "{summary:#}");
    assert!(out.join("a/summary.md").is_file());

    // The same label is never overwritten.
    let (ok, _, stderr) = eval(&[
        "run",
        "--cases",
        &cases,
        "--agent-cmd",
        &agent,
        "--out",
        out.to_str().unwrap(),
        "--label",
        "a",
    ]);
    assert!(!ok && stderr.contains("already holds"), "{stderr}");

    // Nor are the songs of an eval that stopped before its summary.
    std::fs::create_dir_all(out.join("cut/house/run-1")).unwrap();
    std::fs::write(
        out.join("cut/house/run-1/project.overdaw.json"),
        "half a song",
    )
    .unwrap();
    let (ok, _, stderr) = eval(&[
        "run",
        "--cases",
        &cases,
        "--agent-cmd",
        &agent,
        "--out",
        out.to_str().unwrap(),
        "--label",
        "cut",
    ]);
    assert!(!ok && stderr.contains("unfinished eval"), "{stderr}");

    // A model that never finishes is stopped and scores what it left.
    let started = Instant::now();
    let (ok, _, stderr) = eval(&[
        "run",
        "--cases",
        &cases,
        "--agent-cmd",
        "sleep 30",
        "--timeout",
        "1",
        "--no-audio",
        "--out",
        out.to_str().unwrap(),
        "--label",
        "b",
    ]);
    assert!(ok, "{stderr}");
    assert!(started.elapsed().as_secs() < 15);
    let b = read(&out.join("b/summary.json"));
    assert_eq!(b["results"][0]["timed_out"], true);
    assert_eq!(b["results"][0]["score"], 0.0, "{b:#}");

    let (ok, md, stderr) = eval(&[
        "compare",
        out.join("a").to_str().unwrap(),
        out.join("b/summary.json").to_str().unwrap(),
    ]);
    assert!(ok, "{stderr}");
    assert!(
        md.contains("# Beat eval comparison") && md.contains("| house |"),
        "{md}"
    );

    let (ok, json, stderr) = eval(&[
        "score",
        run.join("project.overdaw.json").to_str().unwrap(),
        "--brief",
        r#"{"genre":"dnb"}"#,
        "--no-audio",
    ]);
    assert!(ok, "{stderr}");
    let card: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(card["brief"]["genre"], "dnb");
    assert_eq!(card["facts"]["bpm"], 124.0);
    assert_eq!(
        card["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == "tempo")
            .unwrap()["earned"],
        0.0,
        "124 BPM is far below drum & bass"
    );
}

/// The server as a script starts it: `serve --project` on a song that is
/// already there used to save an empty project over it at once.
#[test]
fn serve_keeps_a_song_that_is_already_there() {
    let dir = tempfile::tempdir().unwrap();
    let song = dir.path().join("song.overdaw.json");
    let mut p = daw_core::Project::demo_4bar();
    p.name = "My song".into();
    p.save_to_file(&song).unwrap();
    let bytes = std::fs::read(&song).unwrap();
    let path = song.to_str().unwrap();
    let (ok, _, stderr) = eval(&["serve", "--project", path]);
    assert!(ok, "{stderr}");
    assert_eq!(std::fs::read(&song).unwrap(), bytes);
    for start in ["empty", "demo"] {
        let (ok, _, stderr) = eval(&["serve", "--project", path, "--start", start]);
        assert!(!ok && stderr.contains("already holds a song"), "{stderr}");
        assert_eq!(std::fs::read(&song).unwrap(), bytes);
    }
}

/// Opening a variant must never overwrite its source with a transcript or summary.
#[test]
fn serve_protects_start_project_from_log_and_summary_paths() {
    for flag in ["--log", "--session"] {
        for hard_link in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let source = dir.path().join("Original.overdaw.json");
            let copy = dir.path().join("Variation.overdaw.json");
            daw_core::Project::demo_4bar()
                .save_to_file(&source)
                .unwrap();
            let expected = std::fs::read(&source).unwrap();
            let output = if hard_link {
                let alias = dir.path().join("same-file.json");
                std::fs::hard_link(&source, &alias).unwrap();
                alias
            } else {
                source.clone()
            };
            let (ok, _, error) = eval(&[
                "serve",
                "--start",
                source.to_str().unwrap(),
                "--project",
                copy.to_str().unwrap(),
                flag,
                output.to_str().unwrap(),
            ]);
            assert!(
                !ok && error.contains(flag) && error.contains("--start"),
                "{flag}: {error}"
            );
            assert_eq!(std::fs::read(&source).unwrap(), expected);
            assert!(!copy.exists(), "fail before publishing the variant");
        }
    }
}

#[test]
fn serve_reports_cannot_replace_the_starting_song_when_forking() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("Original.overdaw.json");
    let variant = dir.path().join("Variation.overdaw.json");
    let source_path = source.to_str().unwrap();
    let variant_path = variant.to_str().unwrap();
    let mut song = daw_core::Project::demo_4bar();
    song.name = "Cedar After Rain".into();
    song.save_to_file(&source).unwrap();
    let original = std::fs::read(&source).unwrap();
    for flag in ["--session", "--log"] {
        let (ok, _, error) = eval(&[
            "serve",
            "--start",
            source_path,
            "--project",
            variant_path,
            flag,
            source_path,
        ]);
        assert!(
            !ok && error.contains(flag) && error.contains("--start"),
            "{error}"
        );
        assert_eq!(std::fs::read(&source).unwrap(), original);
        assert!(
            !variant.exists(),
            "refusal must not leave a partial variation"
        );
    }
    let summary = dir.path().join("session.json");
    let log = dir.path().join("calls.jsonl");
    let (ok, _, error) = eval(&[
        "serve",
        "--start",
        source_path,
        "--project",
        variant_path,
        "--session",
        summary.to_str().unwrap(),
        "--log",
        log.to_str().unwrap(),
    ]);
    assert!(ok, "{error}");
    assert_eq!(std::fs::read(&source).unwrap(), original);
    assert_eq!(
        daw_core::Project::load_from_file(&variant).unwrap().name,
        song.name
    );
    assert!(summary.is_file() && log.is_file());
}

/// `echo` stands in for a model that never looks and always says none.
#[test]
fn listening_test_asks_both_versions_about_the_same_song() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().display().to_string();
    let args = |label: &str, more: &[&str]| {
        let mut v = vec!["listen", "--agent-cmd", "echo ANSWER: none", "--out", &out];
        v.extend(["--case", "bass-gap", "--case", "pad-width", "--label"]);
        let v: Vec<String> = v.iter().map(|s| (*s).to_owned()).collect();
        let more: Vec<String> = more.iter().map(|s| (*s).to_owned()).collect();
        [v, vec![label.to_owned()], more].concat()
    };
    let go = |v: Vec<String>| eval(&v.iter().map(String::as_str).collect::<Vec<_>>());
    let (ok, stdout, stderr) = go(args("a", &["--runs", "2"]));
    assert!(ok, "{stderr}");
    assert!(stdout.contains("| bass-gap |"), "{stdout}");
    let summary: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("a/summary.json")).unwrap())
            .unwrap();
    let rows = summary["results"].as_array().unwrap();
    assert_eq!(rows.len(), 8);
    for pair in rows.chunks(2) {
        assert_ne!(pair[0]["version"], pair[1]["version"]);
        assert_eq!(pair[0]["truth"], pair[1]["truth"]);
        assert_eq!(pair[0]["answer"], "none");
    }
    let song = |v: &str| {
        std::fs::read(
            dir.path()
                .join(format!("a/{v}/bass-gap/run-1/Audio/part-2.wav")),
        )
        .unwrap()
    };
    assert!(song("pictures") == song("numbers"));
    // Results are never overwritten, and mistakes are named.
    assert!(!go(args("a", &[])).0);
    assert!(
        go(args("b", &["--pictures", "maybe"]))
            .2
            .contains("both, on or off")
    );
    assert!(go(args("c", &["--case", "nope"])).2.contains("nope"));
}

#[test]
fn cases_help_and_mistakes() {
    let (ok, list, _) = eval(&["cases"]);
    assert!(
        ok && list.contains("trap-dark") && list.contains("open-brief"),
        "{list}"
    );
    let (ok, help, _) = eval(&["help"]);
    assert!(ok && help.contains("--agent-cmd"));
    for bad in [
        vec!["dance"],
        vec!["run"],
        vec!["run", "--runs", "0"],
        vec!["run", "--agent", "gpt"],
        vec!["run", "--case", "nope"],
        vec!["run", "--label", "../x"],
        vec!["score"],
        vec!["score", "missing.json"],
        vec!["score", "x.json", "--brief", "{\"genre\":\"polka\"}"],
        vec!["compare", "only-one"],
        vec!["serve"],
    ] {
        let (ok, _, stderr) = eval(&bad);
        assert!(!ok && !stderr.is_empty(), "{bad:?}");
    }
}
