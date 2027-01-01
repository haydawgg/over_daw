//! Window-local activity. MCP here is stateless: an enabled endpoint, a recent
//! request, and an actual running worker are three different things.
use super::{CoProducerState, DawApp, egui, theme};
use daw_mcp::protocol::JsonRpcRequest;
use std::time::Duration;

const RECENT_FOR: Duration = Duration::from_secs(4);

/// Only show known nouns, never material supplied by a client (including the tool
/// name itself). Describes the request, not a promise that an edit was applied.
pub(super) fn request_label(req: &JsonRpcRequest) -> Option<&'static str> {
    match req.method.as_str() {
        "resources/read" => Some("Read project resource"),
        "tools/call" => Some(match req.params.get("name")?.as_str()? {
            "get_session_overview" | "get_overdaw_context" => "Read project overview",
            "get_musical_context"
            | "list_sections"
            | "analyze_motifs"
            | "get_musical_memory"
            | "analyze_song_structure"
            | "analyze_energy_curve"
            | "plan_arrangement" => "Inspect arrangement",
            "get_clip_detail"
            | "get_audio_clip_detail"
            | "get_clip_edit_scope"
            | "list_midi_expression" => "Inspect clip",
            "get_scale_tones" => "Inspect scale tones",
            "suggest_phrase_contour" => "Suggest a phrase",
            "session_journal" => "Access creative journal",
            "inspect_midi_file" => "Inspect MIDI file",
            "import_midi_clip" => "Preview MIDI import",
            "export_midi_clip" => "Request MIDI export",
            "analyze_harmony" | "beat_report" => "Analyze music",
            "analysis_job" => "Review production and track coverage",
            "stage_performance" | "stage_ensemble" | "develop_motif" | "refine_performance" => {
                "Propose a performance"
            }
            "analyze_performance" | "critique_performance" | "compare_alternatives" => {
                "Measure performance"
            }
            "listen_to_preview" | "listen_to_project" | "listen_to_track" => {
                "Request audio excerpt"
            }
            "view_audio" => "Request a picture of the sound",
            "stage_mix" => "Propose a mix change",
            "sound_design" => "Create a processed sample",
            "compare_reference" => "Compare reference audio",
            "load_sampler_instrument" => "Load sampler instrument",
            "write_pitch_glide" => "Edit pitch glide",
            "get_live_meters" => "Read meters",
            "list_plugins" | "list_plugin_params" => "Inspect plug-ins",
            "get_recording_status" | "list_clip_takes" => "Inspect recording",
            "get_last_bounce" => "Read render status",
            "analyze_mix" | "bounce_and_analyze" => "Render and analyze mix",
            "search_samples" => "Search samples",
            "revise_dynamics" => "Propose a dynamics revision",
            "get_preview_status" => "Inspect preview",
            "discard_preview" => "Discard preview",
            "apply_preview" => "Apply preview",
            "combine_directions" | "audition_preview" => "Audition directions",
            "batch" if req.params["arguments"]["dry_run"] == true => "Preview edits",
            "batch" => "Run batch",
            "transport" => "Use transport",
            "undo" => "Undo edit",
            "redo" => "Redo edit",
            "create_track" => "Create track",
            "delete_track" => "Delete track",
            "set_track_mix" | "mix_snapshot" | "set_sidechain" => "Adjust mix",
            "mount_plugin" | "set_plugin_params" | "set_synth_patch" => "Adjust device",
            "edit_automation" => "Edit automation",
            "write_midi_notes"
            | "edit_midi_notes"
            | "quantize_notes"
            | "transform_notes"
            | "edit_midi_expression" => "Edit MIDI",
            "edit_drum_hits" | "apply_groove" | "upsert_drum_pattern" => "Edit drum pattern",
            "load_drum_rack_pad" | "place_audio_sample" => "Place sample",
            "edit_arrangement" | "duplicate_section" | "set_tempo_meter_loop" => "Edit arrangement",
            "edit_clips" | "edit_audio_clips" | "place_arrangement_clips" => "Edit clips",
            "choose_clip_take" => "Select take",
            _ => "Tool request",
        }),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Presence {
    Idle(Option<&'static str>),
    Recent(&'static str),
    Working(&'static str),
    Review,
    Finishing,
}

impl Presence {
    fn display(self) -> (&'static str, &'static str, egui::Color32) {
        use theme::{palette, role};
        match self {
            Self::Idle(previous) => (
                "Idle",
                previous.unwrap_or("Available for requests"),
                palette::text_muted(),
            ),
            Self::Recent(action) => ("Recent request", action, role::accent()),
            Self::Working(task) => ("Working", task, role::ONLINE),
            Self::Review => (
                "Preview staged",
                "Open to review proposed edits",
                role::SOLO,
            ),
            Self::Finishing => ("Finishing render", "New requests are disabled", role::SOLO),
        }
    }
}

impl CoProducerState {
    pub(crate) fn activity_color(&self, now: f64, generation: u64) -> egui::Color32 {
        self.presence(now, generation)
            .map_or(theme::palette::text_faint(), |s| s.display().2)
    }

    fn presence(&self, now: f64, generation: u64) -> Option<Presence> {
        let bouncing = self
            .bounce
            .as_ref()
            .is_some_and(|job| job.generation == generation);
        if !self.is_running() {
            return bouncing.then_some(Presence::Finishing);
        }
        if bouncing {
            return Some(Presence::Working("Rendering and analyzing audio"));
        }
        if self.media_check.is_some() {
            return Some(Presence::Working("Verifying preview media"));
        }
        if self.refresh_in_flight {
            return Some(Presence::Working("Refreshing reviewed samples"));
        }
        if self.reference.as_ref().is_some_and(|r| r.preparing()) {
            return Some(Presence::Working("Preparing reference audio"));
        }
        if self.samples.is_some() {
            return Some(Presence::Working("Preparing audio samples"));
        }
        if self.search.is_some() {
            return Some(Presence::Working("Searching the sample library"));
        }
        if let Some(task) = self.audition.as_ref().and_then(|a| a.background_task()) {
            return Some(Presence::Working(task));
        }
        if let Some((action, at)) = self.recent_request
            && now - at < RECENT_FOR.as_secs_f64()
        {
            return Some(Presence::Recent(action));
        }
        Some(if self.preview.is_some() {
            Presence::Review
        } else {
            Presence::Idle(self.recent_request.map(|(label, _)| label))
        })
    }
}

impl DawApp {
    pub(crate) fn draw_coproducer_presence(&mut self, ui: &mut egui::Ui, now: f64) {
        let Some(state) = self.coproducer.presence(now, self.doc.generation) else {
            return;
        };
        if let Presence::Recent(_) = state
            && let Some((_, at)) = self.coproducer.recent_request
        {
            // An input-triggered frame may supersede a scheduled repaint. Keep the
            // original deadline (not another four seconds) and never poll at idle.
            ui.ctx().request_repaint_after(Duration::from_secs_f64(
                (at + RECENT_FOR.as_secs_f64() - now).max(0.),
            ));
        }
        let (label, detail, color) = state.display();
        // Reserve one steady lane while enabled. A worker transition cannot move
        // transport, overlap an error/Undo pill, steal focus or open a window.
        egui::Panel::top("coproducer_presence")
            .exact_size(24.)
            .frame(
                egui::Frame::new()
                    .fill(theme::palette::bg1())
                    .inner_margin(egui::Margin::symmetric(12, 0)),
            )
            .show(ui, |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let button = if self.coproducer.preview.is_some() {
                        "Review"
                    } else {
                        "Details"
                    };
                    if ui
                        .add(
                            theme::Button::new(button)
                                .small()
                                .kind(theme::Kind::Ghost)
                                .accessible_label("Open Co-Producer activity")
                                .tooltip("Show Co-Producer controls and recent activity"),
                        )
                        .clicked()
                    {
                        self.coproducer.panel_open = true;
                        self.coproducer.ideas_open = false;
                        self.coproducer.tab = if self.coproducer.preview.is_some() {
                            super::ProducerTab::Review
                        } else {
                            super::ProducerTab::History
                        };
                    }
                    if (self.coproducer.read_only || self.coproducer.propose_only)
                        && ui.available_width() > 440.
                    {
                        ui.label(
                            egui::RichText::new(if self.coproducer.read_only {
                                "Read-only"
                            } else {
                                "Propose only"
                            })
                            .size(12.0)
                            .color(theme::palette::text_muted()),
                        );
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 7.;
                        theme::status_dot(ui, color);
                        ui.label(
                            egui::RichText::new("Co-Producer")
                                .size(12.0)
                                .strong()
                                .color(theme::palette::text()),
                        );
                        ui.label(egui::RichText::new(label).size(12.0).strong().color(color));
                        if ui.available_width() > 48. {
                            theme::divider_v(ui, 12.);
                            if matches!(state, Presence::Idle(Some(_))) {
                                ui.label(
                                    egui::RichText::new("Last request:")
                                        .size(12.0)
                                        .color(theme::palette::text_faint()),
                                );
                            }
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(detail)
                                        .size(12.0)
                                        .color(theme::palette::text_muted()),
                                )
                                .truncate(),
                            )
                            .on_hover_text(detail);
                        }
                    });
                });
            });
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{finish, submit};
    use super::*;
    use serde_json::{Value, json};

    fn request(method: &str, params: Value) -> JsonRpcRequest {
        JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(1.into()),
            method: method.into(),
            params,
        }
    }

    #[test]
    fn every_advertised_tool_has_an_activity_label() {
        for tool in daw_mcp::protocol::tool_definitions() {
            let req = request("tools/call", json!({"name":tool["name"]}));
            assert_ne!(
                request_label(&req),
                Some("Tool request"),
                "{}",
                tool["name"]
            );
        }
    }

    #[test]
    fn activity_categories_never_display_untrusted_text_or_lifecycle_noise() {
        for method in [
            "ping",
            "initialize",
            "tools/list",
            "notifications/initialized",
        ] {
            assert_eq!(request_label(&request(method, json!({}))), None);
        }
        assert_eq!(
            request_label(&request(
                "tools/call",
                json!({"name":"secret-song-name","arguments":{"file":"/private/music"}})
            )),
            Some("Tool request")
        );
        assert_eq!(
            request_label(&request(
                "resources/read",
                json!({"uri":"overdaw://project/track/private"})
            )),
            Some("Read project resource")
        );
        assert_eq!(
            request_label(&request(
                "tools/call",
                json!({"name":"batch","arguments":{"dry_run":true,"label":"private"}})
            )),
            Some("Preview edits")
        );
    }

    #[test]
    fn native_requests_show_recent_then_idle_or_staged_without_claiming_a_connection() {
        let ctx = egui::Context::default();
        let mut app = DawApp::new();
        app.coproducer.enabled = true;
        app.coproducer.read_only = false;
        let gen_id = app.doc.generation;
        let tracks = app.project.tracks.len();
        app.ensure_coproducer_at(&ctx, || None);
        assert_eq!(
            app.coproducer.presence(0., gen_id),
            Some(Presence::Idle(None))
        );
        let rpc = |app: &mut DawApp, name: &str, args: Value| {
            let client = submit(app, name, args);
            finish(app, &ctx, client)
        };
        assert_eq!(
            rpc(&mut app, "get_session_overview", json!({}))["isError"],
            false
        );
        assert_eq!(
            app.coproducer.presence(5.999, gen_id),
            Some(Presence::Recent("Read project overview"))
        );
        assert_eq!(
            app.coproducer.presence(6., gen_id),
            Some(Presence::Idle(Some("Read project overview")))
        );
        assert_eq!(app.project.tracks.len(), tracks);
        assert_eq!(
            rpc(
                &mut app,
                "create_track",
                json!({"name":"Do not display this name"})
            )["isError"],
            false
        );
        assert_eq!(
            app.coproducer.presence(2., gen_id),
            Some(Presence::Recent("Create track"))
        );
        assert_eq!(app.project.tracks.len(), tracks + 1);
        assert_eq!(
            rpc(
                &mut app,
                "batch",
                json!({"dry_run":true,"actions":[{"tool":"create_track","args":{"name":"Proposed"}}]})
            )["isError"],
            false
        );
        assert_eq!(app.coproducer.presence(6., gen_id), Some(Presence::Review));
        assert_eq!(app.project.tracks.len(), tracks + 1);
        // The new document's endpoint must not advertise the previous project's requests.
        app.doc.generation += 1;
        app.ensure_coproducer_at(&ctx, || None);
        assert_eq!(
            app.coproducer.presence(6., app.doc.generation),
            Some(Presence::Idle(None))
        );
        app.coproducer.enabled = false;
        app.stop_coproducer_server();
        assert_eq!(app.coproducer.presence(6., app.doc.generation), None);
    }

    #[test]
    fn working_means_a_live_worker_not_a_timer_or_an_edit_lock() {
        let ctx = egui::Context::default();
        let mut app = DawApp::new();
        app.coproducer.enabled = true;
        app.ensure_coproducer_at(&ctx, || None);
        app.coproducer.read_only = false;
        let gen_id = app.doc.generation;
        app.coproducer.refresh_in_flight = true;
        assert_eq!(
            app.coproducer.presence(1., gen_id),
            Some(Presence::Working("Refreshing reviewed samples"))
        );
        app.coproducer.refresh_in_flight = false;
        let client = submit(&app, "bounce_and_analyze", json!({}));
        let env = app
            .coproducer
            .rpc_rx
            .as_ref()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        assert!(env.try_start());
        let (release, wait) = std::sync::mpsc::channel();
        app.spawn_coproducer_bounce(&ctx, env, move |_| wait.recv().unwrap());
        // The real worker beats both elapsed time and a status read while rendering.
        app.coproducer.recent_request = Some(("Read render status", 2.));
        for now in [2., 120.] {
            assert_eq!(
                app.coproducer.presence(now, gen_id),
                Some(Presence::Working("Rendering and analyzing audio"))
            );
        }
        let _engine = crate::edit::tests::attach_engine(&mut app);
        let (tx, mut commands) = rtrb::RingBuffer::new(32);
        app.audio.engine.as_mut().unwrap().cmd_tx = crate::engine_commands::EngineCommands::new(tx);
        for (now, target) in [(8., true), (9., false)] {
            app.toggle_play_or_finish_recording(now);
            assert!(matches!(
                commands.pop(), Ok(daw_core::Command::SetPlayingAcknowledged { playing, .. }) if playing == target
            ));
        }
        app.coproducer.enabled = false;
        app.stop_coproducer_server();
        assert_eq!(
            app.coproducer.presence(121., gen_id),
            Some(Presence::Finishing)
        );
        assert_eq!(app.coproducer.presence(121., gen_id + 1), None);
        release.send(Ok(json!({}))).unwrap();
        let _ = client.join().unwrap();
        app.poll_coproducer_bounce();
        assert_eq!(app.coproducer.presence(121., gen_id), None);
    }

    #[test]
    fn compact_and_wide_activity_strip_exposes_readable_state_without_blocking_other_controls() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.enable_accesskit();
        let mut app = DawApp::new();
        app.coproducer.enabled = true;
        app.ensure_coproducer_at(&ctx, || None);
        app.coproducer.recent_request = Some(("Read project overview", 1.));
        for width in [320., 540., 1200.] {
            for now in [1., 8.] {
                for _ in 0..2 {
                    let mut out = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(egui::Rect::from_min_size(
                                egui::Pos2::ZERO,
                                egui::vec2(width, 400.),
                            )),
                            ..Default::default()
                        },
                        |ui| {
                            app.draw_coproducer_presence(ui, now);
                            egui::CentralPanel::default().show(ui, |ui| {
                                let _ = ui.button("Play song");
                            });
                        },
                    );
                    out.textures_delta.clear();
                    let nodes = out.platform_output.accesskit_update.unwrap().nodes;
                    let bounds = |name: &str| {
                        nodes
                            .iter()
                            .find_map(|(_, n)| {
                                (n.label().or(n.value()) == Some(name))
                                    .then(|| n.bounds())
                                    .flatten()
                            })
                            .unwrap_or_else(|| panic!("No {name} at {width}"))
                    };
                    let state = bounds(if now == 1. { "Recent request" } else { "Idle" });
                    let open = bounds("Open Co-Producer activity");
                    assert!(state.x1 <= open.x0 && open.x1 <= width as f64);
                    assert!(bounds("Play song").y0 >= state.y1);
                }
            }
        }
        assert!(!app.coproducer.panel_open);
    }
}
