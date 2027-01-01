//! Resolve bar gestures against real clip bounds before entering the edit log.
use super::{playlist::blocks, *};
use crate::clipboard::ClipRef;

#[derive(Clone, Copy, Debug)]
pub(super) struct Placement {
    pub source: ClipRef,
    pub start: u64,
    pub end: u64,
    pub count: u64,
    stride: u64,
}

impl DawApp {
    pub(super) fn desk_next_bar(&self) -> u64 {
        let meter = self.project.signature_map();
        let end = self
            .selected_track_id
            .zip(self.selected_clip)
            .and_then(|(tid, c)| c.bounds(&self.project, tid))
            .map_or(self.transport.playhead_tick, |(start, len)| {
                start.saturating_add(len)
            });
        let floor = meter.bar_index(end);
        floor.saturating_add(u64::from(meter.bar_tick(floor) < end))
    }

    pub(super) fn desk_source(&self) -> Result<ClipRef, &'static str> {
        self.selected_track_id
            .zip(self.selected_clip)
            .ok_or("Select a MIDI phrase or step pattern in Channels first.")
    }

    pub(super) fn desk_place_plan(&self, bar: u64) -> Result<Placement, &'static str> {
        self.placement(self.desk_source()?, bar, bar)
    }

    // The last bar is inclusive. Snap the first copy to a bar and tile the
    // actual duration, even across meter changes. A click always makes one.
    pub(super) fn placement(
        &self,
        source: ClipRef,
        first: u64,
        last: u64,
    ) -> Result<Placement, &'static str> {
        if let Some(reason) = self.desk_edit_lock() {
            return Err(reason);
        }
        let (tid, clip) = source;
        let SelectedClip::Midi(id) = clip else {
            return Err("Audio clips stay in the native editor. Select a MIDI phrase to place.");
        };
        let track = self
            .project
            .track(tid)
            .filter(|t| t.accepts_clips())
            .ok_or("Choose an unfrozen instrument channel.")?;
        let stride = self
            .project
            .clip(tid, id)
            .ok_or("The source clip is no longer in this song.")?
            .length_ticks;
        let meter = self.project.signature_map();
        let start = meter.bar_tick(first);
        let distance = meter.bar_tick(last).saturating_sub(start);
        let count = distance
            .checked_div(stride)
            .ok_or("Select a non-empty phrase.")?
            .saturating_add(1);
        if count > clipboard::MAX_REPEATS {
            return Err("Limit: 64 repeats per edit");
        }
        let end = stride
            .checked_mul(count)
            .and_then(|n| start.checked_add(n))
            .ok_or("That position is beyond the end of the timeline.")?;
        if blocks(track).any(|c| c.start < end && start < c.end) {
            return Err("That span is occupied. Choose a free bar on the source channel.");
        }
        Ok(Placement {
            source,
            start,
            end,
            count,
            stride,
        })
    }

    pub(super) fn desk_place(&mut self, bar: u64) -> Result<(), &'static str> {
        self.commit_placement(self.desk_place_plan(bar)?, false)
    }

    pub(super) fn commit_placement(
        &mut self,
        plan: Placement,
        variation: bool,
    ) -> Result<(), &'static str> {
        debug_assert_eq!(plan.end - plan.start, plan.count * plan.stride);
        self.edit(edit::Sync::SEQUENCE, |app| {
            // A late failure (e.g. the event limit) must discard all copies.
            let mut trial = app.project.clone();
            let placed = clipboard::repeat_clips(
                &mut trial,
                &[plan.source],
                plan.start,
                plan.stride,
                plan.count,
                false,
            )?;
            let Some(&(row, SelectedClip::Midi(id))) = placed.first() else {
                return Err("No clip was placed.");
            };
            // The desk promises independent copies, also of a linked clip.
            let old = app.project.track(row).map_or(&[][..], |t| &t.clips);
            let new: Vec<u64> = trial
                .track(row)
                .into_iter()
                .flat_map(|t| &t.clips)
                .map(|c| c.id)
                .filter(|id| old.iter().all(|c| c.id != *id))
                .collect();
            for clip in new {
                trial.make_independent(clip);
            }
            if variation {
                let track = trial.track(row).unwrap();
                let name = &trial.clip(row, id).unwrap().name;
                let base = name
                    .rsplit_once(" – Variation ")
                    .filter(|(_, n)| n.parse::<u64>().is_ok())
                    .map_or(name.as_str(), |(base, _)| base);
                let base = if base.trim().is_empty() { "Beat" } else { base };
                let names = track
                    .clips
                    .iter()
                    .map(|c| c.name.as_str())
                    .collect::<std::collections::HashSet<_>>();
                let next = (1..)
                    .map(|n| format!("{base} – Variation {n}"))
                    .find(|s| !names.contains(s.as_str()))
                    .unwrap();
                trial.clip_mut(row, id).unwrap().name = next;
            }
            app.project = trial;
            app.desk_select(row, Some(SelectedClip::Midi(id)));
            Ok(())
        })?;
        if self.edits.last_edit_rejected() {
            return Err("The project size limit prevented placement.");
        }
        Ok(())
    }

    pub(crate) fn can_make_variation(&self) -> bool {
        let Ok((track, SelectedClip::Midi(id))) = self.desk_source() else {
            return false;
        };
        self.desk_edit_lock().is_none()
            && self.project.track(track).is_some_and(|t| t.accepts_clips())
            && self.project.clip(track, id).is_some()
    }

    pub(crate) fn make_variation(&mut self, time: f64) {
        let target = self
            .desk
            .target_bar
            .filter(|_| self.on_desk_board() && self.desk.board == Some(Board::Playlist))
            .unwrap_or_else(|| self.desk_next_bar());
        let result = self
            .desk_place_plan(target)
            .and_then(|plan| self.commit_placement(plan, true));
        if let Err(reason) = result {
            self.set_status(reason, true, time);
            return;
        }
        // Keep the original and its first variations on the same page.
        self.desk.first_bar = target / 8 * 8;
        if self.pattern_target().is_some() {
            self.set_desk_open(true);
            self.desk_show_board(Board::Rack);
        } else {
            self.desk_native(BottomTab::PianoRoll);
            self.timeline
                .scroll_to(self.project.signature_map().bar_tick(target));
        }
        self.set_undoable_status(
            format!("Editing independent variation at bar {}", target + 1),
            time,
        );
    }
}
