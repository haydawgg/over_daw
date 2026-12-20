// Layout limits in a short window must never invert.
use super::*;
use crate::commands::CommandId;

impl Window {
    /// The pointer icon over `at` after one frame.
    fn cursor_at(&mut self, at: egui::Pos2) -> egui::CursorIcon {
        self.time += 1.0 / 60.0;
        let app = &mut self.app;
        let frame = &mut self.frame;
        let mut output = self.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(self.screen),
                time: Some(self.time),
                events: vec![egui::Event::PointerMoved(at)],
                ..Default::default()
            },
            |ui| eframe::App::ui(app, ui, frame),
        );
        output.textures_delta.clear();
        output.platform_output.cursor_icon
    }
}

#[test]
fn the_arrangement_divider_drags_with_the_cue_desk_open_in_a_short_window() {
    // 680 px with the Keyboard Panel leaves the arrangement so little room
    // that the Cue Desk's cap fell below the divider's minimum, and the first
    // drag panicked in f32::clamp.
    let mut w = Window::new(1280.0, 680.0);
    let (ctx, time) = (w.ctx.clone(), w.time);
    w.app.run_command(CommandId::KeyboardPanel, &ctx, time);
    w.settle();
    w.app.timeline.cue_panel_open = true;
    w.settle();
    let x = 640.0;
    let at = (60..660)
        .step_by(2)
        .map(|y| egui::pos2(x, y as f32))
        .find(|&at| w.cursor_at(at) == egui::CursorIcon::ResizeVertical)
        .expect("the arrangement divider");
    let press = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    w.step(vec![press(at, true)]);
    for dy in [10.0, 25.0, 40.0] {
        w.step(vec![egui::Event::PointerMoved(at + egui::vec2(0.0, dy))]);
    }
    w.step(vec![press(at + egui::vec2(0.0, 40.0), false)]);
    w.settle();
    assert!(
        w.app.layout.arrange_height.is_some(),
        "the drag sized the arrangement"
    );
}
