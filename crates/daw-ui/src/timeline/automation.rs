use super::*;

/// Empty lane returned for a send that has no stored points yet.
static EMPTY_AUTOMATION_LANE: daw_core::AutomationLane = daw_core::AutomationLane {
    enabled: false,
    points: Vec::new(),
};

/// Master plug-in parameter lane by stable `(slot, param_id)`.
fn master_param_lane(
    project: &daw_core::Project,
    slot: u8,
    param_id: u32,
) -> Option<&daw_core::ParamLane> {
    project
        .master_param_automation
        .iter()
        .find(|p| p.slot == slot && p.param_id == param_id)
}

/// Every automation lane available on a target (master only has volume and
/// master insert parameters).
pub(super) fn target_all(project: &daw_core::Project, target: LaneTarget) -> Vec<AutoParam> {
    match target {
        LaneTarget::Master => {
            let mut lanes = vec![AutoParam::Volume];
            lanes.extend(
                project
                    .master_param_automation
                    .iter()
                    .map(|p| AutoParam::Plugin {
                        slot: p.slot,
                        param_id: p.param_id,
                    }),
            );
            lanes
        }
        LaneTarget::Track(id) => project
            .track(id)
            .map_or_else(Vec::new, |track| AutoParam::all(project, track)),
    }
}

fn lane_exists(project: &daw_core::Project, target: LaneTarget, param: AutoParam) -> bool {
    match target {
        LaneTarget::Master => match param {
            AutoParam::Volume => true,
            AutoParam::Plugin { slot, param_id } => {
                master_param_lane(project, slot, param_id).is_some()
            }
            AutoParam::Pan | AutoParam::Send { .. } => false,
        },
        LaneTarget::Track(id) => project
            .track(id)
            .is_some_and(|track| param.exists(project, track)),
    }
}

pub(super) fn lane_title(
    project: &daw_core::Project,
    target: LaneTarget,
    param: AutoParam,
) -> String {
    match target {
        LaneTarget::Master => match param {
            AutoParam::Volume => "Master Volume".to_owned(),
            AutoParam::Plugin { slot, param_id } => master_param_lane(project, slot, param_id)
                .map_or_else(|| "Master Parameter".to_owned(), |p| p.name.clone()),
            AutoParam::Pan | AutoParam::Send { .. } => "Master".to_owned(),
        },
        LaneTarget::Track(id) => project.track(id).map_or_else(
            || "Automation".to_owned(),
            |track| param.title(project, track),
        ),
    }
}

fn lane_range(
    project: &daw_core::Project,
    target: LaneTarget,
    param: AutoParam,
) -> (f64, f64, bool) {
    if target == LaneTarget::Master
        && let AutoParam::Plugin { slot, param_id } = param
    {
        return master_param_lane(project, slot, param_id)
            .map_or((0.0, 1.0, false), |p| (p.min, p.max, p.stepped));
    }
    if target == LaneTarget::Master && param == AutoParam::Volume {
        return (0.0, 1.5, false);
    }
    project
        .track(target.id())
        .map_or((0.0, 1.0, false), |track| param.range(track))
}

fn lane_static_value(project: &daw_core::Project, target: LaneTarget, param: AutoParam) -> f32 {
    if target == LaneTarget::Master {
        return match param {
            AutoParam::Volume => project.master_volume,
            AutoParam::Plugin { .. } => 0.5,
            AutoParam::Pan | AutoParam::Send { .. } => 0.0,
        };
    }
    project
        .track(target.id())
        .map_or(0.0, |track| param.static_value(track))
}

/// Read-only lane lookup for a track or the master bus.
pub(super) fn lane_ref(
    project: &daw_core::Project,
    target: LaneTarget,
    param: AutoParam,
) -> Option<&daw_core::AutomationLane> {
    match target {
        LaneTarget::Master => match param {
            AutoParam::Volume => Some(&project.master_volume_automation),
            AutoParam::Plugin { slot, param_id } => {
                master_param_lane(project, slot, param_id).map(|p| &p.lane)
            }
            AutoParam::Pan | AutoParam::Send { .. } => None,
        },
        LaneTarget::Track(track_id) => {
            let track = project.track(track_id)?;
            Some(match param {
                AutoParam::Volume => &track.volume_automation,
                AutoParam::Pan => &track.pan_automation,
                AutoParam::Send { return_id } => track
                    .send_automation
                    .iter()
                    .find(|send| send.return_id == return_id)
                    .map_or(&EMPTY_AUTOMATION_LANE, |send| &send.lane),
                AutoParam::Plugin { slot, param_id } => {
                    &track
                        .param_automation
                        .iter()
                        .find(|p| p.slot == slot && p.param_id == param_id)?
                        .lane
                }
            })
        }
    }
}

/// Mutable lane lookup for a track or the master bus. Send lanes and
/// master plug-in lanes are created on first edit.
pub(super) fn lane_mut(
    project: &mut daw_core::Project,
    target: LaneTarget,
    param: AutoParam,
) -> Option<&mut daw_core::AutomationLane> {
    match target {
        LaneTarget::Master => match param {
            AutoParam::Volume => Some(&mut project.master_volume_automation),
            AutoParam::Plugin { slot, param_id } => {
                let existing = project
                    .master_param_automation
                    .iter()
                    .position(|p| p.slot == slot && p.param_id == param_id);
                if let Some(index) = existing {
                    return Some(&mut project.master_param_automation[index].lane);
                }
                if project.master_param_automation.len() >= daw_core::MAX_PARAM_LANES {
                    return None;
                }
                project.master_param_automation.push(daw_core::ParamLane {
                    plugin_uid: 0,
                    slot,
                    param_id,
                    name: "Parameter".to_owned(),
                    min: 0.0,
                    max: 1.0,
                    stepped: false,
                    lane: daw_core::AutomationLane::default(),
                });
                Some(&mut project.master_param_automation.last_mut().unwrap().lane)
            }
            AutoParam::Pan | AutoParam::Send { .. } => None,
        },
        LaneTarget::Track(track_id) => {
            if let AutoParam::Send { return_id } = param
                && !project.send_targets(track_id).contains(&return_id)
            {
                return None;
            }
            let track = project.track_mut(track_id)?;
            Some(match param {
                AutoParam::Volume => &mut track.volume_automation,
                AutoParam::Pan => &mut track.pan_automation,
                AutoParam::Send { return_id } => {
                    let existing = track
                        .send_automation
                        .iter()
                        .position(|send| send.return_id == return_id);
                    if let Some(index) = existing {
                        return Some(&mut track.send_automation[index].lane);
                    }
                    if track.send_automation.len() >= daw_core::MAX_RETURNS {
                        return None;
                    }
                    track.send_automation.push(daw_core::SendLane {
                        return_id,
                        lane: daw_core::AutomationLane::default(),
                    });
                    &mut track.send_automation.last_mut().unwrap().lane
                }
                AutoParam::Plugin { slot, param_id } => {
                    let existing = track
                        .param_automation
                        .iter()
                        .position(|param| param.slot == slot && param.param_id == param_id);
                    if let Some(index) = existing {
                        return Some(&mut track.param_automation[index].lane);
                    }
                    if track.param_automation.len() >= daw_core::MAX_PARAM_LANES {
                        return None;
                    }
                    track.param_automation.push(daw_core::ParamLane {
                        plugin_uid: 0,
                        slot,
                        param_id,
                        name: "Parameter".to_owned(),
                        min: 0.0,
                        max: 1.0,
                        stepped: false,
                        lane: daw_core::AutomationLane::default(),
                    });
                    &mut track.param_automation.last_mut().unwrap().lane
                }
            })
        }
    }
}

/// Plug-in parameter lanes draw in violet.
const PLUGIN_LANE_COLOR: egui::Color32 = theme::role::AUTO_PARAM;

impl AutoParam {
    /// Every lane the track can show, in menu / cycling order.
    pub(super) fn all(project: &daw_core::Project, track: &daw_core::Track) -> Vec<AutoParam> {
        let mut lanes = vec![Self::Volume, Self::Pan];
        if !track.is_return() {
            // Only returns a send could reach without closing a routing cycle.
            lanes.extend(
                project
                    .send_targets(track.id)
                    .into_iter()
                    .map(|return_id| Self::Send { return_id }),
            );
        }
        lanes.extend(track.param_automation.iter().map(|p| Self::Plugin {
            slot: p.slot,
            param_id: p.param_id,
        }));
        lanes
    }

    /// Whether this lane still exists on `track`.
    pub(super) fn exists(self, project: &daw_core::Project, track: &daw_core::Track) -> bool {
        match self {
            Self::Plugin { .. } => self.param_lane(track).is_some(),
            Self::Send { return_id } => {
                project
                    .track(return_id)
                    .is_some_and(daw_core::Track::is_return)
                    && project.send_targets(track.id).contains(&return_id)
            }
            _ => true,
        }
    }

    pub(super) fn param_lane(self, track: &daw_core::Track) -> Option<&daw_core::ParamLane> {
        match self {
            Self::Plugin { slot, param_id } => track
                .param_automation
                .iter()
                .find(|p| p.slot == slot && p.param_id == param_id),
            _ => None,
        }
    }

    pub(super) fn title(self, project: &daw_core::Project, track: &daw_core::Track) -> String {
        match self {
            Self::Volume => "Volume".to_owned(),
            Self::Pan => "Pan".to_owned(),
            Self::Send { return_id } => project
                .track(return_id)
                .map_or_else(|| "Send".to_owned(), |t| format!("Send → {}", t.name)),
            Self::Plugin { .. } => self
                .param_lane(track)
                .map_or_else(|| "Parameter".to_owned(), |p| p.name.clone()),
        }
    }

    pub(super) fn color(self) -> egui::Color32 {
        match self {
            Self::Volume => theme::role::AUTO_VOLUME,
            Self::Pan => theme::role::AUTO_PAN,
            Self::Send { .. } => theme::role::MONITOR,
            Self::Plugin { .. } => PLUGIN_LANE_COLOR,
        }
    }

    pub(super) fn lane(self, track: &daw_core::Track) -> &daw_core::AutomationLane {
        match self {
            Self::Volume => &track.volume_automation,
            Self::Pan => &track.pan_automation,
            Self::Send { return_id } => track
                .send_automation
                .iter()
                .find(|send| send.return_id == return_id)
                .map_or(&EMPTY_AUTOMATION_LANE, |send| &send.lane),
            Self::Plugin { slot, param_id } => {
                &track
                    .param_automation
                    .iter()
                    .find(|p| p.slot == slot && p.param_id == param_id)
                    .expect("lane checked to exist before draw")
                    .lane
            }
        }
    }

    pub(super) fn lane_mut(self, track: &mut daw_core::Track) -> &mut daw_core::AutomationLane {
        match self {
            Self::Volume => &mut track.volume_automation,
            Self::Pan => &mut track.pan_automation,
            Self::Send { return_id } => {
                if let Some(index) = track
                    .send_automation
                    .iter()
                    .position(|send| send.return_id == return_id)
                {
                    return &mut track.send_automation[index].lane;
                }
                track.send_automation.push(daw_core::SendLane {
                    return_id,
                    lane: daw_core::AutomationLane::default(),
                });
                &mut track.send_automation.last_mut().unwrap().lane
            }
            Self::Plugin { slot, param_id } => {
                &mut track
                    .param_automation
                    .iter_mut()
                    .find(|p| p.slot == slot && p.param_id == param_id)
                    .expect("lane checked to exist before draw")
                    .lane
            }
        }
    }

    /// Lane height fraction (`0..=1`) for a parameter value.
    pub(super) fn norm_of(self, value: f32) -> f32 {
        match self {
            Self::Volume => crate::mixer::gain_to_fader(value),
            Self::Pan => (value.clamp(-1.0, 1.0) + 1.0) * 0.5,
            Self::Send { .. } => value.clamp(0.0, 1.0),
            Self::Plugin { .. } => value.clamp(0.0, 1.0),
        }
    }

    fn value_from_norm(self, norm: f32) -> f32 {
        let norm = norm.clamp(0.0, 1.0);
        match self {
            Self::Volume => crate::mixer::fader_to_gain(norm),
            Self::Pan => {
                let pan = norm * 2.0 - 1.0;
                // Snap to center within 2 %.
                if pan.abs() < 0.02 { 0.0 } else { pan }
            }
            Self::Send { .. } | Self::Plugin { .. } => norm,
        }
    }

    /// `range` is the plug-in parameter's `(min, max, stepped)` for plug-in lanes.
    pub(super) fn format(self, value: f32, range: (f64, f64, bool)) -> String {
        match self {
            Self::Volume => crate::mixer::format_db(value),
            Self::Pan => crate::mixer::format_pan(value),
            Self::Send { .. } => format!("{:.0}%", value.clamp(0.0, 1.0) * 100.0),
            Self::Plugin { .. } => {
                let (min, max, stepped) = range;
                let v = min + f64::from(value.clamp(0.0, 1.0)) * (max - min);
                if stepped || v.abs() >= 100.0 {
                    format!("{v:.0}")
                } else if v.abs() >= 10.0 {
                    format!("{v:.1}")
                } else {
                    format!("{v:.2}")
                }
            }
        }
    }

    pub(super) fn range(self, track: &daw_core::Track) -> (f64, f64, bool) {
        match self {
            Self::Send { .. } => (0.0, 1.0, false),
            _ => self
                .param_lane(track)
                .map_or((0.0, 1.0, false), |p| (p.min, p.max, p.stepped)),
        }
    }

    /// The fader / knob value the lane falls back to.
    fn static_value(self, track: &daw_core::Track) -> f32 {
        match self {
            Self::Volume => track.volume,
            Self::Pan => track.pan,
            Self::Send { return_id } => track.send_level(return_id),
            Self::Plugin { .. } => 0.5,
        }
    }
}

/// A lane name cut to fit the automation chip.
fn chip_name(name: &str) -> String {
    let mut chars = name.chars();
    let short: String = chars.by_ref().take(8).collect();
    if chars.next().is_some() {
        format!("{short}…")
    } else {
        short
    }
}

impl TimelineView {
    /// A track's volume or pan automation, drawn over its (dimmed) clips and edited with the
    /// mouse: click adds a point, drag moves it, Alt+drag a segment bends it, double-click
    /// deletes a point, right-click for more. The chip at the left switches the parameter
    /// and turns the lane between Read and Off.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn automation_lane(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        target: LaneTarget,
        param: AutoParam,
        lane_rect: egui::Rect,
        lane_resp: &egui::Response,
        px_per_tick: f32,
        meter: &daw_core::SignatureMap,
        out: &mut TimelineOutput,
    ) {
        let track_id = target.id();
        if !lane_exists(project, target, param) {
            self.close_target_lane(target, param);
            return;
        }
        let title = lane_title(project, target, param);
        let range = lane_range(project, target, param);
        let visible = lane_rect.intersect(ui.clip_rect());
        if !visible.is_positive() {
            return;
        }
        let painter = ui.painter_at(lane_rect);
        let inner = lane_rect.shrink2(egui::vec2(0.0, 6.0));
        let y_of = |value: f32| inner.bottom() - inner.height() * param.norm_of(value);
        let value_at_y =
            |y: f32| param.value_from_norm((inner.bottom() - y) / inner.height().max(1.0));
        let x_of = |tick: u64| lane_rect.left() + tick as f32 * px_per_tick;
        let tick_at_x = |x: f32| ((x - lane_rect.left()).max(0.0) / px_per_tick).round() as u64;
        let point_hit = |lane: &daw_core::AutomationLane, pos: egui::Pos2| {
            lane.points
                .iter()
                .position(|p| egui::pos2(x_of(p.tick), y_of(p.value)).distance(pos) <= 7.0)
        };

        // Parameter / mode chip at the visible left edge.
        let chip = egui::Rect::from_min_size(
            egui::pos2(visible.left() + 6.0, lane_rect.top() + 4.0),
            egui::vec2(132.0, 18.0),
        );
        let (name_rect, mode_rect) = chip.split_left_right_at_x(chip.left() + 84.0);
        let id = ui
            .scope_id()
            .with(("automation_chip", track_id, format!("{param:?}")));
        let name_resp = ui
            .interact(name_rect, id.with("param"), egui::Sense::click())
            .on_hover_text(if matches!(param, AutoParam::Plugin { .. }) {
                format!("{title}: click for the next automation lane")
            } else {
                "Switch to the next automation lane (volume, pan, plug-in parameters)".to_owned()
            });
        let mode_resp = ui
            .interact(mode_rect, id.with("mode"), egui::Sense::click())
            .on_hover_text("Read: the lane drives the track · Off: the fader / knob does");
        name_resp.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{title} automation"))
        });
        let enabled = lane_ref(project, target, param).is_some_and(|lane| lane.enabled);
        mode_resp.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Button, true, enabled, "Read automation")
        });
        if name_resp.clicked() {
            // Cycle this lane to the next parameter (closing it if that lane
            // is already open below).
            let all = target_all(project, target);
            let next = all
                .iter()
                .position(|p| *p == param)
                .map_or(all.first().copied().unwrap_or(param), |at| {
                    all[(at + 1) % all.len()]
                });
            match target {
                LaneTarget::Track(id) => {
                    let mut remove_track = false;
                    if let Some(params) = self.automation_lanes.get_mut(&id) {
                        if params.contains(&next) {
                            params.retain(|p| *p != param);
                        } else if let Some(slot) = params.iter_mut().find(|p| **p == param) {
                            *slot = next;
                        }
                        remove_track = params.is_empty();
                    }
                    if remove_track {
                        self.automation_lanes.remove(&id);
                    }
                }
                LaneTarget::Master => {
                    if self.master_auto_lanes.contains(&next) {
                        self.master_auto_lanes.retain(|p| *p != param);
                    } else if let Some(slot) =
                        self.master_auto_lanes.iter_mut().find(|p| **p == param)
                    {
                        *slot = next;
                    }
                    if self.master_auto_lanes.is_empty() {
                        self.show_master_automation = false;
                    }
                }
            }
        }
        if mode_resp.clicked()
            && let Some(lane) = lane_mut(project, target, param)
        {
            lane.enabled = !lane.enabled;
            out.sequence_dirty = true;
            out.discrete_edited = true;
        }
        let pos = lane_resp
            .interact_pointer_pos()
            .or_else(|| lane_resp.hover_pos());
        let press_origin = ui.input(|i| i.pointer.press_origin());
        let on_chip = name_resp.hovered()
            || mode_resp.hovered()
            || pos.is_some_and(|p| chip.contains(p))
            || press_origin.is_some_and(|p| chip.contains(p));

        // Editing.
        let lane = lane_ref(project, target, param).unwrap_or(&EMPTY_AUTOMATION_LANE);
        let hovered_point = pos.filter(|_| !on_chip).and_then(|p| point_hit(lane, p));
        if hovered_point.is_some()
            || self
                .auto_drag
                .is_some_and(|d| d.track_id == track_id && d.bend.is_none())
        {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        } else if lane_resp.hovered() && !on_chip {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        let mut changed = false;
        if !on_chip && lane_resp.double_clicked() {
            if let Some(index) = hovered_point {
                if let Some(lane) = lane_mut(project, target, param) {
                    lane.points.remove(index);
                }
                changed = true;
            }
        } else if !on_chip
            && lane_resp.drag_started()
            && let Some(press) = press_origin
        {
            let alt = ui.input(|i| i.modifiers.alt);
            let lane = lane_mut(project, target, param).expect("lane exists and is mutable");
            let tick = tick_at_x(press.x);
            if let Some(index) = point_hit(lane, press) {
                self.auto_drag = Some(AutoDrag {
                    track_id,
                    param,
                    index,
                    bend: None,
                });
            } else if alt {
                let index = lane.points.partition_point(|p| p.tick <= tick);
                if index > 0 && index < lane.points.len() {
                    let curve = lane.points[index - 1].curve;
                    self.auto_drag = Some(AutoDrag {
                        track_id,
                        param,
                        index: index - 1,
                        bend: Some((curve, press.y)),
                    });
                }
            } else {
                if lane.points.is_empty() {
                    lane.enabled = true;
                }
                // The drag that follows records the new point as one undo step.
                let index = lane.insert_point(meter.snap(tick, self.snap), value_at_y(press.y));
                self.auto_drag = Some(AutoDrag {
                    track_id,
                    param,
                    index,
                    bend: None,
                });
                out.sequence_dirty = true;
            }
        } else if !on_chip
            && lane_resp.clicked()
            && hovered_point.is_none()
            && let Some(pos) = pos
        {
            let lane = lane_mut(project, target, param).expect("lane exists and is mutable");
            if lane.points.is_empty() {
                lane.enabled = true;
            }
            lane.insert_point(meter.snap(tick_at_x(pos.x), self.snap), value_at_y(pos.y));
            changed = true;
        } else if !on_chip && lane_resp.secondary_clicked() {
            self.auto_menu = Some((track_id, param, hovered_point));
        }

        if let Some(drag) = self
            .auto_drag
            .filter(|d| d.track_id == track_id && d.param == param)
        {
            let lane = lane_mut(project, target, param).expect("lane exists and is mutable");
            if let Some(pointer) = ui.input(|i| i.pointer.interact_pos())
                && drag.index < lane.points.len()
            {
                match drag.bend {
                    Some((start_curve, start_y)) => {
                        if let Some(next) = lane.points.get(drag.index + 1).copied() {
                            let rising = next.value >= lane.points[drag.index].value;
                            let up = (start_y - pointer.y) / 50.0;
                            let curve =
                                (start_curve + if rising { -up } else { up }).clamp(-1.0, 1.0);
                            lane.points[drag.index].curve = curve;
                            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
                            egui::Tooltip::always_open(
                                ui.ctx().clone(),
                                ui.layer_id(),
                                egui::Id::unique("automation_drag_tip"),
                                egui::PopupAnchor::Pointer,
                            )
                            .show(|ui| {
                                let label = if curve.abs() < 0.01 {
                                    "Linear".to_owned()
                                } else {
                                    format!("Curve {:+.0}%", curve * 100.0)
                                };
                                ui.label(label);
                            });
                        }
                    }
                    None => {
                        let low = if drag.index == 0 {
                            0
                        } else {
                            lane.points[drag.index - 1].tick + 1
                        };
                        let high = lane
                            .points
                            .get(drag.index + 1)
                            .map_or(u64::MAX, |p| p.tick.saturating_sub(1));
                        let tick = meter
                            .snap(tick_at_x(pointer.x), self.snap)
                            .clamp(low, high.max(low));
                        let value = value_at_y(pointer.y.clamp(inner.top(), inner.bottom()));
                        let point = &mut lane.points[drag.index];
                        point.tick = tick;
                        point.value = value;
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                        egui::Tooltip::always_open(
                            ui.ctx().clone(),
                            ui.layer_id(),
                            egui::Id::unique("automation_drag_tip"),
                            egui::PopupAnchor::Pointer,
                        )
                        .show(|ui| {
                            ui.label(format!("{title} {}", param.format(value, range)));
                        });
                    }
                }
                out.sequence_dirty = true;
            }
            if ui.input(|i| i.pointer.primary_down()) {
                out.gesture_active = true;
            } else {
                self.auto_drag = None;
                out.discrete_edited = true;
            }
        }

        if self
            .auto_menu
            .is_some_and(|(t, p, _)| t == track_id && p == param)
        {
            let point = self.auto_menu.and_then(|(_, _, p)| p);
            lane_resp.context_menu(|ui| {
                if let Some(lane) = lane_mut(project, target, param) {
                    if let Some(index) = point.filter(|&i| i < lane.points.len()) {
                        if ui.button("Delete Point").clicked() {
                            lane.points.remove(index);
                            changed = true;
                            ui.close();
                        }
                        let bent = lane.points.get(index).is_some_and(|p| p.curve != 0.0);
                        if ui
                            .add_enabled(bent, egui::Button::new("Straighten Curve"))
                            .clicked()
                        {
                            lane.points[index].curve = 0.0;
                            changed = true;
                            ui.close();
                        }
                        ui.separator();
                    }
                    let mut read = lane.enabled;
                    if ui
                        .checkbox(&mut read, "Read (the lane drives the parameter)")
                        .changed()
                    {
                        lane.enabled = read;
                        changed = true;
                    }
                    if ui
                        .add_enabled(
                            !lane.points.is_empty(),
                            egui::Button::new(format!("Clear {title} Automation")),
                        )
                        .clicked()
                    {
                        lane.points.clear();
                        // Clearing the points also clears Read, so an emptied lane
                        // does not keep driving the parameter.
                        lane.enabled = false;
                        changed = true;
                        ui.close();
                    }
                }
                ui.separator();
                let others: Vec<(AutoParam, String)> = target_all(project, target)
                    .into_iter()
                    .filter(|p| *p != param)
                    .map(|p| (p, lane_title(project, target, p)))
                    .collect();
                for (other, other_title) in others {
                    if ui
                        .button(format!("Show {other_title} Automation"))
                        .clicked()
                    {
                        match target {
                            LaneTarget::Track(id) => {
                                let lanes = self.automation_lanes.entry(id).or_default();
                                if !lanes.contains(&other) {
                                    lanes.push(other);
                                }
                            }
                            LaneTarget::Master => {
                                self.show_master_automation = true;
                                if !self.master_auto_lanes.contains(&other) {
                                    self.master_auto_lanes.push(other);
                                }
                            }
                        }
                        ui.close();
                    }
                }
                if let AutoParam::Plugin { slot, param_id } = param
                    && ui.button(format!("Remove {title} Lane")).clicked()
                {
                    // Stable (slot, param_id) keys: sibling open lanes need
                    // no index remapping after this removal.
                    match target {
                        LaneTarget::Track(id) => {
                            if let Some(track) = project.track_mut(id)
                                && let Some(at) = track
                                    .param_automation
                                    .iter()
                                    .position(|p| p.slot == slot && p.param_id == param_id)
                            {
                                track.param_automation.remove(at);
                            }
                        }
                        LaneTarget::Master => {
                            if let Some(at) = project
                                .master_param_automation
                                .iter()
                                .position(|p| p.slot == slot && p.param_id == param_id)
                            {
                                project.master_param_automation.remove(at);
                            }
                        }
                    }
                    self.close_target_lane(target, param);
                    match target {
                        LaneTarget::Track(id) => {
                            let lanes = self.automation_lanes.entry(id).or_default();
                            if !lanes.contains(&AutoParam::Volume) {
                                lanes.push(AutoParam::Volume);
                            }
                        }
                        LaneTarget::Master => {
                            if self.master_auto_lanes.is_empty() {
                                self.master_auto_lanes.push(AutoParam::Volume);
                            }
                        }
                    }
                    self.auto_drag = None;
                    out.sequence_dirty = true;
                    out.discrete_edited = true;
                    ui.close();
                    return;
                }
                if ui.button("Hide Automation").clicked() {
                    self.close_target_lane(target, param);
                    ui.close();
                }
            });
            if !lane_resp.context_menu_opened() {
                self.auto_menu = None;
            }
        }
        if changed {
            out.sequence_dirty = true;
            out.discrete_edited = true;
        }

        // The lane menu can remove this lane.
        if !lane_exists(project, target, param) {
            return;
        }

        // Painting: dim the clips, then the curve on top.
        let lane = lane_ref(project, target, param).unwrap_or(&EMPTY_AUTOMATION_LANE);
        let color = if lane.enabled {
            param.color()
        } else {
            theme::palette::TEXT_FAINT
        };
        painter.rect_filled(lane_rect, 0.0, theme::alpha(theme::palette::SHADOW, 120));
        let reference = match param {
            AutoParam::Volume => 1.0,
            AutoParam::Pan => 0.0,
            AutoParam::Send { .. } => 0.0,
            AutoParam::Plugin { .. } => 0.5,
        };
        painter.hline(
            visible.x_range(),
            y_of(reference),
            egui::Stroke::new(1.0, theme::alpha(theme::palette::HIGHLIGHT, 28)),
        );
        if lane.points.is_empty() {
            let y = y_of(lane_static_value(project, target, param));
            let mut x = visible.left();
            while x < visible.right() {
                painter.hline(
                    x..=(x + 6.0).min(visible.right()),
                    y,
                    egui::Stroke::new(1.5, color.gamma_multiply(0.6)),
                );
                x += 12.0;
            }
            if lane_rect.height() >= 30.0 {
                painter.text(
                    egui::pos2(chip.right() + 10.0, chip.center().y),
                    egui::Align2::LEFT_CENTER,
                    format!(
                        "Click to add {} points · Alt+drag bends a segment",
                        title.to_lowercase()
                    ),
                    egui::FontId::proportional(11.0),
                    theme::palette::TEXT_MUTED,
                );
            }
        } else {
            let mut line = Vec::with_capacity(lane.points.len() * 8 + 2);
            line.push(egui::pos2(
                visible.left().min(x_of(lane.points[0].tick)),
                y_of(lane.points[0].value),
            ));
            for (index, point) in lane.points.iter().enumerate() {
                let start = egui::pos2(x_of(point.tick), y_of(point.value));
                line.push(start);
                if let Some(next) = lane.points.get(index + 1) {
                    let end_x = x_of(next.tick);
                    if point.curve != 0.0 && end_x > visible.left() && start.x < visible.right() {
                        let steps = ((end_x - start.x) / 4.0).clamp(2.0, 48.0) as usize;
                        for step in 1..steps {
                            let t = step as f32 / steps as f32;
                            let value = point.value
                                + (next.value - point.value)
                                    * daw_core::automation_curve(t, point.curve);
                            line.push(egui::pos2(start.x + (end_x - start.x) * t, y_of(value)));
                        }
                    }
                }
            }
            let last = lane.points[lane.points.len() - 1];
            line.push(egui::pos2(
                visible.right().max(x_of(last.tick)),
                y_of(last.value),
            ));
            painter.add(egui::Shape::line(line, egui::Stroke::new(2.0, color)));
            if let Some(drag) = self
                .auto_drag
                .filter(|d| d.track_id == track_id && d.param == param && d.bend.is_some())
                && let (Some(a), Some(b)) =
                    (lane.points.get(drag.index), lane.points.get(drag.index + 1))
            {
                let (x0, x1) = (x_of(a.tick), x_of(b.tick));
                let seg_steps = ((x1 - x0) / 4.0).clamp(2.0, 48.0) as usize;
                let seg: Vec<egui::Pos2> = (0..=seg_steps)
                    .map(|step| {
                        let t = step as f32 / seg_steps as f32;
                        let value =
                            a.value + (b.value - a.value) * daw_core::automation_curve(t, a.curve);
                        egui::pos2(x0 + (x1 - x0) * t, y_of(value))
                    })
                    .collect();
                painter.add(egui::Shape::line(
                    seg,
                    egui::Stroke::new(3.0, theme::palette::HIGHLIGHT),
                ));
            }
            let active = self
                .auto_drag
                .filter(|d| d.track_id == track_id && d.param == param && d.bend.is_none())
                .map(|d| d.index);
            for (index, point) in lane.points.iter().enumerate() {
                let center = egui::pos2(x_of(point.tick), y_of(point.value));
                if !visible.expand(6.0).contains(center) {
                    continue;
                }
                let hot = hovered_point == Some(index) || active == Some(index);
                painter.circle(
                    center,
                    if hot { 5.0 } else { 3.5 },
                    if hot {
                        theme::palette::HIGHLIGHT
                    } else {
                        color
                    },
                    egui::Stroke::new(1.0, theme::alpha(theme::palette::SHADOW, 180)),
                );
            }
            if let Some(index) = hovered_point.filter(|_| self.auto_drag.is_none()) {
                let point = lane.points[index];
                let center = egui::pos2(x_of(point.tick), y_of(point.value));
                painter.text(
                    center + egui::vec2(8.0, -8.0),
                    egui::Align2::LEFT_BOTTOM,
                    param.format(point.value, range),
                    egui::FontId::monospace(10.5),
                    theme::palette::HIGHLIGHT,
                );
            }
        }

        // Chip on top of everything.
        let chip_painter = ui.painter();
        chip_painter.rect(
            chip,
            4.0,
            theme::palette::BG2,
            egui::Stroke::new(1.0, theme::palette::BORDER),
            egui::StrokeKind::Inside,
        );
        if name_resp.hovered() {
            chip_painter.rect_filled(name_rect.shrink(1.0), 3.0, theme::palette::BG4);
        }
        chip_painter.text(
            name_rect.center(),
            egui::Align2::CENTER_CENTER,
            format!("{} ▾", chip_name(&title)),
            egui::FontId::proportional(11.0),
            param.color(),
        );
        let mode_fill = if lane.enabled {
            param.color().gamma_multiply(0.85)
        } else {
            theme::palette::BG3
        };
        chip_painter.rect_filled(mode_rect.shrink(2.0), 3.0, mode_fill);
        chip_painter.text(
            mode_rect.center(),
            egui::Align2::CENTER_CENTER,
            if lane.enabled { "Read" } else { "Off" },
            egui::FontId::proportional(11.0),
            if lane.enabled {
                theme::palette::TEXT_ON_LIGHT
            } else {
                theme::palette::TEXT_MUTED
            },
        );
    }
}
