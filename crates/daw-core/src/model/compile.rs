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
                for (point, local) in clip.iter_control_occurrences() {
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
                for (note, iter, occ_start, occ_end) in clip.iter_note_occurrences() {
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

        control_events.sort_by_key(|ev| {
            (
                ev.tick,
                matches!(ev.kind, MidiControlKind::PolyPressure(_)),
                ev.track_id,
                ev.kind.dispatch_order(),
                ev.kind.dispatch_channel(ev.channel),
            )
        });

        let automation = self
            .tracks
            .iter()
            .filter_map(|track| {
                // Freeze prints inserts, fader and pan into the dry stereo file.
                // Sends are downstream of that print: their envelopes still
                // control how much of it reaches each live return.
                let printed = track.is_frozen();
                let lane = |lane: &AutomationLane| {
                    if !printed && lane.is_active() {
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
                    .filter(|p| !printed && p.lane.is_active())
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn midi_occurrence_stream_matches_reference_at_loop_edges() {
        let mut project = Project::default();
        let track = project.tracks[0].id;
        let clip_id = project.add_clip(track, "Edge cases", 0, 12).unwrap();
        let clip = project
            .track_mut(track)
            .unwrap()
            .clips
            .iter_mut()
            .find(|clip| clip.id == clip_id)
            .unwrap();
        for (id, offset, duration) in [(901, 0, 0), (902, 5, 9), (903, 6, 3), (904, 12, u64::MAX)] {
            clip.notes.push(MidiNote {
                id,
                pitch: 64,
                velocity: 95,
                start_tick: offset,
                duration_ticks: duration,
                channel: Some(4),
            });
            clip.control_events.push(MidiControlPoint {
                id: id + 100,
                tick: offset,
                kind: MidiControlKind::PitchBend,
                value: -123,
                channel: Some(4),
            });
        }
        for (looped, length, cycle) in [
            (false, 0, None),
            (false, 13, None),
            (true, 12, Some(6)),
            (true, 13, Some(6)),
            (true, 11, Some(0)),
            (true, 4, Some(25)),
            (true, 20_000, Some(3)),
            (true, u64::MAX, Some(u64::MAX - 1)),
        ] {
            clip.length_ticks = length;
            clip.looped = looped;
            clip.loop_length_ticks = cycle;
            let cycle = if looped {
                clip.loop_cycle_ticks()
            } else {
                length.max(1)
            };
            let copies = if looped {
                length
                    .div_ceil(cycle)
                    .clamp(1, MAX_LOOP_ITERATIONS_PER_CLIP)
            } else {
                1
            };
            let reference = |tick: u64| {
                (0..copies)
                    .filter(move |_| tick < cycle)
                    .map(move |iter| {
                        let base = iter.saturating_mul(cycle);
                        (iter, base.saturating_add(tick), base.saturating_add(cycle))
                    })
                    .take_while(move |&(_, start, _)| start < length)
            };
            let expected_notes: Vec<_> = clip
                .notes
                .iter()
                .flat_map(|note| {
                    reference(note.start_tick).map(move |(iter, start, stop)| {
                        let end = start
                            .saturating_add(note.duration_ticks.max(1))
                            .min(stop)
                            .min(length);
                        (note, iter, start, end)
                    })
                })
                .collect();
            assert_eq!(
                clip.iter_note_occurrences().collect::<Vec<_>>(),
                expected_notes
            );
            let expected_controls: Vec<_> = clip
                .control_events
                .iter()
                .flat_map(|point| reference(point.tick).map(move |(_, start, _)| (point, start)))
                .collect();
            assert_eq!(
                clip.iter_control_occurrences().collect::<Vec<_>>(),
                expected_controls
            );
        }
    }

    #[test]
    fn looped_schedule_keeps_bank_protocol_and_note_retrigger_order() {
        let mut project = Project::default();
        project.tracks.clear();
        let track = project.add_track("Keys").unwrap();
        let clip_id = project.add_clip(track, "Banked pattern", 40, 13).unwrap();
        let clip = project
            .track_mut(track)
            .unwrap()
            .clips
            .iter_mut()
            .find(|c| c.id == clip_id)
            .unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(6);
        clip.notes.push(MidiNote {
            id: 200,
            start_tick: 0,
            duration_ticks: 6,
            pitch: 60,
            velocity: 110,
            channel: Some(4),
        });
        clip.control_events = [
            (MidiControlKind::ControlChange(0), 1),
            (MidiControlKind::ProgramChange, 8),
            (MidiControlKind::ControlChange(0), 2),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (kind, value))| MidiControlPoint {
            id: 300 + i as u64,
            tick: 0,
            kind,
            value,
            channel: Some(4),
        })
        .collect();
        let seq = project.compile_sequence();
        assert_eq!(
            seq.events
                .iter()
                .map(|event| (event.tick, event.kind))
                .collect::<Vec<_>>(),
            [
                (40, NoteEventKind::NoteOn),
                (46, NoteEventKind::NoteOff),
                (46, NoteEventKind::NoteOn),
                (52, NoteEventKind::NoteOff),
                (52, NoteEventKind::NoteOn),
                (53, NoteEventKind::NoteOff)
            ]
        );
        assert_eq!(seq.events[0].note_id, 200);
        assert_eq!(
            seq.events[2].note_id,
            crate::voice::derive_note_id(200, crate::voice::NoteSalt::LoopIteration(1))
        );
        assert_eq!(
            seq.events[4].note_id,
            crate::voice::derive_note_id(200, crate::voice::NoteSalt::LoopIteration(2))
        );
        assert!(seq.events.iter().all(|event| event.channel == Some(4)));
        assert_eq!(
            seq.control_events
                .iter()
                .map(|event| (event.tick, event.kind, event.value, event.channel))
                .collect::<Vec<_>>(),
            [40, 46, 52]
                .into_iter()
                .flat_map(|tick| [
                    (tick, MidiControlKind::ControlChange(0), 1, Some(4)),
                    (tick, MidiControlKind::ProgramChange, 8, Some(4)),
                    (tick, MidiControlKind::ControlChange(0), 2, Some(4)),
                ])
                .collect::<Vec<_>>()
        );
    }
}
