//! Live automation writing (Touch / Latch): while the transport plays,
//! dragging a volume/pan/plug-in parameter slider writes breakpoints into
//! the matching lane at the playhead instead of only moving the control.

use daw_core::{AutomationLane, ParamLane, Project};

use crate::DawApp;

/// Which lane a live-write session feeds.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum AutoLaneKind {
    Volume,
    Pan,
    Send {
        return_id: u64,
    },
    Param {
        slot: u8,
        param_id: u32,
        min: f64,
        max: f64,
        stepped: bool,
        name: String,
    },
}

/// One in-progress live-write gesture.
#[derive(Debug, Clone)]
pub(crate) struct AutoWriteSession {
    pub(crate) track_id: u64,
    pub(crate) kind: AutoLaneKind,
    pub(crate) start_tick: u64,
    pub(crate) last_write_tick: u64,
    pub(crate) last_value: f32,
    pub(crate) last_call: f64,
    /// Project as it was before the gesture, for one undo step on finish.
    pub(crate) before: Project,
    /// Normalized value the control had before the gesture, when the
    /// caller knows it (plug-in parameters have no project field to read
    /// it back from). Touch returns here when no lane existed.
    pub(crate) origin: Option<f32>,
}

impl DawApp {
    /// Records one live automation point at the playhead (called from slider
    /// drags while playing in Touch/Latch mode). Rewrites the segment since
    /// the last write, enables the lane, and pushes updated sequence data
    /// throttled to ~20 Hz.
    pub(crate) fn note_auto_write(
        &mut self,
        track_id: u64,
        kind: AutoLaneKind,
        value: f32,
        ui_time: f64,
    ) {
        self.note_auto_write_with_snapshot(track_id, kind, value, ui_time, None);
    }

    /// Like [`Self::note_auto_write`] but the session's `before` snapshot is
    /// the caller-supplied pre-widget project (captured before the fader /
    /// knob mutation), so Touch return ramps target the pre-drag value.
    pub(crate) fn note_auto_write_with_snapshot(
        &mut self,
        track_id: u64,
        kind: AutoLaneKind,
        value: f32,
        ui_time: f64,
        before_snapshot: Option<Project>,
    ) {
        use crate::timeline::AutoWriteMode;

        if self.timeline.auto_write_mode == AutoWriteMode::Read || !self.project.transport.playing {
            self.finish_auto_write(ui_time);
            return;
        }
        let tick = self.transport.playhead_tick;
        let restart = !self
            .auto_write
            .session
            .as_ref()
            .is_some_and(|session| session.track_id == track_id && session.kind == kind);
        if restart {
            self.finish_auto_write(ui_time);
            let origin = self
                .auto_write
                .pending_origin
                .take()
                .filter(|(origin_track, origin_kind, _)| {
                    *origin_track == track_id && *origin_kind == kind
                })
                .map(|(_, _, value)| value);
            self.auto_write.session = Some(AutoWriteSession {
                track_id,
                kind: kind.clone(),
                start_tick: tick,
                last_write_tick: tick,
                last_value: value,
                last_call: ui_time,
                before: before_snapshot.unwrap_or_else(|| self.project.clone()),
                origin,
            });
        }
        // A backward playhead jump (loop wrap or seek) closes the current
        // write span cleanly: the finished span is thinned in place below
        // and a new span starts at the jump target, instead of one
        // segment stretching across the discontinuity.
        let mut split_span: Option<(u64, u64)> = None;
        let (from, to) = {
            let session = self.auto_write.session.as_mut().expect("session just set");
            if tick < session.last_write_tick {
                split_span = Some((session.start_tick, session.last_write_tick));
                session.start_tick = tick;
            }
            (session.last_write_tick.min(tick), tick)
        };
        // Pre-write boundary anchor: when a span begins (fresh session or
        // after a backward jump), pin the tick just before it to the
        // underlying (pre-gesture) value, so the span before the gesture
        // keeps sounding exactly as it did — on an existing lane, and
        // just as much on a disabled lane whose stale points are about
        // to be cleared. Without it the first written value would play
        // from the last earlier point (or the song start) instead.
        let pre_anchor = if (restart || split_span.is_some()) && tick > 0 {
            let session = self.auto_write.session.as_ref().expect("session just set");
            Some((
                tick - 1,
                Self::auto_underlying_value(
                    &session.before,
                    track_id,
                    &kind,
                    session.origin,
                    tick - 1,
                    value,
                ),
            ))
        } else {
            None
        };
        if let Some(lane) = Self::auto_lane_mut(&mut self.project, track_id, &kind) {
            if restart && !lane.enabled {
                // A switched-off lane was not playing: the control's static
                // value was. Writing into it starts fresh instead of
                // silently re-enabling stale points around the new ones
                // (undoable: the session's `before` keeps them).
                lane.points.clear();
            }
            if let Some((lo, hi)) = split_span {
                Self::thin_auto_segment(lane, lo, hi);
            }
            if let Some((at, anchor_value)) = pre_anchor {
                lane.insert_point(at, anchor_value);
            }
            lane.enabled = true;
            lane.points.retain(|p| p.tick <= from || p.tick > to);
            lane.insert_point(tick, value);
        }
        if let Some(session) = &mut self.auto_write.session {
            session.last_write_tick = tick;
            session.last_value = value;
            session.last_call = ui_time;
        }
        // An origin is only meaningful for the write it was queued with.
        self.auto_write.pending_origin = None;
        if ui_time - self.auto_write.last_sync >= 0.05 {
            self.auto_write.last_sync = ui_time;
            self.sync_sequence_to_engine();
        }
    }

    /// Per-frame housekeeping: Touch finishes on pointer release (with a
    /// return ramp), Latch keeps writing the held value until playback
    /// stops, and any session finalizes when the transport stops.
    /// `control_held` is whether the pointer is currently down: while a
    /// Touch control is held still, widgets stop emitting `changed()`
    /// events, so the heartbeat here refreshes `last_call` and keeps
    /// writing the held value at the playhead instead of letting the
    /// session time out mid-drag.
    pub(crate) fn poll_auto_write(&mut self, ui_time: f64, control_held: bool) {
        use crate::timeline::AutoWriteMode;

        let Some(session) = self.auto_write.session.as_ref() else {
            return;
        };
        if !self.project.transport.playing || self.timeline.auto_write_mode == AutoWriteMode::Read {
            self.finish_auto_write(ui_time);
            return;
        }
        if self.timeline.auto_write_mode == AutoWriteMode::Touch {
            if control_held {
                if self.transport.playhead_tick == session.last_write_tick {
                    if let Some(active) = &mut self.auto_write.session {
                        active.last_call = ui_time;
                    }
                } else {
                    let (track_id, kind, value) =
                        (session.track_id, session.kind.clone(), session.last_value);
                    self.note_auto_write(track_id, kind, value, ui_time);
                }
                return;
            }
            // Released: finalize now, no arbitrary 50 ms grace period.
            self.finish_auto_write_touch(ui_time);
            return;
        }
        if ui_time - session.last_call < 0.05 {
            return;
        }
        match self.timeline.auto_write_mode {
            AutoWriteMode::Read => self.finish_auto_write(ui_time),
            AutoWriteMode::Touch => self.finish_auto_write_touch(ui_time),
            AutoWriteMode::Latch => {
                let (track_id, kind, value) =
                    (session.track_id, session.kind.clone(), session.last_value);
                self.note_auto_write(track_id, kind, value, ui_time);
            }
        }
    }

    /// Whether the control driving a live write is still being touched: the
    /// mouse is down, or a hardware controller is mid-sweep (a learned CC
    /// arrived within the MIDI Learn gesture window, ~300 ms). Without the
    /// second half every CC would end the Touch session immediately and the
    /// next one would restart it from the already-moved value — Latch.
    pub(crate) fn auto_write_control_held(&self, pointer_down: bool) -> bool {
        pointer_down || self.midi_learn.gesture_last.is_some()
    }

    /// Finalizes the session plainly (mode switch, track switch, stop).
    pub(crate) fn finish_auto_write(&mut self, _ui_time: f64) {
        self.finish_auto_write_inner(false);
    }

    /// Touch release: ramp back to the underlying lane value, then thin.
    fn finish_auto_write_touch(&mut self, _ui_time: f64) {
        self.finish_auto_write_inner(true);
    }

    fn finish_auto_write_inner(&mut self, touch_release: bool) {
        let Some(session) = self.auto_write.session.take() else {
            return;
        };
        // Where the Touch return lands: `touch_return_ms` after the last
        // written point (at least one tick).
        let return_tick = if touch_release {
            let tempo = self.project.tempo_map();
            let from = tempo.tick_to_seconds(session.last_write_tick);
            let to = from + f64::from(self.timeline.touch_return_ms.max(0.0)) / 1_000.0;
            tempo
                .seconds_to_tick(to)
                .max(session.last_write_tick.saturating_add(1))
        } else {
            session.last_write_tick
        };
        // A disabled lane did not sound before the touch: return to the
        // control's static value, as if there were no lane.
        let had_points = Self::auto_lane_ref(&session.before, session.track_id, &session.kind)
            .filter(|lane| lane.enabled)
            .is_some_and(|lane| !lane.points.is_empty());
        if touch_release {
            // Underlying value: what the pre-gesture lane sounded where the
            // return lands (evaluated on the session's `before` snapshot,
            // so written points never pollute the ramp target), or the
            // control's pre-gesture value when there was no automation.
            let underlying = Self::auto_underlying_value(
                &session.before,
                session.track_id,
                &session.kind,
                session.origin,
                return_tick,
                session.last_value,
            );
            if let Some(lane) =
                Self::auto_lane_mut(&mut self.project, session.track_id, &session.kind)
            {
                // The glide replaces whatever the lane held in between.
                lane.points
                    .retain(|p| p.tick <= session.last_write_tick || p.tick > return_tick);
                lane.insert_point(return_tick, underlying);
                // A lane that did not exist before the touch must also keep
                // the untouched value *before* the gesture: otherwise the
                // first written value would play from the song start.
                if !had_points && session.start_tick > 0 {
                    lane.insert_point(session.start_tick - 1, underlying);
                }
            }
        }
        let Some(lane) = Self::auto_lane_mut(&mut self.project, session.track_id, &session.kind)
        else {
            return;
        };
        // Thin only what was written: the last held value is the
        // segment's endpoint, so the Touch return (outside it) can never
        // thin it away and turn the hold into an early ramp.
        Self::thin_auto_segment(lane, session.start_tick, session.last_write_tick);
        // One undo step + dirty tracking for the whole gesture, when the
        // lane actually changed (points and/or enabled state).
        let before_lane = Self::auto_lane_ref(&session.before, session.track_id, &session.kind);
        let lane_changed = match (
            before_lane,
            Self::auto_lane_ref(&self.project, session.track_id, &session.kind),
        ) {
            (Some(before), Some(after)) => {
                before.enabled != after.enabled || before.points != after.points
            }
            (None, Some(after)) => after.enabled || !after.points.is_empty(),
            (Some(_), None) => true,
            (None, None) => false,
        };
        if lane_changed {
            // The slider drag that drove this write may also have a
            // coalesced gesture entry pending; cancel it so the frame
            // commit does not record a second, slightly different step.
            self.undo.history.cancel_gesture();
            self.undo.gesture_in_progress = false;
            self.commit_session_edit(&session.before, crate::edit::Sync::SEQUENCE);
        } else {
            self.sync_sequence_to_engine();
        }
    }

    /// The value a lane sounded at `at_tick` before a write gesture: the
    /// pre-gesture lane's value there when it was enabled, otherwise the
    /// control's static pre-gesture value (plug-in parameters: the
    /// queued origin, falling back to `fallback` when unknown).
    fn auto_underlying_value(
        before: &Project,
        track_id: u64,
        kind: &AutoLaneKind,
        origin: Option<f32>,
        at_tick: u64,
        fallback: f32,
    ) -> f32 {
        let before_points = Self::auto_lane_ref(before, track_id, kind)
            .filter(|lane| lane.enabled)
            .map(|lane| lane.points.as_slice())
            .unwrap_or_default();
        if let Some(value) = daw_core::automation_value(before_points, at_tick) {
            return value;
        }
        match kind {
            AutoLaneKind::Volume if track_id == daw_core::MASTER_BUS_ID => before.master_volume,
            AutoLaneKind::Volume => before.track(track_id).map_or(0.8, |t| t.volume),
            AutoLaneKind::Pan => before.track(track_id).map_or(0.0, |t| t.pan),
            AutoLaneKind::Send { return_id } => before
                .track(track_id)
                .map_or(0.0, |t| t.send_level(*return_id)),
            // Plug-in parameters: back to where the knob was before it
            // was touched. Only when that is unknown does Touch fall
            // back to holding the last value.
            AutoLaneKind::Param { .. } => origin.unwrap_or(fallback),
        }
    }

    /// Thins the written segment `[lo, hi]` of `lane` in place (points
    /// outside it are untouched), keeping the segment's endpoints.
    fn thin_auto_segment(lane: &mut AutomationLane, lo: u64, hi: u64) {
        let start = lane.points.partition_point(|p| p.tick < lo);
        let end = lane.points.partition_point(|p| p.tick <= hi);
        let mut segment = lane.points[start..end].to_vec();
        // A short turn near either endpoint can be the entire gesture,
        // especially when a loop wrap splits it. Only thin by value error.
        daw_core::thin_automation_points(&mut segment, 1, 0.01);
        lane.points.splice(start..end, segment);
    }

    /// Read-only lane lookup (never creates a lane, unlike `auto_lane_mut`).
    fn auto_lane_ref<'a>(
        project: &'a Project,
        track_id: u64,
        kind: &AutoLaneKind,
    ) -> Option<&'a AutomationLane> {
        if track_id == daw_core::MASTER_BUS_ID {
            return match kind {
                AutoLaneKind::Volume => Some(&project.master_volume_automation),
                AutoLaneKind::Param { slot, param_id, .. } => project
                    .master_param_automation
                    .iter()
                    .find(|param| param.slot == *slot && param.param_id == *param_id)
                    .map(|param| &param.lane),
                AutoLaneKind::Pan | AutoLaneKind::Send { .. } => None,
            };
        }
        let track = project.track(track_id)?;
        match kind {
            AutoLaneKind::Volume => Some(&track.volume_automation),
            AutoLaneKind::Pan => Some(&track.pan_automation),
            AutoLaneKind::Send { return_id } => track
                .send_automation
                .iter()
                .find(|send| send.return_id == *return_id)
                .map(|send| &send.lane),
            AutoLaneKind::Param { slot, param_id, .. } => track
                .param_automation
                .iter()
                .find(|param| param.slot == *slot && param.param_id == *param_id)
                .map(|param| &param.lane),
        }
    }

    fn auto_lane_mut<'a>(
        project: &'a mut Project,
        track_id: u64,
        kind: &AutoLaneKind,
    ) -> Option<&'a mut AutomationLane> {
        if let AutoLaneKind::Send { return_id } = kind
            && !project.send_targets(track_id).contains(return_id)
        {
            return None;
        }
        if track_id == daw_core::MASTER_BUS_ID {
            return match kind {
                AutoLaneKind::Volume => Some(&mut project.master_volume_automation),
                AutoLaneKind::Param {
                    slot,
                    param_id,
                    min,
                    max,
                    stepped,
                    name,
                } => {
                    let existing = project
                        .master_param_automation
                        .iter()
                        .position(|param| param.slot == *slot && param.param_id == *param_id);
                    if let Some(index) = existing {
                        return Some(&mut project.master_param_automation[index].lane);
                    }
                    if project.master_param_automation.len() >= daw_core::MAX_PARAM_LANES {
                        return None;
                    }
                    project.master_param_automation.push(ParamLane {
                        plugin_uid: 0,
                        slot: *slot,
                        param_id: *param_id,
                        name: name.clone(),
                        min: *min,
                        max: *max,
                        stepped: *stepped,
                        lane: AutomationLane::default(),
                    });
                    Some(&mut project.master_param_automation.last_mut().unwrap().lane)
                }
                AutoLaneKind::Pan | AutoLaneKind::Send { .. } => None,
            };
        }
        let track = project.track_mut(track_id)?;
        match kind {
            AutoLaneKind::Volume => Some(&mut track.volume_automation),
            AutoLaneKind::Pan => Some(&mut track.pan_automation),
            AutoLaneKind::Send { return_id } => {
                let existing = track
                    .send_automation
                    .iter()
                    .position(|send| send.return_id == *return_id);
                if let Some(index) = existing {
                    return Some(&mut track.send_automation[index].lane);
                }
                if track.send_automation.len() >= daw_core::MAX_RETURNS {
                    return None;
                }
                track.send_automation.push(daw_core::SendLane {
                    return_id: *return_id,
                    lane: AutomationLane::default(),
                });
                Some(&mut track.send_automation.last_mut().unwrap().lane)
            }
            AutoLaneKind::Param {
                slot,
                param_id,
                min,
                max,
                stepped,
                name,
            } => {
                let existing = track
                    .param_automation
                    .iter()
                    .position(|param| param.slot == *slot && param.param_id == *param_id);
                if let Some(index) = existing {
                    return Some(&mut track.param_automation[index].lane);
                }
                if track.param_automation.len() >= daw_core::MAX_PARAM_LANES {
                    return None;
                }
                track.param_automation.push(ParamLane {
                    plugin_uid: 0,
                    slot: *slot,
                    param_id: *param_id,
                    name: name.clone(),
                    min: *min,
                    max: *max,
                    stepped: *stepped,
                    lane: AutomationLane::default(),
                });
                Some(&mut track.param_automation.last_mut().unwrap().lane)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auto_write::AutoLaneKind;
    use crate::timeline::AutoWriteMode;

    fn playing_app(mode: AutoWriteMode) -> (DawApp, u64) {
        let mut app = DawApp::new();
        app.timeline.auto_write_mode = mode;
        app.project.transport.playing = true;
        let track = app.project.tracks[0].id;
        (app, track)
    }

    #[test]
    fn touch_writes_points_then_ramps_back_on_release() {
        let (mut app, track) = playing_app(AutoWriteMode::Touch);
        app.transport.playhead_tick = 0;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.5, 0.0);
        app.transport.playhead_tick = 480;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.8, 0.01);
        app.transport.playhead_tick = 960;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.8, 0.02);
        // Released: poll finishes with a return ramp to the underlying value.
        app.poll_auto_write(0.2, false);
        assert!(app.auto_write.session.is_none());
        let lane = &app.project.track(track).unwrap().volume_automation;
        assert!(lane.enabled);
        let ticks: Vec<u64> = lane.points.iter().map(|p| p.tick).collect();
        assert_eq!(ticks.first(), Some(&0));
        assert!(ticks.contains(&480));
        assert!(ticks.contains(&961), "return ramp at 961: {ticks:?}");
        assert_eq!(lane.points[0].value, 0.5);
    }

    #[test]
    fn touch_uses_pre_widget_snapshot_for_return_ramp() {
        let (mut app, track) = playing_app(AutoWriteMode::Touch);
        // Pre-widget project: fader at its original 0.9-ish value (demo
        // default volume). The widget mutates the fader first, then the
        // write arrives with the pre-widget snapshot.
        let before = app.project.clone();
        let original = before.track(track).unwrap().volume;
        app.project.track_mut(track).unwrap().volume = 0.5;
        app.transport.playhead_tick = 0;
        app.note_auto_write_with_snapshot(track, AutoLaneKind::Volume, 0.5, 0.0, Some(before));
        app.poll_auto_write(0.2, false);
        let lane = &app.project.track(track).unwrap().volume_automation;
        let ramp = lane.points.last().unwrap();
        assert_eq!(
            ramp.value, original,
            "Touch ramps back to the pre-drag fader value"
        );
    }

    #[test]
    fn touch_finish_does_not_double_record_with_slider_gesture() {
        let (mut app, track) = playing_app(AutoWriteMode::Touch);
        // The fader drag that drives the write also has a coalesced
        // gesture pending; finishing the write must cancel it so the
        // frame commit records exactly one undo step.
        app.undo.history.begin_gesture(&app.project);
        app.transport.playhead_tick = 0;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.5, 0.0);
        app.project.track_mut(track).unwrap().volume = 0.5;
        app.poll_auto_write(0.2, false);
        assert_eq!(app.undo.history.undo_len(), 1);
        assert!(!app.undo.history.end_gesture(&app.project));
        assert_eq!(app.undo.history.undo_len(), 1);
    }

    #[test]
    fn finish_after_multiple_frames_does_not_record_an_out_of_order_snapshot() {
        let (mut app, track) = playing_app(AutoWriteMode::Touch);
        let before = app.project.clone();
        app.transport.playhead_tick = 0;
        app.note_auto_write_with_snapshot(
            track,
            AutoLaneKind::Volume,
            0.5,
            0.0,
            Some(before.clone()),
        );
        app.transport.playhead_tick = 480;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.8, 0.01);
        // A later frame's widget snapshot already contains the written
        // points; flushing it before the session's pre-gesture snapshot would
        // put the undo stack out of order.
        app.undo.frame_before = Some(app.project.clone());
        app.finish_auto_write(0.02);
        assert_eq!(
            app.undo.history.undo_len(),
            1,
            "one step for the whole write"
        );
        let restored = app.undo.history.undo(&app.project).unwrap();
        let lane = &restored.track(track).unwrap().volume_automation;
        assert!(
            !lane.enabled && lane.points.is_empty(),
            "undo must land on the pre-gesture lane"
        );
        assert!(
            app.undo.history.undo(&restored).is_none(),
            "no intermediate frame snapshot may remain on the undo stack"
        );
    }

    #[test]
    fn latch_keeps_writing_after_release_until_stop() {
        let (mut app, track) = playing_app(AutoWriteMode::Latch);
        app.transport.playhead_tick = 0;
        app.note_auto_write(track, AutoLaneKind::Pan, 0.25, 0.0);
        app.transport.playhead_tick = 480;
        app.note_auto_write(track, AutoLaneKind::Pan, -0.25, 0.01);
        // Slider released, playback continues: poll keeps writing the held value.
        app.transport.playhead_tick = 960;
        app.poll_auto_write(0.1, false);
        assert!(app.auto_write.session.is_some(), "latch session persists");
        let lane = &app.project.track(track).unwrap().pan_automation;
        assert!(
            lane.points
                .iter()
                .any(|p| p.tick == 960 && p.value == -0.25)
        );
        // Stopping finalizes (thins) and clears the session.
        app.project.transport.playing = false;
        app.poll_auto_write(0.2, false);
        assert!(app.auto_write.session.is_none());
    }
    #[test]
    fn touch_held_still_does_not_finish_until_release() {
        let (mut app, track) = playing_app(AutoWriteMode::Touch);
        app.transport.playhead_tick = 0;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.5, 0.0);
        // Held steady at 0.5 for 0.25 s of playback: no changed() events,
        // only the held heartbeat. The session must survive and no return
        // ramp may be written yet.
        for step in 1..=5_u64 {
            app.transport.playhead_tick = step * 480;
            app.poll_auto_write(0.05 * step as f64, true);
            assert!(
                app.auto_write.session.is_some(),
                "held Touch session finished early at step {step}"
            );
        }
        let lane = &app.project.track(track).unwrap().volume_automation;
        assert!(
            lane.points.iter().all(|p| p.value == 0.5),
            "no premature return ramp while held: {:?}",
            lane.points
        );
        assert!(
            lane.points.iter().any(|p| p.tick == 2_400),
            "heartbeat kept writing at the playhead: {:?}",
            lane.points
        );
        // Release finalizes immediately (next poll, no 50 ms wait).
        app.poll_auto_write(0.26, false);
        assert!(
            app.auto_write.session.is_none(),
            "release finalizes the session"
        );
        let lane = &app.project.track(track).unwrap().volume_automation;
        assert!(
            lane.points.iter().any(|p| p.tick == 2_401),
            "return ramp written on release: {:?}",
            lane.points
        );
    }

    fn param_kind() -> AutoLaneKind {
        AutoLaneKind::Param {
            slot: 1,
            param_id: 7,
            min: 0.0,
            max: 1.0,
            stepped: false,
            name: "Cutoff".to_owned(),
        }
    }

    #[test]
    fn touch_on_a_static_plugin_parameter_returns_to_its_original_value() {
        let (mut app, track) = playing_app(AutoWriteMode::Touch);
        app.project.track_mut(track).unwrap().clap_effects = vec![daw_core::ClapPluginConfig {
            bundle_path: "fx.clap".into(),
            plugin_id: "fx".into(),
            ..Default::default()
        }];
        // The knob sat at 0.3 (no automation) and is dragged to 0.9.
        app.auto_write.pending_origin = Some((track, param_kind(), 0.3));
        app.transport.playhead_tick = 960;
        app.note_auto_write(track, param_kind(), 0.6, 0.0);
        assert!(app.auto_write.pending_origin.is_none(), "origin consumed");
        app.transport.playhead_tick = 1_440;
        app.note_auto_write(track, param_kind(), 0.9, 0.01);
        app.poll_auto_write(0.2, false);
        let lane = &app.project.track(track).unwrap().param_automation[0].lane;
        let points: Vec<(u64, f32)> = lane.points.iter().map(|p| (p.tick, p.value)).collect();
        // Before the touch: untouched value; during: written; after: back.
        assert_eq!(
            daw_core::automation_value(&lane.points, 0),
            Some(0.3),
            "{points:?}"
        );
        assert_eq!(daw_core::automation_value(&lane.points, 1_440), Some(0.9));
        assert_eq!(
            daw_core::automation_value(&lane.points, 5_000),
            Some(0.3),
            "Touch is not Latch: {points:?}"
        );
    }

    #[test]
    fn touch_return_time_glides_back_over_the_configured_span() {
        let (mut app, track) = playing_app(AutoWriteMode::Touch);
        app.project.transport.bpm = 120.0;
        app.project.tempo_points.clear();
        app.timeline.touch_return_ms = 500.0; // one beat at 120 BPM
        let original = app.project.track(track).unwrap().volume;
        app.transport.playhead_tick = 0;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.2, 0.0);
        app.transport.playhead_tick = 960;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.2, 0.01);
        app.poll_auto_write(0.2, false);
        let lane = &app.project.track(track).unwrap().volume_automation;
        let ret = lane.points.last().unwrap();
        assert_eq!(ret.tick, 960 + 960, "return lands one beat later");
        assert_eq!(ret.value, original);
        let mid = daw_core::automation_value(&lane.points, 1_440).unwrap();
        assert!(mid > 0.2 && mid < original, "glides, not jumps: {mid}");
    }

    #[test]
    fn stale_origin_is_not_applied_to_a_different_write() {
        let (mut app, track) = playing_app(AutoWriteMode::Touch);
        app.auto_write.pending_origin = Some((track, param_kind(), 0.3));
        app.transport.playhead_tick = 0;
        app.note_auto_write(track, AutoLaneKind::Pan, 0.5, 0.0);
        assert!(app.auto_write.pending_origin.is_none());
        assert_eq!(app.auto_write.session.as_ref().unwrap().origin, None);
    }

    #[test]
    fn touch_into_a_disabled_lane_returns_to_the_static_value() {
        let (mut app, track) = playing_app(AutoWriteMode::Touch);
        let static_volume = app.project.track(track).unwrap().volume;
        {
            let lane = &mut app.project.track_mut(track).unwrap().volume_automation;
            lane.insert_point(0, 0.1);
            lane.insert_point(10_000, 0.1);
            lane.enabled = false;
        }
        app.transport.playhead_tick = 960;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.5, 0.0);
        app.transport.playhead_tick = 1_440;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.6, 0.01);
        app.poll_auto_write(0.2, false);
        let lane = &app.project.track(track).unwrap().volume_automation;
        assert!(lane.enabled);
        assert_eq!(
            daw_core::automation_value(&lane.points, 20_000),
            Some(static_volume),
            "stale disabled points are not resurrected: {:?}",
            lane.points
        );
        assert_eq!(
            daw_core::automation_value(&lane.points, 0),
            Some(static_volume)
        );
        // Undo restores the disabled lane exactly.
        let undone = app.undo.history.undo(&app.project).unwrap();
        let lane = &undone.track(track).unwrap().volume_automation;
        assert!(!lane.enabled && lane.points.len() == 2);
    }

    #[test]
    fn touch_on_existing_lane_inserts_a_pre_write_anchor() {
        // Writing into an enabled lane mid-song must pin the tick just
        // before the gesture to the lane's pre-gesture value, so the
        // span before the touch keeps sounding as it did (instead of
        // the first written value bleeding backwards to the last point).
        let (mut app, track) = playing_app(AutoWriteMode::Touch);
        {
            let lane = &mut app.project.track_mut(track).unwrap().volume_automation;
            lane.enabled = true;
            lane.insert_point(0, 0.1);
            lane.insert_point(10_000, 0.1);
        }
        app.transport.playhead_tick = 960;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.5, 0.0);
        let lane = &app.project.track(track).unwrap().volume_automation;
        assert_eq!(
            daw_core::automation_value(&lane.points, 959),
            Some(0.1),
            "anchor at the tick before the gesture: {:?}",
            lane.points
        );
        assert_eq!(daw_core::automation_value(&lane.points, 480), Some(0.1));
        assert_eq!(daw_core::automation_value(&lane.points, 960), Some(0.5));
    }

    #[test]
    fn latch_into_disabled_lane_anchors_the_static_value() {
        // Latch finishes plainly (no Touch return ramp): the pre-write
        // anchor must still be there after finish, pinning everything
        // before the gesture to the static control value.
        let (mut app, track) = playing_app(AutoWriteMode::Latch);
        let static_volume = app.project.track(track).unwrap().volume;
        {
            let lane = &mut app.project.track_mut(track).unwrap().volume_automation;
            lane.insert_point(0, 0.1);
            lane.insert_point(10_000, 0.1);
            lane.enabled = false;
        }
        app.transport.playhead_tick = 960;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.5, 0.0);
        app.transport.playhead_tick = 1_440;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.6, 0.01);
        app.project.transport.playing = false;
        app.poll_auto_write(0.2, false);
        assert!(app.auto_write.session.is_none());
        let lane = &app.project.track(track).unwrap().volume_automation;
        assert_eq!(
            daw_core::automation_value(&lane.points, 0),
            Some(static_volume),
            "pre-gesture span keeps the static value: {:?}",
            lane.points
        );
        assert_eq!(
            daw_core::automation_value(&lane.points, 959),
            Some(static_volume)
        );
        assert_eq!(daw_core::automation_value(&lane.points, 1_440), Some(0.6));
    }

    #[test]
    fn gain_and_pan_keep_short_turns_across_a_block_and_loop_wrap() {
        for kind in [AutoLaneKind::Volume, AutoLaneKind::Pan] {
            let (mut app, track) = playing_app(AutoWriteMode::Latch);
            app.project.transport.bpm = 120.0;
            app.project.tempo_points.clear();
            app.project.transport.loop_region = daw_core::LoopRegion {
                enabled: true,
                start_tick: 0,
                end_tick: 16,
            };
            // 25 frames/tick at 48 kHz. Tick 5 is just before frame 128.
            let writes = [
                (10, 0.2),
                (11, 0.8),
                (15, 0.2),
                (0, 0.2),
                (5, 0.8),
                (6, 0.2),
            ];
            for (index, (tick, value)) in writes.into_iter().enumerate() {
                app.transport.playhead_tick = tick;
                app.note_auto_write(track, kind.clone(), value, index as f64 * 0.01);
            }
            app.finish_auto_write(0.06);
            let lane = DawApp::auto_lane_ref(&app.project, track, &kind).unwrap();
            for (tick, value) in writes {
                assert_eq!(
                    daw_core::automation_value(&lane.points, tick),
                    Some(value),
                    "{kind:?} at {tick}: {:?}",
                    lane.points
                );
            }
            assert_eq!(app.undo.history.undo_len(), 1);
        }
    }

    #[test]
    fn backward_seek_splits_the_write_span_cleanly() {
        // Playhead jumps backwards mid-gesture (loop wrap / seek): the
        // previous span closes at its last written point and a new span
        // starts at the jump target with a boundary anchor, instead of
        // one segment stretching across the discontinuity.
        let (mut app, track) = playing_app(AutoWriteMode::Touch);
        let static_volume = app.project.track(track).unwrap().volume;
        app.transport.playhead_tick = 480;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.5, 0.0);
        app.transport.playhead_tick = 960;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.6, 0.01);
        // Seek back and keep writing.
        app.transport.playhead_tick = 240;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.7, 0.02);
        assert_eq!(
            app.auto_write.session.as_ref().unwrap().start_tick,
            240,
            "a new span starts at the jump target"
        );
        let lane = &app.project.track(track).unwrap().volume_automation;
        assert_eq!(
            daw_core::automation_value(&lane.points, 239),
            Some(static_volume),
            "boundary anchor before the new span: {:?}",
            lane.points
        );
        assert_eq!(
            daw_core::automation_value(&lane.points, 960),
            Some(0.6),
            "the closed previous span keeps its endpoint"
        );
        assert_eq!(daw_core::automation_value(&lane.points, 240), Some(0.7));
    }
}
