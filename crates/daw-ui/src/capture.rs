//! Developer screenshot mode for checking layouts without driving the desktop.
//!
//! `OVERDAW_CAPTURE=out.ppm` opens a maximized, non-activated window, renders a few frames,
//! writes the window's own framebuffer to `out.ppm`, and exits. It never touches other
//! windows. `OVERDAW_CAPTURE_SCENARIO` picks the starting state (see [`Scenario`]).
//! `OVERDAW_CAPTURE_SCALE` overrides pixels per UI point for display-scale checks, and
//! `OVERDAW_CAPTURE_SIZE=1280x720` sizes the window instead of maximizing it.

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
    /// Command search over the demo.
    Palette,
    /// Generated shortcut reference over the demo.
    Shortcuts,
    Bindings,
    Steps,
    Correction,
    Reference,
    Setup,
    Reliability,
    /// The demo with the keyboard, Export WAV, and Audio & MIDI panels open.
    Panels,
    /// An audio take recording from the default input (needs an input device).
    Recording,
    /// A two-second take recorded and stopped, so the new audio clip shows.
    Recorded,
    /// The demo with tempo changes and the tempo lane open.
    Tempo,
    /// A generated audio clip that follows a tempo change and is then reversed.
    Stretch,
    /// The demo playing with a built-in EQ (and its spectrum) in Devices.
    Spectrum,
    ExpandedEq,
    /// The demo playing with the inspector tuner on.
    Tuner,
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
            Ok("palette") => Scenario::Palette,
            Ok("reference") => Scenario::Reference,
            Ok("setup") => Scenario::Setup,
            Ok("reliability") => Scenario::Reliability,
            Ok("correction") => Scenario::Correction,
            Ok("steps") => Scenario::Steps,
            Ok("bindings") => Scenario::Bindings,
            Ok("shortcuts") => Scenario::Shortcuts,
            Ok("panels") => Scenario::Panels,
            Ok("recording") => Scenario::Recording,
            Ok("recorded") => Scenario::Recorded,
            Ok("tempo") => Scenario::Tempo,
            Ok("stretch") => Scenario::Stretch,
            Ok("expanded-eq") => Scenario::ExpandedEq,
            Ok("spectrum") => Scenario::Spectrum,
            Ok("tuner") => Scenario::Tuner,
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

    /// `true` on the one frame where the Recorded scenario stops its take.
    pub(crate) fn stop_recording_now(&self) -> bool {
        self.scenario == Scenario::Recorded && self.frames == 150
    }

    /// Call once per frame. Requests the screenshot after the layout has settled and exits
    /// the process once the image is written.
    pub(crate) fn tick(&mut self, ctx: &egui::Context) {
        ctx.request_repaint();
        if self.frames == 0
            && let Some(scale) = std::env::var("OVERDAW_CAPTURE_SCALE")
                .ok()
                .and_then(|value| value.parse::<f32>().ok())
                .filter(|scale| (0.75..=3.0).contains(scale))
        {
            ctx.set_pixels_per_point(scale);
        }
        self.frames += 1;
        if self.done.load(Ordering::Acquire) {
            std::process::exit(0);
        }
        // A recording needs a couple of seconds of input to show.
        let settle = match self.scenario {
            Scenario::Recording => 150,
            Scenario::Recorded => 190,
            Scenario::Stretch => 90,
            Scenario::Spectrum | Scenario::ExpandedEq | Scenario::Tuner => 120,
            _ => 30,
        };
        if !self.requested && self.frames >= settle {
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
