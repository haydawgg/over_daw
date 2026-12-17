//! Direct editing of the red Auto Punch locators, independently of the gold
//! playback loop. Gestures only preview until pointer release.
use super::*;
use crate::punch::{self, Edge};
use daw_core::{PunchRegion, SignatureMap};

impl TimelineView {
    pub(crate) fn cancel_punch_drag(&mut self) -> bool {
        if matches!(
            self.drag,
            TimelineDrag::PunchNew { .. } | TimelineDrag::PunchEdge(_)
        ) {
            self.drag = TimelineDrag::None;
            self.pending_scroll_tick = None;
            true
        } else {
            false
        }
    }
}

pub(super) fn preview(
    drag: TimelineDrag,
    mut region: PunchRegion,
    tick: u64,
) -> Option<Result<PunchRegion, &'static str>> {
    let result = match drag {
        TimelineDrag::PunchNew { anchor } if anchor != tick => {
            Ok(punch::both(anchor.min(tick), anchor.max(tick)))
        }
        TimelineDrag::PunchNew { .. } => Err("Drag to the next grid line to set a punch range"),
        TimelineDrag::PunchEdge(Edge::In) if tick < region.end_tick => {
            region.start_tick = tick;
            Ok(region)
        }
        TimelineDrag::PunchEdge(Edge::Out) if tick > region.start_tick => {
            region.end_tick = tick;
            Ok(region)
        }
        TimelineDrag::PunchEdge(Edge::In) => Err("Punch In must be before Punch Out"),
        TimelineDrag::PunchEdge(Edge::Out) => Err("Punch Out must be after Punch In"),
        _ => return None,
    };
    Some(result)
}

pub(super) fn commit(
    project: &mut Project,
    out: &mut TimelineOutput,
    next: PunchRegion,
    meter: &SignatureMap,
) {
    if project.transport.punch_region != next {
        project.transport.punch_region = next;
        out.discrete_edited = true;
        out.status = Some(punch::label(next, meter));
    }
}

pub(super) struct Layout {
    pub rect: egui::Rect,
    pub origin: f32,
    pub px_per_tick: f32,
}

impl Layout {
    fn x(&self, tick: u64) -> f32 {
        self.origin + tick as f32 * self.px_per_tick
    }

    // Marker flags occupy the bottom 7 points. Give the locators a separate
    // target even when they share a tick with a marker or a loop edge.
    pub fn hit(&self, region: PunchRegion, pos: egui::Pos2) -> Option<Edge> {
        if !region.is_valid()
            || !punch::active(region)
            || !self.rect.contains(pos)
            || !(self.rect.bottom() - 15.0..self.rect.bottom() - 7.0).contains(&pos.y)
        {
            return None;
        }
        [(Edge::In, region.start_tick), (Edge::Out, region.end_tick)]
            .into_iter()
            .map(|(edge, tick)| (edge, (self.x(tick) - pos.x).abs()))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .filter(|&(_, distance)| distance <= 8.0)
            .map(|(edge, _)| edge)
    }

    pub fn paint(
        &self,
        ruler: &egui::Painter,
        lanes: egui::Painter,
        viewport: egui::Rect,
        region: PunchRegion,
        preview: bool,
    ) {
        if !region.is_valid() || !punch::active(region) {
            return;
        }
        let x0 = self.x(region.start_tick);
        let x1 = self.x(region.end_tick);
        let y = self.rect.bottom() - 11.0;
        let color = theme::role::RECORD;
        ruler.rect_filled(
            egui::Rect::from_min_max(egui::pos2(x0, y - 1.5), egui::pos2(x1, y + 1.5)),
            1.0,
            theme::alpha(color, if preview { 135 } else { 225 }),
        );
        for (x, on) in [(x0, region.punch_in), (x1, region.punch_out)] {
            let handle = egui::Rect::from_center_size(egui::pos2(x, y), egui::vec2(8.0, 8.0));
            if on {
                ruler.rect_filled(handle, 2.0, color);
                if viewport.left() <= x && x <= viewport.right() {
                    lanes.vline(
                        x,
                        viewport.y_range(),
                        egui::Stroke::new(1.0, theme::alpha(color, if preview { 145 } else { 65 })),
                    );
                }
            } else {
                ruler.rect_stroke(
                    handle,
                    2.0,
                    egui::Stroke::new(1.0, color),
                    egui::StrokeKind::Inside,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn punch_preview_is_ordered_and_refuses_crossed_locators() {
        let original = punch::both(100, 200);
        assert_eq!(
            preview(TimelineDrag::PunchNew { anchor: 480 }, original, 240),
            Some(Ok(punch::both(240, 480)))
        );
        assert!(
            preview(TimelineDrag::PunchNew { anchor: 480 }, original, 480)
                .unwrap()
                .is_err()
        );
        assert!(
            preview(TimelineDrag::PunchEdge(Edge::In), original, 245)
                .unwrap()
                .is_err()
        );
        assert!(
            preview(TimelineDrag::PunchEdge(Edge::Out), original, 50)
                .unwrap()
                .is_err()
        );
    }
}
