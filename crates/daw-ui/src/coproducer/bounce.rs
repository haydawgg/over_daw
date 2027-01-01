//! A bounce belongs to the document snapshot sent to the supervised worker.

use std::sync::{Arc, mpsc};
use std::time::Instant;

use daw_core::Project;
use daw_mcp::protocol::tool_call_response;
use daw_mcp::transport::LiveRpcEnvelope;
use eframe::egui;
use serde_json::{Map, Value, json};

use super::reject;
use crate::DawApp;
use crate::plugin_worker::McpBounce;

pub(super) struct PendingBounce {
    started: Instant,
    pub(super) generation: u64,
    result: mpsc::Receiver<Result<Arc<Value>, String>>,
}

fn comparison(previous: &Value, current: &Value) -> Option<Value> {
    if current["partial"] == true
        || previous["partial"] == true
        || !current["render"].is_object()
        || current["render"] != previous["render"]
    {
        return None;
    }
    let before = &previous["mix"];
    let after = &current["mix"];
    let delta = |key: &str| {
        let diff = after[key].as_f64()? - before[key].as_f64()?;
        Some((diff * 10.0).round() / 10.0)
    };
    Some(json!({
        "before": before, "after": after,
        "production_delta":daw_mcp::analysis::comparison::delta(before,after,[0.,0.]),
        "delta": {
            "peak_dbfs": delta("peak_dbfs"),
            "true_peak_dbtp":delta("true_peak_dbtp"),
            "rms_dbfs": delta("rms_dbfs"),
            "integrated_lufs": delta("integrated_lufs"),
            "crest_factor_db": delta("crest_factor_db"),
        }
    }))
}

impl DawApp {
    /// The last successful report for the open document, including any comparison.
    pub(crate) fn latest_coproducer_bounce(&self) -> Option<Arc<Value>> {
        self.coproducer
            .latest_bounce
            .as_ref()
            .filter(|(generation, _)| *generation == self.doc.generation)
            .map(|(_, report)| Arc::clone(report))
    }

    /// What `get_last_bounce` reports. The HTTP request behind a long
    /// bounce gives up after 75 seconds while the render carries on, so the
    /// finished report has to stay readable here.
    pub(super) fn coproducer_bounce_status(&mut self) -> Value {
        self.poll_coproducer_bounce();
        if let Some(pending) = &self.coproducer.bounce
            && pending.generation == self.doc.generation
        {
            return json!({
                "status": "running",
                "elapsed_secs": pending.started.elapsed().as_secs(),
            });
        }
        if let Some((generation, error)) = &self.coproducer.latest_bounce_error
            && *generation == self.doc.generation
        {
            return json!({"status": "error", "error": error});
        }
        match self.latest_coproducer_bounce() {
            Some(report) => json!({"status": "done", "report": report.as_ref()}),
            None => json!({"status": "none"}),
        }
    }

    pub(super) fn poll_coproducer_bounce(&mut self) {
        let Some(pending) = &self.coproducer.bounce else {
            return;
        };
        let generation = pending.generation;
        let outcome = match pending.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err("Bounce worker stopped before reporting a result".to_owned())
            }
        };
        self.coproducer.bounce = None;
        if generation == self.doc.generation {
            match outcome {
                Ok(report) => self.coproducer.latest_bounce = Some((generation, report)),
                // Keep the last successful baseline for the next comparison.
                Err(error) => self.coproducer.latest_bounce_error = Some((generation, error)),
            }
        }
    }

    pub(super) fn spawn_coproducer_bounce(
        &mut self,
        ctx: &egui::Context,
        env: LiveRpcEnvelope,
        render: impl FnOnce(McpBounce) -> Result<Value, String> + Send + 'static,
    ) {
        if let Err(err) = self.coproducer_mutation_guard() {
            return reject(
                env,
                daw_mcp::protocol::recovery("access_restricted", err, None),
            );
        }
        // A previous worker may have replied since the start of this frame.
        self.poll_coproducer_bounce();
        if let Some(pending) = &self.coproducer.bounce {
            if pending.generation != self.doc.generation {
                return reject(
                    env,
                    "A bounce from the previous project is still finishing; try again shortly"
                        .into(),
                );
            }
            let elapsed = pending.started.elapsed().as_secs();
            return reject(
                env,
                format!(
                    "A Co-Producer bounce is already running ({elapsed}s elapsed); \
                     call get_last_bounce for its report when it finishes"
                ),
            );
        }
        let args = match env.request.params.get("arguments") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(map)) => map.clone(),
            Some(_) => return reject(env, "tool arguments must be a JSON object".into()),
        };

        let failures = self.snapshot_all_clap_states_into_project();
        if let Some(err) = crate::clap_sync::snapshot_abort_message(&failures) {
            return reject(env, err);
        }
        let job = McpBounce {
            project: self.project.clone(),
            origin: self.doc.path.clone(),
            args,
        };
        self.coproducer
            .record_activity("Co-Producer: bounce_and_analyze");
        let wake_ctx = ctx.clone();
        let id = env.request.id.clone().unwrap_or(Value::Null);
        let reply_tx = env.reply_tx.clone();
        let previous = self.latest_coproducer_bounce();
        let (tx, result) = mpsc::channel();
        let generation = self.doc.generation;
        match std::thread::Builder::new()
            .name("overdaw-mcp-bounce".into())
            .spawn(move || {
                let result = render(job).map(|mut report| {
                    let diff = previous
                        .as_ref()
                        .and_then(|before| comparison(before, &report));
                    report["comparison"] = diff.unwrap_or(Value::Null);
                    report
                });
                // Publish either outcome to the UI even when the HTTP caller timed out.
                let _ = tx.send(result.clone().map(Arc::new));
                // Reply directly to the original caller even if the UI changed songs.
                let _ = reply_tx.send(Some(tool_call_response(id, result)));
                wake_ctx.request_repaint();
            }) {
            Ok(_) => {
                self.coproducer.latest_bounce_error = None;
                self.coproducer.bounce = Some(PendingBounce {
                    started: Instant::now(),
                    generation,
                    result,
                })
            }
            Err(err) => reject(env, format!("failed to start offline bounce thread: {err}")),
        }
    }
}

/// The proposal a listening question can be compared on.
#[derive(Clone, Copy)]
pub(super) struct Listen<'a> {
    id: &'a str,
    locked: bool,
    grouped: bool,
}
impl<'a> Listen<'a> {
    pub fn to(p: &'a daw_mcp::tools::BatchPreview) -> Self {
        Self {
            id: p.id(),
            locked: p.combined_range().is_some(),
            grouped: p.grouped(),
        }
    }
    /// One proposal gets a quick listen. Comparing a group also verifies the
    /// rest of the song, and that may replace a proposal with a repaired one.
    fn request(self, cue: &Value) -> Value {
        let mut request = if self.locked {
            json!({"action":"prepare","matched":true})
        } else {
            cue["audition"].clone()
        };
        request["preview_id"] = json!(self.id);
        if !self.locked && self.grouped {
            request["compare_all"] = json!(true);
        }
        request
    }
}

/// Previous and latest refer to completed renders, never live meter values.
/// Present a record of the last render, never claim it describes unrendered edits.
pub(super) fn review_panel(
    ui: &mut egui::Ui,
    project: &Project,
    report: &Value,
    preview: Option<Listen<'_>>,
) -> Option<Value> {
    let review = &report["musical_review"];
    let cues = review["cues"].as_array()?;
    let mut listen = None;
    ui.collapsing(format!("Listening notes · last render ({})", cues.len()), |ui| {
        ui.weak("Listening questions, not a grade. Stage a revision to A/B it against the original.");
        if cues.is_empty() {
            ui.label("No cues in the measured range. That is not a quality verdict.");
        }
        if review["event_coverage_limited"] == true || review["audio_coverage"]["limited"] == true {
            ui.weak("Limited coverage. Unmeasured parts may still need attention.");
        }
        let highlights = review["highlights"].as_array().unwrap_or(cues);
        for (i, cue) in highlights.iter().enumerate() {
            ui.push_id(i, |ui| draw_cue(ui, project, cue, preview, &mut listen));
        }
        let rest: Vec<_> = cues.iter().filter(|c| !highlights.contains(c)).collect();
        if !rest.is_empty() {
            ui.collapsing("More listening questions", |ui| {
                for (i, cue) in rest.into_iter().enumerate() {
                    ui.push_id(i, |ui| draw_cue(ui, project, cue, preview, &mut listen));
                }
            });
        }
    });
    listen
}

fn draw_cue(
    ui: &mut egui::Ui,
    project: &Project,
    cue: &Value,
    preview: Option<Listen<'_>>,
    listen: &mut Option<Value>,
) {
    let label = match cue["code"].as_str() {
        Some("kick_bass_pocket") => "Kick / bass pocket",
        Some("short_hat_choke") => "Short hat accent",
        Some("return_phrase") => "Returning phrase",
        Some("mono_translation") => "Small-speaker balance",
        Some("possible_low_masking") => "Low-end overlap",
        _ => "Listening cue",
    };
    let (position, source, tracks) = cue_evidence(project, cue);
    ui.strong(format!("{position} · {label}"));
    ui.small(format!("{source} · {tracks}"));
    ui.label(cue["listen_for"].as_str().unwrap_or(""));
    if let Some(preview) = preview {
        let caption = if preview.locked {
            "Prepare A/B in locked range"
        } else {
            "Prepare A/B here"
        };
        if ui.add(crate::theme::Button::new(caption).small()).clicked() {
            *listen = Some(preview.request(cue));
        }
    }
}

/// Where a cue is, what it was read from, and the names of its tracks.
pub(super) fn cue_evidence<'a>(
    project: &Project,
    cue: &'a Value,
) -> (&'a str, &'static str, String) {
    let position = cue["position"].as_str().unwrap_or("Passage");
    let source = if cue["source"] == "project_events" {
        "Score"
    } else {
        "Measured stems"
    };
    let tracks = cue["track_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .filter_map(|id| project.track(id))
        .map(|t| t.name.as_str())
        .collect::<Vec<_>>()
        .join(" + ");
    (position, source, tracks)
}

pub(super) fn draw_report(ui: &mut egui::Ui, report: &Value) {
    let range = report["range"].as_str().unwrap_or("Mix");
    let label = if report["partial"] == true {
        format!("Incomplete bounce · {range}")
    } else {
        format!("Latest bounce · {range}")
    };
    ui.collapsing(label, |ui| {
        if let Some(omissions) = report["omissions"].as_array() {
            for omission in omissions {
                if let Some(clips) = omission["clips"].as_array() {
                    for clip in clips {
                        ui.label(format!(
                            "Omitted: {} ({})",
                            clip["name"].as_str().unwrap_or("Clip"),
                            omission["path"].as_str().unwrap_or("unknown file")
                        ));
                    }
                } else if let Some(reason) = omission["reason"].as_str() {
                    ui.label(format!("Omitted: {reason}"));
                }
            }
        }
        let comparison = &report["comparison"];
        let paired = comparison.is_object();
        let measurement = |v: &Value| {
            v.as_f64()
                .map_or_else(|| "—".to_owned(), |n| format!("{n:.1}"))
        };
        egui::Grid::new("bounce-measurements")
            .striped(true)
            .show(ui, |ui| {
                ui.strong("Mix");
                if paired {
                    ui.strong("Previous");
                }
                ui.strong("Latest");
                if paired {
                    ui.strong("Change");
                }
                ui.end_row();
                for (label, key) in [
                    ("Sample peak (dBFS)", "peak_dbfs"),
                    ("True peak (dBTP)", "true_peak_dbtp"),
                    ("RMS (dBFS)", "rms_dbfs"),
                    ("Loudness (LUFS)", "integrated_lufs"),
                    ("Crest (dB)", "crest_factor_db"),
                ] {
                    ui.label(label);
                    if paired {
                        ui.monospace(measurement(&comparison["before"][key]));
                    }
                    ui.monospace(measurement(&report["mix"][key]));
                    if paired {
                        ui.monospace(
                            comparison["delta"][key]
                                .as_f64()
                                .map_or_else(|| "—".to_owned(), |n| format!("{n:+.1}")),
                        );
                    }
                    ui.end_row();
                }
            });
        let bands = &report["mix"]["spectral_balance"];
        ui.collapsing("Frequency balance", |ui| {
            for (name, key) in [
                ("20–60 Hz", "sub_20_60_hz_pct"),
                ("60–250 Hz", "bass_60_250_hz_pct"),
                ("250–500 Hz", "low_mid_250_500_hz_pct"),
                ("500 Hz–2 kHz", "mid_500_2k_hz_pct"),
                ("2–6 kHz", "presence_2k_6k_hz_pct"),
                ("6–20 kHz", "air_6k_20k_hz_pct"),
            ] {
                if let Some(pct) = bands[key].as_f64() {
                    ui.add(
                        egui::ProgressBar::new(pct as f32 / 100.)
                            .text(format!("{name} · {pct:.1}%")),
                    );
                }
            }
        });
        if !paired {
            ui.weak("Bounce again with the same range and settings to compare.");
        }
        let coverage = &report["stem_coverage"];
        if coverage["enabled"] == true {
            let scope = coverage["scope"].as_str().unwrap_or("tracks");
            let scope_label = match scope {
                "buses" => "Bus taps",
                "selected" => "Selected taps",
                _ => "Tracks",
            };
            let offset = coverage["offset"].as_u64().unwrap_or(0);
            let status = coverage["status"].as_str().unwrap_or("");
            if offset > 0 || matches!(status, "page_complete" | "page_with_failures") {
                ui.small(format!(
                    "{scope_label} measured {} of {} (offset {offset}) · {} failed · {status}",
                    coverage["measured"], coverage["eligible"], coverage["failed"]
                ));
            } else {
                ui.small(format!(
                    "{scope_label} measured {} of {} · {} skipped · {} failed",
                    coverage["measured"],
                    coverage["eligible"],
                    coverage["skipped"],
                    coverage["failed"]
                ));
            }
            if scope == "buses" {
                let total_sources = coverage["eligible_source_tracks"].as_u64().unwrap_or(0);
                let unmeasured = coverage["unmeasured_source_ids"]
                    .as_array()
                    .map_or(0, Vec::len);
                let uncovered = coverage["uncovered_direct_source_ids"]
                    .as_array()
                    .map_or(0, Vec::len);
                if uncovered > 0 {
                    ui.small(format!(
                        "{total_sources} source tracks ({unmeasured} unmeasured; {uncovered} bypass measured buses)"
                    ));
                } else {
                    ui.small(format!(
                        "{total_sources} source tracks ({unmeasured} unmeasured)"
                    ));
                }
            }
            if status == "budget_exhausted" {
                let master_label = if report["partial"] == true {
                    "Incomplete bounce published (media omitted)."
                } else {
                    "Master rendered."
                };
                let unmeasured_label = match scope {
                    "buses" => "buses",
                    "selected" => "selected taps",
                    _ => "tracks",
                };
                ui.weak(format!(
                    "{master_label} Optional stem analysis reached its time budget; unmeasured {unmeasured_label} are not silent."
                ));
            }
            if let Some(next) = coverage["next_offset"].as_u64() {
                ui.small(format!("Next diagnostic page: offset {next} (or request the reported pending IDs)."));
            }
        } else {
            ui.small("Diagnostic stem analysis was off for this bounce.");
        }
        for message in report["diagnostics"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            ui.colored_label(crate::theme::role::SOLO, message);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coproducer::tests::{finish, submit};
    use crate::project_files::ProjectAction;

    #[test]
    fn a_cue_only_listens_to_one_proposal_but_compares_a_group() {
        let cue = json!({"position":"2:1:000","source":"rendered_stems","track_ids":[1],
            "audition":{"action":"prepare","start":"3840t","bars":1,"matched":true}});
        let one = Listen {
            id: "a",
            locked: false,
            grouped: false,
        };
        let request = one.request(&cue);
        assert_eq!(request["preview_id"], "a");
        assert_eq!(request["bars"], 1);
        // Verifying may swap in a repaired proposal: never from "listen here".
        assert!(request.get("compare_all").is_none());
        let group = Listen {
            grouped: true,
            ..one
        };
        assert_eq!(group.request(&cue)["compare_all"], true);
        let locked = Listen {
            locked: true,
            ..group
        };
        assert!(locked.request(&cue).get("start").is_none());

        let mut project = Project::default();
        let bass = project.add_track("Bass").unwrap();
        let cue = json!({"position":"2:1:000","source":"project_events","track_ids":[bass,9999]});
        assert_eq!(
            cue_evidence(&project, &cue),
            ("2:1:000", "Score", "Bass".to_owned())
        );
    }

    fn report(peak: f64) -> Value {
        json!({
            "render": {
                "range": "Loop Region", "start_tick": 0, "end_tick": 960,
                "start_sample": 0, "end_sample": 24000,
                "sample_rate": 48000, "frames": 48000, "format": "float32",
                "tail_secs": 0.5, "auto_plugin_tail": false,
            },
            "mix": {"peak_dbfs": peak, "rms_dbfs": -16.0, "integrated_lufs": null},
        })
    }

    #[test]
    fn comparison_requires_the_same_bounds_and_effective_settings() {
        let previous = report(-4.2);
        let mut changed = report(-2.0);
        for (key, value) in [
            ("range", json!("Full Song")),
            ("start_tick", json!(120)),
            ("end_tick", json!(1080)),
            ("start_sample", json!(6000)),
            ("end_sample", json!(30000)),
            ("sample_rate", json!(44100)),
            ("frames", json!(48001)),
            ("format", json!("pcm24")),
            ("tail_secs", json!(0.0)),
            ("auto_plugin_tail", json!(true)),
        ] {
            changed["render"][key] = value;
            assert!(comparison(&previous, &changed).is_none(), "{key}");
            changed["render"][key] = previous["render"][key].clone();
        }
        changed["mix"]["integrated_lufs"] = json!(-12.5);
        let diff = comparison(&previous, &changed).unwrap();
        assert_eq!(diff["delta"]["peak_dbfs"], 2.2);
        assert_eq!(diff["delta"]["rms_dbfs"], 0.0);
        assert!(diff["delta"]["integrated_lufs"].is_null());
    }

    #[test]
    fn a_bounce_finishing_after_new_song_only_replies_to_its_original_client() {
        let ctx = egui::Context::default();
        let mut app = DawApp::new();
        app.coproducer.enabled = true;
        app.ensure_coproducer_at(&ctx, || None);

        // Use the live HTTP transport and hold the renderer until the switch.
        let start = |app: &mut DawApp| {
            let client = submit(app, "bounce_and_analyze", json!({}));
            let env = app
                .coproducer
                .rpc_rx
                .as_ref()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            assert!(env.try_start());
            let (release, wait) = mpsc::channel();
            app.spawn_coproducer_bounce(&ctx, env, move |_| wait.recv().unwrap());
            (client, release)
        };
        let response = |app: &mut DawApp, client| {
            let result = finish(app, &ctx, client);
            app.poll_coproducer_bounce();
            assert_eq!(result["isError"], false, "{result}");
            serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap()
        };

        let (client, release) = start(&mut app);
        release.send(Ok(report(-4.0))).unwrap();
        let first = response(&mut app, client);
        assert!(first["comparison"].is_null());
        assert_eq!(*app.latest_coproducer_bounce().unwrap(), first);

        let (client, release) = start(&mut app);
        app.request_project_action(ProjectAction::New, 1.0);
        app.ensure_coproducer_at(&ctx, || None);
        assert!(app.latest_coproducer_bounce().is_none());
        release.send(Ok(report(-2.0))).unwrap();
        let old = response(&mut app, client);
        assert_eq!(old["comparison"]["before"], first["mix"]);
        assert_eq!(old["comparison"]["after"], old["mix"]);
        assert_eq!(old["comparison"]["delta"]["peak_dbfs"], 2.0);
        assert!(app.latest_coproducer_bounce().is_none());

        let (client, release) = start(&mut app);
        release.send(Ok(report(-1.0))).unwrap();
        let new = response(&mut app, client);
        assert!(new["comparison"].is_null());
        assert_eq!(*app.latest_coproducer_bounce().unwrap(), new);

        let (client, release) = start(&mut app);
        release.send(Err("render failed".into())).unwrap();
        assert_eq!(finish(&mut app, &ctx, client)["isError"], true);
        let (client, release) = start(&mut app);
        release.send(Ok(report(-3.0))).unwrap();
        let compared = response(&mut app, client);
        assert_eq!(compared["comparison"]["before"], new["mix"]);
        assert_eq!(compared["comparison"]["delta"]["peak_dbfs"], -2.0);
        assert_eq!(*app.latest_coproducer_bounce().unwrap(), compared);
    }

    #[test]
    fn get_last_bounce_reports_a_render_that_outlived_its_request() {
        let ctx = egui::Context::default();
        let mut app = DawApp::new();
        app.coproducer.enabled = true;
        app.ensure_coproducer_at(&ctx, || None);
        let status = |app: &mut DawApp| {
            let client = submit(app, "get_last_bounce", json!({}));
            let result = finish(app, &ctx, client);
            assert_eq!(result["isError"], false, "{result}");
            serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap()
        };
        assert_eq!(status(&mut app)["status"], "none");

        let start = |app: &mut DawApp| {
            let client = submit(app, "bounce_and_analyze", json!({}));
            let mut env = app
                .coproducer
                .rpc_rx
                .as_ref()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            assert!(env.try_start());
            // Exercise an actual abandoned reply channel, not just a detached
            // JoinHandle (which leaves the original HTTP worker listening).
            let (reply, abandoned) = mpsc::channel();
            env.reply_tx = reply;
            let (release, wait) = mpsc::channel();
            app.spawn_coproducer_bounce(&ctx, env, move |_| wait.recv().unwrap());
            drop(abandoned);
            let (code, bytes) = client.join().unwrap();
            assert_eq!(code, 200);
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap()["error"]["code"],
                -32003
            );
            release
        };
        let completed = |app: &mut DawApp| {
            let deadline = Instant::now() + std::time::Duration::from_secs(60);
            loop {
                let state = status(app);
                if state["status"] != "running" {
                    break state;
                }
                assert!(Instant::now() < deadline, "worker did not finish");
            }
        };

        let release = start(&mut app);
        assert_eq!(status(&mut app)["status"], "running");
        release.send(Ok(report(-4.0))).unwrap();
        let done = completed(&mut app);
        assert_eq!(done["status"], "done");
        assert_eq!(done["report"]["mix"], report(-4.0)["mix"]);

        let release = start(&mut app);
        assert_eq!(status(&mut app)["status"], "running");
        release.send(Err("boom".to_owned())).unwrap();
        assert_eq!(
            completed(&mut app),
            json!({"status":"error","error":"boom"})
        );

        let release = start(&mut app);
        assert_eq!(status(&mut app)["status"], "running");
        release.send(Ok(report(-2.0))).unwrap();
        let recovered = completed(&mut app);
        assert_eq!(recovered["status"], "done");
        assert_eq!(
            recovered["report"]["comparison"]["before"],
            done["report"]["mix"]
        );
    }

    #[test]
    fn lost_worker_reports_an_error_only_to_the_document_that_started_it() {
        let mut app = DawApp::new();
        let start = |app: &mut DawApp| {
            let (tx, result) = mpsc::channel();
            app.coproducer.bounce = Some(PendingBounce {
                started: Instant::now(),
                generation: app.doc.generation,
                result,
            });
            tx
        };
        let tx = start(&mut app);
        drop(tx);
        let status = app.coproducer_bounce_status();
        assert_eq!(status["status"], "error");
        assert!(status["error"].as_str().is_some_and(|s| !s.is_empty()));
        let tx = start(&mut app);
        app.request_project_action(ProjectAction::New, 1.0);
        assert_eq!(app.coproducer_bounce_status(), json!({"status":"none"}));
        drop(tx);
        assert_eq!(app.coproducer_bounce_status(), json!({"status":"none"}));
    }
}
