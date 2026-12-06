//! Developer screenshot mode for checking layouts without driving the desktop.
//!
//! `OVERDAW_CAPTURE=out.ppm` opens a maximized, non-activated window, renders a few frames,
//! writes the window's own framebuffer to `out.ppm`, and exits. It never touches other
//! windows. `OVERDAW_CAPTURE_SCENARIO` picks the starting state (see [`Scenario`]).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui;

/// Starting state for a capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scenario {
    /// A new, empty project.
    Empty,
    /// The starter demo in Arrange & Edit.
    Demo,
    /// The demo with extra tracks and a multi-clip selection.
    Tracks,
    /// The demo in the Mixer tab.
    Mixer,
}

pub(crate) struct Capture {
    path: PathBuf,
    pub scenario: Scenario,
    frames: u32,
    requested: bool,
    done: Arc<AtomicBool>,
}

impl Capture {
    pub(crate) fn from_env() -> Option<Self> {
        let path = PathBuf::from(std::env::var_os("OVERDAW_CAPTURE")?);
        let scenario = match std::env::var("OVERDAW_CAPTURE_SCENARIO").as_deref() {
            Ok("empty") => Scenario::Empty,
            Ok("tracks") => Scenario::Tracks,
            Ok("mixer") => Scenario::Mixer,
            _ => Scenario::Demo,
        };
        Some(Self {
            path,
            scenario,
            frames: 0,
            requested: false,
            done: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Call once per frame. Requests the screenshot after the layout has settled and exits
    /// the process once the image is written.
    pub(crate) fn tick(&mut self, ctx: &egui::Context) {
        ctx.request_repaint();
        self.frames += 1;
        if self.done.load(Ordering::Acquire) {
            std::process::exit(0);
        }
        if !self.requested && self.frames >= 30 {
            self.requested = true;
            let path = self.path.clone();
            let done = Arc::clone(&self.done);
            ctx.request_screenshot(move |image| {
                if let Err(err) = write_ppm(&path, &image) {
                    eprintln!("capture failed: {err}");
                }
                done.store(true, Ordering::Release);
            });
        }
    }
}

/// Writes an image as binary PPM (P6), which needs no image-encoding dependency.
fn write_ppm(path: &std::path::Path, image: &egui::ColorImage) -> std::io::Result<()> {
    let [width, height] = image.resolution();
    let mut bytes = format!("P6\n{width} {height}\n255\n").into_bytes();
    bytes.reserve(width * height * 3);
    for pixel in image.pixels() {
        bytes.extend_from_slice(&[pixel.r(), pixel.g(), pixel.b()]);
    }
    std::fs::write(path, bytes)
}
