//! Live Co-Producer MCP bridge inside `DawApp`.
//!
//! Hosts a loopback Streamable HTTP MCP server on a background thread and drains
//! incoming tool/resource requests cleanly inside `DawApp::logic`, executing every
//! project mutation through `DawApp::edit` for single-step `Ctrl+Z` undo and
//! targeted audio-engine synchronization.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc;

mod access;
mod audition;
mod bounce;
mod presence;
mod production_review;
mod samples;
mod search;

use bounce::PendingBounce;
use daw_core::{DecodedAudio, MASTER_BUS_ID, Project};
use daw_engine::DiscoveredClapPlugin;
use daw_engine::clap_host::{ClapPluginRole, ClapTrackCommand};
use daw_mcp::default_discovery_path;
use daw_mcp::plugins::{ParamDto, inspect_builtin_params};
use daw_mcp::protocol::{handle_request, plain_text, tool_call_response};
use daw_mcp::tools::{
    EditSync, HostRuntimeStatus, LiveHostBackend, PluginParamEdit, PluginScanStatus,
    ProjectMutation, TrackPeakDto, TransportCommand,
};
use daw_mcp::transport::{LiveHttpServer, LiveRpcEnvelope};
use eframe::egui;
use samples::PendingSamples;
use serde_json::{Map, Value, json};

use crate::{BottomTab, DawApp, SelectedClip, edit, theme};

mod arrangement;
mod endings;
mod ideas;
mod journal;
mod preview;
mod reference;

const MAX_ACTIVITY_LOG: usize = 25;

#[derive(Default, Clone, Copy, Debug, Hash, PartialEq, Eq)]
enum ProducerTab {
    #[default]
    Ideas,
    Review,
    History,
    Setup,
}

pub(crate) struct CoProducerState {
    tab: ProducerTab,
    had_preview: bool,
    journal: journal::View,
    endings: endings::Endings,
    trial: Option<endings::Trial>,
    arrangement: arrangement::View,
    pub(crate) arrangement_open: bool,
    ideas: ideas::Sidebar,
    pub(crate) ideas_open: bool,
    pub(crate) enabled: bool,
    share_audio: bool,
    share_images: bool,
    pub(crate) follow_ai: bool,
    pub(crate) read_only: bool,
    pub(crate) propose_only: bool,
    pub(crate) panel_open: bool,
    pub(crate) last_error: Option<String>,
    pub(crate) activity_log: VecDeque<String>,
    audition: Option<audition::Audition>,
    reference: Option<reference::Reference>,
    render_cache: audition::Cache,
    reviewed_media: std::collections::BTreeMap<String, Arc<audition::media::Media>>,
    refresh_paths: std::collections::BTreeSet<std::path::PathBuf>,
    refresh_in_flight: bool,
    media_check: Option<audition::media::Pending>,
    checked_media: Option<Arc<audition::media::Media>>,
    highlight: Option<(u64, u64, Vec<u32>, f64)>,
    memory: daw_mcp::tools::SessionMemory,
    /// Shared with the checks that render other companies' plug-ins, which
    /// stop while the user records.
    recording: Arc<std::sync::atomic::AtomicBool>,
    preview: Option<daw_mcp::tools::BatchPreview>,
    server: Option<LiveHttpServer>,
    generation: u64,
    // Fixed display-safe request category and UI time, never arguments or credentials.
    recent_request: Option<(&'static str, f64)>,
    samples: Option<PendingSamples>,
    search: Option<search::PendingSearch>,
    bounce: Option<PendingBounce>,
    latest_bounce: Option<(u64, Arc<Value>)>,
    latest_bounce_error: Option<(u64, String)>,
    rpc_rx: Option<mpsc::Receiver<LiveRpcEnvelope>>,
}

impl CoProducerState {
    pub(crate) fn visible(&self) -> bool {
        self.panel_open || self.ideas_open
    }
    pub(crate) fn toggle_panel(&mut self) {
        self.panel_open = !self.visible();
        self.ideas_open = false;
    }
    // The shared audition pipeline also runs for background MCP requests.
    // Only a successful local action should move the user's tab.
    fn review_local_preview(&mut self) {
        self.panel_open = true;
        self.ideas_open = false;
        self.tab = ProducerTab::Review;
    }

    pub(crate) fn capture_arrangement(&mut self, scenario: crate::capture::Scenario) {
        use crate::capture::Scenario;
        self.arrangement.tab = match scenario {
            Scenario::Transitions => arrangement::Tab::Transitions,
            Scenario::Energy => arrangement::Tab::Energy,
            _ => arrangement::Tab::Repeats,
        };
    }
    pub(crate) fn from_settings(settings: &crate::app_settings::AppSettings) -> Self {
        Self {
            tab: Default::default(),
            had_preview: false,
            journal: Default::default(),
            endings: Default::default(),
            trial: None,
            arrangement: Default::default(),
            arrangement_open: false,
            ideas: Default::default(),
            ideas_open: false,
            enabled: settings.coproducer_enabled,
            share_audio: false,
            share_images: false,
            follow_ai: settings.coproducer_follow_ai,
            read_only: settings.coproducer_read_only,
            propose_only: settings.coproducer_propose_only,
            panel_open: false,
            last_error: None,
            recording: Arc::default(),
            activity_log: VecDeque::new(),
            audition: None,
            reference: None,
            render_cache: Default::default(),
            reviewed_media: Default::default(),
            refresh_paths: Default::default(),
            refresh_in_flight: false,
            media_check: None,
            checked_media: None,
            highlight: None,
            memory: Default::default(),
            preview: None,
            server: None,
            generation: 0,
            recent_request: None,
            samples: None,
            search: None,
            bounce: None,
            latest_bounce: None,
            latest_bounce_error: None,
            rpc_rx: None,
        }
    }

    pub(crate) fn highlighted_parameters(&self, track: u64, uid: u64, now: f64) -> &[u32] {
        if self.follow_ai
            && let Some((t, u, ids, until)) = &self.highlight
            && (*t, *u) == (track, uid)
            && now < *until
        {
            ids
        } else {
            &[]
        }
    }

    pub(crate) fn is_running(&self) -> bool {
        self.server.is_some()
    }

    pub(crate) fn url(&self) -> Option<String> {
        self.server.as_ref().map(LiveHttpServer::url)
    }

    pub(crate) fn token(&self) -> Option<&str> {
        self.server.as_ref().map(LiveHttpServer::token)
    }

    pub(crate) fn record_activity(&mut self, entry: impl Into<String>) {
        if self.activity_log.len() >= MAX_ACTIVITY_LOG {
            self.activity_log.pop_back();
        }
        self.activity_log.push_front(entry.into());
    }
}

impl DawApp {
    pub(crate) fn device_chain_param_uid(&self, track: u64, role: ClapPluginRole) -> Option<u64> {
        self.coproducer.highlight.as_ref()?;
        slot_cfg(&self.project, track, role).map(|cfg| cfg.uid)
    }
    fn follow_parameters(&mut self, track: u64, role: ClapPluginRole, params: Vec<u32>, time: f64) {
        if !self.coproducer.follow_ai || params.is_empty() {
            return;
        }
        let Some(cfg) = slot_cfg(&self.project, track, role) else {
            return;
        };
        self.device_chain.reveal = Some((track, cfg.uid));
        self.coproducer.highlight = Some((track, cfg.uid, params, time + 6.0));
        if self.selected_track_id != Some(track) {
            self.selected_clip = None;
        }
        self.selected_track_id = Some(track);
        self.bottom_tab = BottomTab::Devices;
    }

    pub(crate) fn ensure_coproducer_server(&mut self, ctx: &egui::Context) {
        self.ensure_coproducer_at(ctx, default_discovery_path);
    }

    fn ensure_coproducer_at(
        &mut self,
        ctx: &egui::Context,
        discovery: impl FnOnce() -> Option<std::path::PathBuf>,
    ) {
        // Endpoint credentials belong to one open project. A switched document
        // cannot receive an earlier client's requests, including prepared edits.
        if self.coproducer.generation != self.doc.generation {
            self.reset_coproducer();
            self.coproducer.generation = self.doc.generation;
        } else if !self.coproducer.enabled && self.coproducer.is_running() {
            self.stop_coproducer_server();
        }
        // Local phrase trials work with the network endpoint disabled.
        if !self.coproducer.enabled || self.coproducer.server.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let wake_ctx = ctx.clone();
        let wake = Arc::new(move || wake_ctx.request_repaint());
        match LiveHttpServer::start(None, discovery(), tx, wake) {
            Ok(server) => {
                self.coproducer.last_error = None;
                self.coproducer.generation = self.doc.generation;
                self.coproducer.rpc_rx = Some(rx);
                self.coproducer.server = Some(server);
            }
            Err(err) => {
                self.coproducer.last_error = Some(format!("Failed to start Co-Producer: {err}"));
                self.coproducer.enabled = false;
            }
        }
    }

    pub(crate) fn invalidate_coproducer_file_scope(&mut self) {
        // Saved-revision comparisons resolve siblings relative to this file.
        // Their rendered pair and report still belong to the previous destination.
        self.stop_reference();
        self.cancel_audition();
        self.coproducer
            .memory
            .invalidate_file_scope(&mut self.coproducer.preview);
        self.coproducer.journal = Default::default();
    }

    pub(crate) fn sync_coproducer_followed_arming(&mut self) {
        if let Some(preview) = &mut self.coproducer.preview {
            preview.sync_followed_arming(&self.project);
        }
        self.coproducer.memory.sync_followed_arming(&self.project);
    }

    /// Disconnects AI clients. Everything that waits for the musician stays:
    /// the proposals, what was rendered to compare them, the phrase ideas and
    /// the running comparison all work without a client.
    pub(crate) fn stop_coproducer_server(&mut self) {
        self.stop_reference();
        self.coproducer.recent_request = None;
        self.coproducer.share_audio = false;
        self.coproducer.share_images = false;
        self.coproducer.memory.forget_client();
        audition::media::cancel_client(&mut self.coproducer.media_check);
        self.coproducer.server = None;
        self.coproducer.rpc_rx = None;
        self.coproducer.samples = None;
        self.coproducer.search = None;
    }

    /// Another song is open: nothing prepared for the last one applies to it.
    fn reset_coproducer(&mut self) {
        self.stop_coproducer_server();
        self.cancel_audition();
        self.coproducer.highlight = None;
        self.coproducer.endings = Default::default();
        self.coproducer.trial = None;
        self.coproducer.memory = Default::default();
        self.coproducer.render_cache = Default::default();
        self.coproducer.reviewed_media.clear();
        self.coproducer.refresh_paths.clear();
        self.coproducer.refresh_in_flight = false;
        audition::media::cancel_pending(&mut self.coproducer.media_check);
        self.coproducer.checked_media = None;
        self.coproducer.preview = None;
    }

    pub(crate) fn poll_coproducer(&mut self, ctx: &egui::Context, ui_time: f64) {
        self.coproducer.recording.store(
            self.recording.timing_locked(),
            std::sync::atomic::Ordering::Relaxed,
        );
        self.poll_coproducer_bounce();
        self.poll_audition();
        if self.coproducer.reference.is_some()
            && (self.coproducer.read_only
                || self.recording.timing_locked()
                || self.transport.playing_target(&self.project.transport))
        {
            self.stop_reference();
        }
        self.ensure_coproducer_server(ctx);
        self.expire_trial();
        self.poll_reviewed_reloads();
        if self.poll_media_check(ctx, ui_time) || !self.coproducer.is_running() {
            return;
        }

        if let Some(reference) = self.coproducer.reference.as_mut() {
            reference.poll();
        }
        self.poll_sample_search();
        // Keep requests ordered while the sampler works. A single request per
        // frame bounds dispatch and lets the DAW service input and recording.
        if let Some(pending) = self.coproducer.samples.take() {
            let decoded = match pending.result.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => {
                    self.coproducer.samples = Some(pending);
                    return;
                }
                Err(mpsc::TryRecvError::Disconnected) => Err("Sample worker stopped".into()),
            };
            ctx.request_repaint();
            if !pending.env.try_start() {
                return;
            }
            match self
                .coproducer
                .authorize_client(&pending.env.request)
                .and_then(|_| self.coproducer_mutation_guard())
                .map_err(|err| daw_mcp::protocol::recovery("access_restricted", err, None))
                .and(decoded)
            {
                Ok(samples) => {
                    for (path, audio) in samples {
                        self.audio_cache.insert(path, audio);
                    }
                    self.execute_coproducer(pending.env, ui_time);
                }
                Err(err) => reject(pending.env, err),
            }
            return;
        }

        let Some(mut env) = self
            .coproducer
            .rpc_rx
            .as_ref()
            .and_then(|rx| rx.try_recv().ok())
        else {
            return;
        };
        ctx.request_repaint();
        if env.is_pending()
            && let Some(label) = presence::request_label(&env.request)
        {
            self.coproducer.recent_request = Some((label, ui_time));
        }
        let tool_name = (env.request.method == "tools/call")
            .then(|| env.request.params["name"].as_str())
            .flatten()
            .map(str::to_owned);
        let tool = tool_name.as_deref();
        // Requests routed to background workers below never reach
        // `call_tool`, so check their arguments against the schema here too.
        if let Some(name) = tool
            && let Some(args) = env.request.params["arguments"].as_object()
            && let Err(err) = daw_mcp::validate::validate_rpc_args(name, args)
        {
            reject(env, err);
            return;
        }
        // Tools handled here compare enum strings exactly: spell them as the
        // schema does, so `"Stop"` stops instead of failing as unknown.
        if let Some(name) = tool
            && let Some(args) = env.request.params["arguments"].as_object()
            && let Some(canonical) = daw_mcp::validate::canonical_tool_args(name, args)
        {
            env.request.params["arguments"] = Value::Object(canonical);
        }
        if let Err(reason) = self.coproducer.authorize_client(&env.request) {
            reject(
                env,
                daw_mcp::protocol::recovery("access_restricted", reason, None),
            );
            return;
        }
        if tool == Some("search_samples") {
            self.start_sample_search(env, ctx);
            return;
        }
        if let Some(
            name @ ("load_drum_rack_pad"
            | "load_sampler_instrument"
            | "place_audio_sample"
            | "batch"),
        ) = tool
        {
            if !env.is_pending() {
                return;
            }
            match self.prepare_samples(ctx, name, &env.request.params["arguments"]) {
                Ok(Some(result)) => {
                    self.coproducer.samples = Some(PendingSamples { env, result });
                    return;
                }
                Ok(None) => {}
                Err(err) => {
                    reject(env, err);
                    return;
                }
            }
        }
        if let Some((id, media)) = self.media_for_rpc(tool, &env.request.params["arguments"]) {
            if env.is_pending() {
                self.start_media_check(ctx, id, media, audition::media::Request::Rpc(env));
            }
            return;
        }
        if !env.try_start() {
            return;
        }
        self.dispatch_verified_rpc(ctx, env, ui_time);
    }
    fn dispatch_verified_rpc(&mut self, ctx: &egui::Context, env: LiveRpcEnvelope, ui_time: f64) {
        // The access mode or pending choices may have changed during media checks.
        if let Err(reason) = self.coproducer.authorize_client(&env.request) {
            reject(
                env,
                daw_mcp::protocol::recovery("access_restricted", reason, None),
            );
            return;
        }
        let tool = (env.request.method == "tools/call")
            .then(|| env.request.params["name"].as_str())
            .flatten();
        if matches!(
            tool,
            Some("listen_to_project" | "listen_to_track" | "listen_to_preview")
        ) || (tool == Some("analyze_performance")
            && env.request.params["arguments"].get("preview_id").is_some())
        {
            let args = &env.request.params["arguments"];
            let clip = self.listening_excerpt(args, ui_time);
            let mut response = tool_call_response(
                env.request.id.unwrap_or(Value::Null),
                clip.as_ref()
                    .map(|c| c.measurements())
                    .map_err(Clone::clone),
            );
            if tool != Some("analyze_performance")
                && let Ok(clip) = clip
                && let Some(content) = response
                    .result
                    .as_mut()
                    .and_then(|r| r["content"].as_array_mut())
            {
                content.push(clip.audio_block());
                self.coproducer
                    .record_activity("Shared an audio excerpt with an AI client");
            }
            let _ = env.reply_tx.send(Some(response));
        } else if matches!(
            tool,
            Some(
                "audition_preview"
                    | "combine_directions"
                    | "compare_reference"
                    | "critique_performance"
                    | "compare_alternatives"
                    | "refine_performance"
            )
        ) {
            let args = &env.request.params["arguments"];
            let result = if tool == Some("compare_reference") {
                self.compare_reference(ctx, args)
            } else if tool == Some("combine_directions") {
                self.combine_directions(ctx, args)
            } else if matches!(
                tool,
                Some("critique_performance" | "compare_alternatives" | "refine_performance")
            ) {
                self.performance_review(ctx, tool.unwrap(), args, audition::offline)
            } else {
                self.audition(ctx, args)
            };
            let _ = env.reply_tx.send(Some(tool_call_response(
                env.request.id.unwrap_or(Value::Null),
                result,
            )));
        } else if matches!(tool, Some("bounce_and_analyze" | "analyze_mix")) {
            self.spawn_coproducer_bounce(ctx, env, crate::plugin_worker::mcp_bounce);
        } else {
            self.execute_coproducer(env, ui_time);
        }
    }

    fn execute_coproducer(&mut self, env: LiveRpcEnvelope, ui_time: f64) {
        let mut adapter = DawAppMcpAdapter { app: self, ui_time };
        let is_view = env.request.params["name"] == "view_audio";
        let is_journal = env.request.params["name"] == "session_journal";
        let reviewing = matches!(
            env.request.params["name"].as_str(),
            Some(
                "revise_dynamics"
                    | "develop_motif"
                    | "stage_performance"
                    | "stage_ensemble"
                    | "stage_mix"
                    | "import_midi_clip"
                    | "choose_clip_take"
                    | "edit_midi_expression"
                    | "write_pitch_glide"
                    | "load_sampler_instrument"
                    | "place_arrangement_clips"
            )
        ) || env.request.params["name"] == "batch"
            && env.request.params["arguments"]["dry_run"] == true;
        let mut resp = handle_request(&mut adapter, env.request);
        // Authorization can also fail at the final mutation guard, e.g. if
        // recording started while a request was queued.
        if let Some(result) = resp.as_mut().and_then(|v| v.result.as_mut())
            && result["structuredContent"]["code"] == "request_failed"
            && let Some(blocker) = adapter.edit_blocker()
            && result["structuredContent"]["message"] == blocker
        {
            result["structuredContent"] = json!({"code":"access_restricted","message":blocker,"next_read":"get_overdaw_context","retry_safe":false});
        }
        if is_journal {
            self.coproducer.journal.loaded = None;
        }
        if is_view
            && resp
                .as_ref()
                .and_then(|r| r.result.as_ref())
                .is_some_and(|v| v["isError"] == false)
        {
            self.coproducer
                .record_activity("Shared a picture of the sound with an AI client");
        }
        if reviewing
            && resp
                .as_ref()
                .and_then(|r| r.result.as_ref())
                .is_some_and(|v| v["isError"] == false)
        {
            self.coproducer.panel_open = true;
            self.coproducer.record_activity("Batch preview ready");
        }
        let _ = env.reply_tx.send(resp);
    }

    #[cfg(test)]
    pub(crate) fn draw_clip_ideas(&mut self, ui: &mut egui::Ui) {
        if let Some(mut dock) = self.reserve_producer(ui) {
            self.draw_producer(&mut dock);
        } else {
            self.draw_coproducer_window(ui.ctx());
        }
    }

    /// Reserve space before the central panel, but dispatch review actions only
    /// after frame edits commit. This keeps a preview out of the active undo gesture.
    pub(crate) fn reserve_producer(&mut self, ui: &mut egui::Ui) -> Option<egui::Ui> {
        if !self.coproducer.visible() || ui.available_width() < 760. {
            return None;
        }
        let max = (ui.available_width() - 430.).min(560.);
        // A temporary cap (e.g. reopening Library) must not replace the user's width.
        let preferred = self.layout.producer_width.min(max);
        // egui remembers the last displayed size. Restore the preferred
        // width for one frame when the space becomes available again.
        let restore = self.layout.producer_cap.is_some_and(|cap| max > cap);
        let dock = egui::Panel::right("producer_dock")
            .resizable(true)
            .default_size(preferred)
            .min_size(if restore { preferred } else { 310. })
            .max_size(max)
            .show(ui, |ui| {
                let rect = ui.available_rect_before_wrap();
                // Content is painted later into a child, so reserve its full
                // width here or the panel shrinks to its minimum next frame.
                ui.set_min_width(rect.width());
                let mut content = ui.new_child(
                    egui::UiBuilder::new()
                        .id_salt("producer_content")
                        .max_rect(rect),
                );
                content.set_clip_rect(rect.intersect(ui.clip_rect()));
                content
            });
        let width = dock.response.rect.width();
        self.layout.producer_cap =
            (self.layout.producer_width > max && width >= max - 1.).then_some(max);
        if self.layout.producer_cap.is_none() && !ui.input(|i| i.pointer.any_down()) {
            self.layout.producer_width = width.round().clamp(310., 560.);
        }
        Some(dock.inner)
    }

    pub(crate) fn draw_producer(&mut self, ui: &mut egui::Ui) {
        use ProducerTab::*;
        let ctx = ui.ctx().clone();
        let producer = &mut self.coproducer;
        if !producer.visible() {
            return;
        }
        if (producer.ideas_open && !producer.panel_open)
            || (producer.preview.is_none() && producer.tab == Review && producer.had_preview)
        {
            producer.tab = Ideas;
        }
        producer.had_preview = producer.preview.is_some();
        ui.horizontal(|ui| {
            ui.label(theme::heading("Co-Producer"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(
                        theme::Button::icon(theme::Icon::Close)
                            .small()
                            .kind(theme::Kind::Ghost)
                            .tooltip("Close Co-Producer"),
                    )
                    .clicked()
                {
                    producer.panel_open = false;
                    producer.ideas_open = false;
                }
                if producer.enabled {
                    ui.colored_label(theme::role::accent(), "AI enabled");
                }
            });
        });
        if !producer.visible() {
            return;
        }
        let review = if producer.preview.is_some() {
            "Review •"
        } else {
            "Review"
        };
        if theme::tabs(
            ui,
            "producer_tabs",
            &mut producer.tab,
            &[
                (Ideas, "Ideas"),
                (Review, review),
                (History, "History"),
                (Setup, "Setup"),
            ],
            &[],
            theme::Size::Medium,
        ) {
            producer.ideas_open = producer.tab == Ideas;
            producer.panel_open = producer.tab != Ideas;
        }
        ui.separator();
        let tab = producer.tab;
        if tab == Review && self.coproducer.preview.is_some() {
            self.draw_batch_preview(ui);
            return;
        }
        egui::ScrollArea::vertical()
            .id_salt(("producer_tab", tab))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if let Some(err) = &self.coproducer.last_error {
                    ui.colored_label(theme::role::DANGER, err);
                }
                match tab {
                    Ideas => {
                        self.draw_ideas_content(ui);
                        if !self.coproducer.arrangement_open {
                            self.draw_endings(ui);
                        }
                    }
                    Review => {
                        self.remember_why(ui);
                        self.draw_production_status(ui);
                        self.draw_production_review(ui);
                        if self.latest_coproducer_bounce().is_none() {
                            ui.label(
                                "Preview a suggestion in Ideas to compare it with the original.",
                            );
                        }
                        self.draw_mix_report(ui, &ctx);
                    }
                    History => {
                        ui.collapsing("Creative journal", |ui| self.draw_journal(ui));
                        if self.coproducer.memory.history().any(|r| r.2 == "applied") {
                            ui.collapsing("Accepted proposals", |ui| {
                                for (_, label, _) in self
                                    .coproducer
                                    .memory
                                    .history()
                                    .filter(|r| r.2 == "applied")
                                {
                                    ui.small(label.trim_start_matches("Co-Producer: "));
                                }
                            });
                        }
                        ui.label(theme::micro_heading("Recent Co-Producer Activity"));
                        if self.coproducer.activity_log.is_empty() {
                            ui.weak("No AI activity yet. Connect a client in Setup.");
                        } else {
                            egui::ScrollArea::vertical()
                                .max_height(140.0)
                                .show(ui, |ui| {
                                    for line in &self.coproducer.activity_log {
                                        ui.small(line);
                                    }
                                });
                        }

                        self.draw_mix_report(ui, &ctx);
                    }
                    Setup => self.draw_producer_setup(ui, &ctx),
                }
            });
    }

    fn draw_mix_report(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if let Some(report) = self.latest_coproducer_bounce() {
            bounce::draw_report(ui, &report);
            let chosen = self
                .coproducer
                .preview
                .as_ref()
                .filter(|_| self.coproducer.trial.is_none())
                .map(bounce::Listen::to);
            if let Some(args) = bounce::review_panel(ui, &self.project, &report, chosen)
                && let Err(reason) = self.audition(ctx, &args)
            {
                self.coproducer.last_error = Some(plain_text(&reason));
            }
        }
    }

    fn draw_producer_setup(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            let running = self.coproducer.is_running();
            let status = if !self.coproducer.enabled {
                ("Stopped", theme::palette::text_faint())
            } else if !running {
                ("Error", theme::role::DANGER)
            } else if self.coproducer.read_only {
                ("Read-Only", theme::role::SOLO)
            } else if self.coproducer.propose_only {
                ("Propose only", theme::role::SOLO)
            } else {
                ("Available", theme::role::ONLINE)
            };
            ui.colored_label(status.1, format!("● {}", status.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::theme::checkbox(ui, &mut self.coproducer.enabled, "Allow AI clients")
                    .changed()
                {
                    if self.coproducer.enabled {
                        self.ensure_coproducer_server(ctx);
                    } else {
                        self.stop_coproducer_server();
                    }
                }
            });
        });

        self.draw_client_access(ui);
        ui.collapsing("Connect an AI client (MCP)", |ui| {
            self.draw_mcp_connection(ui, ctx)
        });
    }

    /// Compact windows use the same content, with enough height for the action row.
    pub(crate) fn draw_coproducer_window(&mut self, ctx: &egui::Context) {
        if !self.coproducer.visible() {
            return;
        }
        let screen = ctx.content_rect();
        let size = egui::vec2(
            (screen.width() - 24.).clamp(200., 400.),
            (screen.height() - 120.).clamp(160., 700.),
        );
        egui::Window::new("Co-Producer")
            .id(crate::modal_focus::Window::CoProducer.id())
            .title_bar(false)
            .default_size(size)
            .default_pos(egui::pos2(screen.right() - size.x - 12., 92.))
            .show(ctx, |ui| self.draw_producer(ui));
    }

    fn draw_mcp_connection(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if let (Some(url), Some(token)) = (
            self.coproducer.url(),
            self.coproducer.token().map(str::to_owned),
        ) {
            ui.separator();

            let exe_path = std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| "daw-ui".to_owned());
            let stdio_snippet = serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "overdaw": {
                        "command": exe_path,
                        "args": ["--mcp-stdio"]
                    }
                }
            }))
            .unwrap_or_default();

            ui.horizontal(|ui| {
                if ui.button("Copy stdio MCP config").clicked() {
                    ctx.copy_text(stdio_snippet.clone());
                    self.set_status("Copied stdio MCP config JSON", false, self.last_ui_time);
                }
                if ui.button("Copy HTTP URL + token").clicked() {
                    ctx.copy_text(format!("{url}\nAuthorization: Bearer {token}"));
                    self.set_status(
                        "Copied live HTTP URL & bearer token",
                        false,
                        self.last_ui_time,
                    );
                }
            });
            ui.small(format!("Loopback URL: {url}"));
            ui.small(
                "Stdio connects to the last enabled window. Reconnect after switching projects.",
            );
        } else {
            ui.weak("Tick Allow AI clients above to connect one.");
        }
    }

    fn coproducer_mutation_guard(&self) -> Result<(), String> {
        if self.coproducer.read_only {
            return Err("Co-Producer is currently in Read-Only Lock mode".to_owned());
        }
        self.coproducer_snapshot_guard()
    }

    fn coproducer_snapshot_guard(&self) -> Result<(), String> {
        if self.recording.timing_locked() {
            return Err("User is currently recording; retry after recording finishes".to_owned());
        }
        if self.edits.dragging() || self.edits.param_gesture().is_some() {
            return Err("User is actively dragging a control; retry in a moment".to_owned());
        }
        if self.save_path_change_pending() {
            return Err("A Save As is in progress; wait for the new project filename.".into());
        }
        if let Some(reason) = self.files.modal_reason() {
            return Err(format!(
                "{reason}; ask the user to answer it in the OverDAW window, then retry"
            ));
        }
        Ok(())
    }

    /// MCP Undo and Redo only move the Co-Producer's own steps. The history
    /// is shared with the user, so taking back whatever step is newest
    /// used to revert the user's own edits. An automation write in
    /// progress is the user's newest edit too, and it is left running.
    fn coproducer_history_guard(&self, undo: bool) -> Result<(), String> {
        let verb = if undo { "undo" } else { "redo" };
        if self.edits.batch_open() || !self.auto_write.sessions.is_empty() {
            return Err(format!(
                "The user is writing automation right now, so their edit is the newest step; \
                 the Co-Producer can't {verb} until they stop"
            ));
        }
        let (available, label) = if undo {
            (self.edits.can_undo(), self.edits.next_undo_label())
        } else {
            (self.edits.can_redo(), self.edits.next_redo_label())
        };
        if !available {
            return Err(format!("nothing to {verb}"));
        }
        if label.is_some_and(daw_mcp::tools::is_coproducer_label) {
            return Ok(());
        }
        let step = if undo {
            self.edits.undo_labels(&self.project).pop()
        } else {
            self.edits.redo_labels(&self.project).into_iter().next()
        }
        .unwrap_or_default();
        Err(format!(
            "The next step to {verb} is the user's own edit (\"{step}\"), not a Co-Producer edit, \
             so it was left alone. Ask the user to {verb} it in OverDAW if they want to."
        ))
    }
}

fn reject(env: LiveRpcEnvelope, message: String) {
    let id = env.request.id.unwrap_or(Value::Null);
    let _ = env
        .reply_tx
        .send(Some(tool_call_response(id, Err(message))));
}

pub(crate) struct DawAppMcpAdapter<'a> {
    pub(crate) app: &'a mut DawApp,
    pub(crate) ui_time: f64,
}

impl LiveHostBackend for DawAppMcpAdapter<'_> {
    fn project(&self) -> &Project {
        &self.app.project
    }

    fn memory(&mut self) -> &mut daw_mcp::tools::SessionMemory {
        &mut self.app.coproducer.memory
    }
    fn session_access(&self) -> Value {
        let state = &self.app.coproducer;
        json!({"desktop":true,"local_trial":state.trial.is_some(),"bounce_busy":state.bounce.is_some(),"playing":self.app.transport.playing_target(&self.app.project.transport),"mode":state.access_mode(),"audio_sharing":state.share_audio && !state.read_only && state.trial.is_none(),"image_sharing":state.share_images && !state.read_only && state.trial.is_none(),"read_only":state.read_only,"recording":self.app.recording.session.is_some(),"finalizing":self.app.recording.is_finalizing(),"follow_ai":self.app.coproducer.follow_ai})
    }
    fn recording_status(&self, offset: usize, limit: usize) -> Result<Value, String> {
        Ok(self.app.mcp_recording_status(offset, limit))
    }
    fn edit_blocker(&self) -> Option<String> {
        self.app.coproducer_mutation_guard().err().or_else(|| {
            self.app
                .coproducer
                .trial
                .is_some()
                .then(|| "Finish the local comparison in OverDAW first.".to_owned())
        })
    }
    fn batch_preview(&mut self) -> &mut Option<daw_mcp::tools::BatchPreview> {
        &mut self.app.coproducer.preview
    }

    fn edit_revision(&self) -> (u64, u64) {
        (self.app.doc.generation, self.app.edits.history().revision())
    }

    fn supports_direction_intent(&self) -> bool {
        true
    }
    fn preview_verification(&self, id: &str) -> Option<Value> {
        self.app.verification_status(id)
    }
    fn check_preview_apply(&self, id: &str) -> Result<(), String> {
        self.app.check_direction(id)?;
        self.app.verify_apply_media(id)
    }

    fn prepare_preview(&mut self) -> Result<(), String> {
        self.app.coproducer_mutation_guard()?;
        self.app.coproducer_snapshot_guard()?;
        let failures = self.app.snapshot_all_clap_states_into_project();
        if let Some(message) = crate::clap_sync::snapshot_abort_message(&failures) {
            return Err(message);
        }
        Ok(())
    }
    fn prepare_analysis(&mut self) -> Result<(), String> {
        self.app.coproducer_snapshot_guard()?;
        let mut failures = self.app.snapshot_all_clap_states_into_project();
        // A plug-in that crashed while the song played can't say how it is
        // set now. Measure it as reloading it would bring it back, instead of
        // refusing to measure the other tracks.
        let gone = self.app.exited_plugins();
        failures.retain(|failure| !gone.contains(&failure.plugin_id));
        match failures.first() {
            Some(failure) => Err(format!(
                "{} isn't ready to be measured: {}. Try again in a moment.",
                failure.plugin_id, failure.error
            )),
            None => Ok(()),
        }
    }

    fn outside_renderer(&self) -> Option<Arc<dyn daw_mcp::analysis::outside::OutsideRenderer>> {
        Some(Arc::new(crate::plugin_worker::CheckRenderer {
            recording: Arc::clone(&self.app.coproducer.recording),
        }))
    }

    fn discovered_plugins(&self) -> &[DiscoveredClapPlugin] {
        &self.app.clap.discovered
    }

    fn plugin_scan_status(&self) -> PluginScanStatus {
        if self.app.clap.scan_rx.is_some() {
            PluginScanStatus::Running
        } else if self.app.clap.scanned {
            PluginScanStatus::Done
        } else {
            PluginScanStatus::NotRun
        }
    }

    fn start_plugin_scan(&mut self) -> bool {
        let started = self.app.start_plugin_scan();
        if started {
            self.app
                .set_status("Co-Producer: scanning plug-ins…", false, self.ui_time);
        }
        started
    }

    fn selection(&self) -> (Option<u64>, Option<u64>) {
        let clip_id = self.app.selected_clip.map(|sel| match sel {
            SelectedClip::Midi(id) | SelectedClip::Audio(id) => id,
        });
        (self.app.selected_track_id, clip_id)
    }

    fn runtime_status(&self) -> HostRuntimeStatus {
        let snap = self.app.latest_telemetry.as_ref();
        let meter = self.app.project.signature_map();
        let playhead_tick = self.app.transport.playhead_tick;
        let track_peaks = snap
            .map(|s| {
                self.app
                    .project
                    .tracks
                    .iter()
                    .filter_map(|t| {
                        let (l, r) = s.track_peak(t.id);
                        (l > 0.0 || r > 0.0).then(|| TrackPeakDto {
                            track_id: t.id,
                            name: t.name.clone(),
                            left: l,
                            right: r,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut pending_plugin_probes: Vec<String> = self
            .app
            .clap
            .probe_held
            .iter()
            .map(|((tid, role), (key, err))| match err {
                Some(e) => format!("track:{tid} {}: {key} ({e})", slot_label(*role)),
                None => format!("track:{tid} {}: {key} (probing)", slot_label(*role)),
            })
            .collect();
        pending_plugin_probes.sort();

        let mut failed_plugins: Vec<String> = self
            .app
            .clap
            .failed_mounts
            .iter()
            .map(|((tid, role), (name, err))| {
                format!("track:{tid} {}: {name}: {err}", slot_label(*role))
            })
            .collect();
        failed_plugins.sort();
        let (mut state, last_callback_age_ms) = self.app.stream_heartbeat();
        let host = self.app.audio.host.as_ref();
        let last_stream_error = if host.is_some_and(|h| h.engine_panicked()) {
            state = "stalled";
            Some(daw_engine::host::ENGINE_PANIC_MESSAGE.to_owned())
        } else {
            host.and_then(|h| h.last_stream_error())
        };

        HostRuntimeStatus {
            playing: self
                .app
                .transport
                .playing_target(&self.app.project.transport),
            playhead_tick,
            playhead_pos: meter.position(playhead_tick).to_string(),
            metronome_enabled: self.app.metronome.enabled,
            metronome_gain: self.app.metronome.gain,
            audio_online: state == "running",
            audio_configured: host.is_some(),
            stream_state: Some(state),
            stream_errors: host.map_or(0, |h| {
                h.error_count.load(std::sync::atomic::Ordering::Relaxed)
            }),
            last_stream_error,
            last_callback_age_ms,
            active_voices: snap.map_or(0, |s| u32::from(s.active_voices)),
            peak_left: snap.map_or(0.0, |s| s.peak_left),
            peak_right: snap.map_or(0.0, |s| s.peak_right),
            momentary_lufs: snap.map_or(f32::NEG_INFINITY, |s| s.momentary_lufs),
            short_term_lufs: snap.map_or(f32::NEG_INFINITY, |s| s.short_term_lufs),
            integrated_lufs: snap.map_or(f32::NEG_INFINITY, |s| s.integrated_lufs),
            dsp_load: snap.map_or(0.0, |s| s.dsp_load),
            overruns: snap.map_or(0, |s| s.overruns),
            track_peaks,
            pending_plugin_probes,
            failed_plugins,
            undo_depth: self.app.edits.undo_len(),
            redo_depth: self.app.edits.redo_labels(&self.app.project).len(),
        }
    }

    fn list_slot_params(
        &mut self,
        track_id: u64,
        role: ClapPluginRole,
    ) -> Result<Vec<ParamDto>, String> {
        if let Some(rec) = self.app.clap.mounted.get(&(track_id, role))
            && let Some(loaded) = self.app.clap.instances.get_mut(&rec.instance_id)
        {
            return Ok(loaded
                .list_params()
                .into_iter()
                .map(|p| ParamDto {
                    id: p.id,
                    name: p.name,
                    min: p.min_value,
                    max: p.max_value,
                    default: p.default_value,
                    value: p.value,
                    stepped: p.is_stepped,
                    readonly: p.is_readonly,
                    unit: String::new(),
                    display: p.display,
                })
                .collect());
        }

        let cfg = slot_cfg(&self.app.project, track_id, role)
            .ok_or_else(|| "no plug-in mounted in that slot".to_owned())?;
        inspect_builtin_params(&cfg.plugin_id, &cfg.state_blob).ok_or_else(|| {
            "plug-in is not currently mounted live; make sure audio is online or wait a frame for mounting"
                .to_owned()
        })
    }

    fn set_live_params(&mut self, edit: &PluginParamEdit) -> Result<(), String> {
        let (track_id, role, updates) = (edit.track_id, edit.role, &edit.updates);
        self.app.coproducer_mutation_guard()?;
        let failures = self.app.snapshot_all_clap_states_into_project();
        if let Some(reason) = crate::clap_sync::snapshot_abort_message(&failures) {
            return Err(reason);
        }
        let before = self.app.project.clone();
        let previous = self.list_slot_params(track_id, role)?;
        let changes_value = updates.iter().any(|(id, value)| {
            previous
                .iter()
                .any(|p| p.id == *id && (p.value - *value).abs() > 1e-6)
        });
        let is_mounted = self.app.clap.mounted.contains_key(&(track_id, role));
        let mut sync = edit.apply_to_project(&mut self.app.project)?;
        let is_builtin_updated = sync.contains(edit::Sync::CLAP);
        if !is_mounted {
            sync |= edit::Sync::CLAP;
        }

        let msg = format!("Co-Producer: updated {} params", updates.len());
        let changed = self.app.commit_labeled_edit(&before, sync, Some(&msg));
        if self.app.edits.last_edit_rejected() {
            return Err("Edit cancelled: project would exceed playback/save budget".to_owned());
        }
        // Dispatch live audio-thread parameter updates only after the edit commits.
        if is_mounted && let Some(ch) = &mut self.app.audio.engine {
            for &(param_id, value) in updates {
                ch.clap_cmd_tx.send(ClapTrackCommand::SetParam {
                    track_id,
                    role,
                    param_id,
                    value,
                });
            }
            if let Some(rec) = self.app.clap.mounted.get(&(track_id, role))
                && let Some(loaded) = self.app.clap.instances.get_mut(&rec.instance_id)
            {
                if !is_builtin_updated && changes_value {
                    self.app
                        .clap
                        .pending_param_state
                        .insert(rec.instance_id, rec.config.state_blob.clone());
                }
                loaded.mark_dirty();
            }
        }
        // Third-party mounted CLAP params are updated asynchronously via the audio ring buffer,
        // so `cfg.state_blob` matches `before`'s pre-edit snapshot until the next state snapshot;
        // record that pending change so Ctrl+Z still reverts the parameter edit.
        if !changed && !is_builtin_updated && is_mounted && !updates.is_empty() {
            self.app.edits.record_pending_change(&before, Some(&msg));
        }
        self.app.follow_parameters(
            track_id,
            role,
            updates.iter().map(|u| u.0).collect(),
            self.ui_time,
        );
        self.app.coproducer.record_activity(msg.clone());
        self.app.set_undoable_status(msg, self.ui_time);
        Ok(())
    }

    fn mutate_project(
        &mut self,
        sync_hints: EditSync,
        label: &str,
        f: ProjectMutation<'_>,
    ) -> Result<Value, String> {
        self.app.coproducer_mutation_guard()?;
        self.app.snapshot_clap_states_into_project();
        let before = self.app.project.clone();
        let mut focus = None;

        let mut value = match f(&mut self.app.project, &mut focus) {
            Ok(val) => val,
            Err(err) => {
                self.app.project = before;
                return Err(err);
            }
        };

        let earlier = self.app.edits.take_phrase_news();
        let changed = self
            .app
            .commit_labeled_edit(&before, sync_hints, Some(label));
        let news = self.app.edits.take_phrase_news();
        daw_mcp::tools::add_phrase_news(&mut value, &news);
        // The client gets its own copy; the user still hears both.
        self.app.edits.note_phrase_news(earlier);
        self.app.edits.note_phrase_news(news);
        if self.app.edits.last_edit_rejected() {
            return Err("Edit cancelled: project would exceed playback/save budget".to_owned());
        }
        if self.app.coproducer.follow_ai
            && let Some((tid, cid)) = focus
            && let Some(track) = self.app.project.track(tid)
        {
            if self.app.selected_track_id != Some(tid) {
                self.app.selected_clip = None;
            }
            self.app.selected_track_id = Some(tid);
            self.app.mixer.reveal_track(tid);
            if let Some(cid) = cid.filter(|&id| {
                track.clips.iter().any(|c| c.id == id)
                    || track.audio_clips.iter().any(|c| c.id == id)
            }) {
                let selected = if track.audio_clips.iter().any(|c| c.id == cid) {
                    SelectedClip::Audio(cid)
                } else {
                    SelectedClip::Midi(cid)
                };
                self.app.selected_clip = Some(selected);
                if matches!(selected, SelectedClip::Midi(_)) {
                    self.app.bottom_tab = BottomTab::PianoRoll;
                }
            }
        }
        if changed {
            if self.app.coproducer.follow_ai
                && let Some(row) = value["results"]
                    .as_array()
                    .and_then(|rows| rows.iter().rev().find(|r| r["tool"] == "set_plugin_params"))
                && let Some(t) = row["result"]["track_id"].as_u64()
                && let Some(role) = row["result"]["role"].as_str().and_then(|s| {
                    if s == "instrument" {
                        Some(ClapPluginRole::Instrument)
                    } else {
                        s.strip_prefix("effect:")?
                            .parse()
                            .ok()
                            .map(ClapPluginRole::Effect)
                    }
                })
                && let Some(updates) = row["result"]["updated"].as_array()
            {
                self.app.follow_parameters(
                    t,
                    role,
                    updates
                        .iter()
                        .filter_map(|v| v["id"].as_u64().and_then(|id| id.try_into().ok()))
                        .collect(),
                    self.ui_time,
                );
            }
            self.app.coproducer.record_activity(label);
            self.app.set_undoable_status(label, self.ui_time);
        }
        Ok(value)
    }

    fn run_transport(&mut self, cmd: TransportCommand) -> Result<Value, String> {
        self.app.coproducer_mutation_guard()?;
        match cmd {
            TransportCommand::Play => {
                if self.app.playback_blocked_over_budget() {
                    return Err("Playback disabled: project exceeds playback budget".to_owned());
                }
                if self.app.audio.engine.is_some() {
                    let tx = self.app.audio.engine.as_mut().map(|c| &mut c.cmd_tx);
                    self.app
                        .transport
                        .set_playing(&mut self.app.project.transport, true, tx);
                } else {
                    self.app.project.transport.playing = true;
                }
            }
            TransportCommand::Pause => {
                if self.app.audio.engine.is_some() {
                    let tx = self.app.audio.engine.as_mut().map(|c| &mut c.cmd_tx);
                    self.app
                        .transport
                        .set_playing(&mut self.app.project.transport, false, tx);
                } else {
                    self.app.project.transport.playing = false;
                }
            }
            TransportCommand::TogglePlay => {
                if self.app.audio.engine.is_some() {
                    self.app.toggle_play_or_finish_recording(self.ui_time);
                } else {
                    self.app.project.transport.playing = !self.app.project.transport.playing;
                }
            }
            TransportCommand::Stop => {
                let tx = self.app.audio.engine.as_mut().map(|c| &mut c.cmd_tx);
                self.app
                    .transport
                    .stop_and_rewind(&mut self.app.project.transport, tx);
            }
            TransportCommand::SeekTick(tick) => {
                let tx = self.app.audio.engine.as_mut().map(|c| &mut c.cmd_tx);
                self.app
                    .transport
                    .issue_seek_tick(tick, &mut self.app.project.transport, tx);
            }
            TransportCommand::SetLoopEnabled(enabled) => {
                // Named like every other Co-Producer step, so MCP Undo can take it back.
                self.app.snapshot_clap_states_into_project();
                let before = self.app.project.clone();
                self.app.project.transport.loop_region.enabled = enabled;
                let label = format!("{}transport", daw_mcp::tools::EDIT_LABEL_PREFIX);
                if self
                    .app
                    .commit_labeled_edit(&before, edit::Sync::NONE, Some(&label))
                {
                    self.app
                        .send_command(daw_core::Command::SetLoopEnabled(enabled));
                }
            }
            TransportCommand::SetMetronome { enabled, gain } => {
                if let Some(en) = enabled {
                    self.app.metronome.enabled = en;
                }
                if let Some(g) = gain
                    && g.is_finite()
                {
                    self.app.metronome.gain = g.clamp(0.0, 1.0);
                }
                self.app.send_metronome_params();
            }
        }
        serde_json::to_value(self.runtime_status()).map_err(|e| e.to_string())
    }

    fn undo(&mut self) -> Result<Value, String> {
        self.app.coproducer_mutation_guard()?;
        self.app.coproducer_history_guard(true)?;
        if !self.app.perform_undo(self.ui_time) {
            return Err("nothing to undo".to_owned());
        }
        self.app.coproducer.record_activity("Co-Producer: undo");
        Ok(json!({ "undone": true }))
    }

    fn redo(&mut self) -> Result<Value, String> {
        self.app.coproducer_mutation_guard()?;
        self.app.coproducer_history_guard(false)?;
        if !self.app.perform_redo(self.ui_time) {
            return Err("nothing to redo".to_owned());
        }
        self.app.coproducer.record_activity("Co-Producer: redo");
        Ok(json!({ "redone": true }))
    }

    fn project_path(&self) -> Option<&Path> {
        self.app.doc.path.as_deref()
    }

    fn decode_sample_file(
        &mut self,
        path: &Path,
        _max_frames: usize,
    ) -> Result<Arc<DecodedAudio>, String> {
        self.app.coproducer_mutation_guard()?;
        self.app
            .audio_cache
            .get_cached(path)
            .cloned()
            .ok_or_else(|| format!("Sample has not been prepared: {}", path.display()))
    }

    fn bounce_and_analyze(&mut self, _: &Map<String, Value>) -> Result<Value, String> {
        Err("Desktop bounces require the supervised render worker".into())
    }

    fn last_bounce(&mut self) -> Result<Value, String> {
        Ok(self.app.coproducer_bounce_status())
    }

    fn search_samples(&self, _: &Map<String, Value>) -> Result<Value, String> {
        Err("Desktop sample searches require the background worker".into())
    }
}

fn slot_label(role: ClapPluginRole) -> String {
    match role {
        ClapPluginRole::Instrument => "instrument".to_owned(),
        ClapPluginRole::Effect(idx) => format!("effect:{idx}"),
    }
}

fn slot_cfg(
    project: &Project,
    track_id: u64,
    role: ClapPluginRole,
) -> Option<&daw_core::ClapPluginConfig> {
    if track_id == MASTER_BUS_ID {
        return match role {
            ClapPluginRole::Effect(idx) => project.master_effects.get(usize::from(idx)),
            ClapPluginRole::Instrument => None,
        };
    }
    let track = project.track(track_id)?;
    match role {
        ClapPluginRole::Instrument => track.clap_instrument.as_ref(),
        ClapPluginRole::Effect(idx) => track.clap_effects.get(usize::from(idx)),
    }
}

#[cfg(test)]
mod tests {
    mod timeline_audio;
    use super::*;
    use daw_mcp::tools::call_tool_with_discovery;

    #[test]
    /// Build late_latency.c with OVERDAW_TEST_FIXED_LATENCY defined, then set
    /// CLAP_PATH to its folder and OVERDAW_TEST_LATE_LATENCY_CLAP to its path.
    /// Optionally set OVERDAW_TEST_RESTART_CLAP to the original build to
    /// exercise a live restart before transferring the state to the renderer.
    #[ignore = "requires the compiled fixed-latency gain fixture"]
    fn external_gain_reaches_a_bounce_without_saving_the_song() {
        use crate::plugin_probe::{PluginProbes, probe_key};
        let offline_bundle = std::env::var("OVERDAW_TEST_LATE_LATENCY_CLAP").unwrap();
        let bundle =
            std::env::var("OVERDAW_TEST_RESTART_CLAP").unwrap_or_else(|_| offline_bundle.clone());
        let plugin_id = "org.overdaw.test.late";
        let dir = tempfile::tempdir().unwrap();
        for isolated in [false, true] {
            let mut app = DawApp::new();
            app.coproducer.read_only = false;
            app.project = daw_core::Project::demo_4bar();
            let t = app.project.tracks[0].id;
            app.project.tracks[0]
                .clap_effects
                .push(daw_core::ClapPluginConfig {
                    bundle_path: bundle.clone(),
                    plugin_id: plugin_id.into(),
                    plugin_name: "Late Latency".into(),
                    isolated,
                    ..Default::default()
                });
            app.project.normalize_plugin_refs();
            let mut engine = crate::edit::tests::attach_engine(&mut app);
            app.clap.probes = PluginProbes::default();
            let key = format!(
                "{}|isolated={isolated}",
                probe_key(&bundle, plugin_id).unwrap()
            );
            app.clap
                .probes
                .begin_test_probe(key)
                .send(crate::plugin_worker::ProbeOutcome::Ok)
                .unwrap();
            app.clap.probes.poll();
            app.sync_clap_plugins_at_rate(48_000, None, false);
            assert!(
                app.clap
                    .mounted
                    .contains_key(&(t, ClapPluginRole::Effect(0))),
                "{:?}",
                app.clap.failed_mounts
            );
            let mut run = |app: &mut DawApp| {
                for _ in 0..50 {
                    engine.render_interleaved_f32(&mut [0.; 512], 2);
                    if isolated {
                        std::thread::sleep(std::time::Duration::from_millis(6));
                    }
                    app.last_ui_time += 256. / 48_000.;
                    app.drain_clap_garbage();
                    app.service_clap_instances_at_rate_with(
                        48_000,
                        &mut daw_engine::clap_host::ClapAudioNode::isolate,
                    );
                    if !app
                        .clap
                        .mounted
                        .contains_key(&(t, ClapPluginRole::Effect(0)))
                    {
                        app.sync_clap_plugins_at_rate(48_000, None, false);
                    }
                }
            };
            run(&mut app);
            let measure = |app: &mut DawApp, label: &str| {
                let failures = app.snapshot_all_clap_states_into_project();
                assert!(failures.is_empty(), "{failures:?}");
                let args = json!({"range":"loop","format":"float32","sample_rate":48000,"analyze_tracks":false,"tail_secs":0.0,
                    "output_path":dir.path().join(format!("{isolated}-{label}.wav"))});
                let mut offline = app.project.clone();
                let cfg = &mut offline.tracks[0].clap_effects[0];
                let saved = f64::from_ne_bytes(cfg.state_blob.as_ref().try_into().unwrap());
                let expected = if label == "dry" { 1. } else { 0.42 };
                assert!(
                    (saved - expected).abs() < 1e-6,
                    "captured gain {saved} for {label}, isolated={isolated}"
                );
                // The regular fixture deliberately changes latency mid-render.
                // A fixed-latency build accepts the very same state bytes.
                cfg.bundle_path.clone_from(&offline_bundle);
                let report = daw_mcp::analysis::bounce_and_analyze_project(
                    &offline,
                    None,
                    args.as_object().unwrap(),
                )
                .unwrap();
                report["mix"]["peak_amplitude"].as_f64().unwrap()
            };
            let dry = measure(&mut app, "dry");
            assert!(dry > 0.);
            let mut adapter = DawAppMcpAdapter {
                app: &mut app,
                ui_time: 1.,
            };
            call_tool_with_discovery(
                &mut adapter,
                "set_plugin_params",
                &json!({"track":t,"slot":"effect","effect_index":0,"params":{"Gain":0.42}}),
            )
            .unwrap();
            assert!(!app.snapshot_all_clap_states_into_project().is_empty());
            run(&mut app);
            let changed = measure(&mut app, "gain");
            assert!(
                (changed / dry - 0.42).abs() < 0.001,
                "isolated {isolated}, ratio {}",
                changed / dry
            );
        }
    }

    #[test]
    fn http_preview_signals_review_without_stealing_history_and_applies_once() {
        let mut app = DawApp::new();
        app.coproducer.panel_open = true;
        app.coproducer.tab = ProducerTab::History;
        app.coproducer.enabled = true;
        app.coproducer.read_only = false;
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        app.ensure_coproducer_at(&ctx, || None);
        let initial = app.project.clone();
        let client = submit(
            &app,
            "batch",
            json!({"dry_run":true,"actions":[
                {"tool":"create_track","args":{"name":"Verse keys"}},
                {"tool":"set_track_mix","args":{"track":"Verse keys","muted":false}}
            ]}),
        );
        let response = finish(&mut app, &ctx, client);
        assert_eq!(response["isError"], false);
        assert!(app.coproducer.panel_open);
        let preview = app.coproducer.preview.as_ref().unwrap();
        assert_eq!(preview.skipped().len(), 1);
        let id = preview.id().to_owned();
        ctx.enable_accesskit();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| app.draw_producer(ui));
        assert_eq!(app.coproducer.tab, ProducerTab::History);
        assert!(
            output
                .platform_output
                .accesskit_update
                .as_ref()
                .unwrap()
                .nodes
                .iter()
                .any(|(_, node)| node.label() == Some("Review •")
                    || node.value() == Some("Review •"))
        );
        output.textures_delta.clear();
        assert_eq!(app.project, initial);
        let mut adapter = DawAppMcpAdapter {
            app: &mut app,
            ui_time: 3.,
        };
        daw_mcp::tools::accept_preview(&mut adapter, &id).unwrap();
        assert!(daw_mcp::tools::accept_preview(&mut adapter, &id).is_err());
        assert_eq!(adapter.app.edits.undo_len(), 1);
        adapter.undo().unwrap();
        assert_eq!(app.project, initial);
    }

    #[test]
    fn preview_rechecks_lock_and_document_even_with_matching_track_ids() {
        let mut app = DawApp::new();
        app.coproducer.read_only = false;
        let before = app.project.clone();
        let mut adapter = DawAppMcpAdapter {
            app: &mut app,
            ui_time: 1.0,
        };
        let mut batch = json!({
            "dry_run":true, "actions":[{"tool":"create_track","args":{"name":"Keys"}}]
        });
        let result = call_tool_with_discovery(&mut adapter, "batch", &batch).unwrap();
        batch["dry_run"] = json!(false);
        batch["preview_id"] = result["preview_id"].clone();
        adapter.app.coproducer.read_only = true;
        assert!(
            call_tool_with_discovery(&mut adapter, "batch", &batch)
                .unwrap_err()
                .contains("Read-Only")
        );
        adapter.app.coproducer.read_only = false;
        adapter.app.doc.generation += 1;
        assert!(
            call_tool_with_discovery(&mut adapter, "batch", &batch)
                .unwrap_err()
                .contains("stale")
        );
        assert_eq!(app.project, before);
        assert_eq!(app.edits.undo_len(), 0);
    }

    #[test]
    fn live_adapter_respects_read_only_and_gesture_locks_and_undoes_cleanly() {
        let mut app = DawApp::new();
        let initial_tracks = app.project.tracks.len();

        let batch = json!({
            "label": "Test Beat",
            "actions": [
                { "tool": "create_track", "args": { "name": "Live Drums", "plugin": "drums", "preset": "Crisp House" } },
                { "tool": "upsert_drum_pattern", "args": { "track": "Live Drums", "lanes": { "kick": "x...x...x...x..." } } }
            ]
        });

        // Blocked while read-only.
        app.coproducer.read_only = true;
        {
            let mut adapter = DawAppMcpAdapter {
                app: &mut app,
                ui_time: 1.0,
            };
            assert!(call_tool_with_discovery(&mut adapter, "batch", &batch).is_err());
        }
        app.coproducer.read_only = false;

        // Blocked while user drags a slider.
        app.edits.begin_frame(Some(app.project.clone()));
        app.commit_frame_edits(true, false);
        {
            let mut adapter = DawAppMcpAdapter {
                app: &mut app,
                ui_time: 1.0,
            };
            assert!(call_tool_with_discovery(&mut adapter, "batch", &batch).is_err());
        }
        app.edits.begin_frame(Some(app.project.clone()));
        app.commit_frame_edits(false, false);

        // Succeeds when unlocked, selects track/clip under follow_ai, and creates 1 undo step.
        app.coproducer.follow_ai = true;
        {
            let mut adapter = DawAppMcpAdapter {
                app: &mut app,
                ui_time: 2.0,
            };
            let res = call_tool_with_discovery(&mut adapter, "batch", &batch).unwrap();
            assert_eq!(res["count"], 2);
        }
        assert_eq!(app.project.tracks.len(), initial_tracks + 1);
        assert_eq!(app.edits.undo_len(), 1);
        let drum_id = app
            .project
            .tracks
            .iter()
            .find(|t| t.name == "Live Drums")
            .unwrap()
            .id;
        assert_eq!(app.selected_track_id, Some(drum_id));
        assert!(matches!(app.selected_clip, Some(SelectedClip::Midi(_))));

        // Single undo reverts both track and pattern.
        {
            let mut adapter = DawAppMcpAdapter {
                app: &mut app,
                ui_time: 3.0,
            };
            call_tool_with_discovery(&mut adapter, "undo", &json!({})).unwrap();
        }
        assert_eq!(app.project.tracks.len(), initial_tracks);
    }

    #[test]
    fn http_server_and_poll_coproducer_round_trip_and_window_draws() {
        let mut app = DawApp::new();
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);

        let dir = tempfile::tempdir().unwrap();
        let disc = dir.path().join("live-mcp.json");
        let (tx, rx) = mpsc::channel();
        let wake_ctx = ctx.clone();
        let server = LiveHttpServer::start(
            None,
            Some(disc),
            tx,
            Arc::new(move || wake_ctx.request_repaint()),
        )
        .unwrap();
        let port = server.port();
        let token = server.token().to_owned();
        app.coproducer.enabled = true;
        app.coproducer.rpc_rx = Some(rx);
        app.coproducer.server = Some(server);
        app.coproducer.panel_open = true;

        let rpc = json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {
                "name": "set_tempo_meter_loop",
                "arguments": { "bpm": 96.0, "loop_bars": 4 }
            }
        });
        let client = std::thread::spawn(move || {
            daw_mcp::transport::post_mcp_http(port, &token, rpc.to_string().as_bytes()).unwrap()
        });

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !client.is_finished() && std::time::Instant::now() < deadline {
            app.poll_coproducer(&ctx, 1.0);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let (status, body) = client.join().unwrap();
        assert_eq!(status, 200);
        let resp: daw_mcp::protocol::JsonRpcResponse = serde_json::from_slice(&body).unwrap();
        assert_eq!(resp.result.unwrap()["isError"], false);
        assert_eq!(app.project.transport.bpm, 96.0);

        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.draw_coproducer_window(ui.ctx());
        });
        output.textures_delta.clear();
        app.stop_coproducer_server();
        app.coproducer.enabled = false;
    }

    fn write_wav(path: &Path, sample_rate: u32, left: &[f32]) {
        let frames = left.len();
        let data_bytes = (frames * 4) as u32;
        let riff_size = 36 + data_bytes;
        let mut bytes = Vec::with_capacity(44 + data_bytes as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&riff_size.to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&(sample_rate * 4).to_le_bytes());
        bytes.extend_from_slice(&4_u16.to_le_bytes());
        bytes.extend_from_slice(&16_u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_bytes.to_le_bytes());
        for &s in left {
            let q = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            bytes.extend_from_slice(&q.to_le_bytes());
            bytes.extend_from_slice(&q.to_le_bytes());
        }
        std::fs::write(path, bytes).unwrap();
    }

    pub(super) fn submit(
        app: &DawApp,
        tool: &str,
        args: Value,
    ) -> std::thread::JoinHandle<(u16, Vec<u8>)> {
        let server = app.coproducer.server.as_ref().unwrap();
        let port = server.port();
        let token = server.token().to_owned();
        let rpc = json!({"jsonrpc":"2.0","id":12,"method":"tools/call",
            "params":{"name":tool,"arguments":args}});
        std::thread::spawn(move || {
            daw_mcp::transport::post_mcp_http(port, &token, rpc.to_string().as_bytes()).unwrap()
        })
    }

    fn pump_until(app: &mut DawApp, ctx: &egui::Context, done: impl Fn(&DawApp) -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !done(app) {
            assert!(std::time::Instant::now() < deadline);
            app.poll_coproducer(ctx, 2.);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    pub(super) fn finish(
        app: &mut DawApp,
        ctx: &egui::Context,
        client: std::thread::JoinHandle<(u16, Vec<u8>)>,
    ) -> Value {
        pump_until(app, ctx, |_| client.is_finished());
        let (status, body) = client.join().unwrap();
        assert_eq!(status, 200);
        serde_json::from_slice::<Value>(&body).unwrap()["result"].clone()
    }

    #[test]
    fn custom_sample_search_yields_to_ui_and_discards_old_document_result() {
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        for n in 0..512 {
            std::fs::write(dir.path().join(format!("notes-{n}.txt")), []).unwrap();
        }
        write_wav(&dir.path().join("Snare.wav"), 48000, &[0.; 128]);
        let mut app = DawApp::new();
        app.coproducer.enabled = true;
        app.coproducer.read_only = true;
        app.ensure_coproducer_at(&ctx, || None);
        let args = json!({"folder":dir.path()});
        let client = submit(&app, "search_samples", args.clone());
        pump_until(&mut app, &ctx, |a| a.coproducer.search.is_some());
        // The old caller is still pending, but ordinary native work can run now.
        app.doc.generation += 1;
        app.ensure_coproducer_at(&ctx, || None);
        assert!(app.coproducer.search.is_none());
        assert_eq!(client.join().unwrap().0, 503);
        let client = submit(&app, "search_samples", args);
        let reply = finish(&mut app, &ctx, client);
        assert_eq!(reply["isError"], false, "{reply}");
        let data: Value =
            serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(data["count"], 1);
        assert_eq!(data["visited_entries"], 513);
        assert_eq!(data["complete"], true);
    }

    #[test]
    fn locked_restart_rejects_bounce_before_launch_and_keeps_overview_available() {
        let mut app = DawApp::new();
        assert!(!app.coproducer.enabled);
        app.coproducer.enabled = true;
        app.coproducer.read_only = true;
        let mut app = DawApp::from_settings(app.current_settings(), Vec::new());
        let ctx = egui::Context::default();
        app.ensure_coproducer_at(&ctx, || None);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("existing.wav");
        std::fs::write(&path, b"keep").unwrap();
        let client = submit(
            &app,
            "bounce_and_analyze",
            json!({"output_path":path,"overwrite":true}),
        );
        let result = finish(&mut app, &ctx, client);
        assert_eq!(result["isError"], true);
        assert!(
            result["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Read-Only")
        );
        assert!(app.coproducer.bounce.is_none());
        assert_eq!(std::fs::read(path).unwrap(), b"keep");
        let client = submit(&app, "get_session_overview", json!({}));
        assert_eq!(finish(&mut app, &ctx, client)["isError"], false);
    }

    #[test]
    fn http_first_context_reflects_selected_track_and_lock_without_side_effects() {
        let mut app = DawApp::new();
        app.coproducer.enabled = true;
        app.coproducer.read_only = true;
        app.clap.scanned = false;
        app.project.name = "First context".into();
        let track = app.project.tracks.first().unwrap().id;
        app.selected_track_id = Some(track);
        let initial = app.project.clone();
        let undo = app.edits.undo_len();
        let ctx = egui::Context::default();
        app.ensure_coproducer_at(&ctx, || None);
        let client = submit(&app, "get_overdaw_context", json!({}));
        let response = finish(&mut app, &ctx, client);
        assert_eq!(response["isError"], false);
        let data: Value =
            serde_json::from_str(response["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(data["project"]["name"], "First context");
        assert_eq!(data["selection"]["track_id"], track);
        assert_eq!(data["access"]["read_only"], true);
        assert!(
            data["access"]["write_blocker"]
                .as_str()
                .unwrap()
                .contains("Read-Only")
        );
        assert_eq!(data["installed_catalog"]["scan"], "not_run");
        assert!(app.clap.scan_rx.is_none());
        assert!(app.coproducer.preview.is_none());
        assert!(app.coproducer.read_only);
        assert_eq!(app.project, initial);
        assert_eq!(app.edits.undo_len(), undo);
    }

    #[test]
    fn sample_batch_prepares_off_thread_and_rechecks_lock_and_document() {
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let snare = dir.path().join("snappy_snare.wav");
        write_wav(&snare, 44_100, &[0.1; 2205]);
        let mut app = DawApp::new();
        let before = app.project.clone();
        app.samples.folders = vec![dir.path().to_path_buf()];
        app.coproducer.enabled = true;
        app.ensure_coproducer_at(&ctx, || None);
        let batch = json!({"actions":[
            {"tool":"create_track","args":{"name":"Rack","plugin":"drum-rack"}},
            {"tool":"load_drum_rack_pad","args":{"track":"Rack","pad":"snare","sample_path":snare}},
            {"tool":"upsert_drum_pattern","args":{"track":"Rack","lanes":{"snare":"....x.......x..."}}}
        ]});
        app.coproducer.read_only = true;
        assert!(app.prepare_samples(&ctx, "batch", &batch).is_err());
        assert!(
            app.prepare_samples(&ctx, "load_drum_rack_pad", &batch["actions"][1]["args"])
                .is_err()
        );
        app.coproducer.read_only = false;
        let client = submit(&app, "batch", batch.clone());
        pump_until(&mut app, &ctx, |app| app.coproducer.samples.is_some());
        app.coproducer.read_only = true;
        assert_eq!(finish(&mut app, &ctx, client)["isError"], true);
        assert_eq!(app.project, before);
        assert!(app.audio_cache.get_cached(&snare).is_none());
        app.coproducer.read_only = false;
        let client = submit(&app, "batch", batch.clone());
        pump_until(&mut app, &ctx, |app| app.coproducer.samples.is_some());
        app.coproducer.propose_only = true;
        assert_eq!(finish(&mut app, &ctx, client)["isError"], true);
        assert_eq!(app.project, before);
        assert!(app.audio_cache.get_cached(&snare).is_none());
        app.coproducer.propose_only = false;
        let old = app.coproducer.token().unwrap().to_owned();
        let client = submit(&app, "batch", batch.clone());
        pump_until(&mut app, &ctx, |app| app.coproducer.samples.is_some());
        app.doc.generation += 1;
        app.ensure_coproducer_at(&ctx, || None);
        assert_ne!(app.coproducer.token().unwrap(), old);
        assert_eq!(client.join().unwrap().0, 503);
        assert!(app.coproducer.samples.is_none());
        assert_eq!(app.project, before);

        let client = submit(&app, "search_samples", json!({"query":"snare"}));
        let found = finish(&mut app, &ctx, client);
        assert_eq!(
            serde_json::from_str::<Value>(found["content"][0]["text"].as_str().unwrap()).unwrap()["count"],
            1
        );
        let client = submit(&app, "batch", batch);
        let result = finish(&mut app, &ctx, client);
        assert_eq!(result["isError"], false, "{result}");
        assert!(app.audio_cache.get_cached(&snare).is_some());
        assert_eq!(app.edits.undo_len(), 1);
        let client = submit(
            &app,
            "set_plugin_params",
            json!({"track":"Rack","params":{"Master":0.8}}),
        );
        let result = finish(&mut app, &ctx, client);
        assert_eq!(result["isError"], false, "{result}");
    }
}

#[cfg(test)]
mod automation_tests;

#[cfg(test)]
mod expression_placement_tests;
#[cfg(test)]
mod history_rpc_tests;
#[cfg(test)]
mod outside_check_tests;
#[cfg(test)]
mod recorded_take_tests;
