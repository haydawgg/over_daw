//! Shared motion: springs for things that follow a moving target, eased one-shot
//! timelines for brief accents, and the one Reduce Motion check they all obey.
//!
//! Springs keep their velocity when the target changes, so a reversed gesture
//! turns around smoothly instead of restarting. With Reduce Motion on, every helper
//! here returns its final state at once.

use eframe::egui::{self, Color32, CornerRadius, Id, Painter, Rect, Stroke, StrokeKind};

/// How a spring moves: `freq` in Hz (higher settles faster), `damping` as a ratio
/// (1 = no overshoot, below 1 overshoots and settles).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Spring {
    pub freq: f32,
    pub damping: f32,
}

impl Spring {
    /// The leading edge of a sliding indicator: quick, with a hint of overshoot.
    pub const LEAD: Self = Self {
        freq: 10.0,
        damping: 0.8,
    };
    /// The trailing edge of a sliding indicator: catches up about 140 ms later.
    pub const TRAIL: Self = Self {
        freq: 6.8,
        damping: 1.0,
    };
    /// A pressed glyph: squeezes in and bounces once on release.
    pub const PRESS: Self = Self {
        freq: 9.0,
        damping: 0.42,
    };
    /// A shape changing into another (Play ↔ Pause): firm, one small overshoot.
    pub const MORPH: Self = Self {
        freq: 6.0,
        damping: 0.62,
    };
}

/// Whether Reduce Motion is on (see `theme::set_reduced_motion`).
pub(crate) fn reduced(ctx: &egui::Context) -> bool {
    ctx.style_of(egui::Theme::Dark).animation_time <= 0.0
}

/// `seconds`, or zero when motion is reduced. For egui's own timed animations.
pub(crate) fn duration(ctx: &egui::Context, seconds: f32) -> f32 {
    if reduced(ctx) { 0.0 } else { seconds }
}

#[derive(Debug, Clone, Copy)]
struct State {
    x: f32,
    v: f32,
    time: f64,
}

const SETTLE_DISTANCE: f32 = 0.002;
const SETTLE_SPEED: f32 = 0.02;
/// Longest step taken in one frame, so a frame after a long idle pause starts the
/// motion instead of finishing it.
const MAX_DT: f32 = 1.0 / 30.0;
const SUBSTEP: f32 = 1.0 / 240.0;

/// The spring's current position, if it has been driven before.
pub(crate) fn current(ctx: &egui::Context, id: Id) -> Option<f32> {
    ctx.data(|d| d.get_temp::<State>(id)).map(|s| s.x)
}

/// Moves the spring `id` one frame toward `target` and returns its position. The
/// first call starts at rest on `target`.
pub(crate) fn spring(ctx: &egui::Context, id: Id, target: f32, spring: Spring) -> f32 {
    let now = ctx.input(|i| i.time);
    let snap = reduced(ctx);
    let (x, moving) = ctx.data_mut(|d| {
        let state = d.get_temp_mut_or_insert_with(id, || State {
            x: target,
            v: 0.0,
            time: now,
        });
        let dt = ((now - state.time) as f32).clamp(0.0, MAX_DT);
        state.time = now;
        if snap {
            state.x = target;
            state.v = 0.0;
        } else {
            step(state, target, spring, dt);
        }
        (state.x, state.x != target)
    });
    if moving {
        ctx.request_repaint();
    }
    x
}

fn step(state: &mut State, target: f32, spring: Spring, dt: f32) {
    let omega = std::f32::consts::TAU * spring.freq;
    let mut left = dt;
    while left > 0.0 {
        let h = left.min(SUBSTEP);
        let accel = -omega * omega * (state.x - target) - 2.0 * spring.damping * omega * state.v;
        state.v += accel * h;
        state.x += state.v * h;
        left -= h;
    }
    if (state.x - target).abs() < SETTLE_DISTANCE && state.v.abs() < SETTLE_SPEED {
        state.x = target;
        state.v = 0.0;
    }
    if !state.x.is_finite() || !state.v.is_finite() {
        state.x = target;
        state.v = 0.0;
    }
}

/// 0..=1 progress of a one-shot accent that started at `start` and lasts
/// `seconds`. Keeps frames coming until it ends; always 1 when motion is reduced.
pub(crate) fn progress(ctx: &egui::Context, start: f64, seconds: f32) -> f32 {
    if reduced(ctx) {
        return 1.0;
    }
    let t = ((ctx.input(|i| i.time) - start) as f32 / seconds).clamp(0.0, 1.0);
    if t < 1.0 {
        ctx.request_repaint();
    }
    t
}

pub(crate) fn ease_out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

/// Eases out past the end and settles back (a pop).
pub(crate) fn ease_out_back(t: f32) -> f32 {
    const C1: f32 = 1.70158;
    const C3: f32 = C1 + 1.0;
    1.0 + C3 * (t - 1.0).powi(3) + C1 * (t - 1.0).powi(2)
}

/// A ring that leaves `rect` and fades as `t` goes 0 → 1.
pub(crate) fn paint_ripple(
    painter: &Painter,
    rect: Rect,
    radius: f32,
    spread: f32,
    color: Color32,
    t: f32,
) {
    if t >= 1.0 {
        return;
    }
    let e = ease_out_cubic(t);
    let grow = spread * e;
    let alpha = (1.0 - e) * (1.0 - e);
    painter.rect_stroke(
        rect.expand(grow),
        CornerRadius::same((radius + grow).round().clamp(0.0, 255.0) as u8),
        Stroke::new(1.5 + 1.0 * (1.0 - e), color.gamma_multiply(alpha)),
        StrokeKind::Outside,
    );
}

/// Sends a ring out from `rect` each time `active` turns on (Play, Record). The
/// ring may spill past the widget's own clip, up to the panel it sits in.
pub(crate) fn ripple_on_rise(
    ui: &egui::Ui,
    id: Id,
    active: bool,
    rect: Rect,
    radius: f32,
    color: Color32,
) {
    const SECONDS: f32 = 0.5;
    let ctx = ui.ctx();
    let now = ctx.input(|i| i.time);
    let (was, start) = ctx
        .data(|d| d.get_temp::<(bool, Option<f64>)>(id))
        .unwrap_or((active, None));
    let mut start = if active && !was && !reduced(ctx) {
        Some(now)
    } else {
        start
    };
    if let Some(at) = start {
        let t = progress(ctx, at, SECONDS);
        // Lightened so the fading ring reads as light leaving the button, not a shadow.
        let light = crate::theme::lighten(color, 0.45);
        paint_ripple(ui.painter(), rect, radius, 10.0, light, t);
        if t >= 1.0 {
            start = None;
        }
    }
    ctx.data_mut(|d| d.insert_temp(id, (active, start)));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(ctx: &egui::Context, time: f64, f: impl FnMut(&egui::Context)) {
        let mut f = f;
        let input = egui::RawInput {
            time: Some(time),
            ..Default::default()
        };
        ctx.run_ui(input, |ui| f(ui.ctx())).textures_delta.clear();
    }

    #[test]
    fn spring_starts_on_target_then_settles_on_the_new_one() {
        let ctx = egui::Context::default();
        let id = Id::unique("spring_test");
        let mut x = f32::NAN;
        run(&ctx, 0.0, |ctx| x = spring(ctx, id, 10.0, Spring::TRAIL));
        assert_eq!(x, 10.0);
        let mut t = 0.0;
        let mut seen_between = false;
        for _ in 0..120 {
            t += 1.0 / 60.0;
            run(&ctx, t, |ctx| x = spring(ctx, id, 50.0, Spring::TRAIL));
            seen_between |= x > 10.5 && x < 49.5;
        }
        assert!(seen_between, "the spring moved through the space between");
        assert_eq!(x, 50.0, "settles exactly on the target");
    }

    #[test]
    fn spring_keeps_velocity_when_reversed() {
        let ctx = egui::Context::default();
        let id = Id::unique("spring_reverse");
        let mut x = 0.0;
        run(&ctx, 0.0, |ctx| x = spring(ctx, id, 0.0, Spring::LEAD));
        let mut t = 0.0;
        for _ in 0..2 {
            t += 1.0 / 60.0;
            run(&ctx, t, |ctx| x = spring(ctx, id, 100.0, Spring::LEAD));
        }
        // A second spring resting where the first one is now.
        let fresh = Id::unique("spring_reverse_fresh");
        let start = x;
        let mut y = 0.0;
        run(&ctx, t, |ctx| y = spring(ctx, fresh, start, Spring::LEAD));
        t += 1.0 / 60.0;
        run(&ctx, t, |ctx| {
            x = spring(ctx, id, 0.0, Spring::LEAD);
            y = spring(ctx, fresh, 0.0, Spring::LEAD);
        });
        assert!(
            x > y + 1.0,
            "the moving spring turns around more slowly ({x}) than one at rest ({y})"
        );
    }

    #[test]
    fn reduced_motion_snaps_springs_and_accents() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        crate::theme::set_reduced_motion(&ctx, true);
        let id = Id::unique("spring_reduced");
        let mut x = 0.0;
        let mut p = 0.0;
        run(&ctx, 0.0, |ctx| x = spring(ctx, id, 0.0, Spring::LEAD));
        run(&ctx, 1.0 / 60.0, |ctx| {
            x = spring(ctx, id, 80.0, Spring::LEAD);
            p = progress(ctx, 1.0 / 60.0, 0.3);
        });
        assert_eq!(x, 80.0);
        assert_eq!(p, 1.0);
    }

    #[test]
    fn long_idle_pause_starts_motion_instead_of_finishing_it() {
        let ctx = egui::Context::default();
        let id = Id::unique("spring_idle");
        let mut x = 0.0;
        run(&ctx, 0.0, |ctx| x = spring(ctx, id, 0.0, Spring::TRAIL));
        // The next frame arrives 10 s later, when the click happens.
        run(&ctx, 10.0, |ctx| x = spring(ctx, id, 100.0, Spring::TRAIL));
        assert!(
            x > 0.0 && x < 60.0,
            "first frame of the move, not the end: {x}"
        );
    }

    #[test]
    fn eases_start_and_end_where_expected() {
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        assert!(ease_out_back(0.0).abs() < 1e-6);
        assert!((ease_out_back(1.0) - 1.0).abs() < 1e-6);
        assert!(ease_out_back(0.6) > 1.0, "overshoots");
    }
}
