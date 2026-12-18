//! Scripted, app-only capture. Set OVERDAW_CAPTURE=- and OVERDAW_CAPTURE_SCRIPT
//! to a JSON array of frames, e.g. [{"x":540,"y":240},{"x":540,"y":240,"left":true},
//! {"x":720,"y":240,"left":true,"cmd":true,"shift":true},{"x":720,"y":240,
//! "cmd":true,"shift":true}]. Pipe stdout to ffmpeg -f image2pipe -framerate 30
//! -vcodec ppm -i - -pix_fmt yuv420p output.mp4. Use only trusted local input:
//! these are real UI actions. No synthetic musical time: audio uses the device clock.
use std::collections::HashMap;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use eframe::egui::{self, Event, PointerButton};

use crate::theme::{palette, role};

#[derive(serde::Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Frame {
    /// Optional accessible widget name from the previous native frame (logical points).
    target: Option<String>,
    x: f32,
    y: f32,
    left: bool,
    right: bool,
    cmd: bool,
    shift: bool,
    key: String,
    text: String,
}

pub(crate) struct Sequence {
    frames: Vec<Frame>,
    index: usize,
    active: bool,
    semantic: bool,
    targets: HashMap<String, egui::Pos2>,
    pointer: egui::Pos2,
    completed: Arc<AtomicUsize>,
}

impl Sequence {
    pub(super) fn from_env() -> Option<Self> {
        let script = std::env::var_os("OVERDAW_CAPTURE_SCRIPT")?;
        let data = std::fs::read(script).expect("read capture script");
        let frames: Vec<Frame> = serde_json::from_slice(&data).expect("parse capture frames");
        Some(Self {
            semantic: frames.iter().any(|f| f.target.is_some()),
            targets: HashMap::new(),
            pointer: egui::Pos2::ZERO,
            frames,
            index: 0,
            active: false,
            completed: Arc::default(),
        })
    }

    pub(crate) fn input(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        if input.viewport_id != egui::ViewportId::ROOT {
            return;
        }
        if self.semantic {
            ctx.enable_accesskit();
        }
        input.events.clear();
        // Keep just one readback in flight. Native renderers can deliver
        // callbacks asynchronously; don't repeat clicks while waiting.
        self.active = self.index == self.completed.load(Ordering::Acquire);
        if !self.active {
            input.events.push(Event::PointerMoved(self.pointer));
            return;
        }
        if self.index == self.frames.len() {
            std::process::exit(0);
        }
        let frame = &self.frames[self.index];
        let previous = self.index.checked_sub(1).map(|i| &self.frames[i]);
        let pos = frame
            .target
            .as_ref()
            .map(|name| {
                *self.targets.get(name).unwrap_or_else(|| {
                    panic!("capture target {name:?} missing on frame {}", self.index)
                })
            })
            .unwrap_or_else(|| egui::pos2(frame.x, frame.y));
        self.pointer = pos;
        let modifiers = egui::Modifiers {
            command: frame.cmd,
            ctrl: frame.cmd && !cfg!(target_os = "macos"),
            mac_cmd: frame.cmd && cfg!(target_os = "macos"),
            shift: frame.shift,
            ..Default::default()
        };
        input.events.push(Event::ModifiersChanged(modifiers));
        input.focused = true;
        input.events.push(Event::PointerMoved(pos));
        for (button, pressed, was) in [
            (
                PointerButton::Primary,
                frame.left,
                previous.is_some_and(|f| f.left),
            ),
            (
                PointerButton::Secondary,
                frame.right,
                previous.is_some_and(|f| f.right),
            ),
        ] {
            if pressed != was {
                input.events.push(Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers,
                });
            }
        }
        if !frame.key.is_empty() {
            let key = egui::Key::from_name(&frame.key).expect("capture key");
            for pressed in [true, false] {
                input.events.push(Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers,
                });
            }
        }
        if !frame.text.is_empty() {
            input.events.push(Event::Text(frame.text.clone()));
        }
    }

    pub(super) fn tick(&self, ctx: &egui::Context) {
        if !self.active {
            return;
        }
        let frame = &self.frames[self.index];
        let pos = self.pointer;
        // Compositor cursors are not part of a framebuffer. Display the input
        // location, including button state, even when rendering offscreen.
        let color = if frame.left || frame.right {
            role::ACCENT
        } else {
            palette::TEXT
        };
        ctx.debug_painter()
            .circle(pos, 5.0, color, (1.5, palette::SHADOW));
    }

    // One hook per *painted* frame, not per input or egui layout pass:
    // a popup can discard a pass, a hidden window can do logic only.
    pub(crate) fn output(&mut self, output: &mut egui::FullOutput) {
        if !self.active {
            return;
        }
        if self.semantic
            && let Some(update) = &output.platform_output.accesskit_update
        {
            self.targets.clear();
            for (_, node) in &update.nodes {
                if let (Some(b), Some(label)) =
                    (node.bounds(), node.label().or_else(|| node.value()))
                {
                    self.targets.entry(label.to_owned()).or_insert_with(|| {
                        egui::pos2((b.x0 + b.x1) as f32 * 0.5, (b.y0 + b.y1) as f32 * 0.5)
                    });
                }
            }
        }
        self.index += 1;
        let completed = Arc::clone(&self.completed);
        let screenshot = egui::ScreenshotCallback::new(move |image| {
            let bytes = super::ppm(&image);
            let mut output = std::io::stdout().lock();
            output.write_all(&bytes).expect("write capture frame");
            output.flush().expect("flush capture frame");
            completed.fetch_add(1, Ordering::Release);
        });
        output
            .viewport_output
            .get_mut(&egui::ViewportId::ROOT)
            .expect("root viewport")
            .commands
            .push(egui::ViewportCommand::Screenshot(screenshot));
    }
}
