use super::*;

struct Harness {
    ctx: egui::Context,
    lab: Lab,
    t: f64,
}
impl Harness {
    fn new() -> Self {
        Self {
            ctx: Default::default(),
            lab: Lab::default(),
            t: 0.,
        }
    }
    fn frame(&mut self, events: Vec<egui::Event>) {
        self.t += 1. / 60.;
        let mut output = self.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(620., 530.),
                )),
                time: Some(self.t),
                events,
                ..Default::default()
            },
            |ui| self.lab.show(ui),
        );
        // The headless harness has no texture consumer.
        output.textures_delta.clear();
    }
    fn key(&mut self, key: Key) {
        let event = |pressed| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        self.frame(vec![event(true)]);
        self.frame(vec![event(false)]);
    }
}

#[test]
fn editing_across_views_keeps_one_score_without_starting_audio() {
    let mut window = Harness::new();
    window.frame(vec![]);
    let start = window.lab.groove;
    let (v, s) = (window.lab.voice, window.lab.step);
    window.key(Key::Num2);
    window.key(Key::D);
    let pressed = window.lab.groove;
    assert_eq!(pressed.0[v][s].velocity, start.0[v][s].velocity + 8);
    window.key(Key::Num3);
    window.key(Key::A);
    assert_eq!(window.lab.groove.0[v][s].offset, start.0[v][s].offset - 6);
    assert_eq!(window.lab.groove.0[v][s].velocity, pressed.0[v][s].velocity);
    window.key(Key::Num1);
    window.key(Key::X);
    assert!(!window.lab.groove.0[v][s].on);
    window.lab.undo();
    window.lab.undo();
    assert_eq!(window.lab.groove, pressed);
    window.lab.undo();
    assert_eq!(window.lab.groove, start);
    assert!(window.lab.sound.is_none() && window.lab.rendering.is_none());
}

#[test]
fn audition_goes_through_the_native_master_and_retires_after_one_bar() {
    let g = Groove::default();
    let rate = 12_000;
    let (mut engine, mut ch) = daw_engine::AudioEngine::from_project(rate, &g.project());
    let clip = Arc::new(g.render(rate));
    let samples = clip.left_slice().len();
    assert!(
        ch.cmd_tx
            .push(daw_core::Command::PreviewAudio(Some(clip)))
            .is_ok()
    );
    let mut block = [0.; 512];
    let mut peak = 0_f32;
    for _ in 0..samples.div_ceil(256) + 3 {
        engine.render_interleaved_f32(&mut block, 2);
        peak = block.iter().fold(peak, |p, s| p.max(s.abs()));
    }
    assert!(peak > 0.1);
    assert!(block.iter().all(|s| s.abs() < 0.001));
    assert!(
        std::iter::from_fn(|| ch.garbage_rx.pop().ok())
            .any(|g| matches!(g, daw_core::Garbage::PreviewAudio(_)))
    );
}
