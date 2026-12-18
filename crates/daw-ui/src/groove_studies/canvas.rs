use super::{
    Lab, Palette, View, rgb,
    score::{SHIFT, STEPS, VOICES},
};
use egui::{
    Align2, Color32 as C, FontId, Painter, Pos2, Rect, Sense, Stroke, StrokeKind, pos2, vec2,
};
use std::f32::consts::{FRAC_PI_2, TAU};

const VOICE_COLORS: [C; 4] = [
    rgb(222, 242, 136),
    rgb(249, 154, 111),
    rgb(124, 218, 199),
    rgb(189, 173, 251),
];
fn text(p: &Painter, at: Pos2, anchor: Align2, s: impl ToString, size: f32, c: C) {
    p.text(at, anchor, s, FontId::monospace(size), c);
}
fn line(p: &Painter, a: Pos2, b: Pos2, c: C, width: f32) {
    p.line_segment([a, b], Stroke::new(width, c));
}
fn boxline(p: &Painter, r: Rect, c: C, w: f32) {
    p.rect_stroke(r, 2., Stroke::new(w, c), StrokeKind::Inside);
}
fn position(f: Rect) -> (Pos2, f32, bool) {
    let wide = f.width() > 550.;
    let side = if wide {
        (f.width() * 0.52).min(f.height() - 10.)
    } else {
        f.height().min(f.width()) - 32.
    };
    (
        pos2(
            if wide {
                f.left() + f.width() * 0.30
            } else {
                f.center().x
            },
            f.center().y + 3.,
        ),
        (side * 0.5 - 19.).max(24.),
        wide,
    )
}
fn ring(r: f32, v: usize) -> f32 {
    r * (1. - v as f32 * 0.168)
}
fn radial(center: Pos2, r: f32, s: usize) -> Pos2 {
    let a = s as f32 / STEPS as f32 * TAU - FRAC_PI_2;
    center + vec2(a.cos(), a.sin()) * r
}
fn ring_hit(f: Rect, at: Pos2) -> Option<(usize, usize)> {
    let (center, r, _) = position(f);
    let d = at - center;
    let v = (0..4).min_by(|&a, &b| {
        (d.length() - ring(r, a))
            .abs()
            .total_cmp(&(d.length() - ring(r, b)).abs())
    })?;
    let s = (((d.y.atan2(d.x) + FRAC_PI_2) / TAU * 16.).round() as i16).rem_euclid(16) as usize;
    if at.distance(radial(center, ring(r, v), s)) <= (r * 0.086).clamp(5., 13.) {
        Some((v, s))
    } else {
        None
    }
}
fn press_rect(f: Rect) -> Rect {
    Rect::from_min_max(
        pos2(
            f.left() + if f.width() < 550. { 33. } else { 53. },
            f.top() + 22.,
        ),
        pos2(f.right() - 12., f.bottom() - 27.),
    )
}
fn pressed_step(r: Rect, pos: Pos2) -> Option<(usize, i16)> {
    if !r.contains(pos) {
        return None;
    }
    Some((
        ((pos.x - r.left()) / r.width() * 16.)
            .floor()
            .clamp(0., 15.) as usize,
        ((r.bottom() - pos.y) / r.height() * 126.).round() as i16 + 1,
    ))
}
fn bench_area(f: Rect) -> Rect {
    Rect::from_min_max(
        pos2(
            f.left() + if f.width() < 550. { 31. } else { 63. },
            f.top() + 23.,
        ),
        pos2(f.right() - 10., f.bottom() - 8.),
    )
}
fn pocket_cell(f: Rect, s: usize) -> Rect {
    let a = bench_area(f);
    let size = vec2(a.width() / 4., a.height() / 4.);
    Rect::from_min_size(
        a.min + vec2((s % 4) as f32 * size.x, (s / 4) as f32 * size.y),
        size,
    )
}
fn pocket_step(f: Rect, pos: Pos2) -> Option<usize> {
    let a = bench_area(f);
    if !a.contains(pos) {
        return None;
    }
    Some(
        (((pos.y - a.top()) / a.height() * 4.).floor().clamp(0., 3.) as usize) * 4
            + ((pos.x - a.left()) / a.width() * 4.).floor().clamp(0., 3.) as usize,
    )
}
fn pocket_span(r: Rect) -> f32 {
    r.width() * 0.35
}
fn pocket_value(r: Rect, x: f32) -> i16 {
    ((x - r.center().x) / pocket_span(r) * f32::from(SHIFT))
        .round()
        .clamp(-f32::from(SHIFT), f32::from(SHIFT)) as i16
}

impl Lab {
    pub(super) fn figure(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let w = ui.available_width().max(1.);
        let h = if w < 550. { 261. } else { 292. };
        let (r, response) = ui.allocate_exact_size(
            vec2(w, h),
            if self.view == View::Dial {
                Sense::click()
            } else {
                Sense::click_and_drag()
            },
        );
        let response = response.on_hover_text(match self.view {
            View::Dial => "Click any dot to toggle that voice and sixteenth.",
            View::Press => "Drag across columns to paint accents.",
            View::Bench => "Drag within a cell to push a hit earlier or later.",
        });
        let field = Rect::from_min_max(r.min + vec2(5., 26.), r.max - vec2(5., 4.));
        let pos = response.interact_pointer_pos();
        if self.view == View::Dial
            && response.clicked()
            && let Some(pt) = pos
        {
            if let Some((v, s)) = ring_hit(field, pt) {
                self.voice = v;
                self.step = s;
                self.toggle();
            } else if let Some(v) = legend_hit(field, pt) {
                self.voice = v;
            }
        } else if self.view != View::Dial
            && (response.is_pointer_button_down_on() || response.clicked())
            && let Some(pt) = pos
        {
            match self.view {
                View::Press => {
                    if let Some((s, vel)) = pressed_step(press_rect(field), pt) {
                        self.gesture_base.get_or_insert(self.groove);
                        let (old_s, old_v) = self.paint.unwrap_or((s, vel));
                        let dist = s.abs_diff(old_s);
                        if dist > 0 {
                            for i in 1..=dist {
                                let step = if s > old_s { old_s + i } else { old_s - i };
                                self.groove.set_velocity(
                                    self.voice,
                                    step,
                                    old_v + (vel - old_v) * i as i16 / dist as i16,
                                );
                            }
                        } else {
                            self.groove.set_velocity(self.voice, s, vel);
                        }
                        self.step = s;
                        self.paint = Some((s, vel));
                    }
                }
                View::Bench => {
                    let s = self.drag_cell.or_else(|| pocket_step(field, pt));
                    if let Some(s) = s {
                        self.gesture_base.get_or_insert(self.groove);
                        self.step = s;
                        self.drag_cell = Some(s);
                        self.groove.set_offset(
                            self.voice,
                            s,
                            pocket_value(pocket_cell(field, s), pt.x),
                        );
                    }
                }
                _ => {}
            }
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            self.finish_gesture();
        }
        let artist = ui.painter_at(r);
        artist.rect_filled(r, 5., p.plate);
        boxline(&artist, r, p.line, 1.);
        text(
            &artist,
            r.min + vec2(13., 9.),
            Align2::LEFT_TOP,
            format!(
                "FIG. {}  /  {}",
                self.view.number(),
                match self.view {
                    View::Dial => "POLAR SCORE",
                    View::Press => "VELOCITY PLATE",
                    View::Bench => "OFFSET MAGNIFIER",
                }
            ),
            11.,
            p.muted,
        );
        if w > 410. {
            text(
                &artist,
                r.right_top() + vec2(-12., 9.),
                Align2::RIGHT_TOP,
                "VELOUR   /   108 BPM   /   4:4",
                11.,
                p.muted,
            );
        }
        match self.view {
            View::Dial => self.dial(&artist, field, p),
            View::Press => self.press(&artist, field, p),
            View::Bench => self.bench(&artist, field, p),
        }
    }

    fn dial(&self, a: &Painter, f: Rect, p: &Palette) {
        let (center, r, wide) = position(f);
        for s in 0..STEPS {
            let beat = s % 4 == 0;
            line(
                a,
                radial(center, r * 0.38, s),
                radial(center, r * 1.08, s),
                if beat { p.line } else { rgb(40, 60, 57) },
                if beat { 1.3 } else { 1. },
            );
            if beat {
                text(
                    a,
                    radial(center, r + 12., s),
                    Align2::CENTER_CENTER,
                    format!("0{}", s / 4 + 1),
                    11.,
                    p.ink,
                );
            }
        }
        for (v, col) in VOICE_COLORS.iter().copied().enumerate() {
            let radius = ring(r, v);
            a.circle_stroke(
                center,
                radius,
                Stroke::new(
                    if v == self.voice { 2. } else { 1. },
                    if v == self.voice {
                        col.gamma_multiply(0.55)
                    } else {
                        p.line
                    },
                ),
            );
            for s in 0..STEPS {
                let cell = self.groove.0[v][s];
                let at = radial(center, radius, s);
                let dot = if cell.on {
                    2.5 + f32::from(cell.velocity) * 0.030
                } else {
                    2.6
                };
                if cell.on {
                    a.circle_filled(at, dot, col);
                } else {
                    a.circle_filled(at, dot, p.plate);
                    a.circle_stroke(at, dot, Stroke::new(1., p.line));
                }
                if v == self.voice && s == self.step {
                    a.circle_stroke(at, dot + 3., Stroke::new(1.6, p.ink));
                }
            }
        }
        text(
            a,
            center - vec2(0., 8.),
            Align2::CENTER_CENTER,
            format!("{:02}", self.step + 1),
            20.,
            p.ink,
        );
        text(
            a,
            center + vec2(0., 10.),
            Align2::CENTER_CENTER,
            "STEP",
            8.,
            p.muted,
        );
        if wide {
            let x = f.left() + f.width() * 0.58;
            text(
                a,
                pos2(x, f.center().y - 91.),
                Align2::LEFT_CENTER,
                "ORBIT DIRECTORY",
                12.,
                p.muted,
            );
            for (v, col) in VOICE_COLORS.iter().copied().enumerate() {
                let r = legend_row(f, v);
                let yy = r.center().y;
                if v == self.voice {
                    a.rect_filled(r, 3., rgb(38, 58, 54));
                }
                a.circle_filled(pos2(x + 11., yy), 4.5, col);
                text(
                    a,
                    pos2(x + 25., yy),
                    Align2::LEFT_CENTER,
                    VOICES[v].to_uppercase(),
                    13.,
                    p.ink,
                );
                let n = self.groove.0[v].iter().filter(|c| c.on).count();
                text(
                    a,
                    pos2(r.right() - 7., yy),
                    Align2::RIGHT_CENTER,
                    format!("{n:02} / 16"),
                    11.,
                    p.muted,
                );
            }
            text(
                a,
                pos2(x, f.center().y + 80.),
                Align2::LEFT_CENTER,
                "OUTSIDE → INSIDE",
                10.,
                p.muted,
            );
        }
    }

    fn press(&self, a: &Painter, f: Rect, p: &Palette) {
        let plot = press_rect(f);
        for (fraction, number) in [(0., 127), (0.5, 64), (1., 1)] {
            let y = plot.top() + plot.height() * fraction;
            line(a, pos2(plot.left(), y), pos2(plot.right(), y), p.line, 1.);
            text(
                a,
                pos2(plot.left() - 7., y),
                Align2::RIGHT_CENTER,
                number.to_string(),
                10.,
                p.muted,
            );
        }
        let width = plot.width() / 16.;
        for (s, c) in self.groove.0[self.voice].iter().enumerate() {
            let left = plot.left() + width * s as f32;
            let x = left + width * 0.5;
            if s % 4 == 0 {
                line(
                    a,
                    pos2(left, plot.top()),
                    pos2(left, plot.bottom() + 4.),
                    p.line,
                    1.,
                );
            }
            let footprint = Rect::from_min_max(
                pos2(left + width * 0.12, plot.top()),
                pos2(left + width * 0.88, plot.bottom()),
            );
            if s == self.step {
                a.rect_filled(footprint, 0., rgb(226, 212, 185));
            }
            if c.on {
                let y = plot.bottom() - plot.height() * f32::from(c.velocity) / 127.;
                let head = Rect::from_min_max(pos2(footprint.left(), y), footprint.right_bottom());
                // Alternating print blocks separate sixteenths without relying on hue.
                let ink = if c.velocity >= 90 { p.ink } else { p.hot };
                a.rect_filled(head, 0., ink);
                for i in 1..4 {
                    if head.height() > 30. {
                        let mark = head.bottom() - i as f32 * 5.;
                        line(
                            a,
                            pos2(head.left() + 2., mark),
                            pos2(head.right() - 2., mark),
                            p.plate.gamma_multiply(0.7),
                            0.7,
                        );
                    }
                }
                if width > 33. {
                    let inside = y - plot.top() < 15.;
                    let (yy, anchor, color) = if inside {
                        (y + 4., Align2::CENTER_TOP, p.plate)
                    } else {
                        (y - 3., Align2::CENTER_BOTTOM, p.ink)
                    };
                    text(a, pos2(x, yy), anchor, c.velocity.to_string(), 10., color);
                }
            } else {
                a.circle_stroke(pos2(x, plot.bottom() - 4.), 2.3, Stroke::new(1., p.muted));
            }
            text(
                a,
                pos2(x, plot.bottom() + 13.),
                Align2::CENTER_CENTER,
                format!("{:02}", s + 1),
                if width < 26. { 8. } else { 10. },
                if s == self.step { p.hot } else { p.muted },
            );
        }
    }
    fn bench(&self, a: &Painter, f: Rect, p: &Palette) {
        let area = bench_area(f);
        let narrow = f.width() < 550.;
        for beat in 0..4 {
            let row = pocket_cell(f, beat * 4);
            text(
                a,
                pos2(area.left() - 8., row.center().y),
                Align2::RIGHT_CENTER,
                if narrow {
                    format!("{}", beat + 1)
                } else {
                    format!("B 0{}", beat + 1)
                },
                12.,
                p.muted,
            );
        }
        for slot in 0..4 {
            let c = pocket_cell(f, slot);
            text(
                a,
                pos2(c.center().x, area.top() - 10.),
                Align2::CENTER_CENTER,
                ["DOWN", "e", "+", "a"][slot],
                10.,
                p.muted,
            );
        }
        for (s, cell) in self.groove.0[self.voice].iter().enumerate() {
            let r = pocket_cell(f, s).shrink2(vec2(2., 2.));
            let x = r.center().x;
            let y = r.center().y + 3.;
            let span = pocket_span(pocket_cell(f, s));
            let bg = if s == self.step {
                rgb(61, 52, 82)
            } else {
                rgb(46, 42, 67)
            };
            a.rect_filled(r, 2., bg);
            if s == self.step {
                boxline(a, r, p.hot, 1.);
            }
            line(a, pos2(x - span, y), pos2(x + span, y), p.line, 1.);
            line(a, pos2(x, y - 6.), pos2(x, y + 7.), p.muted, 1.);
            if cell.on {
                let dx = span * f32::from(cell.offset) / f32::from(SHIFT);
                let end = pos2(x + dx, y);
                line(
                    a,
                    pos2(x, y),
                    end,
                    if cell.offset < 0 {
                        rgb(130, 215, 236)
                    } else {
                        p.hot
                    },
                    3.,
                );
                a.circle_filled(
                    end,
                    4.4,
                    if cell.offset < 0 {
                        rgb(130, 215, 236)
                    } else {
                        p.hot
                    },
                );
                if r.width() > 80. {
                    text(
                        a,
                        r.left_top() + vec2(4., 2.),
                        Align2::LEFT_TOP,
                        format!("{:+}", cell.offset),
                        9.,
                        p.ink,
                    );
                }
            } else {
                text(
                    a,
                    r.left_top() + vec2(4., 2.),
                    Align2::LEFT_TOP,
                    "·",
                    10.,
                    p.muted,
                );
            }
        }
    }
}
fn legend_row(f: Rect, v: usize) -> Rect {
    Rect::from_min_size(
        pos2(
            f.left() + f.width() * 0.58,
            f.center().y - 68. + v as f32 * 32.,
        ),
        vec2(f.width() * 0.36, 28.),
    )
}
fn legend_hit(f: Rect, pt: Pos2) -> Option<usize> {
    if !position(f).2 {
        return None;
    }
    (0..4).find(|&v| legend_row(f, v).contains(pt))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn radial_targets_and_timing_rulers_survive_narrow_layouts() {
        for width in [300., 515., 950.] {
            let f = Rect::from_min_size(pos2(12., 32.), vec2(width, 257.));
            let (center, r, _) = position(f);
            for v in 0..4 {
                for s in 0..16 {
                    let target = radial(center, ring(r, v), s);
                    assert_eq!(ring_hit(f, target), Some((v, s)));
                    assert!(f.contains(target));
                }
            }
            assert_eq!(ring_hit(f, center), None);
            for s in 0..16 {
                let cell = pocket_cell(f, s);
                assert_eq!(pocket_step(f, cell.center()), Some(s));
                assert_eq!(
                    pocket_value(cell, cell.center().x + 0.5 * pocket_span(cell)),
                    24
                );
            }
        }
    }

    #[test]
    fn pointer_patterns_paint_as_one_undo_and_timing_drag_stays_on_the_grabbed_cell() {
        let mut lab = Lab::default();
        let ctx = egui::Context::default();
        let mut time = 0.;
        let mut frame = |lab: &mut Lab, events| {
            time += 1. / 60.;
            let mut f = Rect::NOTHING;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800., 500.))),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let r = Rect::from_min_size(
                        ui.next_widget_position(),
                        vec2(ui.available_width(), 292.),
                    );
                    f = Rect::from_min_max(r.min + vec2(5., 26.), r.max - vec2(5., 4.));
                    lab.figure(ui, &lab.view.palette());
                },
            );
            output.textures_delta.clear();
            f
        };
        let click = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let moved = egui::Event::PointerMoved;
        let f = frame(&mut lab, vec![]);
        let (center, r, _) = position(f);
        let p = radial(center, ring(r, 0), 1);
        frame(&mut lab, vec![moved(p)]);
        frame(&mut lab, vec![click(p, true)]);
        frame(&mut lab, vec![click(p, false)]);
        assert!(lab.groove.0[0][1].on);
        assert_eq!((lab.voice, lab.step), (0, 1));

        lab.mode(View::Press);
        frame(&mut lab, vec![]);
        let original = lab.groove;
        let plot = press_rect(f);
        let start = pos2(
            plot.left() + plot.width() * 1.5 / 16.,
            plot.bottom() - plot.height() * 0.25,
        );
        let end = pos2(
            plot.left() + plot.width() * 3.5 / 16.,
            plot.bottom() - plot.height() * 0.8,
        );
        frame(&mut lab, vec![moved(start)]);
        frame(&mut lab, vec![click(start, true)]);
        frame(&mut lab, vec![moved(end)]);
        frame(&mut lab, vec![click(end, false)]);
        let row = &lab.groove.0[0];
        assert!(row[1].on && row[2].on && row[3].on);
        assert!(row[1].velocity < row[2].velocity && row[2].velocity < row[3].velocity);
        lab.undo();
        assert_eq!(lab.groove, original);

        lab.mode(View::Bench);
        frame(&mut lab, vec![]);
        let start = pocket_cell(f, 1).center();
        let end = pocket_cell(f, 0).center();
        frame(&mut lab, vec![moved(start)]);
        frame(&mut lab, vec![click(start, true)]);
        frame(&mut lab, vec![moved(end)]);
        frame(&mut lab, vec![click(end, false)]);
        assert_eq!((lab.step, lab.groove.0[0][1].offset), (1, -SHIFT));
        assert_eq!(lab.groove.0[0][0], original.0[0][0]);
        lab.undo();
        assert_eq!(lab.groove, original);
    }
}
