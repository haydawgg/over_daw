//! Compiling the project into the engine's sequence data.

use super::*;

impl Project {
    /// Flattens all project track clips into a sorted immutable [`SequenceData`] snapshot.
    ///
    /// Includes events from all tracks regardless of `muted` or `solo` flags because the
    /// real-time audio mixer gates tracks click-free without rebuilding sequences.
    /// Notes starting at or beyond `clip.length_ticks` (or inside zero-length clips) are skipped,
    /// and note end ticks are clamped to `clip.start_tick + clip.length_ticks`.
    #[must_use]
    pub fn compile_sequence(&self) -> SequenceData {
        let mut events = Vec::new();
        let mut control_events = Vec::new();

        for track in self.tracks.iter().filter(|t| !t.is_frozen()) {
            for clip in &track.clips {
                if clip.length_ticks == 0 || clip.muted {
                    continue;
                }
                // Looped clips tile their pattern (notes + controls) every
                // cycle via the shared bounded traversal.
                let cycle = if clip.looped {
                    clip.loop_cycle_ticks()
                } else {
                    clip.length_ticks.max(1)
                };
                for (point, local) in clip.effective_control_occurrences() {
                    if control_events.len() >= MAX_COMPILED_CONTROL_EVENTS {
                        break;
                    }
                    if !point.kind.is_persistable() {
                        continue;
                    }
                    control_events.push(crate::command::ControlEvent {
                        tick: clip.start_tick.saturating_add(local),
                        track_id: track.id,
                        kind: point.kind,
                        value: point.kind.clamp_value(point.value),
                        channel: point.channel.map(|channel| channel.min(15)),
                    });
                }
                for (note, occ_start, occ_end) in clip.effective_note_occurrences() {
                    if events.len() + 2 > MAX_COMPILED_NOTE_EVENTS {
                        break;
                    }
                    let velocity = note.velocity.clamp(1, 127);
                    let pitch = note.pitch.min(127);
                    let start = clip.start_tick.saturating_add(occ_start);
                    let end = clip.start_tick.saturating_add(occ_end);
                    if end <= start {
                        continue;
                    }
                    // Iterations get deterministic collision-free IDs so the
                    // index/synth never confuse overlapping repeats.
                    let iter = occ_start / cycle;
                    let note_id = if iter == 0 {
                        note.id
                    } else {
                        crate::voice::derive_note_id(
                            note.id,
                            crate::voice::NoteSalt::LoopIteration(iter),
                        )
                    };
                    events.push(NoteEvent {
                        tick: start,
                        kind: NoteEventKind::NoteOn,
                        track_id: track.id,
                        note_id,
                        pitch,
                        velocity,
                        channel: note.channel.map(|channel| channel.min(15)),
                    });
                    events.push(NoteEvent {
                        tick: end,
                        kind: NoteEventKind::NoteOff,
                        track_id: track.id,
                        note_id,
                        pitch,
                        velocity: 0,
                        channel: note.channel.map(|channel| channel.min(15)),
                    });
                }
            }
        }

        events.sort_by_key(|ev| {
            (
                ev.tick,
                ev.kind.sort_order(),
                ev.track_id,
                ev.pitch,
                ev.channel,
                ev.note_id,
            )
        });

        control_events.sort_by_key(|ev| (ev.tick, ev.track_id, ev.kind.order_key(), ev.channel));

        let automation = self
            .tracks
            .iter()
            .filter(|track| !track.is_frozen())
            .filter_map(|track| {
                let lane = |lane: &AutomationLane| {
                    if lane.is_active() {
                        lane.points.clone()
                    } else {
                        Vec::new()
                    }
                };
                let (volume, pan) = (lane(&track.volume_automation), lane(&track.pan_automation));
                let sends: Vec<crate::command::SendAutomation> = track
                    .send_automation
                    .iter()
                    .filter(|send| send.lane.is_active())
                    .map(|send| crate::command::SendAutomation {
                        return_id: send.return_id,
                        points: send.lane.points.clone(),
                    })
                    .collect();
                let params: Vec<ParamAutomation> = track
                    .param_automation
                    .iter()
                    .filter(|p| p.lane.is_active())
                    .map(|p| ParamAutomation {
                        slot: p.slot,
                        param_id: p.param_id,
                        min: p.min,
                        max: p.max,
                        stepped: p.stepped,
                        points: p.lane.points.clone(),
                    })
                    .collect();
                (!volume.is_empty() || !pan.is_empty() || !sends.is_empty() || !params.is_empty())
                    .then_some(TrackAutomation {
                        track_id: track.id,
                        volume,
                        pan,
                        sends,
                        params,
                    })
            })
            .collect();
        let master_volume = if self.master_volume_automation.is_active() {
            self.master_volume_automation.points.clone()
        } else {
            Vec::new()
        };
        let master_params: Vec<ParamAutomation> = self
            .master_param_automation
            .iter()
            .filter(|p| p.lane.is_active())
            .map(|p| ParamAutomation {
                slot: p.slot,
                param_id: p.param_id,
                min: p.min,
                max: p.max,
                stepped: p.stepped,
                points: p.lane.points.clone(),
            })
            .collect();
        SequenceData {
            events,
            control_events,
            automation,
            master_volume,
            master_params,
        }
    }
}
