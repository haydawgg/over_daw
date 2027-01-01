//! `serve`: the OverDAW MCP tools over stdio with no window, saving the
//! project after every edit and keeping a log of the session.

use std::collections::{BTreeMap, HashSet};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::time::Instant;

use daw_mcp::protocol::{JsonRpcRequest, JsonRpcResponse, handle_request};
use daw_mcp::tools::LiveHostBackend;
use daw_mcp::tools::eval::{beat_report_warnings, report_still_current};
use daw_mcp::tools::headless::HeadlessHost;
use serde_json::{Value, json};

/// Longest arguments kept per call in the log.
const MAX_LOGGED_ARGS: usize = 16 * 1024;
const MAX_LOGGED_ERROR: usize = 600;

/// What the model did, written to `session.json` after every tool call so a
/// killed run still leaves it behind.
#[derive(Debug, Default)]
pub struct Session {
    pub tool_calls: u64,
    pub unsupported_calls: u64,
    pub displaced_previews: u64,
    pub first_preview_call: Option<u64>,
    pub first_preview_ms: Option<u64>,
    pub recovered_errors: u64,
    pending_errors: HashSet<String>,
    pub trial: Option<crate::revisions::Trial>,
    pub errors: u64,
    pub by_tool: BTreeMap<String, u64>,
    pub failed_by_tool: BTreeMap<String, u64>,
    pub resources_read: Vec<String>,
    /// The project as the last successful beat_report saw it, and its
    /// whole-song warnings. A bounce carries a whole-song beat_report, so
    /// it counts too.
    pub reported: Option<(daw_core::Project, HashSet<String>)>,
    /// Successful beat_report runs, alone or inside a bounce.
    pub lint_runs: u64,
    /// Edit revision at the last successful bounce.
    pub bounce_revision: Option<u64>,
    /// Staged previews that really went into the project.
    pub previews_applied: u64,
    /// The newest attempt to apply a preview failed, and nothing was applied
    /// or discarded since.
    pub apply_failed: bool,
}

/// Whether a call commits a staged preview: `apply_preview`, or a `batch`
/// repeated with the `preview_id` of its dry run.
fn applies_preview(tool: &str, args: &Value) -> bool {
    tool == "apply_preview"
        || tool == "batch" && args["preview_id"].is_string() && args["dry_run"] != true
}

impl Session {
    pub fn to_json(&self, host: &HeadlessHost) -> Value {
        json!({
            "tool_calls": self.tool_calls,
            "unsupported_calls":self.unsupported_calls,
            "displaced_previews":self.displaced_previews,
            "first_preview_call":self.first_preview_call,
            "first_preview_ms":self.first_preview_ms,
            "recovered_errors":self.recovered_errors,
            "revision_trial":self.trial.as_ref().map(|t|t.grade(host)),
            "errors": self.errors,
            "beat_report_calls": self.by_tool.get("beat_report").copied().unwrap_or(0),
            "lint_runs": self.lint_runs,
            "previews_applied": self.previews_applied,
            "preview_apply_failed": self.apply_failed,
            "pending_preview": host.has_pending_preview(),
            "save_pending":host.save_pending(),
            "undo_depth": host.undo_depth(),
            "by_tool": self.by_tool,
            "failed_by_tool": self.failed_by_tool,
            "resources_read": self.resources_read,
            // Did the model check its final version, or edit after checking?
            // Mix moves after a beat_report leave it current (see
            // report_still_current). Any edit after a bounce changes the sound.
            "beat_report_after_last_edit": self
                .reported
                .as_ref()
                .is_some_and(|(p, w)| report_still_current(p, w, host.project())),
            "bounced_after_last_edit": self.bounce_revision == Some(host.revision()),
        })
    }
}

/// Where `serve` writes its record of the session.
#[derive(Debug, Default, Clone)]
pub struct Outputs {
    /// One JSON line per tool call or resource read.
    pub log: Option<PathBuf>,
    /// The [`Session`] summary.
    pub session: Option<PathBuf>,
}

/// Answers newline-delimited JSON-RPC from `input` until it closes.
pub fn serve(
    host: &mut HeadlessHost,
    input: impl BufRead,
    output: impl Write,
    outputs: &Outputs,
) -> io::Result<Session> {
    serve_trial(host, input, output, outputs, None)
}

pub fn serve_trial(
    host: &mut HeadlessHost,
    input: impl BufRead,
    mut output: impl Write,
    outputs: &Outputs,
    trial: Option<crate::revisions::Trial>,
) -> io::Result<Session> {
    let started = Instant::now();
    let mut session = Session {
        trial,
        ..Session::default()
    };

    if let Some(project_path) = host.project_path() {
        let project_canon = daw_save::save::canonical_project_path(project_path);
        for (name, out) in [("log", &outputs.log), ("session", &outputs.session)] {
            if let Some(out) = out
                && (daw_save::save::canonical_project_path(out) == project_canon
                    || daw_core::file_io::paths_refer_to_same_file(project_path, out)
                        .unwrap_or(false))
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{name} path must not overlap the project file"),
                ));
            }
        }
    }
    let mut log = match &outputs.log {
        Some(path) => Some(io::BufWriter::new(std::fs::File::create(path)?)),
        None => None,
    };
    write_session(host, &session, outputs);
    // Finalize dirty edits even when the requesting client disconnects or
    // an I/O error prevents a reply from reaching it.
    let io_result = (|| -> io::Result<()> {
        for line in input.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let reply = match serde_json::from_str::<Value>(&line) {
                Err(err) => Some(json!({
                    "jsonrpc":"2.0","id":null,
                    "error":{"code":-32700,"message":format!("parse error: {err}")}
                })),
                Ok(Value::Array(batch)) => {
                    let replies: Vec<Value> = batch
                        .into_iter()
                        .filter_map(|msg| {
                            one(host, msg, &mut session, log.as_mut(), started, outputs)
                        })
                        .collect();
                    (!replies.is_empty()).then_some(Value::Array(replies))
                }
                Ok(msg) => one(host, msg, &mut session, log.as_mut(), started, outputs),
            };
            if let Some(reply) = reply {
                serde_json::to_writer(&mut output, &reply)?;
                output.write_all(b"\n")?;
                output.flush()?;
            }
            if let Some(log) = log.as_mut() {
                log.flush()?;
            }
        }
        Ok(())
    })();
    // Only retry an edit which was never persisted. A clean session
    // must never overwrite changes made by another window at shutdown.
    let saved = host.finish_save();
    write_session(host, &session, outputs);
    match (io_result, saved) {
        (Ok(()), Ok(())) => Ok(session),
        (Err(err), Ok(())) | (Ok(()), Err(err)) => Err(err),
        // A failed response must not hide the recovery location.
        (Err(io_err), Err(save_err)) => Err(io::Error::new(
            io_err.kind(),
            format!("{io_err}; {save_err}"),
        )),
    }
}

fn one(
    host: &mut HeadlessHost,
    msg: Value,
    session: &mut Session,
    log: Option<&mut io::BufWriter<std::fs::File>>,
    started: Instant,
    outputs: &Outputs,
) -> Option<Value> {
    let id = msg.get("id").cloned().unwrap_or(Value::Null);
    let req: JsonRpcRequest = match serde_json::from_value(msg) {
        Ok(req) => req,
        Err(err) => {
            return Some(json!({
                "jsonrpc":"2.0","id":id,
                "error":{"code":-32600,"message":format!("invalid request: {err}")}
            }));
        }
    };
    let tool =
        (req.method == "tools/call").then(|| req.params["name"].as_str().unwrap_or("?").to_owned());
    let resource = (req.method == "resources/read")
        .then(|| req.params["uri"].as_str().unwrap_or("?").to_owned());
    let args = req.params.get("arguments").cloned();
    let revision = host.revision();
    let previous: Vec<_> = host.choices().iter().map(|p| p.id().to_owned()).collect();
    let t0 = Instant::now();
    let mut reply = handle_request(host, req).map(to_value);
    if host.revision() != revision
        && let Err(e) = host.save()
    {
        let message = format!(
            "Edit is in memory only. Project save failed: {e}. Keep this session open and restore write access."
        );
        if reply.is_some() {
            reply = Some(
                json!({"jsonrpc":"2.0","id":id,"result":{"isError":true,"content":[{"type":"text","text":message}]}}),
            );
        }
        eprintln!("{message}");
    }
    let ms = t0.elapsed().as_millis() as u64;
    if tool.is_none() && resource.is_none() {
        return reply;
    }
    let error = reply.as_ref().and_then(failure);
    if let Some(name) = &tool {
        if applies_preview(name, args.as_ref().unwrap_or(&Value::Null)) {
            session.apply_failed = error.is_some();
            session.previews_applied += u64::from(error.is_none());
        } else if name == "discard_preview" && error.is_none() {
            session.apply_failed = false;
        }
        session.tool_calls += 1;
        let choices = host.choices();
        if error.is_none()
            && choices
                .iter()
                .any(|p| !previous.iter().any(|id| id == p.id()))
        {
            session.displaced_previews += previous
                .iter()
                .filter(|id| !choices.iter().any(|p| p.id() == *id))
                .count() as u64;
            session.first_preview_call.get_or_insert(session.tool_calls);
            session
                .first_preview_ms
                .get_or_insert(started.elapsed().as_millis() as u64);
        }
        if error.is_some() {
            session.pending_errors.insert(name.clone());
            if reply
                .as_ref()
                .is_some_and(|r| r["result"]["structuredContent"]["code"] == "unsupported_host")
            {
                session.unsupported_calls += 1;
            }
        } else {
            session.recovered_errors += u64::from(session.pending_errors.remove(name));
            if let Some(t) = &mut session.trial
                && name == "get_preview_status"
                && let Some(r) = &mut reply
            {
                t.feedback(host, r);
            }
        }
        *session.by_tool.entry(name.clone()).or_default() += 1;
        if error.is_some() {
            session.errors += 1;
            *session.failed_by_tool.entry(name.clone()).or_default() += 1;
        } else if matches!(name.as_str(), "beat_report" | "bounce_and_analyze") {
            let p = host.project().clone();
            let warnings = beat_report_warnings(&p);
            session.reported = Some((p, warnings));
            session.lint_runs += 1;
            if name == "bounce_and_analyze" {
                session.bounce_revision = Some(host.revision());
            }
        }
    }
    if let Some(uri) = &resource
        && !session.resources_read.contains(uri)
    {
        session.resources_read.push(uri.clone());
    }
    if let Some(log) = log {
        let mut entry = json!({
            "at_ms": started.elapsed().as_millis() as u64,
            "ms": ms,
            "ok": error.is_none(),
        });
        if let Some(name) = &tool {
            entry["tool"] = json!(name);
            let text = args.map(|a| a.to_string()).unwrap_or_default();
            entry["args"] = if text.len() > MAX_LOGGED_ARGS {
                json!(format!(
                    "{}… ({} bytes)",
                    truncate(&text, MAX_LOGGED_ARGS),
                    text.len()
                ))
            } else {
                serde_json::from_str(&text).unwrap_or(Value::Null)
            };
        }
        if let Some(uri) = &resource {
            entry["resource"] = json!(uri);
        }
        if let Some(err) = &error {
            entry["error"] = json!(truncate(err, MAX_LOGGED_ERROR));
        }
        report(
            serde_json::to_writer(&mut *log, &entry)
                .map_err(io::Error::other)
                .and_then(|()| log.write_all(b"\n")),
            "write the call log",
        );
    }

    write_session(host, session, outputs);
    reply
}

fn to_value(resp: JsonRpcResponse) -> Value {
    serde_json::to_value(resp).unwrap_or(Value::Null)
}

/// The error text of a failed tool call or resource read.
fn failure(reply: &Value) -> Option<String> {
    if let Some(err) = reply.get("error") {
        return Some(err["message"].as_str().unwrap_or("error").to_owned());
    }
    let result = &reply["result"];
    (result["isError"] == true).then(|| {
        result["content"][0]["text"]
            .as_str()
            .unwrap_or("error")
            .to_owned()
    })
}

fn truncate(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn write_session(host: &HeadlessHost, session: &Session, outputs: &Outputs) {
    if let Some(path) = &outputs.session {
        let text = serde_json::to_string_pretty(&session.to_json(host)).unwrap_or_default();
        report(std::fs::write(path, text), "write session.json");
    }
}

/// Bookkeeping failures go to stderr: stdout belongs to the protocol.
fn report(result: io::Result<()>, what: &str) {
    if let Err(err) = result {
        eprintln!("overdaw-beat-eval: could not {what}: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflicting_save_reports_failure_and_preserves_both_versions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song.json");
        let mut host = HeadlessHost::new(HeadlessHost::empty_project(), Some(path.clone()), vec![]);
        std::fs::write(&path, b"replaced by another editor").unwrap();
        let input = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"create_track","arguments":{"name":"Recovery"}}}"#;
        let mut out = Vec::new();
        let err = serve(
            &mut host,
            input.as_bytes(),
            &mut out,
            &Outputs {
                log: None,
                session: None,
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("recovered to"));
        let reply: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(reply["result"]["isError"], true);
        assert_eq!(std::fs::read(&path).unwrap(), b"replaced by another editor");
        let recovery = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|f| f.unwrap().path())
            .find(|p| {
                p.file_name()
                    .is_some_and(|name| name.to_string_lossy().contains(".recovery-"))
            })
            .unwrap();
        let project = daw_core::Project::load_from_file(&recovery).unwrap();
        assert!(project.tracks.iter().any(|t| t.name == "Recovery"));
        std::fs::remove_file(&path).unwrap();
        host.finish_save().unwrap();
        assert!(!host.save_pending());
        assert!(path.exists());
    }

    #[test]
    fn loop_toggle_is_persisted_undoable_and_noop_safe() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song.json");
        let mut host = HeadlessHost::new(HeadlessHost::empty_project(), Some(path.clone()), vec![]);
        let call = |name: &str, args: Value| {
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}})
                .to_string()
        };
        let run = |host: &mut HeadlessHost, name: &str, args: Value| {
            serve(
                host,
                call(name, args).as_bytes(),
                io::sink(),
                &Outputs::default(),
            )
            .unwrap();
        };
        run(&mut host, "create_track", json!({"name":"Lead"}));
        let original = host.project().clone();
        let depth = host.undo_depth();
        run(&mut host, "transport", json!({"loop_enabled":true}));
        assert_eq!(host.undo_depth(), depth + 1);
        assert!(
            daw_core::Project::load_from_file(&path)
                .unwrap()
                .transport
                .loop_region
                .enabled
        );
        let revision = host.revision();
        let bytes = std::fs::read(&path).unwrap();
        run(&mut host, "transport", json!({"loop_enabled":true}));
        assert_eq!(host.revision(), revision);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        run(&mut host, "undo", json!({}));
        assert_eq!(
            host.project().transport.loop_region,
            original.transport.loop_region
        );
        assert!(
            !daw_core::Project::load_from_file(&path)
                .unwrap()
                .transport
                .loop_region
                .enabled
        );
        run(&mut host, "redo", json!({}));
        assert!(
            daw_core::Project::load_from_file(&path)
                .unwrap()
                .transport
                .loop_region
                .enabled
        );
    }

    #[test]
    fn serve_refuses_overlapping_project_and_output_paths() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song.overdaw.json");
        let original = HeadlessHost::empty_project();
        original.save_to_file_with_overwrite(&path, false).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let mut host = HeadlessHost::new(original, Some(path.clone()), vec![]);
        for outputs in [
            Outputs {
                log: None,
                session: Some(path.clone()),
            },
            Outputs {
                log: Some(path.clone()),
                session: None,
            },
        ] {
            let err = serve(&mut host, std::io::empty(), Vec::new(), &outputs).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
    }

    #[test]
    fn broken_response_still_recovers_an_unsaved_edit() {
        struct Disconnected;
        impl Write for Disconnected {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "client disconnected",
                ))
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "client disconnected",
                ))
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song.json");
        let mut host = HeadlessHost::new(HeadlessHost::empty_project(), Some(path.clone()), vec![]);
        // Another writer publishes a valid but different project after launch.
        let mut external = HeadlessHost::empty_project();
        external.name = "Other editor".to_owned();
        external.save_to_file_with_overwrite(&path, false).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let input = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"create_track","arguments":{"name":"Unsaved lead"}}}"#;
        let error = serve(
            &mut host,
            input.as_bytes(),
            Disconnected,
            &Outputs::default(),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert!(error.to_string().contains("recovered to"), "{error}");
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        let recovery = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|f| f.unwrap().path())
            .find(|p| {
                p.file_name()
                    .is_some_and(|name| name.to_string_lossy().contains(".recovery-"))
            })
            .unwrap();
        let project = daw_core::Project::load_from_file(&recovery).unwrap();
        assert!(project.tracks.iter().any(|t| t.name == "Unsaved lead"));
    }

    #[test]
    fn serves_tools_saves_edits_and_logs_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project.overdaw.json");
        let outputs = Outputs {
            log: Some(dir.path().join("calls.jsonl")),
            session: Some(dir.path().join("session.json")),
        };
        let mut host = HeadlessHost::new(
            HeadlessHost::empty_project(),
            Some(project.clone()),
            Vec::new(),
        );
        let input = [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"resources/read","params":{"uri":"overdaw://guide/beats"}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"create_track","arguments":{"name":"Drums","plugin":"drums"}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"upsert_drum_pattern","arguments":{"track":"Drums","bars":2,"lanes":{"kick":"X...X...X...X..."}}}}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"no_such_tool","arguments":{}}}"#,
            "not json",
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"batch","arguments":{"dry_run":true,"actions":[{"tool":"set_tempo_meter_loop","args":{"bpm":124}}]}}}"#,
        ]
        .join("\n");
        let mut out = Vec::new();
        let s = serve(&mut host, input.as_bytes(), &mut out, &outputs).unwrap();
        let replies: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        // No reply to the notification; one per request and one parse error.
        assert_eq!(replies.len(), 7, "{replies:#?}");
        assert_eq!(replies[5]["error"]["code"], -32700);
        assert_eq!((s.tool_calls, s.errors), (4, 1));

        let saved = daw_core::Project::load_from_file(&project).unwrap();
        assert!(saved.tracks.iter().any(|t| t.name == "Drums"));
        assert_eq!(saved.transport.bpm, 120.0, "the dry run changed nothing");
        let session: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join("session.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(session["pending_preview"], true, "{session:#}");
        assert_eq!(session["failed_by_tool"]["no_such_tool"], 1);
        assert_eq!(session["resources_read"], json!(["overdaw://guide/beats"]));
        assert_eq!(session["beat_report_after_last_edit"], false, "never ran");
        let log = std::fs::read_to_string(dir.path().join("calls.jsonl")).unwrap();
        let entries: Vec<Value> = log
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(entries.len(), 5);
        assert_eq!(entries[1]["tool"], "create_track");
        assert_eq!(entries[1]["args"]["plugin"], "drums");
        assert_eq!(entries[3]["ok"], false);
    }

    #[test]
    fn only_successful_applies_count_and_reading_leaves_the_file_alone() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project.overdaw.json");
        let outputs = Outputs::default();
        let call = |name: &str, args: Value| json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}});
        let mut host = HeadlessHost::new(
            HeadlessHost::empty_project(),
            Some(project.clone()),
            Vec::new(),
        );
        let mut session = Session::default();
        let send = |host: &mut HeadlessHost, session: &mut Session, msg: Value| {
            one(host, msg, session, None, Instant::now(), &outputs).unwrap()
        };
        let stage = call(
            "batch",
            json!({"dry_run":true,"actions":[{"tool":"set_tempo_meter_loop","args":{"bpm":124}}]}),
        );
        send(&mut host, &mut session, stage.clone());
        send(
            &mut host,
            &mut session,
            call("apply_preview", json!({"preview_id":"0123"})),
        );
        let s = session.to_json(&host);
        assert_eq!(s["by_tool"]["apply_preview"], 1);
        assert_eq!(s["previews_applied"], 0, "{s:#}");
        assert_eq!(s["preview_apply_failed"], true);
        assert_eq!(s["pending_preview"], true);

        let staged = send(&mut host, &mut session, stage);
        let text = staged["result"]["content"][0]["text"].as_str().unwrap();
        let id = serde_json::from_str::<Value>(text).unwrap()["preview_id"].clone();
        assert!(id.is_string(), "{staged:#}");
        send(
            &mut host,
            &mut session,
            call("apply_preview", json!({"preview_id":id})),
        );
        let s = session.to_json(&host);
        assert_eq!(s["previews_applied"], 1, "{s:#}");
        assert_eq!(s["preview_apply_failed"], false);
        assert_eq!(host.project().transport.bpm, 124.0);

        // A session that only reads does not touch the song's file.
        std::fs::write(&project, "as it was").unwrap();
        let read = call("beat_report", json!({})).to_string();
        serve(&mut host, read.as_bytes(), io::sink(), &outputs).unwrap();
        assert_eq!(std::fs::read(&project).unwrap(), b"as it was");
    }

    #[test]
    fn session_knows_whether_the_final_version_was_checked() {
        let dir = tempfile::tempdir().unwrap();
        let outputs = Outputs {
            log: None,
            session: Some(dir.path().join("session.json")),
        };
        let call = |id: u32, name: &str, args: &str| {
            format!(
                r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"{name}","arguments":{args}}}}}"#
            )
        };
        let run = |lines: Vec<String>| {
            let mut host = HeadlessHost::new(HeadlessHost::empty_project(), None, Vec::new());
            serve(
                &mut host,
                lines.join("\n").as_bytes(),
                std::io::sink(),
                &outputs,
            )
            .unwrap();
            serde_json::from_str::<Value>(
                &std::fs::read_to_string(dir.path().join("session.json")).unwrap(),
            )
            .unwrap()
        };
        let edit = call(1, "create_track", r#"{"name":"Drums","plugin":"drums"}"#);
        let report = call(2, "beat_report", "{}");
        let s = run(vec![edit.clone(), report.clone()]);
        assert_eq!(s["beat_report_after_last_edit"], true, "{s:#}");
        assert_eq!(s["bounced_after_last_edit"], false);
        let s = run(vec![report.clone(), edit.clone()]);
        assert_eq!(
            s["beat_report_after_last_edit"], false,
            "edited after the check"
        );
        // Mix moves after the check leave it current, but not the bounce.
        let mix = call(3, "set_track_mix", r#"{"track":1,"volume":0.5,"pan":-0.2}"#);
        let bounce = call(4, "bounce_and_analyze", r#"{"range":"song"}"#);
        let s = run(vec![
            edit.clone(),
            report.clone(),
            bounce.clone(),
            mix.clone(),
        ]);
        assert_eq!(s["errors"], 0, "{s:#}");
        assert_eq!(s["beat_report_after_last_edit"], true, "{s:#}");
        assert_eq!(s["bounced_after_last_edit"], false, "{s:#}");
        // A sidechain or section markers added after the check are fine
        // when they raise no new warning; a new note is not.
        let bass = call(6, "create_track", r#"{"name":"Bass"}"#);
        let duck = call(
            7,
            "mount_plugin",
            r#"{"plugin":"compressor","slot":"effect","track":"Bass","sidechain_source":"Drums"}"#,
        );
        let marker = call(
            8,
            "edit_arrangement",
            r#"{"operation":"add","name":"Intro","position":"1.1.1"}"#,
        );
        let note = call(
            9,
            "write_midi_notes",
            r#"{"track":"Bass","clip_start":"1.1.1","clip_length":"1 bars","notes":[{"pitch":"C2","start":"1.1.1","duration":"1/4"}]}"#,
        );
        let s = run(vec![
            edit.clone(),
            bass.clone(),
            report.clone(),
            duck,
            marker,
        ]);
        assert_eq!(s["errors"], 0, "{s:#}");
        assert_eq!(s["beat_report_after_last_edit"], true, "{s:#}");
        let s = run(vec![edit.clone(), bass, report.clone(), note]);
        assert_eq!(s["errors"], 0, "{s:#}");
        assert_eq!(s["beat_report_after_last_edit"], false, "{s:#}");
        // Renaming a track can change its role, so it does count.
        let rename = call(5, "set_track_mix", r#"{"track":1,"name":"808"}"#);
        let s = run(vec![edit.clone(), report.clone(), rename]);
        assert_eq!(s["beat_report_after_last_edit"], false, "{s:#}");
        // A bounce carries a beat_report, so ending on one checks both.
        let s = run(vec![edit.clone(), bounce.clone()]);
        assert_eq!(s["errors"], 0, "{s:#}");
        assert_eq!(s["beat_report_calls"], 0, "{s:#}");
        assert_eq!(s["lint_runs"], 1, "{s:#}");
        assert_eq!(s["beat_report_after_last_edit"], true, "{s:#}");
        assert_eq!(s["bounced_after_last_edit"], true, "{s:#}");
        let s = run(vec![bounce.clone(), edit.clone()]);
        assert_eq!(s["beat_report_after_last_edit"], false, "{s:#}");
    }
}
