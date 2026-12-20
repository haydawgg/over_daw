//! Applying track, send, plug-in and master automation per control block.

use super::*;

impl TrackMixer {
    /// Points every channel at its automation value (or back at its fader).
    ///
    /// `tick_delayed_by(d)` gives the tick of the audio `d` samples behind the playhead.
    /// Each stage reads its lane at the position of the audio passing through it: an
    /// instrument at the playhead, an insert behind the plug-ins in front of it, a track
    /// fader behind its compensated chain, and a return fader behind the whole mix.
    pub(super) fn apply_automation(
        &mut self,
        lanes: &[daw_core::TrackAutomation],
        tick_delayed_by: impl Fn(u64) -> u64,
    ) {
        self.apply_track_automation(lanes, &tick_delayed_by);
        self.apply_vca_gains(lanes, &tick_delayed_by);
    }

    /// Apply each VCA's mute at the member's mute gate and its level at the
    /// member's fader. Only the former closes pre-fader headphone sends.
    /// Read a VCA lane at each member's latency-aligned fader time.
    pub(super) fn apply_vca_gains(
        &mut self,
        lanes: &[daw_core::TrackAutomation],
        tick_delayed_by: &impl Fn(u64) -> u64,
    ) {
        #[derive(Clone, Copy, Default)]
        struct Vca<'a> {
            id: u64,
            muted: bool,
            gain: f32,
            lane: &'a [daw_core::AutomationPoint],
        }
        let mut vcas = [Vca::default(); daw_core::MAX_VCAS];
        let mut count = 0;
        let mut any_lane = false;
        for slot in &self.channels {
            if !slot.in_use || !slot.is_vca || count == vcas.len() {
                continue;
            }
            let lane = lanes
                .iter()
                .find(|lane| lane.track_id == slot.track_id)
                .map_or(&[][..], |lane| lane.volume.as_slice());
            any_lane |= !lane.is_empty();
            vcas[count] = Vca {
                id: slot.track_id,
                muted: slot.muted,
                gain: slot.volume,
                lane,
            };
            count += 1;
        }
        let paths = any_lane.then(|| self.path_latencies());
        for (index, slot) in self.channels.iter_mut().enumerate() {
            slot.vca_gain = 1.0;
            slot.vca_muted = false;
            if !slot.in_use || slot.vca == 0 {
                continue;
            }
            let Some(vca) = vcas[..count].iter().find(|v| v.id == slot.vca) else {
                continue;
            };
            slot.vca_muted = vca.muted;
            slot.vca_gain = if vca.lane.is_empty() {
                vca.gain
            } else {
                let delay = paths
                    .as_ref()
                    .filter(|_| index < MAX_TRACKS)
                    .map_or(0, |paths| paths.out_time[index] as u64);
                daw_core::automation_value(vca.lane, tick_delayed_by(delay))
                    .map_or(vca.gain, sanitize_volume)
            };
        }
    }

    fn apply_track_automation(
        &mut self,
        lanes: &[daw_core::TrackAutomation],
        tick_delayed_by: &impl Fn(u64) -> u64,
    ) {
        for slot in &mut self.channels {
            slot.auto_volume = None;
            slot.auto_pan = None;
            slot.auto_sends = [None; MAX_RETURNS];
        }
        if lanes.is_empty() {
            return;
        }
        let paths = self.path_latencies();
        let mut routing_changed = false;
        let mut sent_index = 0;
        'lanes: for lane in lanes {
            // The fader and both send taps act on the node's output at its
            // `out_time`; its inserts are fed at `arrival` plus the chain in
            // front of them (see `path_latencies`).
            let slot_index = self
                .channels
                .iter()
                .position(|slot| slot.in_use && slot.track_id == lane.track_id);
            let (arrival, fader_delay) = slot_index
                .filter(|&idx| idx < MAX_TRACKS)
                .map_or((0, 0), |idx| {
                    (paths.arrival[idx] as usize, paths.out_time[idx] as usize)
                });
            if !lane.volume.is_empty() || !lane.pan.is_empty() {
                let tick = tick_delayed_by(fader_delay as u64);
                if let Some(slot) = self.find_slot_mut(lane.track_id) {
                    slot.auto_volume =
                        daw_core::automation_value(&lane.volume, tick).map(sanitize_volume);
                    slot.auto_pan = daw_core::automation_value(&lane.pan, tick).map(sanitize_pan);
                }
            }
            if !lane.sends.is_empty()
                && let Some(slot) = self.find_slot_mut(lane.track_id)
            {
                for send_auto in &lane.sends {
                    // A lane can exist without a static send entry (its fader
                    // sits at zero, which removes `TrackSend`). Route it into
                    // a free slot so the automation is still audible even if
                    // the UI has not pushed an updated routing table yet.
                    let send_index = slot
                        .sends
                        .iter()
                        .position(|send| send.0 == send_auto.return_id)
                        .or_else(|| {
                            let index = slot.sends.iter().position(|send| send.0 == 0)?;
                            slot.sends[index] = (send_auto.return_id, 0.0, false);
                            routing_changed = true;
                            Some(index)
                        });
                    let Some(send_index) = send_index else {
                        continue;
                    };
                    // Pre- and post-fader sends both tap at the node's
                    // output time (just either side of the fader).
                    let tick = tick_delayed_by(fader_delay as u64);
                    slot.auto_sends[send_index] =
                        daw_core::automation_value(&send_auto.points, tick)
                            .map(|value| value.clamp(0.0, 1.0));
                }
            }
            for param in &lane.params {
                let Some(sent) = self.param_sent.get_mut(sent_index) else {
                    break 'lanes;
                };
                sent_index += 1;
                let stage_delay = match param.slot {
                    0 => 0,
                    n => {
                        let fx = usize::from(n - 1);
                        if fx >= daw_core::MAX_TRACK_EFFECTS {
                            continue;
                        }
                        // The insert's main audio is also delayed by the
                        // cumulative sidechain main-path delay in effect
                        // before it, so its automation must read the lane
                        // that much further back.
                        let main_delay = slot_index
                            .filter(|&idx| idx < MAX_TRACKS)
                            .map_or(0, |idx| paths.sc_main_delay[idx][fx] as usize);
                        arrival
                            + self.clap_rack.effect_input_latency(lane.track_id, fx)
                            + main_delay
                    }
                };
                let tick = tick_delayed_by(stage_delay as u64);
                let Some(value) = param.value_at(tick).filter(|v| v.is_finite()) else {
                    continue;
                };
                let key = (lane.track_id, param.slot, param.param_id);
                if (sent.0, sent.1, sent.2) == key && (sent.3 - value).abs() < 1e-9 {
                    continue;
                }
                let role = match param.slot {
                    0 => ClapPluginRole::Instrument,
                    n => ClapPluginRole::Effect(n - 1),
                };
                // Only remember values that were actually queued: a value
                // dropped by a saturated event buffer is retried next chunk.
                *sent = if self.clap_rack.queue_automation_value(
                    lane.track_id,
                    role,
                    param.param_id,
                    value,
                ) {
                    (key.0, key.1, key.2, value)
                } else {
                    (u64::MAX, 0, 0, f64::NAN)
                };
            }
        }
        if routing_changed {
            self.hardware_gate_dirty = true;
            // A send edge appeared: the cached routing plan is out of date.
            self.plan.invalidate();
        }
    }

    /// Applies master insert automation, aligning each effect lane to the
    /// audio that reaches that effect behind the mix's plug-in latency.
    pub(super) fn apply_master_automation(
        &mut self,
        params: &[daw_core::ParamAutomation],
        tick_delayed_by: impl Fn(u64) -> u64,
    ) {
        if params.is_empty() {
            return;
        }
        let total_latency = self.total_latency();
        // Master lanes use a reserved tail of `param_sent`, so track lanes
        // and master lanes can never collide.
        let base = MAX_TRACKS * daw_core::MAX_PARAM_LANES;
        for (lane_index, param) in params.iter().enumerate() {
            if param.slot == 0 {
                continue;
            }
            let effect_index = usize::from(param.slot - 1);
            if effect_index >= daw_core::MAX_TRACK_EFFECTS {
                continue;
            }
            let delay = total_latency
                + self
                    .clap_rack
                    .effect_input_latency(daw_core::MASTER_BUS_ID, effect_index);
            let tick = tick_delayed_by(delay as u64);
            let Some(value) = param.value_at(tick).filter(|v| v.is_finite()) else {
                continue;
            };
            let Some(sent) = self.param_sent.get_mut(base + lane_index) else {
                continue;
            };
            let key = (daw_core::MASTER_BUS_ID, param.slot, param.param_id);
            if (sent.0, sent.1, sent.2) == key && (sent.3 - value).abs() < 1e-9 {
                continue;
            }
            let queued = self.clap_rack.queue_automation_value(
                daw_core::MASTER_BUS_ID,
                ClapPluginRole::Effect(param.slot - 1),
                param.param_id,
                value,
            );
            *sent = if queued {
                (key.0, key.1, key.2, value)
            } else {
                (u64::MAX, 0, 0, f64::NAN)
            };
        }
    }
}
