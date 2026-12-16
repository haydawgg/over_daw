use super::*;

/// Renders downsampled min/max waveform peak columns inside `rect` without scanning PCM samples.
pub fn draw_waveform_peaks(
    painter: &egui::Painter,
    rect: egui::Rect,
    audio: &daw_core::DecodedAudio,
    start_frac: f64,
    span_frac: f64,
    gain: f32,
    color: egui::Color32,
) {
    draw_waveform(painter, rect, audio, gain, color, |u| {
        start_frac + u * span_frac
    });
}

pub(super) fn draw_arranged_waveform(
    painter: &egui::Painter,
    rect: egui::Rect,
    audio: &daw_core::DecodedAudio,
    clip: &daw_core::AudioClip,
    tempo: &daw_core::TempoMap,
    color: egui::Color32,
) {
    let source_secs = audio.duration_secs().max(1e-6);
    if clip.looped {
        // Repeat the source window once per loop cycle across the clip.
        let cycle = clip.loop_cycle_ticks().max(1);
        let len = clip.length_ticks.max(1);
        let window = clip.source_duration_secs(tempo);
        let mut seg_start = 0_u64;
        let mut painted = 0_u64;
        while seg_start < len && painted < daw_core::MAX_LOOP_ITERATIONS_PER_CLIP {
            let seg_end = (seg_start + cycle).min(len);
            let x0 = rect.left() + rect.width() * (seg_start as f32 / len as f32);
            let x1 = rect.left() + rect.width() * (seg_end as f32 / len as f32);
            let sub = egui::Rect::from_min_max(
                egui::pos2(x0, rect.top()),
                egui::pos2(x1.max(x0 + 1.0), rect.bottom()),
            );
            // Every loop segment replays the same source window from the
            // clip offset (matching engine playback), scaled if the final
            // segment is partial.
            let src_start = clip.offset_secs;
            let src_len = ((seg_end - seg_start) as f64 / cycle as f64) * window;
            draw_waveform_peaks(
                painter,
                sub,
                audio,
                src_start / source_secs,
                src_len / source_secs,
                clip.gain,
                color,
            );
            seg_start = seg_end;
            painted += 1;
        }
        return;
    }
    let start = tempo.tick_to_seconds(clip.start_tick);
    if clip.follow_tempo {
        // Stretched audio spreads its source window evenly over the clip's beats.
        let duration = clip.source_duration_secs(tempo);
        draw_waveform_peaks(
            painter,
            rect,
            audio,
            clip.offset_secs / source_secs,
            duration / source_secs,
            clip.gain,
            color,
        );
    } else if tempo.is_constant() {
        let duration = tempo.tick_to_seconds(clip.end_tick()) - start;
        draw_waveform_peaks(
            painter,
            rect,
            audio,
            clip.offset_secs / source_secs,
            duration / source_secs,
            clip.gain,
            color,
        );
    } else {
        draw_waveform(painter, rect, audio, clip.gain, color, |u| {
            let tick = clip.start_tick as f64 + u * clip.length_ticks as f64;
            (tempo.tick_to_seconds_f64(tick) - start + clip.offset_secs) / source_secs
        });
    }
}

/// Draws a min/max waveform as one mesh of 1-point columns, only over the part of
/// `rect` the painter can show. Columns sit on a grid anchored to `rect`'s left
/// edge, so scrolling never reshuffles them, and the peak level is picked so each
/// column reads at least one bin: long clips keep detail when zoomed in and stay
/// cheap when zoomed out.
pub(crate) fn draw_waveform(
    painter: &egui::Painter,
    rect: egui::Rect,
    audio: &daw_core::DecodedAudio,
    gain: f32,
    color: egui::Color32,
    source_fraction: impl Fn(f64) -> f64,
) {
    const COL_W: f32 = 1.0;
    if audio.peaks.is_empty() || rect.width() < 2.0 || rect.height() < 2.0 {
        return;
    }
    let visible = rect.intersect(painter.clip_rect());
    if !visible.is_positive() {
        return;
    }

    let mid_y = rect.center().y;
    let half_h = (rect.height() * 0.48).max(1.0);
    let gain_scale = gain.clamp(0.0, 2.0);
    let width = f64::from(rect.width());
    let u_at = |x: f32| (f64::from(x - rect.left()) / width).clamp(0.0, 1.0);

    painter.line_segment(
        [
            egui::pos2(visible.left(), mid_y),
            egui::pos2(visible.right(), mid_y),
        ],
        egui::Stroke::new(0.6, color.linear_multiply(0.35)),
    );

    let first = ((visible.left() - rect.left()) / COL_W).floor().max(0.0) as usize;
    let last = ((visible.right() - rect.left()) / COL_W).ceil() as usize;
    let cols = last.saturating_sub(first).max(1);
    let span = (source_fraction(u_at(visible.right())) - source_fraction(u_at(visible.left())))
        .abs()
        .max(1e-9);
    let peaks = audio.peaks_with_at_least((cols as f64 / span).ceil().min(1e12) as usize);
    let n_bins = peaks.len();

    let mut mesh = egui::Mesh::default();
    mesh.reserve_triangles(cols * 2);
    mesh.reserve_vertices(cols * 4);
    for col in first..last {
        let x0 = rect.left() + col as f32 * COL_W;
        let x1 = (x0 + COL_W).min(rect.right());
        if x1 <= x0 {
            break;
        }
        let (mut f0, mut f1) = (source_fraction(u_at(x0)), source_fraction(u_at(x1)));
        if f1 < f0 {
            std::mem::swap(&mut f0, &mut f1);
        }
        if f0 >= 1.0 || f1 < 0.0 {
            continue;
        }
        let b0 = ((f0.max(0.0) * n_bins as f64).floor() as usize).min(n_bins - 1);
        let b1 = ((f1.min(1.0) * n_bins as f64).ceil() as usize)
            .max(b0 + 1)
            .min(n_bins);

        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for &(bin_lo, bin_hi) in &peaks[b0..b1] {
            lo = lo.min(bin_lo);
            hi = hi.max(bin_hi);
        }
        if !lo.is_finite() || !hi.is_finite() {
            continue;
        }
        let y_top =
            (mid_y - (hi * gain_scale).clamp(-1.0, 1.0) * half_h).clamp(rect.top(), rect.bottom());
        let y_bot =
            (mid_y - (lo * gain_scale).clamp(-1.0, 1.0) * half_h).clamp(rect.top(), rect.bottom());
        mesh.add_colored_rect(
            egui::Rect::from_min_max(
                egui::pos2(x0, y_top),
                egui::pos2(x1, y_bot.max(y_top + 1.0)),
            ),
            color,
        );
    }
    if !mesh.is_empty() {
        painter.add(egui::Shape::mesh(mesh));
    }
}

/// Linear blend from `a` (t = 0) to `b` (t = 1).
pub(super) fn lerp_color(a: egui::Color32, b: egui::Color32, t: f32) -> egui::Color32 {
    let mix = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    egui::Color32::from_rgb(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()))
}

/// Dashed vertical dividers at every loop-cycle boundary inside a looped clip.
pub(super) fn paint_loop_dividers(
    painter: &egui::Painter,
    cr: egui::Rect,
    length_ticks: u64,
    cycle_ticks: u64,
) {
    if cycle_ticks == 0 || length_ticks <= cycle_ticks {
        return;
    }
    let stroke = egui::Stroke::new(1.0, egui::Color32::from_white_alpha(80));
    let mut boundary = cycle_ticks;
    // Cap at the playback iteration budget: a crafted/huge length must
    // never turn painting into an unbounded loop.
    let mut painted = 0_u64;
    while boundary < length_ticks && painted < daw_core::MAX_LOOP_ITERATIONS_PER_CLIP {
        let x = cr.left() + cr.width() * (boundary as f32 / length_ticks as f32);
        let mut y = cr.top() + 2.0;
        while y < cr.bottom() - 2.0 {
            let seg_end = (y + 4.0).min(cr.bottom() - 2.0);
            painter.line_segment([egui::pos2(x, y), egui::pos2(x, seg_end)], stroke);
            y += 7.0;
        }
        boundary = boundary.saturating_add(cycle_ticks);
        painted += 1;
    }
}

/// Shades the faded part of an audio clip and draws its fade curve over it
/// (the clip's own curve, as the engine renders it).
pub(super) fn paint_fades(
    painter: &egui::Painter,
    cr: egui::Rect,
    ac: &daw_core::AudioClip,
    px_per_tick: f32,
) {
    let top = (cr.top() + CLIP_HEADER_HEIGHT).min(cr.bottom());
    let height = cr.bottom() - top;
    if height < 4.0 {
        return;
    }
    for (fade_out, ticks) in [(false, ac.fade_in_ticks), (true, ac.fade_out_ticks)] {
        let width = (ticks as f32 * px_per_tick).min(cr.width());
        if width < 1.0 {
            continue;
        }
        let edge = if fade_out { cr.right() } else { cr.left() };
        let dir = if fade_out { -1.0 } else { 1.0 };
        let curve = if fade_out {
            ac.fade_out_curve
        } else {
            ac.fade_in_curve
        };
        let y_at = |t: f32| cr.bottom() - height * curve.eval(t);
        let steps = (width / 3.0).ceil().max(1.0) as usize;
        for i in 0..steps {
            let t0 = i as f32 / steps as f32;
            let t1 = (i + 1) as f32 / steps as f32;
            let (x0, x1) = (edge + dir * width * t0, edge + dir * width * t1);
            painter.rect_filled(
                egui::Rect::from_x_y_ranges(x0.min(x1)..=x0.max(x1), top..=y_at((t0 + t1) / 2.0)),
                0.0,
                egui::Color32::from_black_alpha(90),
            );
        }
        let curve: Vec<egui::Pos2> = (0..=24)
            .map(|i| {
                let t = i as f32 / 24.0;
                egui::pos2(edge + dir * width * t, y_at(t))
            })
            .collect();
        painter.add(egui::Shape::line(
            curve,
            egui::Stroke::new(1.5, egui::Color32::from_white_alpha(210)),
        ));
    }
}

/// Paints the take pill and returns its rect (recorded for click handling).
pub(super) fn paint_take_pill(
    painter: &egui::Painter,
    cr: egui::Rect,
    take_count: usize,
    active_take: usize,
) -> egui::Rect {
    let rect = take_pill_rect(cr);
    painter.rect_filled(
        rect,
        3.0,
        egui::Color32::from_rgba_unmultiplied(0, 0, 0, 110),
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        format!("Take {}/{} ▾", active_take + 1, take_count),
        egui::FontId::proportional(10.0),
        egui::Color32::WHITE,
    );
    rect
}

pub(super) fn paint_clip_trim_handle(painter: &egui::Painter, clip: egui::Rect) {
    let inset = (clip.width() * 0.11).clamp(1.0, 4.0);
    for x in [clip.left() + inset, clip.right() - inset] {
        let grip =
            egui::Rect::from_center_size(egui::pos2(x, clip.bottom() - 9.0), egui::vec2(2.0, 9.0));
        painter.rect_filled(grip, 1.0, egui::Color32::from_white_alpha(190));
    }
}

/// Dashed vertical boundary (6 px on, 4 px off) spanning `top..=bottom`.
pub(super) fn paint_dashed_vline(
    painter: &egui::Painter,
    x: f32,
    top: f32,
    bottom: f32,
    color: egui::Color32,
) {
    let mut y = top;
    while y < bottom {
        let end = (y + 6.0).min(bottom);
        painter.line_segment(
            [egui::pos2(x, y), egui::pos2(x, end)],
            egui::Stroke::new(1.5, color),
        );
        y += 10.0;
    }
}

/// Clip length for drag badges: whole bars as "2 Bars", otherwise beats.
pub(crate) fn format_clip_length(
    length_ticks: u64,
    ticks_per_bar: u64,
    ticks_per_beat: u64,
) -> String {
    let tpb = ticks_per_bar.max(1);
    if length_ticks.is_multiple_of(tpb) {
        let bars = length_ticks / tpb;
        return if bars == 1 {
            "1 Bar".to_owned()
        } else {
            format!("{bars} Bars")
        };
    }
    let beats = length_ticks as f64 / ticks_per_beat.max(1) as f64;
    if (beats - beats.round()).abs() < 0.01 {
        let whole = beats.round() as u64;
        if whole == 1 {
            "1 Beat".to_owned()
        } else {
            format!("{whole} Beats")
        }
    } else {
        format!("{beats:.1} Beats")
    }
}

pub(super) fn paint_placement(ui: &egui::Ui, rect: egui::Rect, label: &str) {
    ui.painter().vline(
        rect.left(),
        ui.clip_rect().y_range(),
        egui::Stroke::new(1.0, theme::role::ACCENT),
    );
    let painter = ui.painter_at(rect.intersect(ui.clip_rect()));
    painter.rect_filled(
        rect,
        4.0,
        egui::Color32::from_rgba_unmultiplied(90, 180, 214, 95),
    );
    painter.rect_stroke(
        rect,
        4.0,
        egui::Stroke::new(1.0, theme::role::ACCENT_HOVER),
        egui::StrokeKind::Inside,
    );
    ui.painter().text(
        rect.min + egui::vec2(5.0, 4.0),
        egui::Align2::LEFT_TOP,
        label,
        egui::FontId::proportional(11.0),
        egui::Color32::WHITE,
    );
    // Floating drag badge pill, bottom-right of the placement rect.
    if !label.is_empty() && rect.is_positive() {
        let painter = ui.painter_at(rect.intersect(ui.clip_rect()));
        let galley = painter.layout_no_wrap(
            label.to_owned(),
            egui::FontId::proportional(11.0),
            egui::Color32::WHITE,
        );
        let badge_size = egui::vec2(galley.size().x + 16.0, 18.0);
        let badge = egui::Rect::from_min_size(
            egui::pos2(
                (rect.right() - badge_size.x - 4.0).max(rect.left() + 2.0),
                (rect.bottom() - badge_size.y - 4.0).max(rect.top() + 2.0),
            ),
            badge_size,
        )
        .intersect(rect);
        if badge.is_positive() {
            painter.rect_filled(
                badge,
                9.0,
                egui::Color32::from_rgba_unmultiplied(10, 14, 20, 200),
            );
            painter.rect_stroke(
                badge,
                9.0,
                egui::Stroke::new(1.0, theme::role::ACCENT_HOVER.gamma_multiply(0.7)),
                egui::StrokeKind::Inside,
            );
            painter.galley(
                badge.center() - galley.size() * 0.5,
                galley,
                egui::Color32::WHITE,
            );
        }
    }
}
