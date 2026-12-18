//! Isolated native design lab. Launch explicitly with `--groove-studies`.
mod canvas;
mod score;

use egui::{self, Button, Color32 as C, Frame, Key, RichText, Stroke};
use score::{Groove, STEPS, VOICES};
use std::sync::{Arc, mpsc};

pub(super) fn run() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1060., 790.])
            .with_min_inner_size([460., 390.]),
        persist_window: false,
        ..Default::default()
    };
    // Different app id. In particular this does not instantiate DawApp, read its
    // settings, restore a project, enumerate MIDI ports or run recovery.
    eframe::run_native(
        "OverDAW • Groove Studies",
        options,
        Box::new(|_| Ok(Box::<Lab>::default())),
    )
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
enum View {
    #[default]
    Dial,
    Press,
    Bench,
}
impl View {
    const ALL: [Self; 3] = [Self::Dial, Self::Press, Self::Bench];
    fn name(self) -> &'static str {
        match self {
            Self::Dial => "Phase Dial",
            Self::Press => "Accent Press",
            Self::Bench => "Pocket Bench",
        }
    }
    fn number(self) -> &'static str {
        match self {
            Self::Dial => "01",
            Self::Press => "02",
            Self::Bench => "03",
        }
    }
    fn verb(self) -> &'static str {
        match self {
            Self::Dial => "PLACE",
            Self::Press => "SHAPE",
            Self::Bench => "NUDGE",
        }
    }
    fn strap(self) -> &'static str {
        match self {
            Self::Dial => {
                "Place the beat around a dial. Patterns that line up also sound together."
            }
            Self::Press => "Paint a velocity contour across the bar. Height becomes loudness.",
            Self::Bench => {
                "Move a hit against the clock. The ruler magnifies its timing, not its length."
            }
        }
    }
    fn hint(self) -> &'static str {
        match self {
            Self::Dial => {
                "Click a dot to add or remove a hit. Rotate shifts one voice by a sixteenth."
            }
            Self::Press => {
                "Press or drag across columns to write accents. Drawing on a rest adds a hit."
            }
            Self::Bench => {
                "Drag across a cell to move its hit. The center notch is exact grid time."
            }
        }
    }
}

struct Palette {
    bg: C,
    plate: C,
    ink: C,
    muted: C,
    line: C,
    hot: C,
}
const fn rgb(r: u8, g: u8, b: u8) -> C {
    C::from_rgb(r, g, b)
}
impl View {
    fn palette(self) -> Palette {
        match self {
            Self::Dial => Palette {
                bg: rgb(15, 27, 28),
                plate: rgb(22, 38, 39),
                ink: rgb(235, 246, 224),
                muted: rgb(163, 188, 176),
                line: rgb(61, 83, 78),
                hot: rgb(193, 249, 124),
            },
            Self::Press => Palette {
                bg: rgb(236, 229, 209),
                plate: rgb(247, 239, 217),
                ink: rgb(40, 35, 39),
                muted: rgb(95, 79, 72),
                line: rgb(182, 163, 142),
                hot: rgb(153, 53, 23),
            },
            Self::Bench => Palette {
                bg: rgb(27, 26, 47),
                plate: rgb(36, 34, 58),
                ink: rgb(246, 237, 255),
                muted: rgb(191, 181, 215),
                line: rgb(86, 78, 113),
                hot: rgb(243, 169, 200),
            },
        }
    }
}

struct Output {
    host: daw_engine::AudioHost,
    channels: daw_engine::EngineChannels,
}
struct Lab {
    groove: Groove,
    view: View,
    voice: usize,
    step: usize,
    undo: Vec<Groove>,
    status: String,
    paint: Option<(usize, i16)>,
    drag_cell: Option<usize>,
    gesture_base: Option<Groove>,
    sound: Option<Output>,
    rendering: Option<mpsc::Receiver<daw_core::DecodedAudio>>,
}
impl Default for Lab {
    fn default() -> Self {
        Self {
            groove: Groove::default(),
            view: View::Dial,
            voice: 2,
            step: 6,
            undo: Vec::new(),
            status: "Scratch score only. Your projects and device settings stay untouched.".into(),
            paint: None,
            drag_cell: None,
            gesture_base: None,
            sound: None,
            rendering: None,
        }
    }
}
impl Lab {
    fn remember(&mut self, before: Groove) {
        if self.groove != before && self.undo.last() != Some(&before) {
            if self.undo.len() >= 32 {
                self.undo.remove(0);
            }
            self.undo.push(before);
        }
    }
    fn edit(&mut self, f: impl FnOnce(&mut Groove)) {
        let old = self.groove;
        f(&mut self.groove);
        self.remember(old);
    }
    fn finish_gesture(&mut self) {
        if let Some(old) = self.gesture_base.take() {
            self.remember(old)
        }
        self.paint = None;
        self.drag_cell = None;
    }
    fn undo(&mut self) {
        self.finish_gesture();
        if let Some(last) = self.undo.pop() {
            self.groove = last;
            self.status = "Undid the last gesture.".into();
        }
    }
    fn mode(&mut self, v: View) {
        self.finish_gesture();
        self.view = v;
    }
    fn toggle(&mut self) {
        let (v, s) = (self.voice, self.step);
        self.edit(|g| g.toggle(v, s));
    }
    fn nudge(&mut self, dir: i16) {
        let (v, s, mode) = (self.voice, self.step, self.view);
        let c = self.groove.0[v][s];
        match mode {
            View::Dial => {
                self.edit(|g| g.rotate(v, dir > 0));
                self.step = (s as i16 + dir).rem_euclid(STEPS as i16) as usize;
            }
            View::Press => self.edit(|g| g.set_velocity(v, s, i16::from(c.velocity) + dir * 8)),
            View::Bench => self.edit(|g| g.set_offset(v, s, c.offset + dir * 6)),
        }
    }
    fn audition(&mut self, ctx: &egui::Context) {
        if self.rendering.is_some() {
            return;
        }
        if self.sound.is_none() {
            match daw_engine::AudioHost::start(None, None, &self.groove.project()) {
                Ok((host, channels)) => self.sound = Some(Output { host, channels }),
                Err(e) => {
                    self.status =
                        format!("Audition unavailable: {e}. Editing and MIDI export still work.");
                    return;
                }
            }
        }
        let rate = self.sound.as_ref().map_or(48_000, |s| s.host.sample_rate);
        let (tx, rx) = mpsc::channel();
        let g = self.groove;
        let ctx = ctx.clone();
        self.rendering = Some(rx);
        self.status = "Preparing one bar with OverDAW Drums…".into();
        std::thread::spawn(move || {
            let _ = tx.send(g.render(rate));
            ctx.request_repaint();
        });
    }
    fn poll(&mut self) {
        if let Some(out) = &mut self.sound {
            while out.channels.garbage_rx.pop().is_ok() {}
            if let Some(rx) = &self.rendering {
                match rx.try_recv() {
                    Ok(pcm) => {
                        self.rendering = None;
                        self.status = if out
                            .channels
                            .cmd_tx
                            .push(daw_core::Command::PreviewAudio(Some(Arc::new(pcm))))
                            .is_ok()
                        {
                            "Sent one bar to the default audio output. Audition again to hear new edits.".into()
                        } else {
                            "Audio queue busy; try Audition again.".into()
                        };
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.rendering = None;
                        self.status = "Preview renderer stopped. Try Audition again.".into();
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                }
            }
        }
    }
    fn export(&mut self) {
        if let Some(mut path) = rfd::FileDialog::new()
            .set_title("Export a new groove MIDI file")
            .set_file_name("velour-groove.mid")
            .add_filter("MIDI", &["mid"])
            .save_file()
        {
            if path.extension().is_none() {
                path.set_extension("mid");
            } else if !path
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| x.eq_ignore_ascii_case("mid") || x.eq_ignore_ascii_case("midi"))
            {
                self.status = "Use a .mid or .midi filename. Nothing was written.".into();
                return;
            }
            self.status = match score::write_new_midi(&self.groove, &path) {
                Ok(()) => format!(
                    "Saved {}. Import it as MIDI in OverDAW.",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ),
                Err(daw_core::MidiFileError::Io(e))
                    if e.kind() == std::io::ErrorKind::AlreadyExists =>
                {
                    "That name exists. Choose a new name; the original file was not changed.".into()
                }
                Err(e) => format!("Couldn't save MIDI: {e}"),
            };
        }
    }
    fn keys(&mut self, ctx: &egui::Context) {
        let pressed = |key| ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key));
        for (key, mode) in [
            (Key::Num1, View::Dial),
            (Key::Num2, View::Press),
            (Key::Num3, View::Bench),
        ] {
            if pressed(key) {
                self.mode(mode);
            }
        }
        if pressed(Key::ArrowLeft) {
            self.step = (self.step + 15) % 16;
        }
        if pressed(Key::ArrowRight) {
            self.step = (self.step + 1) % 16;
        }
        if pressed(Key::ArrowUp) {
            self.voice = (self.voice + 3) % 4;
        }
        if pressed(Key::ArrowDown) {
            self.voice = (self.voice + 1) % 4;
        }
        if pressed(Key::X) {
            self.toggle();
        }
        if pressed(Key::A) {
            self.nudge(-1);
        }
        if pressed(Key::D) {
            self.nudge(1);
        }
        if pressed(Key::P) {
            self.audition(ctx);
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::E)) {
            self.export();
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::Z)) {
            self.undo();
        }
    }
    fn show(&mut self, ui: &mut egui::Ui) {
        self.poll();
        self.keys(ui.ctx());
        let small = ui.available_width() < 750.;
        let p = self.view.palette();
        Frame::NONE.fill(p.bg).show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    Frame::NONE
                        .inner_margin(if small { 14 } else { 26 })
                        .show(ui, |ui| self.sheet(ui, &p, small));
                });
        });
    }
    fn sheet(&mut self, ui: &mut egui::Ui, p: &Palette, small: bool) {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing = egui::vec2(8., 7.);
        ui.visuals_mut().override_text_color = Some(p.ink);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("OVERDAW").color(p.ink).strong().size(18.));
            ui.label(mono("  /  NATIVE DESIGN LAB", p.muted));
            ui.label(mono("SERIES 02", p.hot));
        });
        ui.add_space(3.);
        ui.horizontal_wrapped(|ui| {
            for v in View::ALL {
                if tile(
                    ui,
                    &format!("{}   {}", v.number(), v.name()),
                    v == self.view,
                    p,
                ) {
                    self.mode(v);
                    ui.ctx().request_repaint();
                }
            }
        });
        let mode = self.view;
        ui.add_space(if small { 7. } else { 13. });
        ui.label(mono(
            &format!(
                "GROOVE STUDIES     /     {}     /     {}",
                mode.number(),
                mode.verb()
            ),
            p.hot,
        ));
        ui.label(
            RichText::new(mode.name())
                .strong()
                .size(if small { 34. } else { 49. })
                .color(p.ink),
        );
        ui.label(
            RichText::new(mode.strap())
                .size(if small { 14. } else { 16. })
                .color(p.muted),
        );
        ui.add_space(3.);
        ui.horizontal_wrapped(|ui| {
            ui.label(mono("VOICE", p.muted));
            for (v, name) in VOICES.iter().enumerate() {
                if tile(ui, name, v == self.voice, p) {
                    self.voice = v;
                }
            }
        });
        self.figure(ui, p);
        ui.label(RichText::new(mode.hint()).color(p.muted).size(13.));
        self.inspector(ui, p);
        ui.add_space(2.);
        self.actions(ui, p);
        ui.label(RichText::new(&self.status).color(p.muted).size(12.));
        ui.add_space(2.);
        ui.label(mono("1–3: view   ·   ← →: step   ·   ↑ ↓: voice   ·   X: toggle   ·   A / D: adjust   ·   P: audition", p.muted));
    }
    fn inspector(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let c = self.groove.0[self.voice][self.step];
        let detail = if c.on {
            let ms = f64::from(c.offset) * 60_000. / (score::BPM * f64::from(daw_core::PPQ));
            format!(
                "VEL {:03}   /   {:+} ticks ({ms:+.1} ms)",
                c.velocity, c.offset
            )
        } else {
            "REST".into()
        };
        ui.horizontal_wrapped(|ui| {
            ui.label(mono(
                &format!(
                    "{}   /   STEP {:02}   /   {detail}",
                    VOICES[self.voice].to_uppercase(),
                    self.step + 1
                ),
                p.ink,
            ));
            if tile(ui, if c.on { "Remove hit" } else { "Add hit" }, false, p) {
                self.toggle();
            }
            let labels = match self.view {
                View::Dial => ["Rotate left", "Rotate right"],
                View::Press => ["Softer", "Louder"],
                View::Bench => ["Earlier", "Later"],
            };
            for (dir, label) in [(-1, labels[0]), (1, labels[1])] {
                ui.add_enabled_ui(self.view != View::Bench || c.on, |ui| {
                    if tile(ui, label, false, p) {
                        self.nudge(dir);
                    }
                });
            }
        });
    }
    fn actions(&mut self, ui: &mut egui::Ui, p: &Palette) {
        ui.horizontal_wrapped(|ui| {
            if tile(ui, "Audition bar  [P]", true, p) {
                self.audition(ui.ctx());
            }
            if tile(ui, "Export MIDI…", false, p) {
                self.export();
            }
            ui.add_enabled_ui(!self.undo.is_empty(), |ui| {
                if tile(ui, "Undo", false, p) {
                    self.undo();
                }
            });
            if tile(ui, "Reset demo", false, p) {
                self.edit(|g| *g = Groove::default());
                self.status = "Restored the demo groove. Undo restores your edits.".into();
            }
        });
    }
}
impl eframe::App for Lab {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.show(ui);
    }
}
fn mono(s: &str, c: C) -> RichText {
    RichText::new(s).monospace().size(12.).color(c)
}
fn tile(ui: &mut egui::Ui, s: &str, selected: bool, p: &Palette) -> bool {
    let (fg, bg) = if selected {
        (p.bg, p.ink)
    } else {
        (p.ink, p.plate)
    };
    ui.add(
        Button::new(RichText::new(s).size(13.).strong().color(fg))
            .fill(bg)
            .stroke(Stroke::new(1., if selected { p.ink } else { p.line }))
            .corner_radius(3.)
            .min_size(egui::vec2(0., 29.))
            .selected(selected),
    )
    .clicked()
}

#[cfg(test)]
mod interaction_tests;
