//! `run` and `score`: give each case to a model CLI connected to a fresh
//! headless server, then grade what it left behind.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use daw_core::Project;
use daw_mcp::tools::eval::{self, Brief, Evidence};
use serde_json::{Map, Value, json};

use crate::cases::CaseFile;

/// File names inside each run folder.
pub const PROJECT_FILE: &str = "project.overdaw.json";
pub const SESSION_FILE: &str = "session.json";
pub const LOG_FILE: &str = "calls.jsonl";
pub const BOUNCE_FILE: &str = "bounce.wav";
pub const SUMMARY_FILE: &str = "summary.txt";

/// Which model CLI drives the session.
#[derive(Debug, Clone)]
pub enum Agent {
    /// Claude Code in print mode, allowed only the OverDAW tools.
    Claude {
        model: Option<String>,
        extra: Vec<String>,
    },
    /// A shell command template with `{prompt}`, `{prompt_file}`,
    /// `{mcp_config}`, `{server}`, `{dir}` and `{model}` placeholders.
    Command {
        template: String,
        model: Option<String>,
    },
}

impl Agent {
    pub fn describe(&self) -> Value {
        match self {
            Self::Claude { model, extra } => {
                json!({"kind":"claude","model":model,"extra_args":extra})
            }
            Self::Command { template, model } => {
                json!({"kind":"command","template":template,"model":model})
            }
        }
    }
}

pub struct RunOptions {
    pub cases: CaseFile,
    pub only: Vec<String>,
    pub runs: u32,
    pub agent: Agent,
    pub timeout: Duration,
    pub out: PathBuf,
    pub label: String,
    pub samples: Vec<PathBuf>,
    pub audio: bool,
    /// This program, started by the agent as its MCP server.
    pub server_exe: PathBuf,
}

/// Runs every selected case `runs` times and writes `summary.json` and
/// `summary.md` under `out/label`. Returns the summary.
pub fn run(opts: &RunOptions) -> Result<Value, String> {
    let cases: Vec<_> = if opts.only.is_empty() {
        opts.cases.cases.iter().collect()
    } else {
        opts.only
            .iter()
            .map(|id| opts.cases.case(id))
            .collect::<Result<_, _>>()?
    };
    let root = opts.out.join(&opts.label);
    if root.join("summary.json").exists() {
        return Err(format!(
            "{} already holds an eval; pick another --label or --out",
            root.display()
        ));
    }
    // An eval that was cut short leaves songs but no summary. The server
    // would open and continue them, so those runs would not start empty.
    for case in &cases {
        for n in 1..=opts.runs {
            let left = root
                .join(&case.id)
                .join(format!("run-{n}"))
                .join(PROJECT_FILE);
            if left.symlink_metadata().is_ok() {
                return Err(format!(
                    "{} is left from an unfinished eval; pick another --label or --out",
                    left.display()
                ));
            }
        }
    }
    std::fs::create_dir_all(&root)
        .map_err(|e| format!("could not create {}: {e}", root.display()))?;
    let root = root
        .canonicalize()
        .map_err(|e| format!("could not resolve {}: {e}", root.display()))?;
    let mut results = Vec::new();
    let mut stopped = None;
    let total = cases.len() * opts.runs as usize;
    'cases: for case in &cases {
        for n in 1..=opts.runs {
            let dir = root.join(&case.id).join(format!("run-{n}"));
            eprintln!("[{}/{total}] {} run {n} …", results.len() + 1, case.id);
            let row = run_one(opts, &opts.cases.prompt(case), &case.brief, &dir)
                .map_err(|e| format!("{} run {n}: {e}", case.id))?;
            match row["agent_error"].as_str() {
                Some(err) => eprintln!("        agent error: {err} (left out of the scores)"),
                None => eprintln!(
                    "        score {}{}",
                    row["score"],
                    if row["timed_out"] == true {
                        " (timed out)"
                    } else {
                        ""
                    }
                ),
            }
            let mut row = row;
            row["case"] = json!(case.id);
            row["run"] = json!(n);
            row["dir"] = json!(dir.strip_prefix(&root).unwrap_or(&dir));
            let fatal = row["agent_error"].as_str().is_some_and(stops_the_eval);
            results.push(row);
            if fatal {
                let reason = format!(
                    "stopped after {} of {total} runs: {}",
                    results.len(),
                    results
                        .last()
                        .map_or("", |r| r["agent_error"].as_str().unwrap_or(""))
                );
                eprintln!("{reason}");
                stopped = Some(reason);
                break 'cases;
            }
        }
    }
    let mut summary = summarize(opts, &results);
    if let Some(reason) = stopped {
        summary["stopped"] = json!(reason);
    }
    write_json(&root.join("summary.json"), &summary)?;
    std::fs::write(root.join("summary.md"), markdown(&summary))
        .map_err(|e| format!("could not write summary.md: {e}"))?;
    Ok(summary)
}

/// What one agent session left behind.
pub struct Session {
    pub timed_out: bool,
    pub exit_code: Option<i32>,
    pub seconds: f64,
    /// The agent's closing message.
    pub message: Option<String>,
    pub agent_error: Option<String>,
    /// Cost and turns, when the agent reports them.
    pub agent: Value,
    /// The server's `session.json`, or null if it never started.
    pub stats: Value,
}

/// Start the agent on a server for the project in `dir`, and wait for it.
/// `extra` goes to `serve` after the standard arguments.
pub fn session(
    agent: &Agent,
    server_exe: &Path,
    extra: &[&str],
    prompt: &str,
    dir: &Path,
    timeout: Duration,
) -> Result<Session, String> {
    let prompt_file = dir.join("prompt.txt");
    std::fs::write(&prompt_file, prompt).map_err(|e| e.to_string())?;
    let mut server = vec![
        server_exe.display().to_string(),
        "serve".into(),
        "--project".into(),
        dir.join(PROJECT_FILE).display().to_string(),
        "--log".into(),
        dir.join(LOG_FILE).display().to_string(),
        "--session".into(),
        dir.join(SESSION_FILE).display().to_string(),
    ];
    server.extend(extra.iter().map(|s| (*s).to_owned()));
    let mcp_config = dir.join("mcp.json");
    write_json(
        &mcp_config,
        &json!({"mcpServers":{"overdaw":{"command":server[0],"args":server[1..]}}}),
    )?;

    let mut cmd = match agent {
        Agent::Claude { model, extra } => {
            let mut c = Command::new("claude");
            c.args(["-p", prompt, "--mcp-config"])
                .arg(&mcp_config)
                .args([
                    "--strict-mcp-config",
                    // No user or project settings, no code-running tools:
                    // only the OverDAW tools and the MCP resource readers
                    // the guides need.
                    "--restricted",
                    "--tools",
                    "ListMcpResourcesTool,ReadMcpResourceTool",
                    "--allowedTools",
                    "mcp__overdaw",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                ]);
            if let Some(m) = model {
                c.args(["--model", m]);
            }
            c.args(extra);
            c
        }
        Agent::Command { template, model } => {
            let line = fill_template(
                template,
                &[
                    ("prompt", quote(prompt)),
                    ("prompt_file", quote(&prompt_file.display().to_string())),
                    ("mcp_config", quote(&mcp_config.display().to_string())),
                    (
                        "server",
                        server
                            .iter()
                            .map(|w| quote(w))
                            .collect::<Vec<_>>()
                            .join(" "),
                    ),
                    ("dir", quote(&dir.display().to_string())),
                    ("model", quote(model.as_deref().unwrap_or(""))),
                ],
            );
            shell(&line)
        }
    };
    let log = File::create(dir.join("agent.log")).map_err(|e| e.to_string())?;
    let log_err = log.try_clone().map_err(|e| e.to_string())?;
    cmd.current_dir(dir)
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(log_err);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own process group, so a timeout also stops the MCP server.
        cmd.process_group(0);
    }
    let started = Instant::now();
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("could not start the agent: {e}"))?;
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break Some(status);
        }
        if started.elapsed() >= timeout {
            timed_out = true;
            stop(&mut child);
            break child.wait().ok();
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let seconds = started.elapsed().as_secs_f64();

    let agent_log = std::fs::read_to_string(dir.join("agent.log")).unwrap_or_default();
    let message = closing_message(&agent_log);
    if let Some(text) = &message {
        std::fs::write(dir.join(SUMMARY_FILE), text).map_err(|e| e.to_string())?;
    }
    Ok(Session {
        timed_out,
        exit_code: status.and_then(|s| s.code()),
        seconds: round1(seconds),
        message,
        agent_error: agent_error(&agent_log),
        agent: agent_stats(&agent_log),
        stats: read_json(&dir.join(SESSION_FILE)).unwrap_or(Value::Null),
    })
}

fn run_one(opts: &RunOptions, prompt: &str, brief: &Brief, dir: &Path) -> Result<Value, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    let samples: Vec<String> = opts
        .samples
        .iter()
        .flat_map(|s| ["--samples".to_owned(), s.display().to_string()])
        .collect();
    let samples: Vec<&str> = samples.iter().map(String::as_str).collect();
    let s = session(
        &opts.agent,
        &opts.server_exe,
        &samples,
        prompt,
        dir,
        opts.timeout,
    )?;
    let session = dir.join(SESSION_FILE);
    let card = score_files(
        &dir.join(PROJECT_FILE),
        brief,
        session.exists().then_some(session.as_path()),
        opts.audio.then(|| dir.join(BOUNCE_FILE)).as_deref(),
        s.message.as_deref(),
    );
    write_json(&dir.join("score.json"), &card)?;
    Ok(json!({
        "score": card["score"],
        "categories": percent_by_category(&card),
        "warnings": card["warnings"],
        "facts": card["facts"],
        "timed_out": s.timed_out,
        "agent_error": s.agent_error,
        "exit_code": s.exit_code,
        "seconds": s.seconds,
        "agent": s.agent,
        "tool_calls": (!s.stats.is_null()).then(|| s.stats["tool_calls"].clone()),
    }))
}

/// Grades a saved project. A missing or unreadable project scores as an
/// empty one, with the reason in `load_error`. With `bounce`, the song is
/// rendered there (replacing any file) and the mix is graded too.
pub fn score_files(
    project: &Path,
    brief: &Brief,
    session: Option<&Path>,
    bounce: Option<&Path>,
    summary: Option<&str>,
) -> Value {
    let (p, load_error) = match Project::load_from_file(project) {
        Ok(p) => (p, None),
        Err(e) => (
            daw_mcp::tools::headless::HeadlessHost::empty_project(),
            Some(format!("could not load {}: {e}", project.display())),
        ),
    };
    let session = session
        .map(|path| read_json(path).unwrap_or_else(|e| json!({"error": e, "tool_calls": 0})));
    let audio = bounce.map(|wav| {
        // Bounces never overwrite; this path is the scorer's own.
        let _ = std::fs::remove_file(wav);
        let mut args = Map::new();
        args.insert("range".into(), json!("song"));
        args.insert("output_path".into(), json!(wav));
        daw_mcp::analysis::bounce_and_analyze_project(&p, Some(project), &args)
    });
    let evidence = Evidence {
        session: session.as_ref(),
        audio: audio.as_ref(),
        summary,
    };
    let mut card = eval::score(&p, brief, &evidence);
    if let Some(err) = load_error {
        card["load_error"] = json!(err);
    }
    card["brief"] = serde_json::to_value(brief).unwrap_or(Value::Null);
    card
}

fn percent_by_category(card: &Value) -> Value {
    let mut out = Map::new();
    for (cat, v) in card["categories"].as_object().into_iter().flatten() {
        let (e, m) = (
            v["earned"].as_f64().unwrap_or(0.),
            v["max"].as_f64().unwrap_or(0.),
        );
        if m > 0. {
            out.insert(cat.clone(), json!((e / m * 100.).round()));
        }
    }
    Value::Object(out)
}

/// The agent's closing message: the text of Claude Code's result line, or,
/// for other agents, the end of what they printed.
fn closing_message(log: &str) -> Option<String> {
    if let Some(r) = log
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["type"] == "result")
    {
        return r["result"].as_str().map(str::to_owned);
    }
    let text = log.trim();
    if text.is_empty() {
        return None;
    }
    let start = text.len().saturating_sub(2000);
    let start = (start..text.len())
        .find(|&i| text.is_char_boundary(i))
        .unwrap_or(0);
    Some(text[start..].to_owned())
}

/// Cost, turns and time from a Claude Code `stream-json` result line, when
/// the agent printed one.
fn agent_stats(log: &str) -> Value {
    log.lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["type"] == "result")
        .map_or(Value::Null, |r| {
            json!({
                "cost_usd": r["total_cost_usd"],
                "turns": r["num_turns"],
                "duration_ms": r["duration_ms"],
                "is_error": r["is_error"],
            })
        })
}

/// The API error that ended a Claude Code session early, from its result
/// line (`usage_limit_reached`, `overloaded_error`, …). Such a run says
/// nothing about the model, so it is left out of the scores.
fn agent_error(log: &str) -> Option<String> {
    let r = log
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["type"] == "result")?;
    if let Some(e) = r["api_error"].as_str() {
        return Some(e.to_owned());
    }
    r["api_error_status"]
        .as_u64()
        .map(|status| format!("API error {status}"))
}

/// Errors that every later run would hit too.
pub fn stops_the_eval(err: &str) -> bool {
    matches!(
        err,
        "usage_limit_reached" | "authentication_error" | "billing_error" | "permission_error"
    ) || err == "API error 401"
}

fn stop(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let group = format!("-{}", child.id());
        let killed = Command::new("kill")
            .args(["-KILL", "--", &group])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if killed {
            return;
        }
    }
    let _ = child.kill();
}

fn shell(line: &str) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // `cmd` does not read the `\"` that `args` would write for a quote.
        // With /S it drops only the outer pair and runs the rest as typed.
        let mut c = Command::new("cmd");
        c.raw_arg(format!("/S /C \"{line}\""));
        c
    }
    #[cfg(not(windows))]
    {
        let mut c = Command::new("sh");
        c.args(["-c", line]);
        c
    }
}

/// Quotes one word for `sh` (or `cmd` on Windows).
pub fn quote(word: &str) -> String {
    if cfg!(windows) {
        format!("\"{}\"", word.replace('"', "\"\""))
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// Replaces `{name}` placeholders in one pass, so filled-in text is never
/// scanned again.
pub fn fill_template(template: &str, values: &[(&str, String)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('}').and_then(|close| {
            let name = &after[..close];
            values
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| (close, v))
        }) {
            Some((close, v)) => {
                out.push_str(v);
                rest = &after[close + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn summarize(opts: &RunOptions, results: &[Value]) -> Value {
    let mut per_case: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    for r in results {
        per_case
            .entry(r["case"].as_str().unwrap_or_default().to_owned())
            .or_default()
            .push(r);
    }
    let mut cases = Map::new();
    let mut means = Vec::new();
    for (id, all) in &per_case {
        let rows: Vec<&Value> = all
            .iter()
            .copied()
            .filter(|r| r["agent_error"].is_null())
            .collect();
        let errored = all.len() - rows.len();
        let scores: Vec<f64> = rows.iter().filter_map(|r| r["score"].as_f64()).collect();
        if scores.is_empty() {
            cases.insert(
                id.clone(),
                json!({"runs": 0, "errored": errored, "mean": null, "min": null, "max": null,
                       "categories": {}, "timed_out": 0}),
            );
            continue;
        }
        let mean = mean(&scores);
        means.push(mean);
        let mut cats: BTreeMap<String, Vec<f64>> = BTreeMap::new();
        for r in &rows {
            for (k, v) in r["categories"].as_object().into_iter().flatten() {
                if let Some(v) = v.as_f64() {
                    cats.entry(k.clone()).or_default().push(v);
                }
            }
        }
        cases.insert(
            id.clone(),
            json!({
                "runs": rows.len(),
                "errored": errored,
                "mean": round1(mean),
                "min": scores.iter().copied().fold(f64::INFINITY, f64::min),
                "max": scores.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                "categories": cats.iter().map(|(k, v)| (k.clone(), json!(round1(self::mean(v))))).collect::<Map<_, _>>(),
                "timed_out": rows.iter().filter(|r| r["timed_out"] == true).count(),
            }),
        );
    }
    let mut warnings: BTreeMap<String, u64> = BTreeMap::new();
    for r in results.iter().filter(|r| r["agent_error"].is_null()) {
        let mut seen: Vec<&str> = r["warnings"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        seen.sort_unstable();
        seen.dedup();
        for w in seen {
            *warnings.entry(w.to_owned()).or_default() += 1;
        }
    }
    let cost: f64 = results
        .iter()
        .filter_map(|r| r["agent"]["cost_usd"].as_f64())
        .sum();
    json!({
        "label": opts.label,
        "created_unix": SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
        "commit": git_commit(),
        "agent": opts.agent.describe(),
        "runs_per_case": opts.runs,
        "timeout_secs": opts.timeout.as_secs(),
        "audio": opts.audio,
        "overall": (!means.is_empty()).then(|| round1(mean(&means))),
        "scored_runs": results.iter().filter(|r| r["agent_error"].is_null()).count(),
        "errored_runs": results.iter().filter(|r| !r["agent_error"].is_null()).count(),
        "cost_usd": (cost > 0.).then_some((cost * 100.).round() / 100.),
        "cases": cases,
        "warning_runs": warnings,
        "results": results,
    })
}

fn mean(v: &[f64]) -> f64 {
    if v.is_empty() {
        0.
    } else {
        v.iter().sum::<f64>() / v.len() as f64
    }
}

fn round1(x: f64) -> f64 {
    (x * 10.).round() / 10.
}

/// The OverDAW source tree this program was built from, with `-dirty` when
/// it has uncommitted changes. The eval itself runs elsewhere.
fn git_commit() -> Option<String> {
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-C", env!("CARGO_MANIFEST_DIR")])
            .args(args)
            .stderr(Stdio::null())
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let commit = git(&["rev-parse", "--short", "HEAD"])?;
    let dirty =
        git(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty());
    Some(if dirty {
        format!("{commit}-dirty")
    } else {
        commit
    })
}

/// A readable summary of one eval.
pub fn markdown(s: &Value) -> String {
    let mut md = String::new();
    let agent = &s["agent"];
    let _ = writeln!(md, "# Beat eval: {}\n", s["label"].as_str().unwrap_or("?"));
    let _ = writeln!(
        md,
        "Agent: {}{} · commit {} · {} run(s) per case{}\n",
        agent["kind"].as_str().unwrap_or("?"),
        agent["model"]
            .as_str()
            .map(|m| format!(" ({m})"))
            .unwrap_or_default(),
        s["commit"].as_str().unwrap_or("unknown"),
        s["runs_per_case"],
        s["cost_usd"]
            .as_f64()
            .map(|c| format!(" · ${c:.2}"))
            .unwrap_or_default(),
    );
    let _ = writeln!(
        md,
        "**Overall: {}/100** (mean of case means)\n",
        s["overall"]
            .as_f64()
            .map_or("–".to_owned(), |v| v.to_string())
    );
    if let Some(reason) = s["stopped"].as_str() {
        let _ = writeln!(md, "**Incomplete:** {reason}.\n");
    }
    let errored = s["errored_runs"].as_u64().unwrap_or(0);
    if errored > 0 {
        let _ = writeln!(
            md,
            "{errored} run(s) ended in an agent API error and are left out of the scores.\n"
        );
    }
    let _ = writeln!(
        md,
        "| Case | Score | Range | Craft | Brief | Mix | Process | Timed out | Errored |"
    );
    let _ = writeln!(md, "|---|---:|---:|---:|---:|---:|---:|---:|---:|");
    for (id, c) in s["cases"].as_object().into_iter().flatten() {
        let cat = |k: &str| {
            c["categories"][k]
                .as_f64()
                .map_or("–".to_owned(), |v| format!("{v:.0}%"))
        };
        let show = |v: &Value| v.as_f64().map_or("–".to_owned(), |v| v.to_string());
        let _ = writeln!(
            md,
            "| {id} | {} | {}–{} | {} | {} | {} | {} | {} | {} |",
            show(&c["mean"]),
            show(&c["min"]),
            show(&c["max"]),
            cat("craft"),
            cat("brief"),
            cat("mix"),
            cat("process"),
            c["timed_out"],
            c["errored"].as_u64().unwrap_or(0),
        );
    }
    let total = s["scored_runs"]
        .as_u64()
        .unwrap_or_else(|| s["results"].as_array().map_or(0, Vec::len) as u64);
    let mut warnings: Vec<(&String, u64)> = s["warning_runs"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some((k, v.as_u64()?)))
        .collect();
    warnings.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    if !warnings.is_empty() {
        let _ = writeln!(
            md,
            "\nMost common beat_report warnings (runs with it, of {total}):\n"
        );
        for (code, n) in warnings.iter().take(10) {
            let _ = writeln!(md, "- `{code}`: {n}");
        }
    }
    md
}

fn read_json(path: &Path) -> Result<Value, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("could not read {}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("bad JSON in {}: {e}", path.display()))
}

pub fn write_json(path: &Path, v: &Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(v).map_err(|e| e.to_string())?;
    std::fs::write(path, text).map_err(|e| format!("could not write {}: {e}", path.display()))
}

/// Loads a `summary.json`, or the one inside a folder.
pub fn load_summary(path: &Path) -> Result<Value, String> {
    if path.is_dir() {
        read_json(&path.join("summary.json"))
    } else {
        read_json(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_fill_once_and_keep_unknown_braces() {
        let filled = fill_template(
            "agent --mcp {mcp_config} -p {prompt} {json:{x}} {missing}",
            &[
                ("mcp_config", "'a b'".into()),
                ("prompt", "'{mcp_config}'".into()),
            ],
        );
        assert_eq!(
            filled,
            "agent --mcp 'a b' -p '{mcp_config}' {json:{x}} {missing}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn quoting_survives_the_shell() {
        let word = "it's a \"beat\" $HOME `x` \\ ;";
        let out = Command::new("sh")
            .args(["-c", &format!("printf %s {}", quote(word))])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8(out.stdout).unwrap(), word);
    }

    #[cfg(windows)]
    #[test]
    fn quoted_paths_with_spaces_run_from_cmd() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("my agent.cmd");
        std::fs::write(&script, "@echo got %~1\r\n").unwrap();
        let line = format!("{} {}", quote(&script.display().to_string()), quote("a b"));
        let out = shell(&line).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "got a b");
    }

    #[test]
    fn claude_result_lines_give_cost_and_turns() {
        let log = "{\"type\":\"assistant\"}\nnot json\n{\"type\":\"result\",\"total_cost_usd\":0.42,\"num_turns\":17,\"duration_ms\":90000,\"is_error\":false}\n";
        let stats = agent_stats(log);
        assert_eq!(stats["cost_usd"], 0.42);
        assert_eq!(stats["turns"], 17);
        assert_eq!(agent_stats("plain output"), Value::Null);
    }

    #[test]
    fn api_errors_are_recognised_and_usage_limits_stop_the_eval() {
        let limit = "{\"type\":\"result\",\"is_error\":true,\"api_error_status\":429,\"api_error\":\"usage_limit_reached\",\"result\":\"You've hit your limit\"}";
        assert_eq!(agent_error(limit).as_deref(), Some("usage_limit_reached"));
        assert!(stops_the_eval("usage_limit_reached"));
        let overloaded = "{\"type\":\"result\",\"is_error\":true,\"api_error_status\":529}";
        assert_eq!(agent_error(overloaded).as_deref(), Some("API error 529"));
        assert!(!stops_the_eval("API error 529"));
        let fine = "{\"type\":\"result\",\"is_error\":false,\"result\":\"done\"}";
        assert_eq!(agent_error(fine), None);
        assert_eq!(agent_error("plain output"), None);
    }

    #[test]
    fn errored_runs_are_left_out_of_case_and_overall_scores() {
        let opts = RunOptions {
            cases: CaseFile::load(None).unwrap(),
            only: vec![],
            runs: 2,
            agent: Agent::Claude {
                model: None,
                extra: vec![],
            },
            timeout: Duration::from_secs(1),
            out: PathBuf::new(),
            label: "t".into(),
            samples: vec![],
            audio: false,
            server_exe: PathBuf::new(),
        };
        let row = |case: &str, score: f64, err: Option<&str>| {
            json!({"case": case, "score": score, "agent_error": err,
                   "categories": {"craft": score}, "warnings": ["missing_fill"]})
        };
        let s = summarize(
            &opts,
            &[
                row("a", 80., None),
                row("a", 0., Some("API error 529")),
                row("b", 0., Some("usage_limit_reached")),
            ],
        );
        assert_eq!(s["cases"]["a"]["mean"], 80.0);
        assert_eq!(s["cases"]["a"]["errored"], 1);
        assert_eq!(s["cases"]["b"]["mean"], Value::Null);
        assert_eq!(s["overall"], 80.0);
        assert_eq!(s["errored_runs"], 2);
        assert_eq!(s["warning_runs"]["missing_fill"], 1);
        let md = markdown(&s);
        assert!(md.contains("| b | – | –––"), "{md}");
        assert!(md.contains("2 run(s) ended in an agent API error"), "{md}");
    }
}
