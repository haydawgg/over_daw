//! Shared Auto Punch locator editing. The arrangement, command palette and
//! recording options edit the same persisted, independent transport range.
use daw_core::{GridDivision, LoopRegion, PunchRegion, SignatureMap};

pub(crate) const LOCKED: &str = "Finish the take before changing Auto Punch";
pub(crate) const NO_SELECTION: &str = "Select clips to set the punch range";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Edge {
    In,
    Out,
}

pub(crate) fn active(region: PunchRegion) -> bool {
    region.punch_in || region.punch_out
}

pub(crate) fn both(start_tick: u64, end_tick: u64) -> PunchRegion {
    PunchRegion {
        punch_in: true,
        punch_out: true,
        start_tick,
        end_tick,
    }
}

/// Edit one locator at an exact position, leaving the other locator and
/// its switch alone. An unset range gets a nearby sensible second bound.
pub(crate) fn at(
    mut region: PunchRegion,
    edge: Edge,
    tick: u64,
    meter: &SignatureMap,
) -> Result<PunchRegion, &'static str> {
    if !region.is_valid() {
        region = match edge {
            Edge::In => PunchRegion {
                start_tick: tick,
                end_tick: meter.next(tick, GridDivision::Bar),
                ..PunchRegion::default()
            },
            Edge::Out => PunchRegion {
                start_tick: meter.floor(tick.saturating_sub(1), GridDivision::Bar),
                end_tick: tick,
                ..PunchRegion::default()
            },
        };
    }
    match edge {
        Edge::In if tick < region.end_tick => {
            region.start_tick = tick;
            region.punch_in = true;
        }
        Edge::Out if tick > region.start_tick => {
            region.end_tick = tick;
            region.punch_out = true;
        }
        Edge::In => return Err("Punch In must be before Punch Out"),
        Edge::Out => return Err("Punch Out must be after Punch In"),
    }
    Ok(region)
}

/// Seed an unset range from the enabled loop or the bar at the cursor.
pub(crate) fn seeded(loop_region: LoopRegion, tick: u64, meter: &SignatureMap) -> (u64, u64) {
    if loop_region.enabled && loop_region.is_valid() {
        return (loop_region.start_tick, loop_region.end_tick);
    }
    let start = meter.floor(tick, GridDivision::Bar);
    (start, meter.next(start, GridDivision::Bar))
}

pub(crate) fn toggled(
    mut region: PunchRegion,
    loop_region: LoopRegion,
    tick: u64,
    meter: &SignatureMap,
) -> PunchRegion {
    if active(region) {
        region.punch_in = false;
        region.punch_out = false;
        return region;
    }
    if !region.is_valid() {
        (region.start_tick, region.end_tick) = seeded(loop_region, tick, meter);
    }
    both(region.start_tick, region.end_tick)
}

pub(crate) fn label(region: PunchRegion, meter: &SignatureMap) -> String {
    let start = meter.position(region.start_tick);
    let end = meter.position(region.end_tick);
    match (region.punch_in, region.punch_out) {
        (true, true) => format!("Punch {start} to {end}"),
        (true, false) => format!("Punch In at {start}"),
        (false, true) => format!("Punch Out at {end}"),
        (false, false) if region.is_valid() => format!("Off · {start} to {end} retained"),
        (false, false) => "Off · no range set".to_owned(),
    }
}

impl crate::DawApp {
    pub(crate) fn punch_selection_span(&self) -> Option<(u64, u64)> {
        crate::clipboard::group_span(&self.project, &self.timeline.selection)
            .or_else(|| {
                self.selected_track_id
                    .zip(self.selected_clip)
                    .and_then(|(track, clip)| {
                        crate::clipboard::group_span(&self.project, &[(track, clip)])
                    })
            })
            .filter(|&(start, end)| start < end)
    }

    pub(crate) fn run_punch_command(&mut self, id: crate::CommandId, ui_time: f64) {
        use crate::CommandId::*;
        let previous = self.project.transport.punch_region;
        let tick = self.transport.playhead_tick;
        let meter = self.project.signature_map();
        let result = match id {
            TogglePunch => Ok(toggled(
                previous,
                self.project.transport.loop_region,
                tick,
                &meter,
            )),
            PunchSelection => self
                .punch_selection_span()
                .map(|(start, end)| both(start, end))
                .ok_or(NO_SELECTION),
            PunchInPlayhead => at(previous, Edge::In, tick, &meter),
            PunchOutPlayhead => at(previous, Edge::Out, tick, &meter),
            _ => return,
        };
        match result {
            Ok(next) => {
                if next != previous {
                    self.edit(crate::edit::Sync::NONE, |app| {
                        app.project.transport.punch_region = next
                    });
                }
                self.set_status(label(next, &meter), false, ui_time);
            }
            Err(reason) => self.set_status(reason, true, ui_time),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precision_edits_preserve_the_other_edge_and_refuse_a_crossing() {
        let meter = SignatureMap::new(daw_core::TimeSignature::FOUR_FOUR, &[]);
        let start = at(PunchRegion::default(), Edge::In, 101, &meter).unwrap();
        assert_eq!(start.start_tick, 101);
        assert!(start.punch_in && !start.punch_out);
        let range = at(start, Edge::Out, 149, &meter).unwrap();
        assert_eq!(range, both(101, 149));
        assert!(at(range, Edge::In, 149, &meter).is_err());
        assert!(at(range, Edge::Out, 100, &meter).is_err());
        assert!(at(PunchRegion::default(), Edge::Out, 0, &meter).is_err());
        let off = toggled(range, LoopRegion::default(), 0, &meter);
        assert!(!active(off));
        assert_eq!(toggled(off, LoopRegion::default(), 0, &meter), range);
    }
}
