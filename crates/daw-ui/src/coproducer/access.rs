//! Access restrictions belong to the live client boundary. The desktop still
//! commits through accept_reviewed_preview with its ordinary freshness checks.
use super::*;
use daw_mcp::protocol::JsonRpcRequest;

impl CoProducerState {
    pub(super) fn access_mode(&self) -> &'static str {
        if self.read_only {
            "read_only"
        } else if self.propose_only {
            "propose_only"
        } else {
            "edit"
        }
    }

    // New tools are denied in Propose only until their effects have been reviewed.
    pub(super) fn authorize_client(&self, req: &JsonRpcRequest) -> Result<(), String> {
        let trial = self.trial.is_some();
        if req.method == "tools/call"
            && matches!(
                req.params["name"].as_str(),
                Some("listen_to_project" | "listen_to_track" | "listen_to_preview")
            )
        {
            return if self.share_audio && !self.read_only && !trial {
                Ok(())
            } else {
                Err("Audio sharing unavailable. Use local analyze_performance or enable sharing in Co-Producer Setup outside Read-Only Lock and local trials.".into())
            };
        }
        if req.method == "tools/call" && req.params["name"] == "view_audio" {
            return if self.share_images && !self.read_only && !trial {
                Ok(())
            } else {
                Err("Image sharing unavailable. Use analysis_job results or ask the musician to enable Share pictures of the sound in Co-Producer Setup, outside Read-Only Lock and local trials.".into())
            };
        }
        // The tools check the lock before they write to the song. Pending
        // proposals are the musician's to keep or discard while it is on.
        if self.read_only && req.method == "tools/call" && req.params["name"] == "discard_preview" {
            return Err("Co-Producer is currently in Read-Only Lock mode. Only the musician can discard a proposal in OverDAW.".into());
        }
        if (self.read_only || trial)
            && req.method == "tools/call"
            && req.params["name"] == "analysis_job"
            && matches!(
                req.params["arguments"]["action"].as_str(),
                Some("start" | "resume" | "recheck")
            )
        {
            return Err(
                "Client rendering is locked during Read-Only Lock or a local comparison.".into(),
            );
        }
        if !(self.propose_only || trial) || req.method != "tools/call" {
            return Ok(());
        }
        let args = &req.params["arguments"];
        let allowed = match req.params["name"].as_str().unwrap_or_default() {
            "get_overdaw_context"
            | "get_session_overview"
            | "get_musical_context"
            | "get_clip_detail"
            | "get_audio_clip_detail"
            | "get_clip_edit_scope"
            | "list_sections"
            | "list_clip_takes"
            | "list_midi_expression"
            | "list_plugins"
            | "list_plugin_params"
            | "get_recording_status"
            | "get_live_meters"
            | "get_scale_tones"
            | "suggest_phrase_contour"
            | "beat_report"
            | "analyze_harmony"
            | "inspect_midi_file"
            | "search_samples"
            | "get_preview_status"
            | "analyze_motifs"
            | "get_musical_memory"
            | "analyze_song_structure"
            | "analyze_energy_curve"
            | "plan_arrangement"
            | "compare_alternatives"
            | "critique_performance"
            | "analyze_performance"
            | "analysis_job"
            | "get_last_bounce" => true,
            "compare_reference" => {
                args["action"] != "save_report" && (!trial || args["action"] == "status")
            }
            "session_journal" => args["operation"] == "read",
            "audition_preview" if trial => args["action"] == "status",
            "audition_preview" => matches!(
                args["action"].as_str(),
                Some(
                    "prepare"
                        | "status"
                        | "original"
                        | "proposed"
                        | "stop"
                        | "stop_playback"
                        | "parts"
                        | "solo"
                )
            ),
            _ if trial => false,
            // These standalone tools are always staged with keep_previous.
            "revise_dynamics"
            | "develop_motif"
            | "stage_performance"
            | "stage_ensemble"
            | "stage_mix"
            | "choose_clip_take"
            | "edit_midi_expression"
            | "write_pitch_glide"
            | "load_sampler_instrument"
            | "place_arrangement_clips"
            | "combine_directions" => true,
            "import_midi_clip" => self.preview.is_none(),
            "batch" if args["dry_run"] == true && args.get("preview_id").is_none() => {
                if self.preview.is_some() && args["keep_previous"] != true {
                    return Err(
                        "Propose only · set keep_previous:true to retain the existing choices."
                            .into(),
                    );
                }
                true
            }
            _ => false,
        };
        if allowed {
            Ok(())
        } else if trial {
            Err("Finish the local comparison in OverDAW first.".into())
        } else {
            Err("Propose only · use a dry-run batch with keep_previous:true for edits. The musician controls Apply, Discard, transport and file writes in OverDAW.".into())
        }
    }
}

impl DawApp {
    pub(super) fn draw_client_access(&mut self, ui: &mut egui::Ui) {
        let mut mode = self.coproducer.access_mode();
        ui.horizontal_wrapped(|ui| {
            ui.label("AI access");
            crate::theme::segmented(
                ui,
                "ai_access",
                &mut mode,
                &[
                    ("read_only", "Read-Only Lock"),
                    ("propose_only", "Propose only"),
                    ("edit", "Edit"),
                ],
                crate::theme::Size::Small,
            );
        });
        if mode != self.coproducer.access_mode() {
            // Don't install a repair or revision requested with older permissions.
            if self
                .coproducer
                .audition
                .as_ref()
                .is_some_and(|a| a.background_task().is_some())
            {
                self.cancel_audition();
            }
            self.coproducer.read_only = mode == "read_only";
            self.coproducer.propose_only = mode == "propose_only";
        }
        ui.small(match mode {
            "propose_only" => "Clients can stage and audition. Only you can apply or discard.",
            "read_only" => "Clients can inspect the song. Editing and rendering are locked.",
            _ => "Clients can edit directly, control playback and export files.",
        });
        if self.coproducer.read_only {
            self.coproducer.share_audio = false;
            self.coproducer.share_images = false;
        }
        if self.coproducer.enabled && !self.coproducer.read_only {
            crate::theme::checkbox(
                ui,
                &mut self.coproducer.share_audio,
                "Share audio with AI clients",
            );
            ui.small("Any connected client can request repeated excerpts of the mix, stems and previews and may send them to a remote model. Resets when the server stops.");
            crate::theme::checkbox(
                ui,
                &mut self.coproducer.share_images,
                "Share pictures of the sound with AI clients",
            );
            ui.small("For models that read images but cannot hear. Any connected client can request pictures of the mix and single tracks, with track and section names, and may send them to a remote model. No audio is sent. Resets when the server stops.");
        }
        crate::theme::checkbox(ui, &mut self.coproducer.follow_ai, "Follow AI")
            .on_hover_text("Select the tracks and clips edited by Co-Producer.");
    }
}

#[cfg(test)]
mod tests {
    use super::super::recorded_take_tests::rpc;
    use super::*;

    #[test]
    fn propose_only_compares_both_parents_and_the_gentler_return() {
        let mut app = DawApp::new();
        let ctx = egui::Context::default();
        app.coproducer.enabled = true;
        app.coproducer.read_only = false;
        app.coproducer.propose_only = true;
        app.ensure_coproducer_at(&ctx, || None);
        let track = app.project.add_track("Backing").unwrap();
        let clip = app.project.add_clip(track, "Chorus", 0, 7680).unwrap();
        for at in [0, 3840, 4800] {
            app.project.add_note(track, clip, 58, 70, at, 360).unwrap();
        }
        let before = app.project.clone();
        let mut ids = Vec::new();
        for velocity in [82, 105] {
            let stage = rpc(
                &mut app,
                &ctx,
                "batch",
                json!({
                "dry_run":true,"keep_previous":true,"preserve":{"ranges":[[0,3840]]},
                "intent":[{"track":track,"goal":"stronger"}],
                "actions":[{"tool":"edit_midi_notes","args":{"track":track,"clip_id":clip,
                    "start_from":"2.1.1","velocity":velocity}}]}),
            )
            .unwrap();
            ids.push(stage["preview_id"].clone());
        }
        let child = rpc(
            &mut app,
            &ctx,
            "revise_dynamics",
            json!({"track":track,"preview_id":ids[1],
            "start_tick":3840,"end_tick":7680,"velocity_delta":-8}),
        )
        .unwrap();
        assert_eq!(child["parent_preview_id"], ids[1]);
        ids.push(child["preview_id"].clone());
        let args = json!({"action":"prepare","preview_id":ids[2],"compare_all":true,"matched":true,"start":"2.1.1","bars":1});
        app.audition_with(&ctx, &args, |job, _| {
            daw_mcp::analysis::bounce_and_analyze_project(&job.project, None, &job.args)
        })
        .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
        loop {
            let s = rpc(
                &mut app,
                &ctx,
                "audition_preview",
                json!({"action":"status","preview_id":ids[2]}),
            )
            .unwrap();
            if s["status"] != "rendering" {
                assert_eq!(s["status"], "ready", "{s}");
                assert_eq!(s["preview_ids"], json!(ids));
                for id in &ids {
                    app.check_direction(id.as_str().unwrap()).unwrap();
                }
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(
            rpc(
                &mut app,
                &ctx,
                "apply_preview",
                json!({"preview_id":ids[2]})
            )
            .is_err()
        );
        assert_eq!(app.project, before);
        let mut adapter = DawAppMcpAdapter {
            app: &mut app,
            ui_time: 1.,
        };
        daw_mcp::tools::accept_preview(&mut adapter, ids[2].as_str().unwrap()).unwrap();
        assert_eq!(
            adapter.app.project.clip(track, clip).unwrap().notes[1].velocity,
            97
        );
        assert_eq!(adapter.app.edits.undo_len(), 1);
        adapter.undo().unwrap();
        assert_eq!(app.project, before);
    }

    /// Two options change bar 3 and are compared on the lead-in, a bar they
    /// protect. Nothing may be rewritten there, and both stay on offer.
    #[test]
    fn a_repair_never_rewrites_protected_bars_or_ends_the_comparison() {
        let mut app = DawApp::new();
        let ctx = egui::Context::default();
        app.coproducer.enabled = true;
        app.coproducer.read_only = false;
        app.ensure_coproducer_at(&ctx, || None);
        let track = app.project.tracks[0].id;
        let clip = app.project.add_clip(track, "Song", 0, 11520).unwrap();
        for at in [0, 3840, 4800, 7680] {
            app.project.add_note(track, clip, 60, 85, at, 480).unwrap();
        }
        let mut ids = Vec::new();
        for velocity in [100, 65] {
            let args = json!({"dry_run":true,"keep_previous":true,"preserve":{"ranges":[[0,7680]]},
                "actions":[{"tool":"edit_midi_notes","args":{"track":track,"clip_id":clip,
                    "start_from":"3.1.1","velocity":velocity}}]});
            ids.push(rpc(&mut app, &ctx, "batch", args).unwrap()["preview_id"].clone());
        }
        let prepare = json!({"action":"prepare","preview_id":ids[1],"compare_all":true,"start":"2.1.1","bars":1});
        app.audition_with(&ctx, &prepare, |job, _| {
            daw_mcp::analysis::bounce_and_analyze_project(&job.project, None, &job.args)
        })
        .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
        let status = loop {
            let poll = json!({"action":"status","preview_id":ids[1]});
            let s = rpc(&mut app, &ctx, "audition_preview", poll).unwrap();
            if s["status"] != "rendering" {
                break s;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(25));
        };
        assert_eq!(status["status"], "ready", "{status}");
        assert_eq!(status["preview_ids"], json!(ids));
        for direction in status["comparison"]["directions"].as_array().unwrap() {
            assert!(direction["apply_blocker"].is_string(), "{direction}");
        }
    }

    #[test]
    fn propose_only_allows_staging_and_local_acceptance_but_never_client_writes() {
        let mut app = DawApp::new();
        let ctx = egui::Context::default();
        app.coproducer.enabled = true;
        app.coproducer.read_only = false;
        app.coproducer.propose_only = true;
        app.ensure_coproducer_at(&ctx, || None);
        let before = app.project.clone();
        let context = rpc(&mut app, &ctx, "get_overdaw_context", json!({})).unwrap();
        assert_eq!(context["host"], "desktop");
        assert_eq!(context["access"]["can_compare"], true);
        assert_eq!(context["access"]["can_render"], false);
        assert_eq!(context["access"]["can_discard"], false);
        assert_eq!(context["access"]["mode"], "propose_only");
        assert_eq!(context["access"]["can_apply"], false);
        assert_eq!(context["access"]["can_stage"], true);
        let actions = json!([{"tool":"create_track","args":{"name":"Chorus"}}]);
        let batch = json!({"dry_run":true,"actions":actions});
        let stage = rpc(&mut app, &ctx, "batch", batch.clone()).unwrap();
        let id = stage["preview_id"].as_str().unwrap();
        let choice = json!({"preview_id":id});
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("bounce.wav");
        for (tool, args) in [
            ("batch", batch),
            ("batch", json!({"actions":actions,"preview_id":id})),
            ("batch", json!({"actions":actions})),
            ("apply_preview", choice.clone()),
            ("discard_preview", choice.clone()),
            ("create_track", json!({"name":"Direct"})),
            (
                "set_plugin_params",
                json!({"track":1,"params":{"Master":0.5}}),
            ),
            ("transport", json!({"action":"play"})),
            (
                "session_journal",
                json!({"operation":"add","text":"Suggestion","category":"style"}),
            ),
            (
                "export_midi_clip",
                json!({"path":tmp.path().join("clip.mid"),"track":1,"clip_id":1}),
            ),
            ("undo", json!({})),
            ("redo", json!({})),
            ("bounce_and_analyze", json!({"output_path":target})),
            ("analyze_mix", json!({"output_path":target})),
            (
                "audition_preview",
                json!({"preview_id":id,"action":"refine"}),
            ),
        ] {
            let error = rpc(&mut app, &ctx, tool, args).unwrap_err();
            assert!(error.contains("Propose only"), "{tool} {error}");
        }
        assert!(!target.exists());
        assert_eq!(app.project, before);
        assert_eq!(app.edits.undo_len(), 0);
        let status = rpc(&mut app, &ctx, "get_preview_status", choice).unwrap();
        assert_eq!(status["verification"]["state"], "unchecked");
        // The Rust test harness isn't a desktop worker executable. Use the
        // same in-process offline renderer as the listening tests.
        let args = json!({"preview_id":id,"action":"prepare","bars":1});
        let request=serde_json::from_value(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"audition_preview","arguments":args}})).unwrap();
        app.coproducer.authorize_client(&request).unwrap();
        app.audition_with(&ctx, &args, |job, _| {
            daw_mcp::analysis::bounce_and_analyze_project(&job.project, None, &job.args)
        })
        .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
        loop {
            let status = rpc(
                &mut app,
                &ctx,
                "audition_preview",
                json!({"preview_id":id,"action":"status"}),
            )
            .unwrap();
            if status["status"] != "rendering" {
                assert_eq!(status["status"], "ready", "{status}");
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        rpc(
            &mut app,
            &ctx,
            "audition_preview",
            json!({"preview_id":id,"action":"stop"}),
        )
        .unwrap();
        let mut adapter = DawAppMcpAdapter {
            app: &mut app,
            ui_time: 1.,
        };
        daw_mcp::tools::accept_preview(&mut adapter, id).unwrap();
        assert!(daw_mcp::tools::accept_preview(&mut adapter, id).is_err());
        assert_eq!(adapter.app.edits.undo_len(), 1);
        adapter.undo().unwrap();
        assert_eq!(app.project, before);
    }

    #[test]
    fn read_only_keeps_pending_proposals_out_of_reach_of_clients() {
        let mut app = DawApp::new();
        let ctx = egui::Context::default();
        app.coproducer.enabled = true;
        app.coproducer.read_only = false;
        app.ensure_coproducer_at(&ctx, || None);
        let batch = json!({"dry_run":true,"keep_previous":true,"actions":[{"tool":"create_track","args":{"name":"Chorus"}}]});
        let first = rpc(&mut app, &ctx, "batch", batch.clone()).unwrap()["preview_id"].clone();
        let second = rpc(&mut app, &ctx, "batch", batch.clone()).unwrap()["preview_id"].clone();
        app.coproducer.read_only = true;
        let before = app.project.clone();
        let pending = |app: &DawApp| {
            let active = app.coproducer.preview.as_ref().unwrap();
            let all = app.coproducer.memory.directions(active);
            (
                active.id().to_owned(),
                all.iter().map(|p| p.id().to_owned()).collect::<Vec<_>>(),
            )
        };
        let locked = rpc(&mut app, &ctx, "get_overdaw_context", json!({})).unwrap();
        for key in [
            "can_stage",
            "can_apply",
            "can_compare",
            "can_analyze",
            "can_render",
            "can_discard",
        ] {
            assert_eq!(locked["access"][key], false, "{key}");
        }
        let kept = pending(&app);
        assert_eq!(kept.1.len(), 2);
        for (tool, args) in [
            ("analysis_job", json!({"action":"start"})),
            (
                "analysis_job",
                json!({"action":"recheck","job_id":"previous"}),
            ),
            (
                "stage_mix",
                json!({"workflow":"transient","target_track":1}),
            ),
            ("discard_preview", json!({"preview_id":first})),
            ("discard_preview", json!({"preview_id":second})),
            ("apply_preview", json!({"preview_id":first})),
            ("batch", batch.clone()),
            (
                "batch",
                json!({"dry_run":true,"actions":[{"tool":"create_track","args":{"name":"Bridge"}}]}),
            ),
            (
                "batch",
                json!({"dry_run":true,"preview_id":first,"actions":[{"tool":"create_track","args":{"name":"Bridge"}}]}),
            ),
            (
                "audition_preview",
                json!({"preview_id":first,"action":"prepare","bars":1}),
            ),
        ] {
            let error = rpc(&mut app, &ctx, tool, args.clone()).unwrap_err();
            assert_eq!(pending(&app), kept, "{tool} {args}");
            assert!(error.contains("Read-Only"), "{tool} {args}: {error}");
        }
        assert_eq!(app.project, before);
        assert_eq!(app.edits.undo_len(), 0);
        // The musician still decides.
        let mut desktop = DawAppMcpAdapter {
            app: &mut app,
            ui_time: 1.,
        };
        daw_mcp::tools::discard_preview(&mut desktop, first.as_str().unwrap()).unwrap();
        assert_eq!(pending(&app).1, [second.as_str().unwrap()]);
    }
}

#[cfg(test)]
mod listening_tests {
    use super::super::{
        recorded_take_tests::rpc,
        tests::{finish, submit},
    };
    use super::*;
    #[test]
    fn audio_sharing_is_local_opt_in_and_expires_with_project_or_server() {
        let mut app = DawApp::new();
        let ctx = egui::Context::default();
        app.coproducer.enabled = true;
        app.coproducer.read_only = false;
        app.coproducer.propose_only = true;
        app.ensure_coproducer_at(&ctx, || None);
        let t = app.project.add_track("Answer").unwrap();
        let c = app.project.add_clip(t, "Trial", 0, 3840).unwrap();
        app.project.add_note(t, c, 48, 100, 240, 240).unwrap();
        let before = app.project.clone();
        let job=rpc(&mut app,&ctx,"analysis_job",json!({"action":"start","start_tick":0,"end_tick":960,"performance_excerpt":true,"view":true,"stem_track_ids":[t],"tail_secs":0})).unwrap();
        let id = &job["job_id"];
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
        loop {
            let result = rpc(
                &mut app,
                &ctx,
                "analysis_job",
                json!({"action":"status","job_id":id}),
            )
            .unwrap();
            if result["status"] != "pending" {
                assert_eq!(result["status"], "complete", "{result}");
                break;
            }
            assert!(std::time::Instant::now() < deadline);
        }
        let source = json!({"job_id":id});
        assert!(rpc(&mut app, &ctx, "listen_to_project", source.clone()).is_err());
        // Pictures have their own switch. Neither one opens the other.
        assert!(rpc(&mut app, &ctx, "view_audio", source.clone()).is_err());
        app.coproducer.share_images = true;
        assert!(rpc(&mut app, &ctx, "listen_to_project", source.clone()).is_err());
        let access = rpc(&mut app, &ctx, "get_overdaw_context", json!({})).unwrap();
        assert_eq!(access["access"]["image_sharing"], true);
        assert_eq!(access["access"]["audio_sharing"], false);
        let req = submit(&app, "view_audio", json!({"job_id":id,"tracks":[t]}));
        let seen = finish(&mut app, &ctx, req);
        assert_eq!(seen["isError"], false, "{}", seen["content"][0]);
        assert_eq!(seen["content"][1]["mimeType"], "image/png");
        app.coproducer.share_images = false;
        let local = submit(&app, "analyze_performance", source.clone());
        let report = finish(&mut app, &ctx, local);
        assert_eq!(report["isError"], false, "{report}");
        assert_eq!(report["content"].as_array().unwrap().len(), 1);
        app.coproducer.share_audio = true;
        assert!(rpc(&mut app, &ctx, "view_audio", source.clone()).is_err());
        assert_eq!(
            rpc(&mut app, &ctx, "get_overdaw_context", json!({})).unwrap()["access"]["audio_sharing"],
            true
        );
        for (tool, args) in [
            ("listen_to_project", source.clone()),
            ("listen_to_track", json!({"job_id":id,"track":t})),
        ] {
            let req = submit(&app, tool, args);
            let res = finish(&mut app, &ctx, req);
            assert_eq!(res["isError"], false, "{}", res["content"][0]);
            assert_eq!(res["content"][1]["mimeType"], "audio/wav");
            assert!(
                res["content"][1]["data"]
                    .as_str()
                    .unwrap()
                    .starts_with("UklG")
            );
        }
        let staged = rpc(
            &mut app,
            &ctx,
            "stage_performance",
            json!({"feel":"laid_back","parts":[{"role":"keys","track":t,"clip_id":c}]}),
        )
        .unwrap();
        let preview = &staged["preview_id"];
        app.audition_with(
            &ctx,
            &json!({"action":"prepare","preview_id":preview,"start":"1.1.1","bars":1}),
            |job, _| daw_mcp::analysis::bounce_and_analyze_project(&job.project, None, &job.args),
        )
        .unwrap();
        loop {
            let status = rpc(
                &mut app,
                &ctx,
                "audition_preview",
                json!({"action":"status","preview_id":preview}),
            )
            .unwrap();
            if status["status"] != "rendering" {
                assert_eq!(status["status"], "ready", "{status}");
                break;
            }
            assert!(std::time::Instant::now() < deadline);
        }
        for version in ["original", "proposed"] {
            let args = json!({"preview_id":preview,"version":version});
            let req = submit(&app, "listen_to_preview", args.clone());
            let res = finish(&mut app, &ctx, req);
            assert_eq!(res["content"][1]["type"], "audio", "{}", res["content"][0]);
            assert!(
                rpc(&mut app, &ctx, "analyze_performance", args).unwrap()["frames"]
                    .as_u64()
                    .unwrap()
                    > 0
            );
        }
        assert_eq!(app.project, before);
        app.coproducer.share_images = true;
        app.coproducer.read_only = true;
        assert!(rpc(&mut app, &ctx, "listen_to_project", source.clone()).is_err());
        assert!(rpc(&mut app, &ctx, "view_audio", source.clone()).is_err());
        app.coproducer.read_only = false;
        app.project.add_track("Edit").unwrap();
        assert!(rpc(&mut app, &ctx, "listen_to_project", source).is_err());
        app.stop_coproducer_server();
        assert!(!app.coproducer.share_audio && !app.coproducer.share_images);
    }
}
