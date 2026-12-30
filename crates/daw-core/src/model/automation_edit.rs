//! Moving, copying and removing automation along with clip and time edits.

use super::*;

impl Project {
    /// Automation lanes of a track: volume, pan, sends, then every parameter lane.
    fn automation_lanes_mut(track: &mut Track) -> Vec<&mut AutomationLane> {
        let mut lanes: Vec<&mut AutomationLane> =
            vec![&mut track.volume_automation, &mut track.pan_automation];
        for send in &mut track.send_automation {
            lanes.push(&mut send.lane);
        }
        for param in &mut track.param_automation {
            lanes.push(&mut param.lane);
        }
        lanes
    }

    /// Whether a same-track copy would remove or change an existing
    /// destination point. Includes the interpolated anchors that the copy
    /// actually writes, and treats an unchanged shared boundary as safe.
    #[must_use]
    pub fn copied_automation_conflicts(&self, id: u64, start: u64, end: u64, delta: i64) -> bool {
        let Some(t) = self.track(id) else {
            return false;
        };
        let span = start.saturating_add_signed(delta)..=end.saturating_add_signed(delta);
        [&t.volume_automation, &t.pan_automation]
            .into_iter()
            .chain(t.send_automation.iter().map(|s| &s.lane))
            .chain(t.param_automation.iter().map(|p| &p.lane))
            .any(|lane| {
                let first = lane.points.partition_point(|p| p.tick < *span.start());
                let existing =
                    &lane.points[first..lane.points.partition_point(|p| p.tick <= *span.end())];
                if existing.is_empty() {
                    return false;
                }
                let copied = Self::span_automation_points(lane, start, end, delta);
                !copied.is_empty()
                    && existing.iter().any(|old| {
                        copied
                            .binary_search_by_key(&old.tick, |p| p.tick)
                            .ok()
                            .is_none_or(|i| copied[i] != *old)
                    })
            })
    }

    /// Points that represent a lane's shape over `[span_start, span_end)`
    /// shifted by `delta_ticks`: the explicit points inside the span plus
    /// evaluated edge anchors when the span boundary falls on an implicit
    /// ramp, so sparse automation follows clips too.
    fn span_automation_points(
        lane: &AutomationLane,
        span_start: u64,
        span_end: u64,
        delta_ticks: i64,
    ) -> Vec<AutomationPoint> {
        if lane.points.is_empty() {
            return Vec::new();
        }
        let mut points: Vec<AutomationPoint> = lane
            .points
            .iter()
            .filter(|point| (span_start..span_end).contains(&point.tick))
            .map(|point| AutomationPoint {
                tick: point.tick.saturating_add_signed(delta_ticks),
                ..*point
            })
            .collect();
        let dest_start = span_start.saturating_add_signed(delta_ticks);
        let dest_end = span_end.saturating_add_signed(delta_ticks);
        let start_value = lane.value_at(span_start);
        let earliest_value = points
            .iter()
            .min_by_key(|point| point.tick)
            .map(|point| point.value);
        if !points.iter().any(|point| point.tick == dest_start)
            && let Some(value) = start_value
            && earliest_value.is_none_or(|first| (first - value).abs() > 1e-6)
        {
            points.push(AutomationPoint {
                tick: dest_start,
                value,
                // Keep the bend of the segment this anchor splits; a linear
                // anchor flattened a curved ramp that crossed the span start.
                curve: lane.split_curve_at(span_start),
            });
        }
        if let Some(end_value) = lane.value_at(span_end) {
            let last_value = points
                .iter()
                .max_by_key(|point| point.tick)
                .map_or(start_value, |point| Some(point.value));
            let needs_end = last_value.is_none_or(|value| (value - end_value).abs() > 1e-6);
            if needs_end && !points.iter().any(|point| point.tick == dest_end) {
                points.push(AutomationPoint {
                    tick: dest_end,
                    value: end_value,
                    curve: 0.0,
                });
            }
        }
        points.sort_by_key(|point| point.tick);
        points
    }

    /// A track's existing lane for `key`.
    fn automation_lane_for_key<'a>(
        track: &'a mut Track,
        key: &AutoLaneKey,
    ) -> Option<&'a mut AutomationLane> {
        match key {
            AutoLaneKey::Volume => Some(&mut track.volume_automation),
            AutoLaneKey::Pan => Some(&mut track.pan_automation),
            AutoLaneKey::Send { return_id } => track
                .send_automation
                .iter_mut()
                .find(|send| send.return_id == *return_id)
                .map(|send| &mut send.lane),
            AutoLaneKey::Param { slot, param_id } => track
                .param_automation
                .iter_mut()
                .find(|param| param.slot == *slot && param.param_id == *param_id)
                .map(|param| &mut param.lane),
        }
    }

    /// After a copy landed on its own lane, restores what the lane played
    /// before and after the copied span. The copy's first point would
    /// otherwise pull the original phrase's last segment toward it, and its
    /// last point would bend the way to the next one. `before` is the lane
    /// without the copy.
    fn keep_automation_around_copy(
        lane: &mut AutomationLane,
        before: &AutomationLane,
        span_start: u64,
        span_end: u64,
        delta_ticks: i64,
    ) {
        let start = span_start.saturating_add_signed(delta_ticks);
        let end = span_end.saturating_add_signed(delta_ticks);
        let (Some(first), Some(tail)) = (before.value_at(span_start), before.value_at(end)) else {
            return;
        };
        let differs = |lane: &AutomationLane, tick: u64, value: f32| {
            lane.value_at(tick)
                .is_some_and(|now| (now - value).abs() > 1e-6)
        };
        let set = |lane: &mut AutomationLane, tick: u64, value: f32, curve: f32| {
            let index = lane.insert_point(tick, value);
            lane.points[index].curve = curve;
        };
        let missing = |lane: &AutomationLane, tick: u64| {
            lane.points.binary_search_by_key(&tick, |p| p.tick).is_err()
        };
        // The two values meet as a step, one tick wide.
        if let Some(edge) = start.checked_sub(1)
            && let Some(held) = before.value_at(edge)
        {
            if missing(lane, start) && (differs(lane, start, first) || differs(lane, edge, held)) {
                set(lane, start, first, before.split_curve_at(span_start));
            }
            if missing(lane, edge) && differs(lane, edge, held) {
                set(lane, edge, held, 0.0);
            }
        }
        if differs(lane, end, tail) {
            let edge = end - 1;
            if edge > start
                && missing(lane, edge)
                && let Some(last) = lane.value_at(edge)
            {
                set(lane, edge, last, 0.0);
            }
            set(lane, end, tail, before.split_curve_at(end));
        }
    }

    /// Moves automation points inside `[span_start, span_end)` on
    /// `from_track` to `to_track`, shifted by `delta_ticks` (clip-move follow).
    pub fn carry_automation_on_move(
        &mut self,
        from_track: u64,
        to_track: u64,
        span_start: u64,
        span_end: u64,
        delta_ticks: i64,
    ) {
        let mut new_lanes = std::collections::HashMap::new();
        let allowed = self.transferable_param_keys(
            from_track,
            to_track,
            span_start,
            span_end,
            &mut new_lanes,
        );
        let mut new_send_lanes = std::collections::HashMap::new();
        let allowed_sends = self.transferable_send_ids(
            from_track,
            to_track,
            span_start,
            span_end,
            &mut new_send_lanes,
        );
        let moved = self.take_automation_in_span_filtered(
            from_track,
            span_start,
            span_end,
            delta_ticks,
            (from_track != to_track).then_some(&allowed),
            (from_track != to_track).then_some(&allowed_sends),
        );
        self.insert_automation_points(to_track, moved);
    }

    /// Parameter-lane keys that may move `from_track -> to_track` for points
    /// inside the span: the destination slot must host the same plug-in, and
    /// creating a new destination lane must stay within `MAX_PARAM_LANES`
    /// after accounting for lanes already allocated earlier in the batch.
    fn transferable_param_keys(
        &self,
        from_track: u64,
        to_track: u64,
        _span_start: u64,
        _span_end: u64,
        new_lanes: &mut std::collections::HashMap<u64, HashSet<(u8, u32)>>,
    ) -> HashSet<(u8, u32)> {
        let mut allowed = HashSet::new();
        let Some(src) = self.track(from_track) else {
            return allowed;
        };
        if from_track == to_track {
            for param in &src.param_automation {
                allowed.insert((param.slot, param.param_id));
            }
            return allowed;
        }
        let Some(dst) = self.track(to_track) else {
            return allowed;
        };
        let dst_keys: HashSet<(u8, u32)> = dst
            .param_automation
            .iter()
            .map(|param| (param.slot, param.param_id))
            .collect();
        let projected = new_lanes.entry(to_track).or_default();
        for param in &src.param_automation {
            if param.lane.points.is_empty() {
                continue;
            }
            let key = (param.slot, param.param_id);
            let src_plugin = src.plugin_id_at_slot(param.slot);
            let dst_plugin = dst.plugin_id_at_slot(param.slot);
            if src_plugin.is_none() || src_plugin != dst_plugin {
                continue;
            }
            if dst_keys.contains(&key) {
                allowed.insert(key);
                continue;
            }
            if dst.param_automation.len() + projected.len() >= MAX_PARAM_LANES {
                continue;
            }
            projected.insert(key);
            allowed.insert(key);
        }
        allowed
    }

    /// Send-lane return IDs that may move `from_track -> to_track` for
    /// points inside the span. Mirrors the destination checks in
    /// [`Self::insert_automation_points`] (return-track destinations and
    /// routing cycles reject; new lanes must fit `MAX_RETURNS` after
    /// accounting for lanes allocated earlier in the batch) so rejected
    /// points are never drained from the source in the first place.
    fn transferable_send_ids(
        &self,
        from_track: u64,
        to_track: u64,
        _span_start: u64,
        _span_end: u64,
        new_lanes: &mut std::collections::HashMap<u64, HashSet<u64>>,
    ) -> HashSet<u64> {
        let mut allowed = HashSet::new();
        let Some(src) = self.track(from_track) else {
            return allowed;
        };
        if from_track == to_track {
            return src
                .send_automation
                .iter()
                .map(|send| send.return_id)
                .collect();
        }
        let Some(dst) = self.track(to_track) else {
            return allowed;
        };
        if dst.is_return() {
            return allowed;
        }
        let projected = new_lanes.entry(to_track).or_default();
        for send in &src.send_automation {
            if send.lane.points.is_empty() {
                continue;
            }
            let return_id = send.return_id;
            if self.routing_reaches(return_id, to_track) {
                continue;
            }
            if dst
                .send_automation
                .iter()
                .any(|existing| existing.return_id == return_id)
            {
                allowed.insert(return_id);
                continue;
            }
            if dst.send_automation.len() + projected.len() >= MAX_RETURNS {
                continue;
            }
            projected.insert(return_id);
            allowed.insert(return_id);
        }
        allowed
    }

    /// Moves automation for several clip moves at once
    /// (`(from_track, to_track, span_start, span_end, delta_ticks)` each):
    /// every source span is extracted first, then all destination points
    /// are inserted in a second pass. Per-clip `carry_automation_on_move`
    /// calls would shift Clip A's already-moved points a second time when
    /// Clip B's span overlaps them. Parameter points the destination cannot
    /// accept are left on the source track rather than drained and dropped.
    pub fn carry_automation_batch(&mut self, moves: &[(u64, u64, u64, u64, i64)]) {
        let mut new_lanes: std::collections::HashMap<u64, HashSet<(u8, u32)>> =
            std::collections::HashMap::new();
        let mut new_send_lanes: std::collections::HashMap<u64, HashSet<u64>> =
            std::collections::HashMap::new();
        let mut staged: Vec<(u64, Vec<AutomationTransfer>)> = Vec::new();
        for &(from_track, to_track, span_start, span_end, delta_ticks) in moves {
            let allowed = self.transferable_param_keys(
                from_track,
                to_track,
                span_start,
                span_end,
                &mut new_lanes,
            );
            let allowed_sends = self.transferable_send_ids(
                from_track,
                to_track,
                span_start,
                span_end,
                &mut new_send_lanes,
            );
            let points = self.take_automation_in_span_filtered(
                from_track,
                span_start,
                span_end,
                delta_ticks,
                (from_track != to_track).then_some(&allowed),
                (from_track != to_track).then_some(&allowed_sends),
            );
            staged.push((to_track, points));
        }
        for (to_track, points) in staged {
            self.insert_automation_points(to_track, points);
        }
    }

    fn accepts_automation(&self, to_track: u64, transfer: &AutomationTransfer) -> bool {
        let Some(target) = self.track(to_track) else {
            return false;
        };
        match &transfer.key {
            AutoLaneKey::Param { slot, .. } if transfer.source_track != to_track => {
                let src = self
                    .track(transfer.source_track)
                    .and_then(|track| track.plugin_id_at_slot(*slot));
                src.is_some() && src == target.plugin_id_at_slot(*slot)
            }
            AutoLaneKey::Send { return_id } => {
                !target.is_return() && !self.routing_reaches(*return_id, to_track)
            }
            _ => true,
        }
    }

    /// Copies automation points inside `[span_start, span_end)` from
    /// `from_track` to `to_track`, shifted by `delta_ticks` (clip duplicate).
    pub fn duplicate_automation_in_span(
        &mut self,
        from_track: u64,
        to_track: u64,
        span_start: u64,
        span_end: u64,
        delta_ticks: i64,
    ) {
        let Some(track) = self.track(from_track) else {
            return;
        };
        let mut copied: Vec<AutomationTransfer> = Vec::new();
        let mut collect = |lane: &AutomationLane, key: AutoLaneKey, template: Option<ParamLane>| {
            for point in Self::span_automation_points(lane, span_start, span_end, delta_ticks) {
                copied.push(AutomationTransfer {
                    key: key.clone(),
                    template: template.clone(),
                    enabled: lane.enabled,
                    point,
                    source_track: from_track,
                });
            }
        };
        collect(&track.volume_automation, AutoLaneKey::Volume, None);
        collect(&track.pan_automation, AutoLaneKey::Pan, None);
        for send in &track.send_automation {
            collect(
                &send.lane,
                AutoLaneKey::Send {
                    return_id: send.return_id,
                },
                None,
            );
        }
        for param in &track.param_automation {
            collect(
                &param.lane,
                AutoLaneKey::Param {
                    slot: param.slot,
                    param_id: param.param_id,
                },
                Some(param.clone()),
            );
        }
        // Only clear a destination lane if its replacement can land.
        copied.retain(|transfer| self.accepts_automation(to_track, transfer));
        let dest_start = span_start.saturating_add_signed(delta_ticks);
        let dest_end = span_end.saturating_add_signed(delta_ticks);
        let mut keys: Vec<AutoLaneKey> = Vec::new();
        for transfer in &copied {
            if !keys.contains(&transfer.key) {
                keys.push(transfer.key.clone());
            }
        }
        let mut before = Vec::new();
        if let Some(track) = self.track_mut(to_track) {
            for key in keys {
                if let Some(lane) = Self::automation_lane_for_key(track, &key) {
                    let original = (from_track == to_track).then(|| lane.clone());
                    lane.points
                        .retain(|point| point.tick < dest_start || point.tick > dest_end);
                    before.extend(original.map(|lane| (key, lane)));
                }
            }
        }
        self.insert_automation_points(to_track, copied);
        if let Some(track) = self.track_mut(to_track).filter(|_| !before.is_empty()) {
            for (key, original) in before {
                if let Some(lane) = Self::automation_lane_for_key(track, &key) {
                    Self::keep_automation_around_copy(
                        lane,
                        &original,
                        span_start,
                        span_end,
                        delta_ticks,
                    );
                }
            }
        }
    }

    /// Removes automation points inside `[span_start, span_end)` on a track
    /// (clip delete/cut follow).
    pub fn remove_automation_in_span(&mut self, track_id: u64, span_start: u64, span_end: u64) {
        if let Some(track) = self.track_mut(track_id) {
            for lane in Self::automation_lanes_mut(track) {
                lane.points
                    .retain(|p| !(span_start..span_end).contains(&p.tick));
            }
        }
    }

    pub fn take_automation_in_span(
        &mut self,
        from_track: u64,
        span_start: u64,
        span_end: u64,
        delta_ticks: i64,
    ) -> Vec<AutomationTransfer> {
        self.take_automation_in_span_filtered(
            from_track,
            span_start,
            span_end,
            delta_ticks,
            None,
            None,
        )
    }

    fn take_automation_in_span_filtered(
        &mut self,
        from_track: u64,
        span_start: u64,
        span_end: u64,
        delta_ticks: i64,
        allowed_params: Option<&HashSet<(u8, u32)>>,
        allowed_sends: Option<&HashSet<u64>>,
    ) -> Vec<AutomationTransfer> {
        let mut moved = Vec::new();
        let Some(track) = self.track_mut(from_track) else {
            return moved;
        };
        #[allow(clippy::too_many_arguments)]
        fn take(
            lane: &mut AutomationLane,
            key: AutoLaneKey,
            template: Option<ParamLane>,
            span_start: u64,
            span_end: u64,
            delta_ticks: i64,
            source_track: u64,
            out: &mut Vec<AutomationTransfer>,
        ) {
            let enabled = lane.enabled;
            let points = Project::span_automation_points(lane, span_start, span_end, delta_ticks);
            for point in points {
                out.push(AutomationTransfer {
                    key: key.clone(),
                    template: template.clone(),
                    enabled,
                    point,
                    source_track,
                });
            }
            lane.points
                .retain(|point| !(span_start..span_end).contains(&point.tick));
        }
        take(
            &mut track.volume_automation,
            AutoLaneKey::Volume,
            None,
            span_start,
            span_end,
            delta_ticks,
            from_track,
            &mut moved,
        );
        take(
            &mut track.pan_automation,
            AutoLaneKey::Pan,
            None,
            span_start,
            span_end,
            delta_ticks,
            from_track,
            &mut moved,
        );
        for send in &mut track.send_automation {
            // Send lanes the destination cannot accept (return target,
            // routing cycle, or lane capacity — preflighted by
            // `transferable_send_ids`) stay on the source instead of
            // being drained and then dropped by the insert.
            if let Some(allowed) = allowed_sends
                && !allowed.contains(&send.return_id)
            {
                continue;
            }
            take(
                &mut send.lane,
                AutoLaneKey::Send {
                    return_id: send.return_id,
                },
                None,
                span_start,
                span_end,
                delta_ticks,
                from_track,
                &mut moved,
            );
        }
        for param in &mut track.param_automation {
            if let Some(allowed) = allowed_params
                && !allowed.contains(&(param.slot, param.param_id))
            {
                continue;
            }
            let key = AutoLaneKey::Param {
                slot: param.slot,
                param_id: param.param_id,
            };
            let template = param.clone();
            take(
                &mut param.lane,
                key,
                Some(template),
                span_start,
                span_end,
                delta_ticks,
                from_track,
                &mut moved,
            );
        }
        moved
    }

    pub fn insert_automation_points(&mut self, to_track: u64, points: Vec<AutomationTransfer>) {
        // A plug-in parameter point only transfers to another track when
        // both tracks host the same plug-in at that slot; otherwise the
        // destination lane would drive an unrelated parameter. Same-track
        // transfers always land.
        let allowed: Vec<bool> = points
            .iter()
            .map(|transfer| self.accepts_automation(to_track, transfer))
            .collect();
        let Some(track) = self.track_mut(to_track) else {
            return;
        };
        for (transfer, ok) in points.into_iter().zip(allowed) {
            if !ok {
                continue;
            }
            let AutomationTransfer {
                key,
                template,
                enabled,
                point,
                ..
            } = transfer;
            let lane = match &key {
                AutoLaneKey::Volume => Some(&mut track.volume_automation),
                AutoLaneKey::Pan => Some(&mut track.pan_automation),
                AutoLaneKey::Send { return_id } => {
                    let existing = track
                        .send_automation
                        .iter_mut()
                        .find(|send| send.return_id == *return_id);
                    match existing {
                        Some(send) => Some(&mut send.lane),
                        None => {
                            if track.send_automation.len() >= MAX_RETURNS {
                                continue;
                            }
                            track.send_automation.push(SendLane {
                                return_id: *return_id,
                                lane: AutomationLane::default(),
                            });
                            Some(
                                &mut track
                                    .send_automation
                                    .last_mut()
                                    .expect("lane just pushed")
                                    .lane,
                            )
                        }
                    }
                }
                AutoLaneKey::Param { slot, param_id } => {
                    let existing = track
                        .param_automation
                        .iter_mut()
                        .find(|param| param.slot == *slot && param.param_id == *param_id);
                    match existing {
                        Some(param) => Some(&mut param.lane),
                        None => {
                            if track.param_automation.len() >= MAX_PARAM_LANES {
                                continue;
                            }
                            let mut lane_template = template.unwrap_or_default();
                            lane_template.slot = *slot;
                            lane_template.param_id = *param_id;
                            // The template's uid names the source track's
                            // plug-in instance; the destination may host a
                            // different instance of the same plug-in, so
                            // leave it unbound and let normalization rebind
                            // by slot instead of dropping the lane.
                            lane_template.plugin_uid = 0;
                            lane_template.lane = AutomationLane::default();
                            track.param_automation.push(lane_template);
                            Some(
                                &mut track
                                    .param_automation
                                    .last_mut()
                                    .expect("lane just pushed")
                                    .lane,
                            )
                        }
                    }
                }
            };
            if let Some(lane) = lane {
                if enabled {
                    lane.enabled = true;
                }
                // Preserve the transferred point's curve bend (insert_point
                // would otherwise reset/replace it with a straight segment).
                let index = lane.insert_point(point.tick, point.value);
                lane.points[index].curve = point.curve;
            }
        }
        for lane in Self::automation_lanes_mut(track) {
            lane.points.sort_by_key(|p| p.tick);
        }
    }
}
