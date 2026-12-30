//! Scripted, app-only capture. Set OVERDAW_CAPTURE=- and OVERDAW_CAPTURE_SCRIPT
//! to a JSON array of frames, e.g. [{"x":540,"y":240},{"x":540,"y":240,"left":true},
//! {"x":720,"y":240,"left":true,"cmd":true,"shift":true},{"x":720,"y":240,
//! "cmd":true,"shift":true}]. Pipe stdout to ffmpeg -f image2pipe -framerate 30
//! -vcodec ppm -i - -pix_fmt yuv420p output.mp4. Use only trusted local input:
//! these are real UI actions. No synthetic musical time: audio uses the device clock.
//!
//! Frames may also hold `"alt": true`; `"pick": "/abs/out.wav"`, which answers
//! the next file picker with that path (`""` cancels it); and `"wait": true`,
//! which waits for an export/save. `advance_ticks` waits for real transport progress;
//! use it off-loop. `pressed: true/false` with `key` holds/releases a note. A scripted run never
//! opens a native file dialog: a picker with no queued answer is cancelled.
//! A picked save path that exists counts as consent to replace it.
use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::path::PathBuf;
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
    alt: bool,
    key: String,
    /// Omitted sends a tap; an explicit edge allows a held instrument key.
    pressed: Option<bool>,
    /// Advance this many song ticks after entering this frame, without faking time.
    advance_ticks: Option<u64>,
    text: String,
    /// Answer for the next file picker; an empty string cancels it.
    pick: Option<String>,
    /// Hold this frame until no export is rendering.
    wait: bool,
}

/// Scripted frames run on their own clock, this far apart, not the wall
/// clock. A slow or throttled window (an occluded one can take seconds per
/// frame) must not turn a scripted click into a long press, nor two clicks
/// into a double click.
const FRAME_SECONDS: f64 = 1.0 / 20.0;

pub(crate) struct Sequence {
    frames: Vec<Frame>,
    index: usize,
    active: bool,
    semantic: bool,
    targets: HashMap<String, egui::Pos2>,
    pointer: egui::Pos2,
    completed: Arc<AtomicUsize>,
    /// Queued answers for file pickers, oldest first (`None` cancels).
    picks: VecDeque<Option<PathBuf>>,
    /// The frame whose `pick` was already queued, so a held frame queues once.
    queued: Option<usize>,
    entered_at_tick: u64,
}

impl Sequence {
    pub(super) fn from_env() -> Option<Self> {
        let script = std::env::var_os("OVERDAW_CAPTURE_SCRIPT")?;
        let data = std::fs::read(script).expect("read capture script");
        let frames: Vec<Frame> = serde_json::from_slice(&data).expect("parse capture frames");
        Some(Self::new(frames))
    }

    #[cfg(test)]
    pub(super) fn from_json(frames: &str) -> Self {
        Self::new(serde_json::from_str(frames).expect("parse capture frames"))
    }

    fn new(frames: Vec<Frame>) -> Self {
        Self {
            semantic: frames.iter().any(|f| f.target.is_some()),
            targets: HashMap::new(),
            pointer: egui::Pos2::ZERO,
            frames,
            index: 0,
            active: false,
            completed: Arc::default(),
            picks: VecDeque::new(),
            queued: None,
            entered_at_tick: 0,
        }
    }

    /// The answer for a file picker opening now: the next queued `pick`, or a
    /// cancel when none is queued (a script never opens a native dialog).
    pub(crate) fn take_pick(&mut self) -> Option<PathBuf> {
        let answer = self.picks.pop_front().flatten();
        if answer.is_none() {
            eprintln!("capture: file picker cancelled (no scripted pick)");
        }
        answer
    }

    /// Waits read device-driven transport and background I/O without simulating either.
    pub(crate) fn input(
        &mut self,
        ctx: &egui::Context,
        input: &mut egui::RawInput,
        io_busy: bool,
        playhead: u64,
    ) {
        if input.viewport_id != egui::ViewportId::ROOT {
            return;
        }
        if self.semantic {
            ctx.enable_accesskit();
        }
        input.events.clear();
        // The capture is intentionally not an activated OS window. Maintain
        // its scripted focus on *every* root pass, including async readback
        // and clock/I/O waits; a one-frame blur would truncate a held note.
        input.focused = true;
        input.time = Some(self.index as f64 * FRAME_SECONDS);
        input.predicted_dt = FRAME_SECONDS as f32;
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
        if self.queued != Some(self.index) {
            self.queued = Some(self.index);
            self.entered_at_tick = playhead;
            if let Some(pick) = &frame.pick {
                self.picks
                    .push_back((!pick.is_empty()).then(|| PathBuf::from(pick)));
            }
        }
        if (frame.wait && io_busy)
            || frame
                .advance_ticks
                .is_some_and(|n| playhead.saturating_sub(self.entered_at_tick) < n)
        {
            // Hold without a screenshot; the frame runs once the render ends.
            self.active = false;
            input.events.push(Event::PointerMoved(self.pointer));
            return;
        }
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
            alt: frame.alt,
        };
        input.events.push(Event::ModifiersChanged(modifiers));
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
            for pressed in [true, false]
                .into_iter()
                .filter(|edge| frame.pressed.is_none_or(|p| *edge == p))
            {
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
            role::accent()
        } else {
            palette::text()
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs one input pass; returns the events and marks the frame painted.
    fn step(seq: &mut Sequence, exporting: bool) -> Vec<Event> {
        let ctx = egui::Context::default();
        let mut raw = egui::RawInput::default();
        seq.input(&ctx, &mut raw, exporting, 0);
        if seq.active {
            seq.index += 1;
            seq.completed.fetch_add(1, Ordering::Release);
        }
        raw.events
    }

    #[test]
    fn frames_run_on_the_script_clock_so_a_slow_window_still_clicks() {
        let mut seq =
            Sequence::from_json(r#"[{"x":5,"y":5},{"x":5,"y":5,"left":true},{"x":5,"y":5}]"#);
        let ctx = egui::Context::default();
        let mut times = Vec::new();
        for _ in 0..3 {
            // However long the real frame took, the input clock advances
            // by one script frame.
            std::thread::sleep(std::time::Duration::from_millis(5));
            let mut raw = egui::RawInput::default();
            seq.input(&ctx, &mut raw, false, 0);
            times.push(raw.time.expect("scripted time"));
            seq.index += 1;
            seq.completed.fetch_add(1, Ordering::Release);
        }
        assert_eq!(times, [0.0, FRAME_SECONDS, 2.0 * FRAME_SECONDS]);
        let press = times[2] - times[1];
        assert!(press < 0.8, "a scripted press stays a click ({press} s)");
    }

    #[test]
    fn alt_frames_send_the_alt_modifier_with_their_key() {
        let mut seq = Sequence::from_json(
            r#"[{"key":"ArrowRight","alt":true},{"key":"ArrowRight","alt":true,"shift":true}]"#,
        );
        for shift in [false, true] {
            let events = step(&mut seq, false);
            let pressed = events.iter().find_map(|e| match e {
                Event::Key {
                    key: egui::Key::ArrowRight,
                    pressed: true,
                    modifiers,
                    ..
                } => Some(*modifiers),
                _ => None,
            });
            let m = pressed.expect("key press sent");
            assert!(m.alt && m.shift == shift && !m.command, "{m:?}");
        }
    }

    #[test]
    fn inactive_os_window_does_not_release_a_scripted_note_during_readback_or_clock_waits() {
        let mut seq = Sequence::from_json(
            r#"[{"key":"A","pressed":true},{"advance_ticks":600},{"key":"A","pressed":false}]"#,
        );
        let ctx = egui::Context::default();
        let pass = |seq: &mut Sequence, tick, held| {
            // A real non-activated capture window reports this even between
            // requested frames. The ordinary app rightly releases input on blur.
            let mut raw = egui::RawInput {
                focused: false,
                ..Default::default()
            };
            seq.input(&ctx, &mut raw, false, tick);
            assert!(
                raw.focused,
                "a capture wait must not masquerade as focus loss"
            );
            let mut out = ctx.run_ui(raw, |ui| {
                assert_eq!(ui.input(|i| i.key_down(egui::Key::A)), held);
            });
            out.textures_delta.clear();
        };
        pass(&mut seq, 0, true); // key goes down
        seq.index = 1;
        pass(&mut seq, 10, true); // screenshot has not arrived
        assert!(!seq.active);
        seq.completed.store(1, Ordering::Release);
        pass(&mut seq, 20, true); // starts the 600-tick wait
        pass(&mut seq, 619, true);
        assert!(!seq.active);
        pass(&mut seq, 620, true);
        assert!(seq.active);
        seq.index = 2;
        seq.completed.store(2, Ordering::Release);
        pass(&mut seq, 630, false); // only the script's explicit release ends it
    }

    #[test]
    fn held_notes_and_clock_waits_do_not_repeat_an_edge_or_advance_a_stalled_transport() {
        let mut seq = Sequence::from_json(
            r#"[{"key":"A","pressed":true},{"advance_ticks":480},{"key":"A","pressed":false}]"#,
        );
        let edges = |events: Vec<Event>| {
            events
                .iter()
                .filter_map(|e| match e {
                    Event::Key {
                        key: egui::Key::A,
                        pressed,
                        ..
                    } => Some(*pressed),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(edges(step(&mut seq, false)), [true]);
        let ctx = egui::Context::default();
        for (tick, ready) in [(900, false), (900, false), (1379, false), (1380, true)] {
            let mut raw = egui::RawInput::default();
            seq.input(&ctx, &mut raw, false, tick);
            assert_eq!(seq.active, ready);
            assert!(edges(raw.events).is_empty());
        }
        seq.index += 1;
        seq.completed.fetch_add(1, Ordering::Release);
        assert_eq!(edges(step(&mut seq, false)), [false]);
    }

    #[test]
    fn picks_queue_in_order_cancel_by_default_and_wait_holds_for_the_export() {
        let mut seq = Sequence::from_json(
            r#"[{"pick":"/tmp/a.wav"},{"pick":""},{"wait":true,"pick":"/tmp/b.wav"},{}]"#,
        );
        step(&mut seq, false);
        step(&mut seq, false);
        // A held frame queues its pick once and does not advance.
        for _ in 0..3 {
            assert_eq!(step(&mut seq, true).len(), 1, "only the pointer");
            assert_eq!(seq.index, 2);
        }
        step(&mut seq, false);
        assert_eq!(seq.index, 3);
        assert_eq!(seq.take_pick(), Some(PathBuf::from("/tmp/a.wav")));
        assert_eq!(seq.take_pick(), None, "an empty pick cancels");
        assert_eq!(seq.take_pick(), Some(PathBuf::from("/tmp/b.wav")));
        assert_eq!(seq.take_pick(), None, "nothing queued cancels");
    }
}
