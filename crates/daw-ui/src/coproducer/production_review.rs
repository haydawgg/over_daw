//! The session job belongs to both MCP and the musician. Reuse the normal
//! proposal and comparison paths, including freshness and approval checks.
use super::*;

/// Whether a failed plug-in is missing from the measured mix.
fn mix_incomplete(report: &Value) -> bool {
    report["not_measured"]
        .as_array()
        .is_some_and(|gaps| gaps.iter().any(|gap| gap["missing_from_mix"] == true))
}

/// The answer first: how many things to look at, then what was covered. An
/// unfinished check never reads as a clean one.
fn verdict(report: &Value, measured: usize, eligible: u64) -> (String, String) {
    let production = &report["musical_review"]["production"];
    let listed = production["findings"].as_array().map_or(0, Vec::len) as u64;
    let found = production["total"].as_u64().unwrap_or(0).max(listed);
    let partial = report["partial"] == true
        || (measured as u64) < eligible
        || report["musical_review"]["audio_coverage"]["limited"] == true
        || report["musical_review"]["event_coverage_limited"] == true;
    let over = report["mix"]["true_peak_dbtp"]
        .as_f64()
        .is_some_and(|db| db > 0.);
    // Levels that leave out a plug-in say nothing about the real mix.
    let over = over && !mix_incomplete(report);
    let headline = match (found + u64::from(over), partial) {
        (0, _) if eligible == 0 => "No tracks to compare".to_owned(),
        (0, true) if measured == 0 => "Nothing could be measured".to_owned(),
        (0, false) => "Nothing stood out".to_owned(),
        (0, true) => "Nothing stood out so far".to_owned(),
        (1, _) => "1 thing to check".to_owned(),
        (n, _) => format!("{n} things to check"),
    };
    let covered = if (measured as u64) < eligible {
        format!("{measured} of {eligible} tracks measured")
    } else {
        format!("{} measured", theme::counted(measured, "track"))
    };
    let shown = if found > listed {
        format!(" · first {listed} shown")
    } else {
        String::new()
    };
    let detail = match report["range"].as_str() {
        Some(range) => format!("{range} · {covered}{shown}"),
        None => format!("{covered}{shown}"),
    };
    let peak = if over {
        " · the mix peaks over 0 dB"
    } else {
        ""
    };
    let limit = if partial { " · limited coverage" } else { "" };
    (headline, detail + peak + limit)
}

impl DawApp {
    fn production_tool(&mut self, name: &str, args: Value) -> Result<Value, String> {
        let ui_time = self.last_ui_time;
        daw_mcp::tools::call_tool(&mut DawAppMcpAdapter { app: self, ui_time }, name, &args)
    }
    pub(super) fn draw_production_review(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.strong("Production review");
        let rev = (self.doc.generation, self.edits.history().revision());
        let latest = self.coproducer.memory.analysis.latest(rev);
        let mut action = None;
        let mut fix = None;
        let mut seek = None;
        let pending = latest
            .as_ref()
            .is_some_and(|(s, _)| s["status"] == "pending");
        if !pending {
            ui.horizontal_wrapped(|ui| {
                for (label, range) in [("Check song", "song"), ("Check loop", "loop")] {
                    if ui.button(label).clicked() {
                        action = Some(json!({"action":"start","range":range}));
                    }
                }
                if self.coproducer_history_guard(true).is_ok()
                    && ui.button("Undo last AI edit").clicked()
                    && let Err(e) = self.production_tool("undo", json!({}))
                {
                    self.coproducer.last_error = Some(e);
                }
            });
        }
        if let Some((status, report)) = latest {
            let id = &status["job_id"];
            let state = status["status"].as_str().unwrap_or_default();
            let count = status["measured_ids"].as_array().map_or(0, Vec::len);
            let all = status["eligible"].as_u64().unwrap_or(0);
            if pending {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(250));
                let caption = if self.recording.timing_locked() {
                    "Carries on when you finish recording".into()
                } else if all == 0 {
                    "Checking the master…".into()
                } else {
                    format!(
                        "{count} of {all} tracks · {:.0}s",
                        status["elapsed_seconds"].as_f64().unwrap_or_default()
                    )
                };
                ui.add(egui::ProgressBar::new(count as f32 / all.max(1) as f32).text(caption));
                if ui.button("Cancel analysis").clicked() {
                    action = Some(json!({"action":"cancel","job_id":id}));
                }
            } else if state == "stale" {
                ui.weak("The project changed. Check the section again.");
                if ui.button("Recheck same passage").clicked() {
                    action = Some(json!({"action":"recheck","job_id":id}));
                }
            } else {
                if state != "complete" {
                    ui.small(format!("{count} of {all} tracks · {state}"));
                }
                if let Some(e) = status["error"].as_str() {
                    ui.colored_label(theme::role::DANGER, e);
                }
                if matches!(state, "failed" | "cancelled") && ui.button("Resume analysis").clicked()
                {
                    action = Some(json!({"action":"resume","job_id":id}));
                }
            }
            if let Some(ids) = status["outstanding_ids"]
                .as_array()
                .filter(|ids| !ids.is_empty())
                && state != "stale"
            {
                let title = if pending {
                    "Still to measure"
                } else {
                    "Not measured"
                };
                ui.collapsing(title, |ui| {
                    for track in ids
                        .iter()
                        .filter_map(Value::as_u64)
                        .filter_map(|id| self.project.track(id))
                    {
                        ui.small(&track.name);
                    }
                });
            }
            if let Some(report) = report {
                let (headline, detail) = verdict(&report, count, all);
                ui.label(theme::heading(headline));
                ui.label(detail);
                for gap in report["not_measured"].as_array().into_iter().flatten() {
                    ui.colored_label(
                        theme::role::SOLO,
                        gap["message"].as_str().unwrap_or_default(),
                    )
                    .on_hover_text(gap["reason"].as_str().unwrap_or_default());
                }
                if mix_incomplete(&report) {
                    ui.label(
                        "The mix levels below leave that out, so don't judge loudness by them.",
                    );
                }
                ui.weak("Last rendered snapshot · listen in context before changing a layer.");
                let review = &report["musical_review"];
                if let Some(questions) = review["highlights"].as_array().filter(|q| !q.is_empty()) {
                    ui.label(theme::micro_heading("Listen for"));
                    for cue in questions {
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
                            .filter_map(|id| self.project.track(id))
                            .map(|t| t.name.as_str())
                            .collect::<Vec<_>>()
                            .join(" + ");
                        if ui.link(format!("{position} · {tracks}")).clicked() {
                            seek = cue["range_ticks"][0].as_u64();
                        }
                        ui.small(format!(
                            "{source} · {}",
                            cue["listen_for"].as_str().unwrap_or_default()
                        ));
                    }
                }
                ui.push_id("job-mix", |ui| bounce::draw_report(ui, &report));
                if review["production"]["sustained_overlaps_checked"] == false
                    && review["production"]["pairs_checked"]
                        .as_u64()
                        .is_some_and(|n| n > 0)
                {
                    ui.weak("Too long to check for overlapping sounds at once. Loop a section and choose Check loop.");
                }
                for (i, cue) in review["production"]["findings"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    ui.push_id((id.as_str(),i),|ui|{
                        let title=cue["type"].as_str().unwrap_or("listening cue").replace('_'," ");
                        let at=cue["start_seconds"].as_f64().unwrap_or_default();
                        let tracks=cue["tracks"].as_array().into_iter().flatten().filter_map(Value::as_u64).filter_map(|id|self.project.track(id)).map(|t|t.name.as_str()).collect::<Vec<_>>().join(" + ");
                        ui.horizontal_wrapped(|ui|{
                            if ui.link(format!("{at:.2}s · {}",cue["positions"][0].as_str().unwrap_or(""))).clicked(){seek=cue["range_ticks"][0].as_u64();}
                            ui.strong(title);
                        });
                        ui.small(tracks);
                        ui.label(cue["listen_for"].as_str().unwrap_or_default());
                        if let Some(b)=cue["frequency_hz"].as_array(){
                            ui.small(format!("{}–{} Hz · {} confidence",b[0],b[1],cue["confidence"].as_str().unwrap_or("limited")));
                        }
                        ui.collapsing("Why this came up",|ui|{
                            if let Some(data)=cue["evidence"].as_object(){
                                for (key,v) in data{
                                    if let Some(n)=v.as_f64(){ui.small(format!("{}  {n:.1}",key.replace('_'," ")));}
                                }
                            }
                            ui.weak(cue["limitations"].as_str().unwrap_or_default());
                        });
                        if state=="complete"&&cue["suggestion"]["action"]=="dynamic_eq"{
                            let key=ui.scope_id().with("depth");
                            let mut depth=ui.data(|d|d.get_temp::<f32>(key)).unwrap_or(2.5);
                            ui.add(theme::ValueSlider::new(&mut depth,0.5..=6.).text("Max cut").suffix(" dB").fixed_decimals(1).step_by(0.1));
                            ui.data_mut(|d|d.insert_temp(key,depth));
                            if ui.button("Preview this cut").clicked(){
                                let mut args=json!({"workflow":"harshness","target_track":cue["tracks"][0],"maximum_reduction_db":depth,"frequency_hz":cue["frequency_hz"]});
                                if args["frequency_hz"][1].as_u64().is_some_and(|v|v>18000) {
                                    args["frequency_hz"][1]=json!(18000);
                                }
                                if cue["tracks"][1].is_number(){args["trigger_track"]=cue["tracks"][1].clone();args["workflow"]=json!("duck");}
                                fix=Some((id.clone(),args,cue["audition"].clone()));
                            }
                        }
                        ui.separator();
                    });
                }
                if let Some(rows) = review["sections"].as_array() {
                    ui.collapsing("Energy by section", |ui| {
                        for row in rows {
                            if let Some(db) = row["rms_dbfs"].as_f64() {
                                ui.add(
                                    egui::ProgressBar::new(((db as f32 + 60.) / 60.).clamp(0., 1.))
                                        .text(format!(
                                            "{} · {db:.1} dB RMS",
                                            row["name"].as_str().unwrap_or("Section")
                                        )),
                                );
                            }
                        }
                    });
                }
                if let Some(rows) = review["musicianship"]["groove"]["instruments"].as_array() {
                    ui.collapsing("Groove · early to late", |ui| {
                        ui.weak("The middle is the straight sixteenth grid.");
                        for row in rows {
                            let n = row["mean_offset_ms"].as_f64().unwrap_or_default();
                            let label = row["instrument"].as_str().unwrap_or("Part");
                            ui.add(
                                egui::ProgressBar::new((0.5 + n as f32 / 100.).clamp(0., 1.))
                                    .text(format!("{label} · {n:+.1} ms")),
                            );
                        }
                    });
                }
            }
        }
        if let Some(tick) = seek
            && self.recording.session.is_none()
        {
            let tx = self.audio.engine.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .issue_seek_tick(tick, &mut self.project.transport, tx);
        }
        if let Some(args) = action {
            self.coproducer.last_error = self.production_tool("analysis_job", args).err();
            ui.ctx().request_repaint();
        }
        if let Some((id, args, mut listen)) = fix {
            let result = self
                .production_tool("analysis_job", json!({"action":"result","job_id":id}))
                .and_then(|verified| {
                    if verified["status"] != "complete" {
                        return Err("Media changed. Analyze this passage again.".to_owned());
                    }
                    self.production_tool("stage_mix", args)
                })
                .and_then(|proposal| {
                    listen["preview_id"] = proposal["preview_id"].clone();
                    self.audition(ui.ctx(), &listen)
                });
            self.coproducer.last_error = result.err();
        }
        if let Some(reference) = &self.coproducer.reference {
            let blind = reference.is_blind();
            let actions: &[&str] = if blind {
                &["a", "b", "reveal", "stop"]
            } else {
                &["current", "reference", "stop"]
            };
            if let Some(a) = reference.revealed_choice() {
                ui.label(format!("A was the {a}."));
            }
            ui.horizontal_wrapped(|ui| {
                for &label in actions {
                    if ui.button(label.to_uppercase()).clicked() {
                        match self.compare_reference(ui.ctx(), &json!({"action":label})) {
                            Ok(v) if v["a_is"].is_string() => self
                                .coproducer
                                .record_activity(format!("A was {}", v["a_is"])),
                            Err(e) => self.coproducer.last_error = Some(e),
                            _ => {}
                        }
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_verdict_counts_findings_and_never_calls_a_partial_check_clean() {
        let report = |findings: usize, partial: bool| {
            json!({"range":"Loop Region","partial":partial,"musical_review":{"production":{
                "findings":vec![json!({}); findings],"total":findings}}})
        };
        let head = |report: &Value, measured| verdict(report, measured, 4).0;
        assert_eq!(head(&report(0, false), 4), "Nothing stood out");
        assert_eq!(head(&report(0, false), 2), "Nothing stood out so far");
        assert_eq!(head(&report(0, true), 4), "Nothing stood out so far");
        assert_eq!(head(&report(1, false), 4), "1 thing to check");
        assert_eq!(head(&report(3, false), 4), "3 things to check");
        assert_eq!(
            verdict(&report(0, false), 4, 4).1,
            "Loop Region · 4 tracks measured"
        );
        let mut hot = report(0, false);
        hot["mix"]["true_peak_dbtp"] = json!(0.4);
        assert_eq!(head(&hot, 4), "1 thing to check");
        assert!(verdict(&hot, 4, 4).1.ends_with("peaks over 0 dB"));
        assert_eq!(verdict(&report(0, false), 0, 0).0, "No tracks to compare");
        let mut capped = report(2, false);
        capped["musical_review"]["production"]["total"] = json!(9);
        let (headline, detail) = verdict(&capped, 4, 4);
        assert_eq!(headline, "9 things to check");
        assert!(detail.ends_with("first 2 shown"), "{detail}");
    }

    #[test]
    fn review_stage_listen_commit_and_undo() {
        let ctx = egui::Context::default();
        let mut app = DawApp::new();
        app.coproducer.read_only = false;
        app.project = Project::demo_4bar();
        let original = app.project.clone();
        let target = app.project.tracks[0].id;
        let id = app
            .production_tool(
                "analysis_job",
                json!({"action":"start","start_tick":0,"end_tick":3840,"tail_secs":0}),
            )
            .unwrap()["job_id"]
            .clone();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        loop {
            let job = app
                .production_tool("analysis_job", json!({"action":"result","job_id":id}))
                .unwrap();
            if job["status"] != "pending" {
                assert_eq!(job["status"], "complete", "{job}");
                assert!(
                    !job["report"]["musical_review"]["production"]["profiles"]
                        .as_array()
                        .unwrap()
                        .is_empty()
                );
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let edit=app.production_tool("stage_mix",json!({"workflow":"harshness","target_track":target,"frequency_hz":[150,700],"maximum_reduction_db":3,"threshold_db":-65})).unwrap();
        let preview = &edit["preview_id"];
        assert_eq!(original, app.project);
        app.audition_with(&ctx,&json!({"action":"prepare","preview_id":preview,"start":"1.1.1","bars":1,"matched":true}),
            |job,_|daw_mcp::analysis::bounce_and_analyze_project(&job.project,None,&job.args)).unwrap();
        loop {
            let result = app
                .audition(&ctx, &json!({"action":"status","preview_id":preview}))
                .unwrap();
            if result["status"] != "rendering" {
                assert_eq!(result["status"], "ready", "{result}");
                let change = &result["comparison"]["directions"][0]["before_after"];
                assert!(change["matched_rms_db"].is_number(), "{change}");
                assert!(
                    change["source_true_peak_db"].as_f64().unwrap().abs() > 0.01,
                    "{change}"
                );
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(original, app.project);
        app.production_tool("apply_preview", json!({"preview_id":preview}))
            .unwrap();
        assert_ne!(original, app.project);
        assert_eq!(
            app.production_tool("analysis_job", json!({"action":"result","job_id":id}))
                .unwrap()["status"],
            "stale"
        );
        app.production_tool("undo", json!({})).unwrap();
        assert_eq!(original, app.project);
    }

    /// Checks a one-bar section, plays two seconds of the song, then stages a
    /// cut from the finished check the way **Preview this cut** does.
    #[test]
    fn playback_keeps_a_check_of_automated_plugins_current() {
        let mut app = DawApp::new();
        app.coproducer.read_only = false;
        app.project = Project::demo_4bar();
        let track = app.project.track_mut(app.project.tracks[0].id).unwrap();
        track.clap_effects.push(daw_core::ClapPluginConfig {
            bundle_path: daw_core::BUILTIN_CLAP_BUNDLE.to_owned(),
            plugin_id: daw_core::BUILTIN_DELAY_ID.to_owned(),
            ..Default::default()
        });
        let mut lane = daw_core::AutomationLane {
            enabled: true,
            points: vec![],
        };
        lane.insert_point(0, 0.1);
        lane.insert_point(3840, 0.9);
        track.param_automation.push(daw_core::ParamLane {
            plugin_uid: 0,
            slot: 1,
            param_id: 1,
            name: "Feedback".into(),
            min: 0.,
            max: 0.95,
            stepped: false,
            lane,
        });
        app.project.normalize_plugin_refs();
        let mut engine = crate::edit::tests::attach_engine(&mut app);
        app.sync_clap_plugins_at_rate(48_000, None, false);
        app.sync_sequence_to_engine();
        let mut audio = vec![0f32; 1024];
        engine.render_interleaved_f32(&mut audio, 2);
        app.drain_clap_garbage();

        let args = json!({"action":"start","start_tick":0,"end_tick":1920,"tail_secs":0,"analyze_tracks":false});
        let id = app.production_tool("analysis_job", args).unwrap()["job_id"].clone();
        let result = |app: &mut DawApp| {
            app.production_tool("analysis_job", json!({"action":"result","job_id":id}))
                .unwrap()["status"]
                .clone()
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while result(&mut app) == "pending" {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(result(&mut app), "complete");

        let slot_state = |app: &DawApp| app.project.tracks[0].clap_effects[0].state_blob.clone();
        let before = slot_state(&app);
        app.send_command(daw_core::Command::SetPlaying(true));
        for _ in 0..200 {
            engine.render_interleaved_f32(&mut audio, 2);
            app.drain_clap_garbage();
        }
        app.send_command(daw_core::Command::SetPlaying(false));
        engine.render_interleaved_f32(&mut audio, 2);
        assert_eq!(result(&mut app), "complete", "only playback happened");
        assert_ne!(before, slot_state(&app), "the lane moved the saved value");

        // The lane itself, and values it doesn't drive, still count.
        let played = app.project.clone();
        app.project.tracks[0].param_automation[0].lane.points[1].value = 0.2;
        assert_eq!(result(&mut app), "stale", "the automation was edited");
        app.project = played;
    }
}
