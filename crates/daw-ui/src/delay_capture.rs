//! Developer-only deterministic frame sequence, using the desktop renderer,
//! real app event handling and live audio graph, without touching user devices.
use crate::{
    ActiveEngine, BottomTab, DawApp, EngineCommands, capture::Scenario,
    engine_commands::ClapCommands, theme,
};
use egui::{Event, Key, Modifiers, PointerButton, Pos2};
use std::{
    fs::File,
    io::{BufWriter, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

pub(super) struct DelayCapture {
    app: DawApp,
    engine: daw_engine::AudioEngine,
    input: Vec<(usize, Pos2, String)>,
    pointer: Pos2,
    pressed: bool,
    frame: usize,
    count: usize,
    scale: f32,
    complete: Arc<AtomicUsize>,
    sink: Arc<Mutex<BufWriter<File>>>,
    audio: Option<hound::WavWriter<BufWriter<File>>>,
}

impl DelayCapture {
    pub(super) fn new() -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        use std::env::var;
        let path = std::path::PathBuf::from(var("OVERDAW_CAPTURE")?);
        let mut input = Vec::new();
        for line in std::fs::read_to_string(var("OVERDAW_CAPTURE_SCRIPT")?)?.lines() {
            let fields = line.split_whitespace().collect::<Vec<_>>();
            if let [frame, x, y, kind] = fields.as_slice() {
                input.push((
                    frame.parse()?,
                    egui::pos2(x.parse()?, y.parse()?),
                    kind.to_string(),
                ));
            }
        }
        let mut app = DawApp::from_settings(Default::default(), Vec::new());
        app.apply_capture_scenario(Scenario::Demo);
        app.add_return(true, 0.);
        let ret = app.selected_track_id.ok_or("missing return")?;
        app.project
            .set_send_level(app.project.tracks[0].id, ret, 0.85);
        app.project.transport.bpm = 120.;
        app.project.transport.loop_region.enabled = true;
        app.project.transport.loop_region.end_tick = 4 * 3840;
        app.project.tempo_points = vec![daw_core::TempoPoint {
            tick: 7680,
            bpm: 96.,
        }];
        app.project.signature_points = vec![daw_core::SignaturePoint {
            tick: 7680,
            signature: daw_core::TimeSignature {
                numerator: 3,
                denominator: 4,
            },
        }];
        app.project.master_volume = 0.60;
        app.bottom_tab = BottomTab::Devices;
        app.layout.arrange_height = Some(140.);
        app.layout.reduce_motion = var("OVERDAW_CAPTURE_REDUCE_MOTION").is_ok();
        let (engine, ch) = daw_engine::AudioEngine::from_project_live(48000, &app.project);
        app.engine_track_ids = app.project.tracks.iter().map(|t| t.id).collect();
        app.audio.engine = Some(ActiveEngine {
            cmd_tx: EngineCommands::new(ch.cmd_tx),
            armed_track_id: ch.armed_track_id,
            telemetry: ch.telemetry,
            garbage_rx: ch.garbage_rx,
            clap_cmd_tx: ClapCommands::new(ch.clap_cmd_tx),
            clap_garbage_rx: ch.clap_garbage_rx,
            monitor_garbage_rx: ch.monitor_garbage_rx,
            delay_grow_rx: ch.delay_grow_rx,
            midi_control_rx: ch.midi_control_rx,
        });
        app.sync_clap_plugins_at_rate(48000, None, false);
        app.toggle_play_or_finish_recording(0.);
        let audio = hound::WavWriter::create(
            path.with_extension("wav"),
            hound::WavSpec {
                channels: 2,
                sample_rate: 48000,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )?;
        Ok(Self {
            app,
            engine,
            input,
            pointer: egui::pos2(10., 10.),
            pressed: false,
            frame: 0,
            count: var("OVERDAW_CAPTURE_FRAMES")?.parse()?,
            scale: var("OVERDAW_CAPTURE_SCALE")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(1.0),
            complete: Arc::default(),
            sink: Arc::new(Mutex::new(BufWriter::new(File::create(path)?))),
            audio: Some(audio),
        })
    }
}

impl eframe::App for DelayCapture {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if self.frame == 0 {
            ctx.set_pixels_per_point(self.scale);
        }
        raw.events.clear();
        raw.events.push(Event::ModifiersChanged(Modifiers::NONE));
        raw.focused = true;
        raw.time = Some(self.frame as f64 / 60.);
        raw.predicted_dt = 1. / 60.;
        for (_, pos, kind) in self.input.iter().filter(|i| i.0 == self.frame) {
            self.pointer = *pos;
            raw.events.push(Event::PointerMoved(*pos));
            match kind.as_str() {
                "down" | "up" => {
                    self.pressed = kind == "down";
                    raw.events.push(Event::PointerButton {
                        pos: *pos,
                        button: PointerButton::Primary,
                        pressed: self.pressed,
                        modifiers: Modifiers::NONE,
                    });
                }
                "scroll" | "back" => raw.events.push(Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0., if kind == "scroll" { -300. } else { 300. }),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: Modifiers::NONE,
                }),
                "undo" | "redo" | "esc" | "space" => {
                    let (key, modifiers) = match kind.as_str() {
                        "undo" => (Key::Z, Modifiers::COMMAND),
                        "redo" => (Key::Z, Modifiers::COMMAND | Modifiers::SHIFT),
                        "esc" => (Key::Escape, Modifiers::NONE),
                        _ => (Key::Space, Modifiers::NONE),
                    };
                    raw.events.push(Event::ModifiersChanged(modifiers));
                    for pressed in [true, false] {
                        raw.events.push(Event::Key {
                            key,
                            physical_key: None,
                            pressed,
                            repeat: false,
                            modifiers,
                        });
                    }
                }
                _ => {}
            }
        }
        raw.events.push(Event::PointerMoved(self.pointer));
    }
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if self.complete.load(Ordering::Acquire) == self.count {
            if let (Ok(mut sink), Some(audio)) = (self.sink.lock(), self.audio.take())
                && sink.flush().is_ok()
                && audio.finalize().is_ok()
            {
                std::process::exit(0);
            }
            std::process::exit(1);
        }
        self.app.logic(ctx, frame);
    }
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let start = std::time::Instant::now();
        self.app.ui(ui, frame);
        let ctx = ui.ctx();
        ctx.request_repaint();
        if self.frame >= self.count || ctx.will_discard() {
            return;
        }
        let painter = ctx.debug_painter();
        painter.circle_filled(
            self.pointer,
            if self.pressed { 6. } else { 4. },
            theme::palette::text_bright(),
        );
        painter.circle_stroke(
            self.pointer,
            if self.pressed { 7. } else { 5. },
            (1.5, theme::palette::bg0()),
        );
        let elapsed = start.elapsed();
        // Desktop normally gets the sample rate used for state restores from
        // its physical host. Service that same code path for our virtual clock.
        if self.app.clap.mounted.iter().any(|(&(id, role), rec)| {
            let Some(track) = self.app.project.track(id) else {
                return false;
            };
            let cfg = match role {
                daw_engine::clap_host::ClapPluginRole::Instrument => track.clap_instrument.as_ref(),
                daw_engine::clap_host::ClapPluginRole::Effect(index) => {
                    track.clap_effects.get(index as usize)
                }
            };
            cfg.is_some_and(|cfg| cfg.state_blob != rec.config.state_blob)
        }) {
            self.app.sync_clap_plugins_at_rate(48000, None, false);
            self.app.device_chain.param_cache.clear();
        }
        let mut samples = [0.0; 1600];
        for block in samples.chunks_mut(256) {
            self.engine.render_interleaved_f32(block, 2);
        }
        if let Some(audio) = self.audio.as_mut() {
            for x in samples {
                if audio.write_sample(x).is_err() {
                    std::process::exit(1);
                }
            }
        }
        let sink = self.sink.clone();
        let complete = self.complete.clone();
        let n = self.frame;
        eprintln!(
            "Frame {n} {} {} {} {:?}",
            elapsed.as_micros(),
            self.app.transport.playhead_tick,
            self.app.clap.mounted.len(),
            self.app.selected_track_id
        );
        ctx.request_screenshot(move |image| {
            let [w, h] = image.resolution();
            let mut bytes = format!("P6\n{w} {h}\n255\n").into_bytes();
            bytes.reserve(w * h * 3);
            for p in image.pixels() {
                bytes.extend_from_slice(&[p.r(), p.g(), p.b()]);
            }
            if let Ok(mut sink) = sink.lock()
                && complete.load(Ordering::Acquire) == n
                && sink.write_all(&bytes).is_ok()
            {
                complete.fetch_add(1, Ordering::Release);
            } else {
                std::process::exit(1);
            }
        });
        self.frame += 1;
    }
}
