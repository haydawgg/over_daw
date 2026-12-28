//! Tile the selection as a phrase, not as independently looped clips. The stride
//! includes gaps and pickups. Preview and commit use the same integer geometry.
use super::*;

/// Limit the cost of a single gesture, including accidental drags at song zoom.
/// Reject the whole request instead of silently placing a prefix of it.
use crate::clipboard::MAX_REPEATS;
pub(super) const RECORDING: &str = "Finish recording to repeat clips";
const MORE_DISTANCE: &str = "Drag farther right to repeat";
const MAX_NEW_CLIPS: u64 = 1024;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Extent {
    Drag(u64),
    LoopEnd,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Plan {
    count: u64,
    stride: u64,
    from: u64,
    until: u64,
}

impl Plan {
    /// The caller expands linked microphones before asking for a plan.
    pub(super) fn new(
        project: &Project,
        group: &[ClipRef],
        extent: Extent,
    ) -> Result<Self, &'static str> {
        let (first, from) =
            clipboard::group_span(project, group).ok_or("Select clips to repeat")?;
        let stride = from
            .checked_sub(first)
            .filter(|&s| s > 0)
            .ok_or("Select a longer phrase")?;
        let count = match extent {
            Extent::Drag(distance) => {
                // Snap to the nearest whole phrase, independent of grid and grab point.
                let n = distance.saturating_add(stride / 2) / stride;
                if n == 0 {
                    return Err(MORE_DISTANCE);
                }
                n
            }
            Extent::LoopEnd => {
                let region = &project.transport.loop_region;
                if !region.enabled || !region.is_valid() {
                    return Err("Enable a loop to repeat into");
                }
                if first < region.start_tick || from > region.end_tick {
                    return Err("Select a phrase inside the loop");
                }
                let n = (region.end_tick - from) / stride;
                if n == 0 {
                    return Err("Extend the loop to fit another whole phrase");
                }
                n
            }
        };
        if count > MAX_REPEATS || count.saturating_mul(group.len() as u64) > MAX_NEW_CLIPS {
            return Err("Limit: 64 repeats or 1,024 new clips per edit");
        }
        let until = stride
            .checked_mul(count)
            .and_then(|len| from.checked_add(len))
            .ok_or("Repeats would extend past the timeline")?;
        // Reserve the rests as well as the notes. Never change the groove by
        // layering a copy over existing material, including on a hidden mic.
        let mut checked = HashSet::new();
        for &(track, clip) in group {
            if clip.bounds(project, track).is_none() {
                return Err("Select the phrase again");
            }
            if !checked.insert(track) {
                continue;
            }
            let row = project
                .track(track)
                .filter(|r| r.accepts_clips())
                .ok_or("Unfreeze every track in the phrase")?;
            let occupied = |start: u64, end: u64| start < until && end > from;
            if row
                .clips
                .iter()
                .any(|c| occupied(c.start_tick, c.start_tick.saturating_add(c.length_ticks)))
                || row
                    .audio_clips
                    .iter()
                    .any(|c| occupied(c.start_tick, c.end_tick()))
            {
                return Err("Destination occupied · clear space first");
            }
        }
        // Fixed-time audio can occupy a different number of beats at its
        // destination. Check every copy, not just its start tempo or the last
        // repeat. Keep hovering read-only; no project, clip or take clones.
        if !project.tempo_points.is_empty() {
            let mut tempo = None;
            for &(track, clip) in group {
                if let SelectedClip::Audio(id) = clip
                    && let Some(audio) = project.audio_clip(track, id)
                    && !audio.follow_tempo
                {
                    let map = tempo.get_or_insert_with(|| project.tempo_map());
                    if (1..=count).any(|i| {
                        audio.moved_length_ticks(map, audio.start_tick + stride * i)
                            != audio.length_ticks
                    }) {
                        return Err(clipboard::REPEAT_TEMPO_MISMATCH);
                    }
                }
            }
        }
        Ok(Self {
            count,
            stride,
            from,
            until,
        })
    }

    /// Preview the command before the musician commits to filling a long
    /// arrangement. Linked rows count even when the selection is collapsed.
    pub(super) fn loop_selection(
        project: &Project,
        group: &[ClipRef],
    ) -> Result<u64, &'static str> {
        let mut expanded = group.to_vec();
        if !link_selection(project, &mut expanded) {
            return Err(LINK_WARNING);
        }
        Self::new(project, &expanded, Extent::LoopEnd).map(|plan| plan.count)
    }

    /// When the final copy extends beyond the right edge, reveal only the
    /// missing part. Jumping all the way to its start can overshoot the song
    /// and make the next layout visibly snap back to the clamped offset.
    pub(super) fn reveal_tick(self, (start, end): (u64, u64), primary: u64) -> u64 {
        if primary < start || end <= start {
            return primary;
        }
        self.until.saturating_sub(end - start).clamp(start, primary)
    }

    pub(super) fn label(self, meter: &daw_core::SignatureMap) -> String {
        let first = meter.bar_index(self.from);
        let end = meter.bar_index(self.until);
        let range = if meter.bar_tick(first) == self.from && meter.bar_tick(end) == self.until {
            if first + 1 == end {
                format!("bar {end}")
            } else {
                format!("bars {}–{end}", first + 1)
            }
        } else {
            format!(
                "{} to {}",
                meter.position(self.from),
                meter.position(self.until)
            )
        };
        format!(
            "{} · {range}",
            clipboard::count_label(self.count as usize, "repeat")
        )
    }

    pub(super) fn commit(
        self,
        project: &mut Project,
        group: &[ClipRef],
        follow: bool,
    ) -> Result<Vec<ClipRef>, &'static str> {
        // Do not touch project, clipboard or history until even the last copy
        // has passed the same checks as direct copy (including lane conflicts).
        let mut trial = project.clone();
        let copies = clipboard::repeat_clips(
            &mut trial,
            group,
            self.from,
            self.stride,
            self.count,
            follow,
        )?;
        trial
            .validate_loop_budgets()
            .map_err(|_| "Repeat fewer clips to fit the playback budget")?;
        *project = trial;
        Ok(copies)
    }
}

pub(super) fn preview(
    ui: &egui::Ui,
    project: &Project,
    group: &[ClipRef],
    plan: Result<Plan, &'static str>,
    grid: Grid<'_>,
    lanes: &[(u64, egui::Rect, egui::Rect)],
    pos: egui::Pos2,
) {
    let (label, accent) = match plan {
        Ok(plan) => {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Copy);
            for &(track, clip) in group {
                let Some((start, len)) = clip.bounds(project, track) else {
                    continue;
                };
                let Some(&(_, lane, visible)) = lanes.iter().find(|(id, _, _)| *id == track) else {
                    continue;
                };
                let Some(row) = project.track(track) else {
                    continue;
                };
                let (name, color) = match clip {
                    SelectedClip::Midi(id) => {
                        project.clip(track, id).map(|c| (c.name.as_str(), c.color))
                    }
                    SelectedClip::Audio(id) => project
                        .audio_clip(track, id)
                        .map(|c| (c.name.as_str(), c.color)),
                }
                .unwrap_or_default();
                let accent = crate::clip_accent_color(row, color);
                let painter = ui.painter_at(visible);
                for i in 1..=plan.count {
                    let rect = clip_rect(lane, start + plan.stride * i, len, grid.px_per_tick);
                    if !visible.intersects(rect) {
                        continue;
                    }
                    painter.rect_filled(rect, 4., theme::alpha(accent, 46));
                    painter.rect_stroke(rect, 4., (1., accent), egui::StrokeKind::Inside);
                    if rect.width() > 28. {
                        let inner = rect.shrink2(egui::vec2(6., 3.));
                        let label = if rect.width() > 80. {
                            format!("+{i}  {name}")
                        } else {
                            format!("+{i}")
                        };
                        painter.with_clip_rect(inner.intersect(visible)).text(
                            inner.left_bottom(),
                            egui::Align2::LEFT_BOTTOM,
                            label,
                            egui::FontId::proportional(12.0),
                            theme::palette::TEXT,
                        );
                    }
                }
            }
            (plan.label(grid.meter), role::ACCENT)
        }
        Err(MORE_DISTANCE) => {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            (MORE_DISTANCE.to_owned(), role::ACCENT)
        }
        Err(reason) => {
            ui.ctx().set_cursor_icon(egui::CursorIcon::NotAllowed);
            (reason.to_owned(), role::DANGER)
        }
    };
    // Keep the count over the section strip, never underneath the pointer or
    // the leading edge of a ghost. The lane's own painter would clip this.
    let painter = ui.ctx().layer_painter(egui::LayerId::new(
        egui::Order::Tooltip,
        ui.scope_id().with("repeat-range"),
    ));
    let text = painter.layout_no_wrap(
        label,
        egui::FontId::proportional(12.0),
        theme::palette::TEXT,
    );
    let size = text.size() + egui::vec2(18., 10.);
    let screen = ui.ctx().content_rect().shrink(6.);
    let at = egui::pos2(
        pos.x - size.x / 2.,
        ui.clip_rect().top().min(pos.y) - size.y - 8.,
    );
    let badge = egui::Rect::from_min_size(at.min(screen.max - size).max(screen.min), size);
    painter.rect_filled(badge, 6., theme::palette::BG0);
    painter.rect_stroke(badge, 6., (1., accent), egui::StrokeKind::Inside);
    painter.galley(badge.min + egui::vec2(9., 5.), text, theme::palette::TEXT);
}
