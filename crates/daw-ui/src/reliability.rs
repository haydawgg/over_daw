//! Non-consuming view of the live engine. The serialized report is an allowlist:
//! no project, device, track or plug-in strings, paths, logs or audio.
use crate::{
    BottomTab, ClapPluginRole, DawApp,
    modal_focus::Window,
    project_files::FilePicker,
    theme::{self, palette, role},
};
use egui::{RichText, Ui, vec2};
use serde::Serialize;
use std::sync::atomic::Ordering;

mod session_tools;
pub(crate) mod take_compare;

/// The pages of Session Reliability.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Page {
    /// Engine health, routing and project checks.
    #[default]
    Engine,
    /// Take comparison, the session's recordings and their gaps.
    Takes,
    /// Audio-thread cost of each mounted plug-in.
    Plugins,
}

#[derive(Default)]
pub(super) struct Dashboard {
    pub open: bool,
    pub(crate) page: Page,
    generation: u64,
    started_ns: u64,
}

impl Dashboard {
    pub fn engine_started(&mut self) {
        self.generation += 1;
        self.started_ns = daw_core::monotonic_ns();
    }
}

#[derive(Serialize, Debug, PartialEq, Eq, Clone, Copy)]
enum Heartbeat {
    Offline,
    Starting,
    Live,
    Stalled,
}

fn heartbeat(online: bool, age_ms: Option<u64>, uptime_ms: u64, budget_ms: f64) -> Heartbeat {
    let limit = (budget_ms * 5.).ceil().max(500.) as u64;
    if !online {
        Heartbeat::Offline
    } else if age_ms.unwrap_or(uptime_ms) > limit {
        Heartbeat::Stalled
    } else if age_ms.is_none() {
        Heartbeat::Starting
    } else {
        Heartbeat::Live
    }
}

#[derive(Serialize, Debug, PartialEq, Eq, Clone, Copy)]
enum Compensation {
    Unknown,
    Growing,
    Capped,
    Ready,
}

#[derive(Serialize)]
struct PluginIssue {
    #[serde(skip)]
    track_id: u64,
    // Numbers refer to the order in the project. None denotes master or instrument.
    track_number: Option<usize>,
    insert_number: Option<usize>,
    failure: &'static str,
}

#[derive(Serialize)]
struct Report {
    version: &'static str,
    os: &'static str,
    arch: &'static str,
    generation: u64,
    backend: Option<&'static str>,
    sample_rate: Option<u32>,
    channels: Option<u16>,
    block_frames: Option<u32>,
    budget_ms: Option<f64>,
    heartbeat: Heartbeat,
    last_callback_age_ms: Option<u64>,
    callbacks: u64,
    callback_us: Vec<u32>,
    p99_us: Option<u32>,
    max_us: Option<u32>,
    overruns: u64,
    overruns_since_reset: u64,
    driver_underruns: u64,
    stream_errors: u64,
    pending_commands: usize,
    pending_plugin_commands: usize,
    dropped_commands: u64,
    leaked_objects: u64,
    pdc: Compensation,
    latency_frames: Option<u32>,
    mounted: usize,
    checking: usize,
    mounts_pending: bool,
    issues: Vec<PluginIssue>,
    /// Stereo hardware output pairs the open device provides.
    output_pairs: Option<usize>,
    /// The driver refused the widest layout and fell back to a narrower one.
    output_fallback: Option<bool>,
    /// Tracks and buses routed directly to each hardware pair (index 0 =
    /// Out 1/2), bypassing the master.
    hardware_routes: Vec<usize>,
    /// Direct hardware routes whose pair the open device does not have.
    unavailable_routes: usize,
    tracks: usize,
    playback_blocked: bool,
    cache_bytes: usize,
    cache_budget_bytes: usize,
    failed_media: usize,
    recovery: &'static str,
    unsaved: bool,
}

/// Per-pair counts of direct hardware routes, and how many of them target
/// a pair beyond `pairs` (unavailable on the open device).
fn output_routing(project: &daw_core::Project, pairs: usize) -> (Vec<usize>, usize) {
    let mut routes = vec![0_usize; daw_core::MAX_OUTPUT_PAIRS];
    let mut unavailable = 0;
    for pair in project
        .tracks
        .iter()
        .filter_map(|track| track.hardware_output)
    {
        let pair = usize::from(pair);
        if let Some(count) = routes.get_mut(pair) {
            *count += 1;
        }
        if pair >= pairs {
            unavailable += 1;
        }
    }
    (routes, unavailable)
}

fn timings(times: &[u32]) -> (Option<u32>, Option<u32>) {
    if times.is_empty() {
        return (None, None);
    }
    let mut sorted = times.to_vec();
    let index = (sorted.len() * 99).div_ceil(100) - 1;
    let p99 = *sorted.select_nth_unstable(index).1;
    (Some(p99), times.iter().copied().max())
}

impl DawApp {
    pub(crate) fn stream_heartbeat(&self) -> (&'static str, Option<u64>) {
        let now = daw_core::monotonic_ns();
        let block = self
            .latest_telemetry
            .as_ref()
            .filter(|s| s.block_frames > 0 && s.sample_rate > 0);
        let age = block.map(|s| now.saturating_sub(s.published_at_ns) / 1_000_000);
        let budget = block.map_or(0., |s| {
            f64::from(s.block_frames) * 1000. / f64::from(s.sample_rate)
        });
        let state = heartbeat(
            self.audio.host.is_some() && self.audio.engine.is_some(),
            age,
            now.saturating_sub(self.reliability.started_ns) / 1_000_000,
            budget,
        );
        (
            match state {
                Heartbeat::Offline => "offline",
                Heartbeat::Starting => "starting",
                Heartbeat::Stalled => "stalled",
                Heartbeat::Live => "running",
            },
            age,
        )
    }

    fn reliability_report(&self) -> Report {
        let host = self.audio.host.as_ref();
        let engine = self.audio.engine.as_ref();
        let snap = self.latest_telemetry.as_ref();
        let (callbacks, growing, callback_us) = engine
            .map(|ch| ch.telemetry.callback_history())
            .unwrap_or_default();
        let (p99_us, max_us) = timings(&callback_us);
        let now = daw_core::monotonic_ns();
        let uptime = now.saturating_sub(self.reliability.started_ns) / 1_000_000;
        let block = snap.filter(|s| s.block_frames > 0 && s.sample_rate > 0 && callbacks > 0);
        let last_callback_age_ms = block.map(|s| now.saturating_sub(s.published_at_ns) / 1_000_000);
        let budget_ms = block.map(|s| f64::from(s.block_frames) * 1000. / f64::from(s.sample_rate));
        let heartbeat = heartbeat(
            host.is_some() && engine.is_some(),
            last_callback_age_ms,
            uptime,
            budget_ms.unwrap_or_default(),
        );
        let pdc = match block {
            _ if heartbeat != Heartbeat::Live => Compensation::Unknown,
            Some(s) if s.latency_capped => Compensation::Capped,
            Some(_) if growing => Compensation::Growing,
            Some(_) => Compensation::Ready,
            None => Compensation::Unknown,
        };
        let (pending_commands, dropped_commands) =
            engine.map(|ch| ch.cmd_tx.queue_stats()).unwrap_or_default();
        let mut issues = Vec::new();
        let mut issue = |&(track_id, role): &crate::ClapSlot, failure| {
            let track_number = self
                .project
                .tracks
                .iter()
                .position(|t| t.id == track_id)
                .map(|n| n + 1);
            let insert_number = match role {
                ClapPluginRole::Instrument => None,
                ClapPluginRole::Effect(i) => Some(usize::from(i) + 1),
            };
            issues.push(PluginIssue {
                track_id,
                track_number,
                insert_number,
                failure,
            });
        };
        for slot in self.clap.failed_mounts.keys() {
            issue(slot, "Mount failed");
        }
        let mut checking = 0;
        for (slot, (_, error)) in &self.clap.probe_held {
            if error.is_some() {
                issue(slot, "Safety check failed");
            } else {
                checking += 1;
            }
        }
        if let Some(ch) = engine {
            for slot @ &(track, role) in self.clap.mounted.keys() {
                let bit = match role {
                    ClapPluginRole::Instrument => 0,
                    ClapPluginRole::Effect(i) => {
                        u32::from(i) + u32::from(track != daw_core::MASTER_BUS_ID)
                    }
                };
                if ch.telemetry.plugin_failed(track, bit) {
                    issue(slot, "Processing failed");
                }
            }
        }
        issues.sort_by_key(|i| (i.track_number, i.insert_number, i.failure));
        let (hardware_routes, unavailable_routes) =
            output_routing(&self.project, self.available_output_pairs());
        Report {
            version: env!("CARGO_PKG_VERSION"),
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            generation: self.reliability.generation,
            backend: host.map(|h| h.host_id.name()),
            sample_rate: host.map(|h| h.sample_rate),
            channels: host.map(|h| h.channels),
            block_frames: block.map(|s| s.block_frames),
            budget_ms,
            heartbeat,
            last_callback_age_ms,
            callbacks,
            callback_us,
            p99_us,
            max_us,
            overruns: snap.map_or(0, |s| s.overruns),
            overruns_since_reset: self.status_bar.overruns_since_reset(),
            driver_underruns: host.map_or(0, |h| h.xruns.load(Ordering::Relaxed)),
            stream_errors: host.map_or(0, |h| h.error_count.load(Ordering::Relaxed)),
            pending_commands,
            dropped_commands,
            pending_plugin_commands: engine.map_or(0, |ch| ch.clap_cmd_tx.pending_count()),
            leaked_objects: snap.map_or(0, |s| s.leaked_garbage_count),
            pdc,
            latency_frames: block.map(|s| s.output_latency_frames),
            mounted: self.clap.mounted.len(),
            checking,
            mounts_pending: self.clap.mount_backlog || self.clap.sync_pending,
            issues,
            output_pairs: host.map(|_| self.available_output_pairs()),
            output_fallback: host.map(|h| h.channel_fallback),
            hardware_routes,
            unavailable_routes,
            tracks: self.project.tracks.len(),
            playback_blocked: self.playback_over_budget.is_some(),
            cache_bytes: self.audio_cache.resident_bytes(),
            cache_budget_bytes: self.audio_cache.max_bytes(),
            failed_media: self.audio_cache.project_failure_count(),
            recovery: self.recovery_activity(),
            unsaved: self.edits.is_dirty(),
        }
    }

    pub(super) fn draw_reliability(&mut self, ctx: &egui::Context) {
        if std::mem::take(&mut self.studio.takes_requested) {
            self.reliability.open = true;
            self.reliability.page = Page::Takes;
        }
        self.check_take_preview();
        if !self.reliability.open {
            return;
        }
        let r = self.reliability_report();
        let mut open = true;
        let size = ctx.content_rect().size();
        let width = (size.x - 60.).clamp(310., 820.);
        let height = (size.y - 36.).max(200.);
        egui::Window::new(crate::theme::window_title("Session reliability"))
            .id(Window::Reliability.id())
            .open(&mut open)
            .collapsible(false)
            .default_pos(ctx.content_rect().center() - vec2(width * 0.5, height.min(572.) * 0.5))
            .fixed_size(vec2(width, height.min(572.)))
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let hint =
                        "Local JSON with timings and counts. No names, paths, errors or audio.";
                    if ui
                        .add(theme::Button::primary("Save diagnostics…"))
                        .on_hover_text(hint)
                        .clicked()
                    {
                        match serde_json::to_vec_pretty(&r) {
                            Ok(bytes) => self.files.picker = Some(FilePicker::Diagnostics(bytes)),
                            Err(e) => self.set_status(
                                format!("Could not prepare diagnostics: {e}"),
                                true,
                                self.last_ui_time,
                            ),
                        }
                    }
                    if ui.button("Audio settings").clicked() {
                        self.layout.show_audio_settings = true;
                        self.reliability.open = false;
                    }
                    let reset = egui::Button::new("Reset overruns");
                    if ui
                        .add_enabled(r.overruns_since_reset > 0, reset)
                        .on_hover_text("Clear the meter count and keep the engine total.")
                        .clicked()
                    {
                        self.status_bar.reset_overruns();
                    }
                    ui.weak("Paths and names excluded");
                });
                ui.add_space(4.);
                if theme::tabs(
                    ui,
                    "reliability_page",
                    &mut self.reliability.page,
                    &[
                        (Page::Engine, "Engine"),
                        (Page::Takes, "Takes"),
                        (Page::Plugins, "Plug-ins"),
                    ],
                    &[
                        "Callback timing, devices, routing and project checks",
                        "Compare takes, review recordings and jump to input gaps",
                        "Audio-thread cost and latency of each plug-in",
                    ],
                    theme::Size::Small,
                ) {
                    self.studio.notice.clear();
                }
                ui.add_space(4.);
                if self.reliability.page != Page::Engine {
                    let unlocked = self.session_tools_unlocked();
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if self.reliability.page == Page::Takes {
                                self.take_report(ui, unlocked);
                            } else {
                                self.plugin_tools(ui, unlocked);
                            }
                            if !self.studio.notice.is_empty() {
                                ui.separator();
                                ui.label(&self.studio.notice);
                            }
                        });
                    return;
                }
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        r.header(ui);
                        r.chart(ui);
                        ui.add_space(5.);
                        if ui.available_width() >= 655. {
                            ui.columns(3, |cols| {
                                r.engine_panel(&mut cols[0]);
                                r.routing_panel(&mut cols[1]);
                                r.project_panel(&mut cols[2]);
                            });
                        } else {
                            r.engine_panel(ui);
                            r.routing_panel(ui);
                            r.project_panel(ui);
                        }
                        if r.failed_media > 0 && ui.button("Locate missing media…").clicked() {
                            self.files.show_missing_media = true;
                            self.reliability.open = false;
                        }
                        for issue in &r.issues {
                            ui.horizontal_wrapped(|ui| {
                                ui.colored_label(role::SOLO, issue.failure);
                                let name = self
                                    .project
                                    .track(issue.track_id)
                                    .map_or("Master", |t| t.name.as_str());
                                let slot = issue
                                    .insert_number
                                    .map_or_else(|| "Instrument".into(), |n| format!("Insert {n}"));
                                if ui.button("Devices").clicked() {
                                    self.selected_track_id = Some(issue.track_id);
                                    self.selected_clip = None;
                                    self.bottom_tab = BottomTab::Devices;
                                    self.reliability.open = false;
                                }
                                ui.label(format!("{name} · {slot}"));
                            });
                        }
                    });
            });
        self.reliability.open &= open;
        self.check_take_preview();
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
}

fn panel(ui: &mut Ui, heading: &str, add: impl FnOnce(&mut Ui)) {
    egui::Frame::new()
        .fill(palette::bg1())
        .inner_margin(12)
        .corner_radius(crate::theme::radius::MD)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().interact_size.y = 18.;
            ui.spacing_mut().item_spacing.y = 4.;
            ui.label(theme::heading(heading).size(15.0));
            ui.add_space(3.);
            add(ui);
        });
}

fn row(ui: &mut Ui, label: &str, value: impl ToString, warn: bool) -> egui::Response {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).color(palette::text_muted()).size(13.0));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                RichText::new(value.to_string())
                    .monospace()
                    .size(13.0)
                    .color(if warn { role::SOLO } else { palette::text() }),
            );
        });
    })
    .response
}

impl Report {
    fn header(&self, ui: &mut Ui) {
        let (status, color) = match self.heartbeat {
            Heartbeat::Offline => ("Offline", role::DANGER),
            Heartbeat::Starting => ("Starting", role::accent()),
            Heartbeat::Stalled => ("No heartbeat", role::DANGER),
            Heartbeat::Live => ("Live", role::ONLINE),
        };
        ui.horizontal_wrapped(|ui| {
            theme::badge(ui, status, color);
            ui.label(theme::heading(format!("Engine {}", self.generation)).size(15.0))
                .on_hover_text("Generation increases each time an output engine starts.");
            if let (Some(host), Some(rate), Some(ch)) =
                (self.backend, self.sample_rate, self.channels)
            {
                ui.weak(format!("{host}  ·  {rate} Hz  ·  {ch} ch"));
            }
            if let (Some(block), Some(age)) = (self.block_frames, self.last_callback_age_ms) {
                ui.weak(format!("·  {block} frames  ·  Last callback {age} ms ago"));
            }
        });
        let message = match self.heartbeat {
            Heartbeat::Offline => Some("Choose an output in Audio settings to start monitoring."),
            Heartbeat::Stalled => {
                Some("Audio has stopped responding. Check the device in Audio settings.")
            }
            _ if self.playback_blocked => {
                Some("Playback blocked. Reduce the project’s playback workload.")
            }
            _ if self.dropped_commands > 0 => {
                Some("Commands were dropped. Restart audio to resync with the project.")
            }
            _ if self.pdc == Compensation::Capped => {
                Some("Latency exceeds the compensation limit. Some tracks play late.")
            }
            _ if self.overruns_since_reset > 0 || self.driver_underruns > 0 => {
                Some("Late buffers can cause dropouts. Try a larger buffer in Audio settings.")
            }
            _ => None,
        };
        if let Some(message) = message {
            ui.colored_label(role::SOLO, message);
        }
        ui.add_space(4.);
    }

    fn chart(&self, ui: &mut Ui) {
        let budget = self.budget_ms.unwrap_or_default() as f32;
        let ms = |us: Option<u32>| {
            us.map_or_else(|| "—".to_owned(), |v| format!("{:.2} ms", v as f64 / 1000.))
        };
        egui::Frame::new()
            .fill(palette::bg0())
            .inner_margin(12)
            .corner_radius(crate::theme::radius::MD)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(theme::heading("Callback time").size(15.0));
                    ui.weak(format!("Last {} buffers", self.callback_us.len()));
                    ui.add_space(8.);
                    ui.colored_label(role::accent(), format!("P99  {}", ms(self.p99_us)))
                        .on_hover_text("99% of recent callbacks finished within this time.");
                    ui.label(format!("Max  {}", ms(self.max_us)));
                    if budget > 0. {
                        ui.colored_label(role::SOLO, format!("Budget  {budget:.2} ms"))
                            .on_hover_text("Time available for the latest output buffer.");
                    }
                });
                ui.add_space(4.);
                let h = (ui.ctx().content_rect().height() - 490.).clamp(58., 128.);
                let (rect, response) =
                    ui.allocate_exact_size(vec2(ui.available_width(), h), egui::Sense::hover());
                let painter = ui.painter_at(rect);
                let scale = (self.max_us.unwrap_or(0) as f32 / 1000.)
                    .max(budget)
                    .max(0.1)
                    * 1.14;
                let y = |v: f32| rect.bottom() - v * rect.height() / scale;
                for i in 0..=4 {
                    painter.hline(
                        rect.x_range(),
                        y(scale * i as f32 / 4.),
                        (1., palette::bg2()),
                    );
                }
                let n = self.callback_us.len();
                if n == 0 {
                    painter.text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "Waiting for audio callbacks",
                        egui::FontId::proportional(13.0),
                        palette::text_muted(),
                    );
                    return;
                }
                let dx = rect.width() / n as f32;
                for (i, &us) in self.callback_us.iter().enumerate() {
                    let time = us as f32 / 1000.;
                    let x = rect.left() + (i as f32 + 0.5) * dx;
                    let color = if time > budget && budget > 0. {
                        role::DANGER
                    } else {
                        role::accent()
                    };
                    painter.vline(
                        x,
                        y(time).min(rect.bottom() - 1.)..=rect.bottom(),
                        (dx.clamp(1., 4.), color),
                    );
                }
                if budget > 0. {
                    painter.hline(rect.x_range(), y(budget), (1.5, role::SOLO));
                }
                if let Some(pos) = response.hover_pos() {
                    let i = (((pos.x - rect.left()) / dx) as usize).min(n - 1);
                    painter.vline(
                        pos.x,
                        rect.y_range(),
                        (1., crate::theme::palette::HIGHLIGHT),
                    );
                    let number = self.callbacks.saturating_sub((n - i - 1) as u64);
                    response
                        .on_hover_text(format!("Buffer {number}  ·  {} µs", self.callback_us[i]));
                }
            });
    }

    fn engine_panel(&self, ui: &mut Ui) {
        panel(ui, "Audio engine", |ui| {
            row(ui, "Callbacks", self.callbacks, false);
            row(
                ui,
                "Overruns",
                self.overruns_since_reset,
                self.overruns_since_reset > 0,
            )
            .on_hover_text(format!(
                "{} callbacks exceeded their budget since this engine started.",
                self.overruns
            ));
            row(
                ui,
                "Driver underruns",
                self.driver_underruns,
                self.driver_underruns > 0,
            )
            .on_hover_text("Output xruns reported by the driver. Some drivers do not report them.");
            row(
                ui,
                "Stream errors",
                self.stream_errors,
                self.stream_errors > 0,
            )
            .on_hover_text("All driver errors including reported underruns.");
            row(ui, "Pending commands", self.pending_commands, false);
            row(
                ui,
                "Dropped commands",
                self.dropped_commands,
                self.dropped_commands > 0,
            );
            row(
                ui,
                "Leaked objects",
                self.leaked_objects,
                self.leaked_objects > 0,
            );
        });
    }

    fn routing_panel(&self, ui: &mut Ui) {
        panel(ui, "Routing & plug-ins", |ui| {
            row(
                ui,
                "PDC",
                format!("{:?}", self.pdc),
                self.pdc == Compensation::Capped,
            )
            .on_hover_text(
                "Plug-in delay compensation. Growing means the engine needs larger delay buffers.",
            );
            let latency = self.latency_frames.zip(self.sample_rate).map_or_else(
                || "—".into(),
                |(n, rate)| {
                    format!(
                        "{n} / {:.1} ms",
                        1000. * f64::from(n) / f64::from(rate.max(1))
                    )
                },
            );
            row(ui, "Latency", latency, false)
                .on_hover_text("Mix compensation in frames and milliseconds.");
            row(ui, "Mounted", self.mounted, false);
            row(
                ui,
                "Mount queue",
                if self.mounts_pending { "Busy" } else { "Idle" },
                false,
            );
            row(ui, "Safety checks", self.checking, false);
            row(
                ui,
                "Plug-in failures",
                self.issues.len(),
                !self.issues.is_empty(),
            );
            row(ui, "Pending commands", self.pending_plugin_commands, false)
                .on_hover_text("Plug-in commands waiting to reach the audio thread.");
            let direct: usize = self.hardware_routes.iter().sum();
            let outputs = match self.output_pairs {
                Some(pairs) => format!(
                    "{pairs} pair{} · {direct} direct{}{}",
                    if pairs == 1 { "" } else { "s" },
                    if self.unavailable_routes > 0 {
                        format!(" · {} unavailable", self.unavailable_routes)
                    } else {
                        String::new()
                    },
                    if self.output_fallback == Some(true) {
                        " · fallback layout"
                    } else {
                        ""
                    },
                ),
                None => format!("offline · {direct} direct"),
            };
            row(
                ui,
                "Output routing",
                outputs,
                self.unavailable_routes > 0 || self.output_fallback == Some(true),
            )
            .on_hover_text(
                "Hardware output pairs on the open device, tracks routed straight to a \
                 pair, routes to pairs this device lacks, and whether the driver refused \
                 the widest channel layout.",
            );
        });
    }

    fn project_panel(&self, ui: &mut Ui) {
        panel(ui, "Project", |ui| {
            row(ui, "Tracks", self.tracks, false);
            row(
                ui,
                "Playback budget",
                if self.playback_blocked {
                    "Exceeded"
                } else {
                    "Within limit"
                },
                self.playback_blocked,
            );
            row(
                ui,
                "Edits",
                if self.unsaved { "Unsaved" } else { "Clean" },
                false,
            );
            row(
                ui,
                "Recovery",
                self.recovery,
                self.unsaved && self.recovery == "Unavailable",
            );
            row(
                ui,
                "Media failures",
                self.failed_media,
                self.failed_media > 0,
            );
            let mib = |b: usize| format!("{:.0} MiB", b as f64 / 1048576.);
            row(
                ui,
                "Audio cache",
                mib(self.cache_bytes),
                self.cache_bytes > self.cache_budget_bytes,
            );
            row(ui, "Cache budget", mib(self.cache_budget_bytes), false);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CommandId;

    #[test]
    fn heartbeat_requires_a_recent_publication_and_allows_large_buffers() {
        assert_eq!(heartbeat(false, Some(5), 12, 5.), Heartbeat::Offline);
        assert_eq!(heartbeat(true, None, 80, 0.), Heartbeat::Starting);
        assert_eq!(heartbeat(true, None, 1000, 0.), Heartbeat::Stalled);
        assert_eq!(heartbeat(true, Some(501), 900, 10.), Heartbeat::Stalled);
        assert_eq!(heartbeat(true, Some(501), 900, 150.), Heartbeat::Live);
        assert_eq!(heartbeat(true, Some(8), 900, 10.), Heartbeat::Live);
    }

    #[test]
    fn nearest_rank_p99_keeps_outliers_in_max() {
        assert_eq!(timings(&[]), (None, None));
        assert_eq!(timings(&[7]), (Some(7), Some(7)));
        let mut times: Vec<_> = (1..=99).rev().collect();
        times.insert(0, 15000);
        assert_eq!(timings(&times), (Some(99), Some(15000)));
        assert_eq!(times[0], 15000);
    }

    #[test]
    fn diagnostic_snapshot_omits_names_paths_and_raw_errors() {
        let mut app = DawApp::new();
        app.doc.path = Some("/home/SECRET/track.json".into());
        app.audio.requested_output.device = Some("SECRET workstation".into());
        let id = app.project.tracks[0].id;
        app.project.track_mut(id).unwrap().name = "SECRET artist".into();
        app.project
            .add_audio_clip(id, "SECRET recording", "/home/SECRET/audio.wav", 0, 960)
            .unwrap();
        app.audio_cache.retain_project_media(&app.project);
        app.audio_cache
            .record_failure("/home/SECRET/audio.wav".into(), "SECRET".into());
        app.clap.failed_mounts.insert(
            (id, ClapPluginRole::Effect(2)),
            (r"C:\SECRET\plugin.clap".into(), "SECRET plugin".into()),
        );
        app.clap.probe_held.insert(
            (id, ClapPluginRole::Instrument),
            ("SECRET key".into(), Some("SECRET failure".into())),
        );
        app.set_status("SECRET log", true, 0.);
        let report = app.reliability_report();
        let json = serde_json::to_string(&report).unwrap();
        assert!(!json.contains("SECRET"));
        assert!(!json.contains("track_id"));
        assert_eq!(report.issues.len(), 2);
        assert_eq!(report.issues[1].track_number, Some(1));
        assert_eq!(report.issues[1].insert_number, Some(3));
        assert_eq!(report.failed_media, 1);
    }

    #[test]
    fn output_routing_counts_direct_routes_per_layout() {
        let mut project = daw_core::Project::demo_4bar();
        let ids: Vec<u64> = (0..3)
            .map(|n| project.add_track(format!("Direct {n}")).unwrap())
            .collect();
        assert!(project.set_hardware_output(ids[0], Some(1)));
        assert!(project.set_hardware_output(ids[1], Some(3)));
        assert!(project.set_hardware_output(ids[2], Some(7)));
        // 2-channel (1 pair), 8-channel (4 pairs), 16-channel (8 pairs).
        for (pairs, unavailable) in [(1, 3), (4, 1), (8, 0)] {
            let (routes, missing) = output_routing(&project, pairs);
            assert_eq!(routes, vec![0, 1, 0, 1, 0, 0, 0, 1]);
            assert_eq!(missing, unavailable, "{pairs} pairs");
        }
        let mut app = DawApp::new();
        app.project = project;
        let report = app.reliability_report();
        assert_eq!(report.output_pairs, None, "no device open in tests");
        assert_eq!(report.output_fallback, None);
        assert_eq!(report.unavailable_routes, 3);
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["hardware_routes"][7], 1);
    }

    #[test]
    fn reporting_does_not_consume_peaks_or_reset_totals() {
        let mut app = DawApp::new();
        app.audio.host = None;
        let mut engine = crate::edit::tests::attach_engine(&mut app);
        app.reliability.engine_started();
        let generation = app.reliability.generation;
        engine.render_interleaved_f32(&mut [0.; 512], 2);
        let ch = app.audio.engine.as_ref().unwrap();
        ch.telemetry.record_dsp_load(1.2);
        assert_eq!(app.reliability_report().callbacks, 1);
        let snap = ch.telemetry.read_and_reset_peaks();
        assert!(snap.dsp_load >= 1.2);
        app.status_bar.update_engine_load(&snap, 0.);
        app.latest_telemetry = Some(snap);
        let report = app.reliability_report();
        assert!(report.overruns_since_reset >= 1);
        assert_eq!(report.block_frames, Some(256));
        app.status_bar.reset_overruns();
        let reset = app.reliability_report();
        assert_eq!(reset.overruns, report.overruns);
        assert_eq!(reset.overruns_since_reset, 0);
        app.reliability.engine_started();
        assert_eq!(app.reliability.generation, generation + 1);
    }

    #[test]
    fn compact_dashboard_opens_export_picker_and_routes_to_settings() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut app = DawApp::new();
        let history = app.edits.undo_len();
        app.run_command(CommandId::Reliability, &ctx, 0.);
        assert!(app.reliability.open);
        let draw = |app: &mut DawApp, events| {
            let raw = egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(840., 580.),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| app.draw_reliability(ui.ctx()));
            out.textures_delta.clear();
            out.shapes
        };
        let click = |app: &mut DawApp, label: &str| {
            draw(app, vec![]);
            let pos = draw(app, vec![])
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == label => {
                        Some(t.visual_bounding_rect().center())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing {label}"));
            for pressed in [true, false] {
                draw(
                    app,
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            pressed,
                            button: egui::PointerButton::Primary,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                );
            }
        };
        click(&mut app, "Save diagnostics…");
        let Some(FilePicker::Diagnostics(bytes)) = app.files.picker.take() else {
            panic!("no diagnostics")
        };
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(value["callback_us"].is_array());
        assert!(app.reliability.open);
        click(&mut app, "Audio settings");
        assert!(!app.reliability.open && app.layout.show_audio_settings);
        assert_eq!(app.edits.undo_len(), history);
    }
}
