use super::*;

use std::ops::Range;

#[cfg(test)]
mod tests;

/// Leave room for short notes (which get a two-point minimum width), stroke
/// caps and antialiasing. The painter still clips the exact original geometry.
const LOOP_PAINT_PAD: f32 = 6.0;

#[derive(Clone, Copy)]
enum LoopPaint {
    Segment,
    Divider,
}

fn preview_tick_x(rect: egui::Rect, length: u64, tick: u64) -> f32 {
    rect.left() + rect.width() * (tick as f32 / length.max(1) as f32)
}

/// Return indexes of the loop parts that can paint into this viewport. Find
/// both ends in pixel space using the same rounded mapping as the painter, so
/// large scroll offsets, tiny clips, and partial final repetitions keep their
/// old geometry. No scan of an off-screen prefix or temporary expanded notes.
fn visible_loop_parts(
    rect: egui::Rect,
    viewport: egui::Rect,
    length: u64,
    cycle: u64,
    part: LoopPaint,
) -> Range<u64> {
    if length == 0
        || cycle == 0
        || !viewport.is_positive()
        || rect.bottom() < viewport.top() - LOOP_PAINT_PAD
        || rect.top() > viewport.bottom() + LOOP_PAINT_PAD
    {
        return 0..0;
    }
    let (start, cap, span) = match part {
        LoopPaint::Segment => (0, daw_core::MAX_LOOP_ITERATIONS_PER_CLIP, 1),
        LoopPaint::Divider => (1, daw_core::MAX_LOOP_ITERATIONS_PER_CLIP + 1, 0),
    };
    let end = length.div_ceil(cycle).min(cap);
    if start >= end {
        return 0..0;
    }
    if viewport.left() <= rect.left() && viewport.right() >= rect.right() {
        return start..end;
    }

    let x_at = |tick| preview_tick_x(rect, length, tick);
    let first = first_loop_index(start, end, |index| {
        x_at((index + span).saturating_mul(cycle).min(length)) < viewport.left() - LOOP_PAINT_PAD
    });
    let last = first_loop_index(first, end, |index| {
        x_at(index * cycle) <= viewport.right() + LOOP_PAINT_PAD
    });
    first..last
}

fn first_loop_index(mut lo: u64, mut hi: u64, before: impl Fn(u64) -> bool) -> u64 {
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if before(mid) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

/// Paint the real clip pattern using its original order and pitch range, but
/// only expand repetitions whose stroke can touch the visible lane.
pub(super) fn draw_midi_preview(
    painter: &egui::Painter,
    rect: egui::Rect,
    clip: &daw_core::Clip,
    color: egui::Color32,
) {
    if rect.height() <= 4.0 || clip.notes.is_empty() {
        return;
    }
    let pp = painter.with_clip_rect(rect);
    if !pp.clip_rect().is_positive() {
        return;
    }
    let (min_pitch, max_pitch) = clip.notes.iter().fold((127_u8, 0_u8), |(lo, hi), note| {
        (lo.min(note.pitch), hi.max(note.pitch))
    });
    let range = max_pitch.saturating_sub(min_pitch);
    let span = f32::from(range.max(7));
    let stroke = egui::Stroke::new(2.0, color);
    let draw = |start, end, pitch| {
        let x0 = preview_tick_x(rect, clip.length_ticks, start);
        let x1 = preview_tick_x(rect, clip.length_ticks, end).max(x0 + 2.0);
        let norm_y = 0.5 + (0.5 * f32::from(range) - f32::from(pitch - min_pitch)) / span;
        let y = rect.top() + 1.0 + norm_y * (rect.height() - 2.0);
        pp.line_segment([egui::pos2(x0, y), egui::pos2(x1, y)], stroke);
    };
    if clip.looped {
        let cycle = clip.loop_cycle_ticks();
        let visible = visible_loop_parts(
            rect,
            pp.clip_rect(),
            clip.length_ticks,
            cycle,
            LoopPaint::Segment,
        );
        for note in clip.notes.iter().filter(|note| note.start_tick < cycle) {
            for index in visible.clone() {
                let base = index * cycle;
                let start = base.saturating_add(note.start_tick);
                let end = start
                    .saturating_add(note.duration_ticks)
                    .min(base.saturating_add(cycle))
                    .min(clip.length_ticks);
                if end > start {
                    draw(start, end, note.pitch);
                }
            }
        }
    } else {
        for note in clip
            .notes
            .iter()
            .filter(|note| note.start_tick < clip.length_ticks)
        {
            draw(
                note.start_tick,
                note.start_tick
                    .saturating_add(note.duration_ticks)
                    .min(clip.length_ticks),
                note.pitch,
            );
        }
    }
}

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
        for index in visible_loop_parts(rect, painter.clip_rect(), len, cycle, LoopPaint::Segment) {
            let seg_start = index * cycle;
            let seg_end = seg_start.saturating_add(cycle).min(len);
            let x0 = preview_tick_x(rect, len, seg_start);
            let x1 = preview_tick_x(rect, len, seg_end);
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
    // Clip gain tops out at 2; the editor also magnifies quiet takes.
    let gain_scale = gain.clamp(0.0, 48.0);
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
        // Keep low-level detail visible. Brighten loud transients with the same
        // gain used for geometry, without another pass over the source audio.
        let peak = (hi.abs().max(lo.abs()) * gain_scale).clamp(0., 1.);
        let ink = lerp_color(color, theme::palette::HIGHLIGHT, 0.38 * peak);
        mesh.add_colored_rect(
            egui::Rect::from_min_max(
                egui::pos2(x0, y_top),
                egui::pos2(x1, y_bot.max(y_top + 1.0)),
            ),
            ink,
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
    let stroke = egui::Stroke::new(1.0, theme::alpha(theme::palette::HIGHLIGHT, 80));
    for index in visible_loop_parts(
        cr,
        painter.clip_rect(),
        length_ticks,
        cycle_ticks,
        LoopPaint::Divider,
    ) {
        let x = preview_tick_x(cr, length_ticks, index * cycle_ticks);
        let mut y = cr.top() + 2.0;
        while y < cr.bottom() - 2.0 {
            let seg_end = (y + 4.0).min(cr.bottom() - 2.0);
            painter.line_segment([egui::pos2(x, y), egui::pos2(x, seg_end)], stroke);
            y += 7.0;
        }
    }
}

/// A clip too short for both a name strip and a preview below it.
pub(super) fn short_clip(cr: egui::Rect) -> bool {
    cr.height() < CLIP_HEADER_HEIGHT * 2.0
}

/// Where a clip's notes or waveform go: under the name strip, or the whole
/// clip when it is short and the name sits on top.
pub(super) fn clip_preview_rect(cr: egui::Rect) -> egui::Rect {
    let top = if short_clip(cr) {
        0.0
    } else {
        CLIP_HEADER_HEIGHT
    };
    egui::Rect::from_min_max(
        egui::pos2(cr.left() + 2.0, cr.top() + top + 2.0),
        egui::pos2(cr.right() - 2.0, cr.bottom() - 3.0),
    )
}

/// What a screen reader calls a clip.
pub(super) fn linked_name(name: &str, copies: usize) -> std::borrow::Cow<'_, str> {
    if copies == 0 {
        name.into()
    } else {
        format!("{name}, linked phrase, {copies} copies").into()
    }
}

/// Marks a clip whose notes follow its linked copies, at the start of its
/// header. `lit` when the selected clip plays the same phrase. Returns the
/// room left for the name.
pub(super) fn paint_link_mark(
    painter: &egui::Painter,
    header: egui::Rect,
    lit: bool,
) -> egui::Rect {
    const WIDTH: f32 = 17.0;
    if header.width() < WIDTH + 3.0 {
        return header;
    }
    let badge = egui::Rect::from_min_size(
        header.min + egui::vec2(4.0, 1.5),
        egui::vec2(WIDTH, (header.height() - 3.0).max(4.0)),
    );
    let (fill, ink) = if lit {
        (theme::palette::HIGHLIGHT, theme::palette::TEXT_ON_LIGHT)
    } else {
        (
            theme::alpha(theme::palette::SHADOW, 110),
            theme::palette::HIGHLIGHT,
        )
    };
    painter.rect_filled(badge, 3.0, fill);
    theme::paint_icon(painter, theme::Icon::Link, badge.center(), 11.0, ink);
    header.with_min_x(badge.right() - 1.0)
}

/// A clip's name in its header. `backing` keeps it readable over a preview.
pub(super) fn paint_clip_title(
    painter: &egui::Painter,
    header: egui::Rect,
    title: String,
    backing: Option<egui::Color32>,
) {
    let painter = painter.with_clip_rect(header.intersect(painter.clip_rect()));
    let at = header.min + egui::vec2(6.0, 1.0);
    let room = header.width() - 12.0;
    // On top of a preview the name leaves a third of it in view.
    let room = if backing.is_some() {
        room.min((header.width() * 0.65).max(48.0))
    } else {
        room
    };
    if room < 10.0 {
        return;
    }
    let mut job = egui::text::LayoutJob::simple_singleline(
        title,
        egui::FontId::proportional(12.0),
        theme::palette::HIGHLIGHT,
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(room);
    let galley = painter.layout_job(job);
    if let Some(fill) = backing {
        painter.rect_filled(
            egui::Rect::from_min_size(at, galley.size()).expand2(egui::vec2(3.0, 0.0)),
            2.0,
            theme::alpha(fill, 200),
        );
    }
    painter.galley(at, galley, theme::palette::HIGHLIGHT);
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
    for (fade_out, ticks, offset) in [
        (false, ac.fade_in_ticks, ac.fade_in_offset_ticks),
        (true, ac.fade_out_ticks, ac.fade_out_offset_ticks),
    ] {
        let visible = ticks.saturating_sub(offset);
        if visible == 0 || ticks == 0 {
            continue;
        }
        let width = (visible as f32 * px_per_tick).min(cr.width());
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
        let shown_ticks = (width / px_per_tick.max(f32::EPSILON)).min(visible as f32);
        let t_start = offset as f32 / ticks as f32;
        let t_span = shown_ticks / ticks as f32;
        let y_at =
            |u: f32| cr.bottom() - height * curve.eval((t_start + t_span * u).clamp(0.0, 1.0));
        let steps = (width / 3.0).ceil().max(1.0) as usize;
        for i in 0..steps {
            let u0 = i as f32 / steps as f32;
            let u1 = (i + 1) as f32 / steps as f32;
            let (x0, x1) = (edge + dir * width * u0, edge + dir * width * u1);
            painter.rect_filled(
                egui::Rect::from_x_y_ranges(x0.min(x1)..=x0.max(x1), top..=y_at((u0 + u1) / 2.0)),
                0.0,
                theme::alpha(theme::palette::SHADOW, 90),
            );
        }
        let curve: Vec<egui::Pos2> = (0..=24)
            .map(|i| {
                let u = i as f32 / 24.0;
                egui::pos2(edge + dir * width * u, y_at(u))
            })
            .collect();
        painter.add(egui::Shape::line(
            curve,
            egui::Stroke::new(1.5, theme::alpha(theme::palette::HIGHLIGHT, 210)),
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
    painter.rect_filled(rect, 3.0, theme::alpha(theme::palette::SHADOW, 110));
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        format!("Take {}/{} ▾", active_take + 1, take_count),
        egui::FontId::proportional(10.5),
        theme::palette::HIGHLIGHT,
    );
    rect
}

pub(super) fn paint_clip_trim_handle(painter: &egui::Painter, clip: egui::Rect) {
    let inset = (clip.width() * 0.11).clamp(1.0, 4.0);
    for x in [clip.left() + inset, clip.right() - inset] {
        let grip =
            egui::Rect::from_center_size(egui::pos2(x, clip.bottom() - 9.0), egui::vec2(2.0, 9.0));
        painter.rect_filled(grip, 1.0, theme::alpha(theme::palette::HIGHLIGHT, 190));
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
        egui::Stroke::new(1.0, theme::role::accent()),
    );
    let painter = ui.painter_at(rect.intersect(ui.clip_rect()));
    painter.rect_filled(rect, 4.0, theme::alpha(theme::role::PLACEMENT, 95));
    painter.rect_stroke(
        rect,
        4.0,
        egui::Stroke::new(1.0, theme::role::accent_hover()),
        egui::StrokeKind::Inside,
    );
    ui.painter().text(
        rect.min + egui::vec2(5.0, 4.0),
        egui::Align2::LEFT_TOP,
        label,
        egui::FontId::proportional(12.0),
        theme::palette::HIGHLIGHT,
    );
    // Floating drag badge pill, bottom-right of the placement rect.
    if !label.is_empty() && rect.is_positive() {
        let painter = ui.painter_at(rect.intersect(ui.clip_rect()));
        let galley = painter.layout_no_wrap(
            label.to_owned(),
            egui::FontId::proportional(12.0),
            theme::palette::HIGHLIGHT,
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
            painter.rect_filled(badge, 9.0, theme::alpha(theme::palette::SCRIM, 200));
            painter.rect_stroke(
                badge,
                9.0,
                egui::Stroke::new(1.0, theme::role::accent_hover().gamma_multiply(0.7)),
                egui::StrokeKind::Inside,
            );
            painter.galley(
                badge.center() - galley.size() * 0.5,
                galley,
                theme::palette::HIGHLIGHT,
            );
        }
    }
}
