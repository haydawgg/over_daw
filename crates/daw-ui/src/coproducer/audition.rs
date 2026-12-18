//! A/B audition owns two bounded, offline renders. Never swap the playing project.
use super::*;
use crate::plugin_worker::{McpBounce, mcp_bounce_controlled};
use daw_core::Command;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

const RATE: u32 = 48000;
const MAX_FRAMES: usize = RATE as usize * 30;
struct Pair {
    raw: [Arc<DecodedAudio>; 2],
    matched: [Arc<DecodedAudio>; 2],
    metrics: Value,
}

pub(super) struct Audition {
    id: String,
    cancel: Arc<AtomicBool>,
    rx: mpsc::Receiver<Result<Pair, String>>,
    result: Option<Result<Pair, String>>,
    pub(super) matched: bool,
    range: [u64; 2],
}
impl Drop for Audition {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed)
    }
}

fn attenuate(audio: &Arc<DecodedAudio>, db: f64) -> Arc<DecodedAudio> {
    if db >= 0. {
        return Arc::clone(audio);
    }
    let gain = 10f32.powf(db as f32 / 20.);
    let scale = |x: &[f32]| x.iter().map(|s| s * gain).collect();
    Arc::new(DecodedAudio::from_channels(
        audio.sample_rate,
        scale(audio.left_slice()),
        scale(audio.right_slice()),
        Vec::new(),
    ))
}
fn render_pair(
    projects: [Project; 2],
    origin: Option<PathBuf>,
    range: [u64; 2],
    cancel: &AtomicBool,
    render: impl Fn(McpBounce, &AtomicBool) -> Result<Value, String>,
) -> Result<Pair, String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let mut sources = Vec::new();
    let mut reports = Vec::new();
    for (i, mut project) in projects.into_iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err("Audition cancelled".into());
        }
        let path = dir.path().join(format!("{i}.wav"));
        let args = json!({"output_path":path,"range":"loop","format":"float32","sample_rate":RATE,"tail_secs":0.0,"analyze_tracks":false});
        project.transport.loop_region = daw_core::LoopRegion {
            enabled: true,
            start_tick: range[0],
            end_tick: range[1],
        };
        let report = render(
            McpBounce {
                project,
                origin: origin.clone(),
                args: args.as_object().unwrap().clone(),
            },
            cancel,
        )?;
        sources.push(
            daw_engine::audio_file::decode_audio_file_limited(&path, MAX_FRAMES)
                .map_err(|e| e.to_string())?,
        );
        reports.push(report["mix"].clone());
    }
    let raw = [sources.remove(0), sources.remove(0)];
    let metric = if reports.iter().all(|r| r["integrated_lufs"].is_number()) {
        "integrated_lufs"
    } else {
        "rms_dbfs"
    };
    let levels = [
        reports[0][metric].as_f64().unwrap_or(-120.),
        reports[1][metric].as_f64().unwrap_or(-120.),
    ];
    // Attenuate the louder render only. Do not match an audible take to silence.
    let target = levels[0].min(levels[1]);
    let db = levels.map(|x| if target <= -90. { 0. } else { target - x });
    let matched = [attenuate(&raw[0], db[0]), attenuate(&raw[1], db[1])];
    Ok(Pair {
        raw,
        matched,
        metrics: json!({"original":reports[0],"proposed":reports[1],"match_metric":metric,"gain_db":db}),
    })
}

impl DawApp {
    pub(super) fn cancel_audition(&mut self) {
        if let Some(a) = self.coproducer.audition.take()
            && let Some(Ok(pair)) = &a.result
            && pair
                .raw
                .iter()
                .chain(&pair.matched)
                .any(|x| self.audio.preview_voice.ptr_eq(&Arc::downgrade(x)))
        {
            self.send_command(Command::PreviewAudio(None));
        }
    }
    pub(super) fn poll_audition(&mut self) {
        let Some(a) = &mut self.coproducer.audition else {
            return;
        };
        if self.coproducer.read_only
            || self.recording.timing_locked()
            || self.transport.playing_target(&self.project.transport)
            || self.coproducer.preview.as_ref().is_none_or(|p| {
                p.id() != a.id
                    || !p.is_current(
                        (self.doc.generation, self.edits.history().revision()),
                        &self.project,
                    )
            })
        {
            self.cancel_audition();
            return;
        }
        if a.result.is_none() {
            a.result = match a.rx.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(_) => Some(Err("Audition worker stopped".into())),
            };
        }
    }
    pub(super) fn audition(&mut self, ctx: &egui::Context, args: &Value) -> Result<Value, String> {
        let id = args["preview_id"].as_str().ok_or("preview_id required")?;
        let action = args["action"].as_str().ok_or("action required")?;
        self.poll_audition();
        if action == "prepare" {
            self.coproducer_mutation_guard()?;
            if self.transport.playing_target(&self.project.transport) {
                return Err("Pause playback before preparing a comparison".into());
            }
            let ui_time = self.last_ui_time;
            let mut adapter = DawAppMcpAdapter { app: self, ui_time };
            adapter.prepare_preview()?;
            daw_mcp::tools::select_preview(&mut adapter, id)?;
            let preview = self.coproducer.preview.as_ref().unwrap();
            if !preview.is_current(
                (self.doc.generation, self.edits.history().revision()),
                &self.project,
            ) {
                return Err("Song changed. Preview again.".into());
            }
            let (a, b) = preview.projects();
            let meter = a.signature_map();
            let lr = a.transport.loop_region;
            let start = args
                .get("start")
                .map(|v| daw_mcp::music::parse_position(v, &meter))
                .transpose()?
                .unwrap_or_else(|| {
                    if lr.enabled {
                        lr.start_tick
                    } else {
                        meter.bar_tick(meter.bar_index(self.transport.playhead_tick))
                    }
                });
            let bars = args
                .get("bars")
                .map(|v| {
                    v.as_i64()
                        .filter(|x| (1..=8).contains(x))
                        .ok_or("Choose 1 to 8 bars")
                })
                .transpose()?
                .unwrap_or(2);
            let mut end = meter.shift_bars(start, bars);
            if lr.enabled && args.get("start").is_none() && args.get("bars").is_none() {
                end = end.min(lr.end_tick)
            }
            for p in [a, b] {
                let tempo = p.tempo_map();
                let frames = tempo
                    .tick_to_sample(end, RATE)
                    .saturating_sub(tempo.tick_to_sample(start, RATE));
                if frames == 0 || frames > MAX_FRAMES as u64 {
                    return Err("Choose a range of up to 30 seconds".into());
                }
            }
            let range = [start, end];
            let projects = [a.clone(), b.clone()];
            let origin = self.doc.path.clone();
            self.cancel_audition();
            let (tx, rx) = mpsc::channel();
            let cancel = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&cancel);
            let wake = ctx.clone();
            std::thread::Builder::new()
                .name("coproducer-audition".into())
                .spawn(move || {
                    let result = render_pair(projects, origin, range, &flag, |job, c| {
                        mcp_bounce_controlled(job, Some(c))
                    });
                    let _ = tx.send(result);
                    wake.request_repaint();
                })
                .map_err(|e| e.to_string())?;
            self.coproducer.audition = Some(Audition {
                id: id.into(),
                rx,
                cancel,
                result: None,
                matched: true,
                range,
            });
            self.coproducer.panel_open = true;
            return Ok(json!({"status":"rendering","range":range}));
        }
        let a = self
            .coproducer
            .audition
            .as_ref()
            .filter(|a| a.id == id)
            .ok_or("Prepare this preview first")?;
        if action == "stop" {
            self.cancel_audition();
            return Ok(json!({"status":"stopped"}));
        }
        if action == "status" {
            return Ok(match &a.result {
                None => json!({"status":"rendering","range":a.range}),
                Some(Ok(pair)) => {
                    json!({"status":"ready","range":a.range,"comparison":pair.metrics})
                }
                Some(Err(e)) => json!({"status":"failed","reason":e}),
            });
        }
        self.coproducer_mutation_guard()?;
        let index = match action {
            "original" => 0,
            "proposed" => 1,
            _ => return Err("Invalid audition action".into()),
        };
        let pair = a
            .result
            .as_ref()
            .ok_or("Still rendering")?
            .as_ref()
            .map_err(Clone::clone)?;
        if self.audio.engine.is_none() {
            return Err("Audio engine offline".into());
        }
        let matched = args.get("matched").and_then(Value::as_bool).unwrap_or(true);
        let voice = Arc::clone(if matched {
            &pair.matched[index]
        } else {
            &pair.raw[index]
        });
        self.stop_sample_preview();
        self.send_command(Command::PreviewAudio(Some(voice)));
        Ok(json!({"playing":action,"matched":matched}))
    }

    pub(super) fn draw_production_status(&mut self, ui: &mut egui::Ui) {
        let tick = self.transport.playhead_tick;
        let sections = self.project.sections();
        let section = sections
            .iter()
            .find(|s| (s.start_tick..s.end_tick).contains(&tick))
            .map_or("Arrangement", |s| s.name.as_str());
        let track = self
            .selected_track_id
            .and_then(|id| self.project.track(id))
            .map_or("No track selected", |t| t.name.as_str());
        ui.label(format!(
            "{section}  ·  {}  ·  {track}",
            self.project.signature_map().position(tick)
        ));
        if let Err(reason) = self.coproducer_mutation_guard() {
            ui.weak(reason);
        }
        if self.coproducer.samples.is_some() || self.coproducer.bounce.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(if self.coproducer.samples.is_some() {
                    "Preparing samples…"
                } else {
                    "Analyzing mix…"
                });
            });
        }
        let mut switch = None;
        for p in self.coproducer.memory.alternatives() {
            if ui
                .button(format!(
                    "Review alternative · {}",
                    p.label().trim_start_matches("Co-Producer: ")
                ))
                .clicked()
            {
                switch = Some(p.id().to_owned())
            }
        }
        if let Some(id) = switch {
            self.cancel_audition();
            let ui_time = self.last_ui_time;
            let _ =
                daw_mcp::tools::select_preview(&mut DawAppMcpAdapter { app: self, ui_time }, &id);
        }
    }

    pub(super) fn draw_audition(&mut self, ui: &mut egui::Ui, id: &str, enabled: bool) {
        let mut action = None;
        let mut matched = true;
        let meter = self.project.signature_map();
        let lr = self.project.transport.loop_region;
        let default_bar = meter
            .bar_index(if lr.enabled {
                lr.start_tick
            } else {
                self.transport.playhead_tick
            })
            .saturating_add(1);
        let key = ui.scope_id().with(("audition-range", id));
        let (mut bar, mut bars) = ui
            .data(|d| d.get_temp::<(u64, u64)>(key))
            .unwrap_or((default_bar, 2));
        if self.coproducer.audition.is_none() {
            ui.horizontal_wrapped(|ui| {
                ui.label("Listen from");
                ui.add(
                    egui::DragValue::new(&mut bar)
                        .prefix("bar ")
                        .range(1..=1_000_000),
                );
                ui.add(egui::DragValue::new(&mut bars).suffix(" bars").range(1..=8));
            });
            ui.data_mut(|d| d.insert_temp(key, (bar, bars)));
        }
        ui.horizontal_wrapped(|ui| {
            if let Some(a) = self.coproducer.audition.as_mut().filter(|a| a.id == id) {
                match &a.result {
                    None => {
                        ui.spinner();
                        ui.label("Rendering A/B…");
                    }
                    Some(Err(e)) => {
                        ui.colored_label(theme::role::DANGER, e);
                    }
                    Some(Ok(pair)) => {
                        ui.checkbox(&mut a.matched, "Match loudness");
                        matched = a.matched;
                        if ui
                            .add_enabled(enabled, egui::Button::new("A · Original"))
                            .clicked()
                        {
                            action = Some("original")
                        }
                        if ui
                            .add_enabled(enabled, egui::Button::new("B · Proposed"))
                            .clicked()
                        {
                            action = Some("proposed")
                        }
                        let m = &pair.metrics;
                        ui.small(format!(
                            "Peak  {:.1} → {:.1} dBFS",
                            m["original"]["peak_dbfs"].as_f64().unwrap_or_default(),
                            m["proposed"]["peak_dbfs"].as_f64().unwrap_or_default()
                        ));
                    }
                }
                if ui.button("Stop & clear").clicked() {
                    action = Some("stop")
                }
            } else if ui
                .add_enabled(enabled, egui::Button::new("Hear changes"))
                .on_hover_text("Render both versions for the chosen range. Pause playback first.")
                .clicked()
            {
                action = Some("prepare")
            }
        });
        if let Some(action) = action
            && let Err(e) = self.audition(
                ui.ctx(),
                &json!({"action":action,"matched":matched,"preview_id":id,"start":{"bar":bar},"bars":bars}),
            )
        {
            self.coproducer.record_activity(&e);
            self.set_status(e, true, self.last_ui_time);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_mcp::tools::call_tool_with_discovery;
    #[test]
    fn audition_renders_real_audio_matches_levels_and_releases_files() {
        let a = Project::demo_4bar();
        let mut b = a.clone();
        b.master_volume *= 0.5;
        let files = std::cell::RefCell::new(Vec::new());
        let pair = render_pair(
            [a, b],
            None,
            [0, 3840],
            &AtomicBool::new(false),
            |job, _| {
                files
                    .borrow_mut()
                    .push(PathBuf::from(job.args["output_path"].as_str().unwrap()));
                daw_mcp::analysis::bounce_and_analyze_project(&job.project, None, &job.args)
            },
        )
        .unwrap();
        assert_eq!(files.borrow().len(), 2);
        assert!(files.borrow().iter().all(|path| !path.exists()));
        let peak = |a: &DecodedAudio| a.left_slice().iter().map(|x| x.abs()).fold(0f32, f32::max);
        assert!(peak(&pair.raw[0]) > peak(&pair.raw[1]) * 1.9);
        assert!((peak(&pair.matched[0]) - peak(&pair.matched[1])).abs() < 0.01);
        assert_eq!(pair.raw[0].frame_count(), pair.raw[1].frame_count());
        assert!(
            render_pair(
                [Project::default(), Project::default()],
                None,
                [0, 960],
                &AtomicBool::new(true),
                |_, _| panic!("cancelled jobs must not launch")
            )
            .is_err()
        );
    }

    #[test]
    fn pending_audition_stops_on_edit_and_locked_desktop_cannot_launch() {
        let mut app = DawApp::new();
        app.coproducer.read_only = false;
        let ctx = egui::Context::default();
        let mut host = DawAppMcpAdapter {
            app: &mut app,
            ui_time: 1.,
        };
        let proposal = call_tool_with_discovery(
            &mut host,
            "batch",
            &json!({"dry_run":true,"actions":[{"tool":"create_track","args":{"name":"Choir"}}]}),
        )
        .unwrap();
        let id = proposal["preview_id"].as_str().unwrap();
        let before = app.project.clone();
        app.coproducer.read_only = true;
        assert!(
            app.audition(&ctx, &json!({"action":"prepare","preview_id":id}))
                .is_err()
        );
        assert!(app.coproducer.audition.is_none());
        app.coproducer.read_only = false;
        let cancel = Arc::new(AtomicBool::new(false));
        let (_tx, rx) = mpsc::channel();
        app.coproducer.audition = Some(Audition {
            id: id.into(),
            cancel: cancel.clone(),
            rx,
            result: None,
            matched: true,
            range: [0, 960],
        });
        assert_eq!(
            app.audition(&ctx, &json!({"action":"status","preview_id":id}))
                .unwrap()["status"],
            "rendering"
        );
        assert_eq!(app.project, before);
        assert_eq!(app.edits.undo_len(), 0);
        app.project.master_volume = 0.37;
        app.poll_audition();
        assert!(app.coproducer.audition.is_none());
        assert!(cancel.load(Ordering::Relaxed));
    }
}
