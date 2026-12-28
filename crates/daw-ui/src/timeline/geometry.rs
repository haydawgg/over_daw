use super::*;

pub(super) fn visible_beats(
    origin: f32,
    viewport: egui::Rect,
    grid: Grid<'_>,
) -> impl Iterator<Item = (f32, u64, bool)> {
    let meter = grid.meter;
    let px = grid.px_per_tick;
    let first = ((viewport.left() - origin) / px) as u64;
    let last = (((viewport.right() - origin) / px).ceil() as u64).min(grid.canvas_ticks);
    let mut tick = meter.floor(first, GridDivision::Bar);
    std::iter::from_fn(move || {
        if tick > last {
            return None;
        }
        let current = tick;
        let bar = meter.bar_index(tick);
        let is_bar = meter.bar_tick(bar) == tick;
        let sig = meter.at(tick);
        tick = if sig.ticks_per_beat() as f32 * px >= 10.0 {
            meter.next(tick, GridDivision::Beat)
        } else {
            let step = (10.0 / px).ceil() as u64;
            meter.bar_tick((bar + 1).max(meter.bar_index(tick.saturating_add(step))))
        };
        if tick <= current {
            return None;
        }
        Some((origin + current as f32 * px, bar, is_bar))
    })
}

pub(super) fn clip_rect(
    lane_rect: egui::Rect,
    start_tick: u64,
    length_ticks: u64,
    px_per_tick: f32,
) -> egui::Rect {
    let x0 = lane_rect.left() + (start_tick as f32) * px_per_tick;
    let w = ((length_ticks as f32) * px_per_tick).max(10.0);
    egui::Rect::from_min_max(
        egui::pos2(x0, lane_rect.top() + 3.0),
        egui::pos2(x0 + w, lane_rect.bottom() - 3.0),
    )
}

pub(super) fn find_any_clip_hit(
    track: &daw_core::Track,
    lane_rect: egui::Rect,
    px_per_tick: f32,
    pos: egui::Pos2,
) -> Option<(SelectedClip, u64, Option<bool>)> {
    // Match visual z-order: Audio clips draw above MIDI clips.
    for ac in track.audio_clips.iter().rev() {
        let cr = clip_rect(lane_rect, ac.start_tick, ac.length_ticks, px_per_tick);
        if cr.contains(pos) {
            let is_resize = clip_trim_edge(cr, pos);
            return Some((SelectedClip::Audio(ac.id), ac.start_tick, is_resize));
        }
    }
    for clip in track.clips.iter().rev() {
        let cr = clip_rect(lane_rect, clip.start_tick, clip.length_ticks, px_per_tick);
        if cr.contains(pos) {
            let is_resize = clip_trim_edge(cr, pos);
            return Some((SelectedClip::Midi(clip.id), clip.start_tick, is_resize));
        }
    }
    None
}

/// Centers of an audio clip's fade-in and fade-out handles, just under the name strip:
/// `[(false, fade-in), (true, fade-out)]`.
pub(super) fn fade_handle_centers(
    cr: egui::Rect,
    ac: &daw_core::AudioClip,
    px_per_tick: f32,
) -> [(bool, egui::Pos2); 2] {
    let y = (cr.top() + CLIP_HEADER_HEIGHT + 5.0).min(cr.bottom() - 4.0);
    let inner = (cr.left() + 6.0)..=(cr.right() - 6.0).max(cr.left() + 6.0);
    let vis_in = ac.fade_in_ticks.saturating_sub(ac.fade_in_offset_ticks);
    let vis_out = ac.fade_out_ticks.saturating_sub(ac.fade_out_offset_ticks);
    [
        (
            false,
            egui::pos2(
                (cr.left() + vis_in as f32 * px_per_tick).clamp(*inner.start(), *inner.end()),
                y,
            ),
        ),
        (
            true,
            egui::pos2(
                (cr.right() - vis_out as f32 * px_per_tick).clamp(*inner.start(), *inner.end()),
                y,
            ),
        ),
    ]
}

/// The fade handle under `pos`: `(audio clip id, is the fade-out handle)`.
pub(super) fn fade_handle_hit(
    track: &daw_core::Track,
    lane_rect: egui::Rect,
    px_per_tick: f32,
    pos: egui::Pos2,
) -> Option<(u64, bool)> {
    track.audio_clips.iter().rev().find_map(|ac| {
        let cr = clip_rect(lane_rect, ac.start_tick, ac.length_ticks, px_per_tick);
        if cr.width() < 24.0 {
            return None;
        }
        fade_handle_centers(cr, ac, px_per_tick)
            .into_iter()
            .find(|(_, center)| center.distance(pos) <= 7.0)
            .map(|(fade_out, _)| (ac.id, fade_out))
    })
}

fn clip_trim_edge(clip: egui::Rect, pos: egui::Pos2) -> Option<bool> {
    let width = (clip.width() * 0.22).clamp(2.0, 8.0);
    if pos.x < clip.left() + width {
        Some(true)
    } else if pos.x >= clip.right() - width {
        Some(false)
    } else {
        None
    }
}

/// Rect of a clip header's take pill (`Take N/M ▾`), if the clip fits one.
pub(super) fn take_pill_rect(cr: egui::Rect) -> egui::Rect {
    egui::Rect::from_min_max(
        egui::pos2(cr.right() - 68.0, cr.top() + 1.0),
        egui::pos2(
            cr.right() - 2.0,
            (cr.top() + CLIP_HEADER_HEIGHT - 1.0).min(cr.bottom()),
        ),
    )
}

pub(super) fn pointer_tick(pos: egui::Pos2, lane: egui::Rect, pixels_per_tick: f32) -> u64 {
    ((pos.x - lane.left()).max(0.0) / pixels_per_tick).round() as u64
}

#[test]
fn signature_map_ruler_keeps_tick_spacing_and_changes_beat_spacing() {
    let meter = daw_core::SignatureMap::new(
        Default::default(),
        &[daw_core::SignaturePoint {
            tick: 3840,
            signature: daw_core::TimeSignature {
                numerator: 3,
                denominator: 8,
            },
        }],
    );
    let grid = Grid {
        meter: &meter,
        canvas_ticks: 5280,
        ticks_per_beat: 960,
        px_per_tick: 0.05,
        playhead_tick: 0,
        release: false,
    };
    let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 22.0));
    let lines: Vec<_> = visible_beats(0.0, viewport, grid).collect();
    assert_eq!(
        &lines[4..],
        &[
            (192.0, 1, true),
            (216.0, 1, false),
            (240.0, 1, false),
            (264.0, 2, true)
        ]
    );
}
