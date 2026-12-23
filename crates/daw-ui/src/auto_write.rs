//! Live automation writing (Touch / Latch / Write / Trim): while the
//! transport plays, dragging a volume/pan/plug-in parameter slider writes
//! breakpoints into the matching lane at the playhead instead of only
//! moving the control. Write also records every untouched fader and pan
//! from play start, and Trim offsets the existing points instead of
//! replacing them.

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

/// Short label for a write mode.
pub(crate) const fn automation_mode_label(mode: crate::timeline::AutoWriteMode) -> &'static str {
    use crate::timeline::AutoWriteMode;
    match mode {
        AutoWriteMode::Read => "Read",
        AutoWriteMode::Touch => "Touch",
        AutoWriteMode::Latch => "Latch",
        AutoWriteMode::Write => "Write",
        AutoWriteMode::Trim => "Trim",
    }
}

/// Every write mode with its menu description, in menu order.
pub(crate) const AUTOMATION_MODES: [(crate::timeline::AutoWriteMode, &str); 5] = {
    use crate::timeline::AutoWriteMode;
    [
        (AutoWriteMode::Read, "Lanes play back as written"),
        (
            AutoWriteMode::Touch,
            "Write while you hold a control, then glide back",
        ),
        (
            AutoWriteMode::Latch,
            "Write from the first move and hold the value until stop",
        ),
        (
            AutoWriteMode::Write,
            "Overwrite fader and pan from play to stop",
        ),
        (
            AutoWriteMode::Trim,
            "Shift existing points while you hold a control",
        ),
    ]
};

/// Per-track (or master) write-mode picker: "Global" follows the toolbar
/// mode, or the track overrides it. Returns whether the choice changed.
pub(crate) fn automation_mode_picker(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    mode: &mut Option<crate::timeline::AutoWriteMode>,
    global: crate::timeline::AutoWriteMode,
) -> bool {
    let selected = match *mode {
        None => format!("Global ({})", automation_mode_label(global)),
        Some(mode) => automation_mode_label(mode).to_owned(),
    };
    let mut changed = false;
    egui::ComboBox::from_id_salt(id_salt)
        .icon(crate::theme::combo_icon)
        .selected_text(selected)
        .width(120.0)
        .show_ui(ui, |ui| {
            let global_label = format!("Global ({})", automation_mode_label(global));
            let modes = AUTOMATION_MODES
                .iter()
                .map(|&(mode, _)| (Some(mode), automation_mode_label(mode)));
            for (value, label) in std::iter::once((None, global_label.as_str())).chain(modes) {
                if ui.selectable_label(*mode == value, label).clicked() && *mode != value {
                    *mode = value;
                    changed = true;
                }
            }
        })
        .response
        .on_hover_text(
            "Live automation write mode for this track. Global follows the toolbar \
             mode; Read never writes, Touch writes while held, Latch holds until stop, \
             Write records fader and pan from play to stop, Trim offsets existing points.",
        );
    changed
}

/// One in-progress live-write gesture on a single lane. Several sessions
/// (one per `(track, lane)`) can write at once; they share the batch's
/// pre-gesture project snapshot for a single undo step.
#[derive(Debug, Clone)]
pub(crate) struct AutoWriteSession {
    pub(crate) track_id: u64,
    pub(crate) kind: AutoLaneKind,
    /// Effective write mode (Touch/Latch) the lane started under; a mode
    /// change mid-gesture finalizes the lane.
    pub(crate) mode: crate::timeline::AutoWriteMode,
    pub(crate) start_tick: u64,
    pub(crate) last_write_tick: u64,
    /// [`crate::transport::TransportBar::seeks`] at the last write: another
    /// count now means the playhead jumped instead of playing on.
    pub(crate) seeks: u64,
    pub(crate) last_value: f32,
    /// UI time of the last write into this lane (control or heartbeat).
    pub(crate) last_call: f64,
    /// UI time the control itself last moved (heartbeats excluded).
    pub(crate) last_input: f64,
    /// Driven by a hardware controller (MIDI Learn) rather than the mouse:
    /// a Touch session stays held while its own CCs keep arriving.
    pub(crate) controller: bool,
    /// This lane as it was before the gesture (`None`: no lane existed).
    pub(crate) before_lane: Option<AutomationLane>,
    /// The control's static (un-automated) value before the gesture, for
    /// volume / pan / sends. `None` for plug-in parameters (see `origin`).
    pub(crate) before_static: Option<f32>,
    /// Normalized value the control had before the gesture, when the
    /// caller knows it (plug-in parameters have no project field to read
    /// it back from). Touch returns here when no lane existed.
    pub(crate) origin: Option<f32>,
    /// Trim: the control's value when the gesture started. Points move by
    /// the control's distance from here.
    pub(crate) trim_from: f32,
}

/// How long a hardware controller counts as "still touching" its control
/// after its last CC (matches the MIDI Learn gesture window).
const CONTROLLER_HOLD_SECS: f64 = 0.3;

impl AutoWriteSession {
    fn matches(&self, track_id: u64, kind: &AutoLaneKind) -> bool {
        self.track_id == track_id && self.kind == *kind
    }

    /// Whether the control behind this session is still being touched.
    fn held(&self, pointer_down: bool, ui_time: f64) -> bool {
        if self.controller {
            ui_time - self.last_input <= CONTROLLER_HOLD_SECS
        } else {
            pointer_down
        }
    }
}

impl DawApp {
    /// The write mode in force for `track_id` (or the master bus): its own
    /// override when set, otherwise the global toolbar mode.
    pub(crate) fn effective_auto_mode(&self, track_id: u64) -> crate::timeline::AutoWriteMode {
        let local = if track_id == daw_core::MASTER_BUS_ID {
            self.project.master_automation_mode
        } else {
            self.project
                .track(track_id)
                .and_then(|track| track.automation_mode)
        };
        local.unwrap_or(self.timeline.auto_write_mode)
    }

    /// Whether moving one of `track_id`'s controls right now writes
    /// automation (playing, and its effective mode is not Read).
    pub(crate) fn auto_writes_track(&self, track_id: u64) -> bool {
        self.project.transport.playing
            && self.effective_auto_mode(track_id) != crate::timeline::AutoWriteMode::Read
    }

    /// Records one live automation point before its control's static value
    /// is changed. A new lane reads its own pre-gesture value directly from
    /// the project; only the first lane snapshots the batch for Undo.
    pub(crate) fn note_auto_write(
        &mut self,
        track_id: u64,
        kind: AutoLaneKind,
        value: f32,
        ui_time: f64,
    ) {
        self.note_auto_write_with_snapshot(track_id, kind, value, ui_time, None);
    }

    /// Like [`Self::note_auto_write`] for a hardware controller (MIDI Learn):
    /// its Touch session stays held while CCs keep arriving, independently
    /// of the mouse and of other lanes being written at the same time.
    pub(crate) fn note_auto_write_from_controller(
        &mut self,
        track_id: u64,
        kind: AutoLaneKind,
        value: f32,
        ui_time: f64,
    ) {
        self.note_auto_write_inner(track_id, kind, value, ui_time, None, true, true);
    }

    /// Like [`Self::note_auto_write`] but a new session's pre-gesture state
    /// comes from the caller-supplied pre-widget project (captured before
    /// the fader / knob mutation), so Touch return ramps target the
    /// pre-drag value.
    pub(crate) fn note_auto_write_with_snapshot(
        &mut self,
        track_id: u64,
        kind: AutoLaneKind,
        value: f32,
        ui_time: f64,
        before_snapshot: Option<Project>,
    ) {
        self.note_auto_write_inner(track_id, kind, value, ui_time, before_snapshot, false, true);
    }

    #[allow(clippy::too_many_arguments)]
    fn note_auto_write_inner(
        &mut self,
        track_id: u64,
        kind: AutoLaneKind,
        value: f32,
        ui_time: f64,
        before_snapshot: Option<Project>,
        controller: bool,
        from_input: bool,
    ) {
        use crate::timeline::AutoWriteMode;

        if !self.project.transport.playing {
            self.finish_auto_write(ui_time);
            return;
        }
        let mode = self.effective_auto_mode(track_id);
        let mut existing = self
            .auto_write
            .sessions
            .iter()
            .position(|session| session.matches(track_id, &kind));
        if let Some(index) = existing
            && self.auto_write.sessions[index].mode != mode
        {
            // The lane's mode changed mid-gesture: close what was written.
            self.finish_auto_write_session(index, false);
            existing = None;
        }
        if mode == AutoWriteMode::Read {
            return;
        }
        // Trim moves existing points: with nothing playing on the lane the
        // control just changes its own value, like Read.
        if mode == AutoWriteMode::Trim
            && existing.is_none()
            && !Self::auto_lane_ref(&self.project, track_id, &kind)
                .is_some_and(AutomationLane::is_active)
        {
            return;
        }
        let tick = self.transport.playhead_tick;
        let seeks = self.transport.seeks;
        let restart = existing.is_none();
        let index = if let Some(index) = existing {
            index
        } else {
            let origin = self
                .auto_write
                .pending_origins
                .iter()
                .position(|(origin_track, origin_kind, _)| {
                    *origin_track == track_id && *origin_kind == kind
                })
                .map(|at| self.auto_write.pending_origins.remove(at).2);
            // The first lane of a batch snapshots the whole project once
            // for the batch's single undo step. Later lanes (including a
            // lane re-touched while another stays held) read only their own
            // current lane and static value, with no further project clone.
            let (before_lane, before_static) = if self.edits.batch_open() {
                (
                    Self::auto_lane_ref(&self.project, track_id, &kind).cloned(),
                    Self::auto_static_value(&self.project, track_id, &kind),
                )
            } else {
                let snapshot = before_snapshot.unwrap_or_else(|| self.project.clone());
                let before_lane = Self::auto_lane_ref(&snapshot, track_id, &kind).cloned();
                let before_static = Self::auto_static_value(&snapshot, track_id, &kind);
                self.edits.begin_batch(snapshot);
                (before_lane, before_static)
            };
            self.auto_write.sessions.push(AutoWriteSession {
                track_id,
                kind: kind.clone(),
                mode,
                start_tick: tick,
                last_write_tick: tick,
                seeks,
                last_value: value,
                last_call: ui_time,
                last_input: ui_time,
                controller,
                trim_from: before_static.or(origin).unwrap_or(value),
                before_lane,
                before_static,
                origin,
            });
            self.auto_write.sessions.len() - 1
        };
        // A playhead jump (loop wrap, or a seek either way) closes the
        // current write span cleanly: the finished span is thinned in place
        // below and a new span starts at the jump target, instead of one
        // segment stretching across the discontinuity. Nothing was played
        // between the two, so what the lane holds there is kept.
        let mut split_span: Option<(u64, u64)> = None;
        let (from, to) = {
            let session = &mut self.auto_write.sessions[index];
            let jumped = tick < session.last_write_tick || seeks != session.seeks;
            session.seeks = seeks;
            if jumped {
                split_span = Some((session.start_tick, session.last_write_tick));
                session.start_tick = tick;
                (tick, tick)
            } else {
                (session.last_write_tick, tick)
            }
        };
        // Pre-write boundary anchor: when a span begins (fresh session or
        // after a jump), pin the tick just before it to the
        // underlying (pre-gesture) value, so the span before the gesture
        // keeps sounding exactly as it did — on an existing lane, and
        // just as much on a disabled lane whose stale points are about
        // to be cleared. Without it the first written value would play
        // from the last earlier point (or the song start) instead.
        let pre_anchor = if (restart || split_span.is_some()) && tick > 0 {
            let session = &self.auto_write.sessions[index];
            let underlying = if split_span.is_some() {
                // A seek inside an active write must not clobber the value
                // the lane holds just before the jump's target.
                Self::auto_lane_ref(&self.project, track_id, &kind)
                    .and_then(|lane| lane.value_at(tick - 1))
                    .unwrap_or_else(|| Self::auto_underlying_value(session, tick - 1, value))
            } else {
                Self::auto_underlying_value(session, tick - 1, value)
            };
            Some((tick - 1, underlying))
        } else {
            None
        };
        if let Some(lane) = Self::auto_lane_mut(&mut self.project, track_id, &kind) {
            if restart && !lane.enabled {
                // A switched-off lane was not playing: the control's static
                // value was. Writing into it starts fresh instead of
                // silently re-enabling stale points around the new ones
                // (undoable: the session's `before_lane` keeps them).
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
            let session = &self.auto_write.sessions[index];
            if session.mode == AutoWriteMode::Trim {
                // Rebuild the span from the lane as it was before the
                // gesture, every point moved by the same offset.
                let before = session
                    .before_lane
                    .as_ref()
                    .map_or(&[][..], |lane| lane.points.as_slice());
                let trim = |base: f32| trim_value(&kind, base, session.trim_from, value);
                for point in before.iter().filter(|p| p.tick > from && p.tick <= to) {
                    let at = lane.insert_point(point.tick, trim(point.value));
                    lane.points[at].curve = point.curve;
                }
                if let Some(base) = daw_core::automation_value(before, tick) {
                    lane.insert_point(tick, trim(base));
                }
            } else {
                lane.insert_point(tick, value);
            }
        }
        let session = &mut self.auto_write.sessions[index];
        session.last_write_tick = tick;
        session.last_value = value;
        session.last_call = ui_time;
        if from_input {
            session.last_input = ui_time;
            session.controller = controller;
        }
        // An origin is only meaningful for the write it was queued with:
        // keep only those whose own write is still queued this frame.
        let requests = &self.auto_write.requests;
        self.auto_write
            .pending_origins
            .retain(|(t, k, _)| requests.iter().any(|(rt, rk, _)| rt == t && rk == k));
        if ui_time - self.auto_write.last_sync >= 0.05 {
            self.auto_write.last_sync = ui_time;
            self.sync_sequence_to_engine();
        }
    }

    /// Drains live-write requests queued by widgets this frame, in order.
    pub(crate) fn drain_auto_write_requests(&mut self, ui_time: f64, snapshot: Option<&Project>) {
        while !self.auto_write.requests.is_empty() {
            let (track_id, kind, value) = self.auto_write.requests.remove(0);
            self.note_auto_write_with_snapshot(track_id, kind, value, ui_time, snapshot.cloned());
        }
        // Origins whose write never arrived (mode Read, stopped) are stale.
        self.auto_write.pending_origins.clear();
    }

    /// Per-frame housekeeping for every active lane: Touch finishes a lane
    /// on release (with a return ramp), Latch keeps writing the held value
    /// until playback stops, and everything finalizes when the transport
    /// stops. `pointer_down` is whether the mouse is down: while a Touch
    /// control is held still, widgets stop emitting `changed()` events, so
    /// the heartbeat here keeps writing the held value at the playhead
    /// instead of letting the session time out mid-drag. Hardware
    /// controller sessions are held while their own CCs keep arriving.
    pub(crate) fn poll_auto_write(&mut self, ui_time: f64, pointer_down: bool) {
        use crate::timeline::AutoWriteMode;

        self.arm_write_pass(ui_time);
        if self.auto_write.sessions.is_empty() {
            return;
        }
        if !self.project.transport.playing {
            self.finish_auto_write(ui_time);
            return;
        }
        let mut index = 0;
        while index < self.auto_write.sessions.len() {
            let session = &self.auto_write.sessions[index];
            let (track_id, kind, value) =
                (session.track_id, session.kind.clone(), session.last_value);
            let mode = self.effective_auto_mode(track_id);
            if mode != session.mode {
                // Switched (globally or on this track): finalize plainly.
                self.finish_auto_write_session(index, false);
                continue;
            }
            // Trim follows Touch timing: it offsets only while held.
            let touch = matches!(mode, AutoWriteMode::Touch | AutoWriteMode::Trim);
            let held = session.held(pointer_down, ui_time);
            let due = ui_time - session.last_call >= 0.05;
            let at_playhead = self.transport.playhead_tick == session.last_write_tick;
            let controller = session.controller;
            if touch && !held {
                // Released: finalize this lane now, no grace period.
                self.finish_auto_write_session(index, true);
                continue;
            }
            if touch && at_playhead {
                self.auto_write.sessions[index].last_call = ui_time;
            } else if touch || due {
                // Touch held still, or Latch heartbeat: keep writing the
                // held value at the playhead.
                self.note_auto_write_inner(track_id, kind, value, ui_time, None, controller, false);
            }
            index += 1;
        }
    }

    /// Write mode records every fader and pan (and the master fader) from
    /// play start until stop, whether or not it is touched: each one not
    /// already writing starts a held session at the playhead with the
    /// control's current value, which a later move then replaces. The pass
    /// joins the current batch, so it undoes as one step like Latch.
    fn arm_write_pass(&mut self, ui_time: f64) {
        use crate::timeline::AutoWriteMode;

        if !self.project.transport.playing {
            return;
        }
        let mut arms = Vec::new();
        if self.effective_auto_mode(daw_core::MASTER_BUS_ID) == AutoWriteMode::Write {
            arms.push((
                daw_core::MASTER_BUS_ID,
                AutoLaneKind::Volume,
                self.project.master_volume,
            ));
        }
        for track in &self.project.tracks {
            if track.is_frozen() || self.effective_auto_mode(track.id) != AutoWriteMode::Write {
                continue;
            }
            arms.push((track.id, AutoLaneKind::Volume, track.volume));
            if !track.is_vca() {
                arms.push((track.id, AutoLaneKind::Pan, track.pan));
            }
        }
        for (track_id, kind, value) in arms {
            if !self.auto_write.writing_lane(track_id, &kind) {
                self.note_auto_write_inner(track_id, kind, value, ui_time, None, false, false);
            }
        }
    }

    /// Finalizes every active lane plainly (mode switch, stop, save) and
    /// commits the batch as one undo step.
    pub(crate) fn finish_auto_write(&mut self, _ui_time: f64) {
        while !self.auto_write.sessions.is_empty() {
            let last = self.auto_write.sessions.len() - 1;
            self.finish_auto_write_session(last, false);
        }
    }

    /// Finalizes one lane (Touch release ramps back to the underlying lane
    /// value first). The batch's single undo step is committed when its
    /// last lane finishes.
    fn finish_auto_write_session(&mut self, index: usize, touch_release: bool) {
        if index >= self.auto_write.sessions.len() {
            return;
        }
        let session = self.auto_write.sessions.remove(index);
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
        let had_points = session
            .before_lane
            .as_ref()
            .filter(|lane| lane.enabled)
            .is_some_and(|lane| !lane.points.is_empty());
        if touch_release {
            // Underlying value: what the pre-gesture lane sounded where the
            // return lands (evaluated on the session's `before_lane`, so
            // written points never pollute the ramp target), or the
            // control's pre-gesture value when there was no automation.
            let underlying = Self::auto_underlying_value(&session, return_tick, session.last_value);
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
        if let Some(lane) = Self::auto_lane_mut(&mut self.project, session.track_id, &session.kind)
        {
            // Thin only what was written: the last held value is the
            // segment's endpoint, so the Touch return (outside it) can never
            // thin it away and turn the hold into an early ramp.
            Self::thin_auto_segment(lane, session.start_tick, session.last_write_tick);
        }
        let lane_changed = match (
            session.before_lane.as_ref(),
            Self::auto_lane_ref(&self.project, session.track_id, &session.kind),
        ) {
            (Some(before), Some(after)) => {
                before.enabled != after.enabled || before.points != after.points
            }
            (None, Some(after)) => after.enabled || !after.points.is_empty(),
            (Some(_), None) => true,
            (None, None) => false,
        };
        self.edits.note_batch_change(lane_changed);
        if !self.auto_write.sessions.is_empty() {
            // Other lanes are still writing: the batch commits once, with
            // the last of them.
            self.sync_sequence_to_engine();
            return;
        }
        // The whole write is one step. The slider drag that drove it may
        // also have a drag step pending; the edit log folds it in so the
        // frame commit does not record a second, slightly different step.
        self.commit_write_batch(crate::edit::Sync::SEQUENCE);
    }

    /// The value a lane sounded at `at_tick` before its write gesture: the
    /// pre-gesture lane's value there when it was enabled, otherwise the
    /// control's static pre-gesture value (plug-in parameters: the
    /// queued origin, falling back to `fallback` when unknown).
    fn auto_underlying_value(session: &AutoWriteSession, at_tick: u64, fallback: f32) -> f32 {
        let before_points = session
            .before_lane
            .as_ref()
            .filter(|lane| lane.enabled)
            .map(|lane| lane.points.as_slice())
            .unwrap_or_default();
        if let Some(value) = daw_core::automation_value(before_points, at_tick) {
            return value;
        }
        // Plug-in parameters: back to where the knob was before it was
        // touched. Only when that is unknown does Touch fall back to
        // holding the last value.
        session.before_static.or(session.origin).unwrap_or(fallback)
    }

    /// Static (un-automated) control value in `project`, for lanes whose
    /// control lives in the project model.
    fn auto_static_value(project: &Project, track_id: u64, kind: &AutoLaneKind) -> Option<f32> {
        match kind {
            AutoLaneKind::Volume if track_id == daw_core::MASTER_BUS_ID => {
                Some(project.master_volume)
            }
            AutoLaneKind::Volume => Some(project.track(track_id).map_or(0.8, |t| t.volume)),
            AutoLaneKind::Pan => Some(project.track(track_id).map_or(0.0, |t| t.pan)),
            AutoLaneKind::Send { return_id } => Some(
                project
                    .track(track_id)
                    .map_or(0.0, |t| t.send_level(*return_id)),
            ),
            AutoLaneKind::Param { .. } => None,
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

/// Trim: `base` moved by the control's travel from `from` to `to`. Volume
/// scales by the same gain ratio (a level change in dB), when it started
/// above silence; other lanes shift by the same amount. Clamped to the
/// lane's range.
fn trim_value(kind: &AutoLaneKind, base: f32, from: f32, to: f32) -> f32 {
    match kind {
        AutoLaneKind::Volume if from > 1e-4 => (base * (to / from)).clamp(0.0, 1.5),
        AutoLaneKind::Volume => (base + to - from).clamp(0.0, 1.5),
        AutoLaneKind::Pan => (base + to - from).clamp(-1.0, 1.0),
        AutoLaneKind::Send { .. } | AutoLaneKind::Param { .. } => {
            (base + to - from).clamp(0.0, 1.0)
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
        assert!(!app.auto_write.writing());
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
        app.edits.begin_frame(Some(app.project.clone()));
        app.commit_frame_edits(true, false);
        app.transport.playhead_tick = 0;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.5, 0.0);
        app.project.track_mut(track).unwrap().volume = 0.5;
        app.poll_auto_write(0.2, false);
        assert_eq!(app.edits.undo_len(), 1);
        // Releasing the fader records nothing more.
        app.edits.begin_frame(Some(app.project.clone()));
        app.commit_frame_edits(false, false);
        assert_eq!(app.edits.undo_len(), 1);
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
        app.edits.begin_frame(Some(app.project.clone()));
        app.finish_auto_write(0.02);
        assert_eq!(app.edits.undo_len(), 1, "one step for the whole write");
        let restored = app.edits.undo_project(&app.project).unwrap();
        let lane = &restored.track(track).unwrap().volume_automation;
        assert!(
            !lane.enabled && lane.points.is_empty(),
            "undo must land on the pre-gesture lane"
        );
        assert!(
            app.edits.undo_project(&restored).is_none(),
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
        assert!(app.auto_write.writing(), "latch session persists");
        let lane = &app.project.track(track).unwrap().pan_automation;
        assert!(
            lane.points
                .iter()
                .any(|p| p.tick == 960 && p.value == -0.25)
        );
        // Stopping finalizes (thins) and clears the session.
        app.project.transport.playing = false;
        app.poll_auto_write(0.2, false);
        assert!(!app.auto_write.writing());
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
                app.auto_write.writing(),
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
        assert!(!app.auto_write.writing(), "release finalizes the session");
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
        app.auto_write
            .pending_origins
            .push((track, param_kind(), 0.3));
        app.transport.playhead_tick = 960;
        app.note_auto_write(track, param_kind(), 0.6, 0.0);
        assert!(app.auto_write.pending_origins.is_empty(), "origin consumed");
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
        app.auto_write
            .pending_origins
            .push((track, param_kind(), 0.3));
        app.transport.playhead_tick = 0;
        app.note_auto_write(track, AutoLaneKind::Pan, 0.5, 0.0);
        assert!(app.auto_write.pending_origins.is_empty());
        assert_eq!(app.auto_write.sessions[0].origin, None);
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
        let undone = app.edits.undo_project(&app.project).unwrap();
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
        assert!(!app.auto_write.writing());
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
            assert_eq!(app.edits.undo_len(), 1);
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
            app.auto_write.sessions[0].start_tick, 240,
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

    #[test]
    fn latch_writes_two_lanes_at_once_and_commits_one_undo_step() {
        let (mut app, track) = playing_app(AutoWriteMode::Latch);
        let before = app.project.clone();
        app.transport.playhead_tick = 0;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.4, 0.0);
        app.transport.playhead_tick = 240;
        app.note_auto_write(track, AutoLaneKind::Pan, -0.5, 0.01);
        assert_eq!(app.auto_write.sessions.len(), 2, "second lane joins");
        app.transport.playhead_tick = 480;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.6, 0.02);
        // Both lanes keep writing their held values after release.
        app.transport.playhead_tick = 960;
        app.poll_auto_write(0.2, false);
        assert_eq!(app.auto_write.sessions.len(), 2);
        let t = app.project.track(track).unwrap();
        assert_eq!(
            daw_core::automation_value(&t.volume_automation.points, 960),
            Some(0.6)
        );
        assert_eq!(
            daw_core::automation_value(&t.pan_automation.points, 960),
            Some(-0.5)
        );
        // Stop: both finalize and commit exactly one undo step.
        app.project.transport.playing = false;
        app.poll_auto_write(0.3, false);
        assert!(!app.auto_write.writing());
        assert_eq!(app.edits.undo_len(), 1);
        let restored = app.edits.undo_project(&app.project).unwrap();
        let t = restored.track(track).unwrap();
        let b = before.track(track).unwrap();
        assert_eq!(t.volume_automation, b.volume_automation);
        assert_eq!(t.pan_automation, b.pan_automation);
    }

    #[test]
    fn touch_releases_each_lane_independently() {
        let (mut app, track) = playing_app(AutoWriteMode::Touch);
        let static_volume = app.project.track(track).unwrap().volume;
        let static_pan = app.project.track(track).unwrap().pan;
        // Mouse rides the fader while a hardware knob sweeps pan.
        app.transport.playhead_tick = 0;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.3, 0.0);
        app.note_auto_write_from_controller(track, AutoLaneKind::Pan, 0.7, 0.0);
        app.transport.playhead_tick = 480;
        app.note_auto_write_from_controller(track, AutoLaneKind::Pan, 0.9, 0.1);
        app.poll_auto_write(0.1, true);
        assert_eq!(app.auto_write.sessions.len(), 2);
        // Mouse released; the knob is still moving: only volume returns.
        app.transport.playhead_tick = 720;
        app.note_auto_write_from_controller(track, AutoLaneKind::Pan, 0.8, 0.2);
        app.poll_auto_write(0.2, false);
        assert_eq!(app.auto_write.sessions.len(), 1);
        assert_eq!(app.auto_write.sessions[0].kind, AutoLaneKind::Pan);
        assert_eq!(app.edits.undo_len(), 0, "batch still open");
        let t = app.project.track(track).unwrap();
        assert_eq!(
            daw_core::automation_value(&t.volume_automation.points, 50_000),
            Some(static_volume),
            "volume returned on release"
        );
        // Knob idle past the hold window: pan returns too, one undo step.
        app.transport.playhead_tick = 960;
        app.poll_auto_write(0.6, false);
        assert!(!app.auto_write.writing());
        assert_eq!(app.edits.undo_len(), 1);
        let t = app.project.track(track).unwrap();
        assert_eq!(
            daw_core::automation_value(&t.pan_automation.points, 480),
            Some(0.9)
        );
        assert_eq!(
            daw_core::automation_value(&t.pan_automation.points, 50_000),
            Some(static_pan)
        );
        let restored = app.edits.undo_project(&app.project).unwrap();
        let t = restored.track(track).unwrap();
        assert!(t.volume_automation.points.is_empty() && t.pan_automation.points.is_empty());
    }

    #[test]
    fn retouching_a_lane_inside_a_batch_returns_to_its_own_written_value() {
        // Lane A is still held while lane B is touched twice: B's second
        // touch must ramp back to what B's first touch wrote, not to the
        // pre-batch value.
        let (mut app, track) = playing_app(AutoWriteMode::Touch);
        app.transport.playhead_tick = 0;
        app.note_auto_write_from_controller(track, AutoLaneKind::Volume, 0.2, 0.0);
        app.note_auto_write(track, AutoLaneKind::Pan, 0.5, 0.0);
        app.transport.playhead_tick = 4_000;
        app.note_auto_write(track, AutoLaneKind::Pan, 0.5, 0.05);
        app.note_auto_write_from_controller(track, AutoLaneKind::Volume, 0.2, 0.05);
        app.poll_auto_write(0.06, false); // pan released, volume held
        app.transport.playhead_tick = 1_000;
        app.note_auto_write(track, AutoLaneKind::Pan, -0.5, 0.1);
        app.note_auto_write_from_controller(track, AutoLaneKind::Volume, 0.2, 0.1);
        app.poll_auto_write(0.11, false);
        let pan = &app.project.track(track).unwrap().pan_automation;
        assert_eq!(daw_core::automation_value(&pan.points, 1_000), Some(-0.5));
        let after = daw_core::automation_value(&pan.points, 3_000).unwrap();
        assert!((after - 0.5).abs() < 1e-6, "{after}: {:?}", pan.points);
        app.finish_auto_write(0.2);
        assert_eq!(app.edits.undo_len(), 1);
    }

    #[test]
    fn several_requests_in_one_frame_all_write_with_their_origins() {
        let (mut app, track) = playing_app(AutoWriteMode::Touch);
        let other = AutoLaneKind::Param {
            slot: 1,
            param_id: 8,
            min: 0.0,
            max: 1.0,
            stepped: false,
            name: "Res".to_owned(),
        };
        app.auto_write
            .pending_origins
            .push((track, param_kind(), 0.1));
        app.auto_write
            .pending_origins
            .push((track, other.clone(), 0.2));
        app.auto_write.requests.push((track, param_kind(), 0.7));
        app.auto_write.requests.push((track, other.clone(), 0.8));
        app.transport.playhead_tick = 960;
        app.drain_auto_write_requests(0.0, None);
        assert_eq!(app.auto_write.sessions.len(), 2);
        assert_eq!(app.auto_write.sessions[0].origin, Some(0.1));
        assert_eq!(app.auto_write.sessions[1].origin, Some(0.2));
        assert!(app.auto_write.requests.is_empty());
        assert!(app.auto_write.pending_origins.is_empty());
    }

    #[test]
    fn backward_seek_splits_each_lane_on_its_own() {
        let (mut app, track) = playing_app(AutoWriteMode::Latch);
        app.transport.playhead_tick = 480;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.5, 0.0);
        app.transport.playhead_tick = 960;
        app.note_auto_write(track, AutoLaneKind::Pan, 0.25, 0.01);
        app.note_auto_write(track, AutoLaneKind::Volume, 0.6, 0.01);
        app.transport.playhead_tick = 240;
        app.poll_auto_write(0.2, false);
        for session in &app.auto_write.sessions {
            assert_eq!(session.start_tick, 240, "{:?}", session.kind);
        }
        let t = app.project.track(track).unwrap();
        assert_eq!(
            daw_core::automation_value(&t.volume_automation.points, 960),
            Some(0.6)
        );
        assert_eq!(
            daw_core::automation_value(&t.pan_automation.points, 960),
            Some(0.25)
        );
        assert_eq!(
            daw_core::automation_value(&t.volume_automation.points, 240),
            Some(0.6)
        );
    }

    #[test]
    fn per_track_modes_override_the_global_mode() {
        let (mut app, touch_track) = playing_app(AutoWriteMode::Read);
        let read_track = app.project.add_track("Read").unwrap();
        let latch_track = app.project.add_track("Latch").unwrap();
        app.project.track_mut(touch_track).unwrap().automation_mode = Some(AutoWriteMode::Touch);
        app.project.track_mut(read_track).unwrap().automation_mode = Some(AutoWriteMode::Read);
        app.project.track_mut(latch_track).unwrap().automation_mode = Some(AutoWriteMode::Latch);
        app.transport.playhead_tick = 0;
        app.note_auto_write(touch_track, AutoLaneKind::Volume, 0.3, 0.0);
        app.note_auto_write(read_track, AutoLaneKind::Volume, 0.3, 0.0);
        app.note_auto_write(latch_track, AutoLaneKind::Volume, 0.3, 0.0);
        let writing: Vec<_> = app
            .auto_write
            .sessions
            .iter()
            .map(|s| (s.track_id, s.mode))
            .collect();
        assert_eq!(
            writing,
            vec![
                (touch_track, AutoWriteMode::Touch),
                (latch_track, AutoWriteMode::Latch)
            ]
        );
        assert!(app.auto_writes_track(touch_track));
        assert!(!app.auto_writes_track(read_track));
        // Released: Touch lane finishes, Latch keeps going.
        app.transport.playhead_tick = 480;
        app.poll_auto_write(0.1, false);
        assert_eq!(app.auto_write.sessions.len(), 1);
        assert_eq!(app.auto_write.sessions[0].track_id, latch_track);
        assert!(
            app.project
                .track(read_track)
                .unwrap()
                .volume_automation
                .points
                .is_empty()
        );
        // A global-mode change does not disturb an overridden track.
        app.timeline.auto_write_mode = AutoWriteMode::Touch;
        app.poll_auto_write(0.2, false);
        assert_eq!(app.auto_write.sessions.len(), 1);
        // Switching the track's own mode mid-gesture finalizes its lane.
        app.project.track_mut(latch_track).unwrap().automation_mode = Some(AutoWriteMode::Read);
        app.poll_auto_write(0.3, false);
        assert!(!app.auto_write.writing());
        assert_eq!(app.edits.undo_len(), 1, "one step for the batch");
    }

    #[test]
    fn master_mode_override_and_global_fallback() {
        let (mut app, track) = playing_app(AutoWriteMode::Latch);
        assert_eq!(app.effective_auto_mode(track), AutoWriteMode::Latch);
        assert_eq!(
            app.effective_auto_mode(daw_core::MASTER_BUS_ID),
            AutoWriteMode::Latch
        );
        app.project.master_automation_mode = Some(AutoWriteMode::Read);
        app.note_auto_write(daw_core::MASTER_BUS_ID, AutoLaneKind::Volume, 0.5, 0.0);
        assert!(!app.auto_write.writing(), "master overridden to Read");
        app.note_auto_write(track, AutoLaneKind::Volume, 0.5, 0.0);
        assert!(app.auto_write.writing(), "tracks still follow the toolbar");
    }

    #[test]
    fn automation_modes_persist_and_templates_reset_them() {
        let mut project = daw_core::Project::demo_4bar();
        let track = project.tracks[0].id;
        project.track_mut(track).unwrap().automation_mode = Some(AutoWriteMode::Latch);
        project.master_automation_mode = Some(AutoWriteMode::Touch);
        let loaded = daw_core::Project::from_json(&project.to_json_pretty().unwrap()).unwrap();
        assert_eq!(
            loaded.track(track).unwrap().automation_mode,
            Some(AutoWriteMode::Latch)
        );
        assert_eq!(loaded.master_automation_mode, Some(AutoWriteMode::Touch));
        // Unset modes are not written, so older files stay unchanged.
        let plain = daw_core::Project::demo_4bar().to_json_pretty().unwrap();
        assert!(!plain.contains("automation_mode"));
        let template = loaded.track_template(track).unwrap();
        let mut other = daw_core::Project::demo_4bar();
        let added = other
            .add_track_from_template(&template, None)
            .expect("template adds");
        assert_eq!(other.track(added).unwrap().automation_mode, None);
        assert!(daw_core::unsaved_change(&project, &{
            let mut p = project.clone();
            p.master_automation_mode = None;
            p
        }));
    }

    fn pan_ticks(app: &DawApp, track: u64) -> Vec<u64> {
        app.project
            .track(track)
            .unwrap()
            .pan_automation
            .points
            .iter()
            .map(|p| p.tick)
            .collect()
    }

    #[test]
    fn an_edit_during_a_latch_write_keeps_undo_in_order() {
        let (mut app, track) = playing_app(AutoWriteMode::Latch);
        app.transport.playhead_tick = 0;
        app.note_auto_write(track, AutoLaneKind::Pan, 0.25, 0.0);
        app.transport.playhead_tick = 480;
        app.note_auto_write(track, AutoLaneKind::Pan, -0.25, 0.01);
        // An explicit edit while Latch still holds the value.
        app.edit(crate::edit::Sync::NONE, |app| {
            app.project.add_marker(3_840);
        });
        app.transport.playhead_tick = 960;
        app.poll_auto_write(0.1, false);
        app.project.transport.playing = false;
        app.poll_auto_write(0.2, false);
        assert!(!app.auto_write.writing());
        assert!(pan_ticks(&app, track).iter().any(|&t| t >= 960));

        // Undo walks back in the order things happened.
        app.perform_undo(1.0);
        assert_eq!(app.project.markers.len(), 1, "the marker stays");
        assert!(
            pan_ticks(&app, track).iter().all(|&t| t <= 480),
            "writes after the edit are undone first: {:?}",
            pan_ticks(&app, track)
        );
        assert!(!pan_ticks(&app, track).is_empty());
        app.perform_undo(1.1);
        assert!(app.project.markers.is_empty(), "then the edit");
        assert!(!pan_ticks(&app, track).is_empty());
        app.perform_undo(1.2);
        assert!(pan_ticks(&app, track).is_empty(), "then the first writes");
    }

    #[test]
    fn safe_undo_splits_note_delete_while_latch_fader_is_held() {
        let (mut app, track) = playing_app(AutoWriteMode::Latch);
        let clip = app.project.add_clip(track, "Beat", 0, 1920).unwrap();
        let note = app.project.add_note(track, clip, 65, 90, 0, 120).unwrap();
        app.edits.begin_frame(Some(app.project.clone()));
        app.note_auto_write(track, AutoLaneKind::Pan, 0.25, 0.0);
        app.commit_frame_edits(true, false);
        app.transport.playhead_tick = 480;
        app.note_auto_write(track, AutoLaneKind::Pan, -0.25, 0.01);
        let first = pan_ticks(&app, track);
        assert!(!first.is_empty());

        // Delete is a discrete editor edit while the pointer still owns
        // the live gesture. Latch continues writing after pointer release.
        app.edits.begin_frame(Some(app.project.clone()));
        assert_eq!(app.project.delete_notes(track, clip, &[note]), 1);
        app.commit_frame_edits(true, true);
        app.commit_frame_edits(false, false);
        app.transport.playhead_tick = 960;
        app.poll_auto_write(0.1, false);
        app.project.transport.playing = false;
        app.poll_auto_write(0.2, false);
        let last = pan_ticks(&app, track);
        assert_ne!(last, first);
        app.perform_undo(1.);
        assert_eq!(pan_ticks(&app, track), first);
        assert!(app.project.clip(track, clip).unwrap().notes.is_empty());
        app.perform_undo(1.1);
        assert_eq!(app.project.clip(track, clip).unwrap().notes[0].id, note);
        assert_eq!(pan_ticks(&app, track), first);
        app.perform_undo(1.2);
        assert!(pan_ticks(&app, track).is_empty());
        assert!(!app.edits.can_undo());
        for i in 0..3 {
            app.perform_redo(2.0 + f64::from(i));
        }
        assert_eq!(pan_ticks(&app, track), last);
        assert!(app.project.clip(track, clip).unwrap().notes.is_empty());
    }

    #[test]
    fn a_piano_roll_or_arrangement_edit_during_a_latch_write_keeps_undo_in_order() {
        let (mut app, track) = playing_app(AutoWriteMode::Latch);
        app.transport.playhead_tick = 0;
        app.note_auto_write(track, AutoLaneKind::Pan, 0.25, 0.0);
        app.transport.playhead_tick = 480;
        app.note_auto_write(track, AutoLaneKind::Pan, -0.25, 0.01);
        // A frame-level editor edit (not the `edit` funnel) while Latch holds.
        app.edits.begin_frame(Some(app.project.clone()));
        app.project.add_marker(3_840);
        let _ = app.commit_frame_edits(false, true);
        app.transport.playhead_tick = 960;
        app.poll_auto_write(0.1, false);
        app.project.transport.playing = false;
        app.poll_auto_write(0.2, false);
        assert!(!app.auto_write.writing());

        app.perform_undo(1.0);
        assert_eq!(app.project.markers.len(), 1, "the marker stays");
        assert!(
            pan_ticks(&app, track).iter().all(|&t| t <= 480),
            "writes after the edit are undone first: {:?}",
            pan_ticks(&app, track)
        );
        assert!(!pan_ticks(&app, track).is_empty());
        app.perform_undo(1.1);
        assert!(app.project.markers.is_empty(), "then the edit");
        assert!(!pan_ticks(&app, track).is_empty());
        app.perform_undo(1.2);
        assert!(pan_ticks(&app, track).is_empty(), "then the first writes");
    }

    #[test]
    fn undo_during_a_live_write_takes_back_what_was_written() {
        let (mut app, track) = playing_app(AutoWriteMode::Latch);
        app.transport.playhead_tick = 0;
        app.note_auto_write(track, AutoLaneKind::Pan, 0.25, 0.0);
        app.transport.playhead_tick = 480;
        app.note_auto_write(track, AutoLaneKind::Pan, -0.25, 0.01);
        assert!(app.auto_write.writing());
        let written = pan_ticks(&app, track);
        assert!(!written.is_empty());

        app.perform_undo(1.0);
        assert!(!app.auto_write.writing(), "the write ended");
        assert!(pan_ticks(&app, track).is_empty(), "and was undone");
        app.perform_redo(1.1);
        assert_eq!(pan_ticks(&app, track), written, "redo brings it back");
    }

    fn lane(points: &[(u64, f32)]) -> daw_core::AutomationLane {
        daw_core::AutomationLane {
            enabled: true,
            points: points
                .iter()
                .map(|&(tick, value)| daw_core::AutomationPoint {
                    tick,
                    value,
                    curve: 0.0,
                })
                .collect(),
        }
    }

    #[test]
    fn write_replaces_untouched_lanes_from_play_start_until_stop() {
        let (mut app, track) = playing_app(AutoWriteMode::Write);
        {
            let t = app.project.track_mut(track).unwrap();
            t.volume = 0.5;
            t.pan = 0.25;
            t.volume_automation = lane(&[(0, 0.2), (960, 0.9), (1920, 0.2), (2880, 0.7)]);
        }
        let undo_before = app.edits.undo_len();
        for (i, tick) in [480, 960, 1440, 1920].into_iter().enumerate() {
            app.transport.playhead_tick = tick;
            app.poll_auto_write(i as f64 * 0.1, false);
        }
        assert!(app.auto_write.writing(), "Write holds until stop");
        app.project.transport.playing = false;
        app.poll_auto_write(1.0, false);
        assert!(!app.auto_write.writing());
        let t = app.project.track(track).unwrap();
        let volume = &t.volume_automation;
        // Before play start the lane is untouched.
        assert_eq!(volume.value_at(0), Some(0.2));
        assert!((volume.value_at(479).unwrap() - (0.2 + 0.7 * 479. / 960.)).abs() < 1e-4);
        // From play start to stop the fader's value replaces the old points.
        for tick in [480, 960, 1440, 1920] {
            assert_eq!(volume.value_at(tick), Some(0.5), "volume at {tick}");
        }
        assert!(
            volume
                .points
                .iter()
                .all(|p| p.tick < 480 || p.tick > 1920 || p.value == 0.5)
        );
        // Later points stay.
        assert_eq!(volume.value_at(2880), Some(0.7));
        // The untouched pan control was written too.
        assert!(t.pan_automation.is_active());
        assert_eq!(t.pan_automation.value_at(1440), Some(0.25));
        assert_eq!(
            app.edits.undo_len(),
            undo_before + 1,
            "the pass undoes as one step"
        );
        app.perform_undo(2.0);
        let t = app.project.track(track).unwrap();
        assert_eq!(t.volume_automation.value_at(960), Some(0.9));
        assert!(!t.pan_automation.is_active());
    }

    #[test]
    fn write_holds_a_touched_control_after_release() {
        let (mut app, track) = playing_app(AutoWriteMode::Write);
        app.project.track_mut(track).unwrap().volume = 0.5;
        app.transport.playhead_tick = 0;
        app.poll_auto_write(0.0, false);
        app.transport.playhead_tick = 480;
        app.project.track_mut(track).unwrap().volume = 0.9;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.9, 0.05);
        // Released: Write keeps writing the last value, unlike Touch.
        for (i, tick) in [960, 1440].into_iter().enumerate() {
            app.transport.playhead_tick = tick;
            app.poll_auto_write(0.2 + i as f64 * 0.1, false);
        }
        app.project.transport.playing = false;
        app.poll_auto_write(1.0, false);
        let volume = &app.project.track(track).unwrap().volume_automation;
        assert_eq!(volume.value_at(0), Some(0.5));
        assert_eq!(volume.value_at(480), Some(0.9));
        assert_eq!(volume.value_at(1440), Some(0.9));
    }

    #[test]
    fn write_leaves_tracks_with_their_own_mode_alone() {
        let (mut app, track) = playing_app(AutoWriteMode::Write);
        app.project.track_mut(track).unwrap().automation_mode = Some(AutoWriteMode::Read);
        app.transport.playhead_tick = 0;
        app.poll_auto_write(0.0, false);
        assert!(!app.auto_write.writing_lane(track, &AutoLaneKind::Volume));
        assert!(
            app.auto_write
                .writing_lane(daw_core::MASTER_BUS_ID, &AutoLaneKind::Volume),
            "the master fader follows the global Write mode"
        );
    }

    #[test]
    fn trim_offsets_existing_points_by_the_controls_travel() {
        let (mut app, track) = playing_app(AutoWriteMode::Trim);
        app.timeline.touch_return_ms = 0.0;
        app.project.track_mut(track).unwrap().pan = 0.0;
        app.project.track_mut(track).unwrap().pan_automation =
            lane(&[(0, -0.5), (960, 0.5), (1920, -0.5), (3840, -0.5)]);
        let before = app.project.clone();
        let undo_before = app.edits.undo_len();
        // The pan knob moves from 0.0 to 0.2 and is held there.
        app.project.track_mut(track).unwrap().pan = 0.2;
        app.transport.playhead_tick = 480;
        app.note_auto_write_with_snapshot(track, AutoLaneKind::Pan, 0.2, 0.0, Some(before));
        for (i, tick) in [960, 1440].into_iter().enumerate() {
            app.transport.playhead_tick = tick;
            app.poll_auto_write(0.1 + i as f64 * 0.1, true);
        }
        // Released: the offset glides back to the lane underneath.
        app.poll_auto_write(0.5, false);
        assert!(!app.auto_write.writing());
        let pan = &app.project.track(track).unwrap().pan_automation;
        assert_eq!(pan.value_at(0), Some(-0.5), "before the gesture");
        assert!((pan.value_at(480).unwrap() - 0.2).abs() < 1e-4);
        assert!((pan.value_at(960).unwrap() - 0.7).abs() < 1e-4);
        assert!((pan.value_at(1440).unwrap() - 0.2).abs() < 1e-4);
        assert_eq!(pan.value_at(1920), Some(-0.5), "after the release");
        assert_eq!(pan.value_at(3840), Some(-0.5));
        assert_eq!(app.edits.undo_len(), undo_before + 1);
    }

    #[test]
    fn trim_without_automation_leaves_the_lane_empty() {
        let (mut app, track) = playing_app(AutoWriteMode::Trim);
        app.transport.playhead_tick = 480;
        app.note_auto_write(track, AutoLaneKind::Volume, 0.3, 0.0);
        assert!(!app.auto_write.writing());
        assert!(
            app.project
                .track(track)
                .unwrap()
                .volume_automation
                .points
                .is_empty()
        );
    }

    #[test]
    fn trim_scales_volume_by_the_fader_gain_ratio() {
        // Raising the fader 6 dB doubles every point's gain.
        assert!((trim_value(&AutoLaneKind::Volume, 0.4, 0.5, 1.0) - 0.8).abs() < 1e-6);
        assert_eq!(trim_value(&AutoLaneKind::Volume, 1.2, 0.5, 1.0), 1.5);
        assert_eq!(trim_value(&AutoLaneKind::Volume, 0.1, 0.0, 0.2), 0.3);
        assert_eq!(trim_value(&AutoLaneKind::Pan, 0.9, 0.0, 0.5), 1.0);
    }

    /// A seek while a lane is being written skips the part in between: it
    /// was never played, so its automation stays.
    #[test]
    fn jumping_ahead_keeps_the_automation_that_was_skipped() {
        let points = [
            (0, 0.2),
            (10_000, 0.4),
            (20_000, 0.9),
            (30_000, 0.1),
            (60_000, 0.9),
        ];
        for mode in [
            AutoWriteMode::Touch,
            AutoWriteMode::Latch,
            AutoWriteMode::Write,
        ] {
            let (mut app, track) = playing_app(mode);
            app.project.track_mut(track).unwrap().volume_automation = lane(&points);
            app.transport.playhead_tick = 480;
            app.note_auto_write(track, AutoLaneKind::Volume, 0.5, 0.0);
            app.transport.playhead_tick = 960;
            app.poll_auto_write(0.1, true);
            // The seek behind the ruler, markers and Go to Bar.
            app.transport
                .issue_seek_tick(50_000, &mut app.project.transport, None);
            app.poll_auto_write(0.2, true);
            app.transport.playhead_tick = 50_400;
            app.poll_auto_write(0.3, true);
            app.finish_auto_write(0.4);

            let lane = &app.project.track(track).unwrap().volume_automation;
            for (tick, value) in points {
                assert!(
                    lane.points
                        .iter()
                        .any(|p| p.tick == tick && p.value == value),
                    "{mode:?} lost the point at {tick}: {:?}",
                    lane.points
                );
            }
            // Both spans were written, and the second did not start early.
            for tick in [480, 960, 50_000, 50_400] {
                assert_eq!(lane.value_at(tick), Some(0.5), "{mode:?} at {tick}");
            }
            let before_jump = lane.value_at(49_999).unwrap();
            assert!(
                (before_jump - 0.5).abs() > 1e-3,
                "{mode:?}: the lane before the target kept its own value"
            );
            app.perform_undo(1.0);
            assert_eq!(
                app.project
                    .track(track)
                    .unwrap()
                    .volume_automation
                    .points
                    .len(),
                points.len(),
                "{mode:?}: one undo step"
            );
        }
    }
}
