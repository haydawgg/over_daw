//! Capture Recent MIDI: turning the retrospective buffer into a clip.

use super::*;

/// Open note-ons per `(channel, pitch)`, FIFO by start tick.
type OpenNotes = HashMap<(Option<u8>, u8), Vec<(u64, u8)>>;

impl DawApp {
    /// Turns the most recent played-but-not-recorded phrase into a MIDI clip
    /// on the armed (or selected) track.
    pub(crate) fn capture_retrospective_midi(&mut self, ui_time: f64) {
        let meter = self.project.signature_map();
        let ticks_per_bar = meter.at(self.transport.playhead_tick).ticks_per_bar();
        let phrase = self.retro.phrase(ticks_per_bar);
        if !phrase
            .iter()
            .any(|e| matches!(e.event, LiveMidiEvent::NoteOn { .. }))
        {
            self.set_status("Play a phrase first, then Capture it", true, ui_time);
            return;
        }
        let Some(track_id) = self
            .project
            .tracks
            .iter()
            .find(|t| t.armed && t.accepts_clips())
            .map(|t| t.id)
            .or_else(|| {
                self.active_track_id().filter(|id| {
                    self.project
                        .track(*id)
                        .is_some_and(daw_core::Track::accepts_clips)
                })
            })
            .or_else(|| {
                if self.master_selected() {
                    return None;
                }
                self.project
                    .tracks
                    .iter()
                    .find(|t| t.accepts_clips())
                    .map(|t| t.id)
            })
        else {
            self.set_status("Arm or select a track to capture MIDI", true, ui_time);
            return;
        };

        let tempo = self.project.tempo_map();
        let playhead = self.transport.playhead_tick;
        let anchor_tick = meter.floor(playhead, self.timeline.snap);
        let first_ns = phrase.first().map_or(0, |e| e.at_ns);
        let tick_of = |event: &RetroEvent| -> u64 {
            if let Some(tick) = event.song_tick {
                tick
            } else {
                let delta_secs = event.at_ns.saturating_sub(first_ns) as f64 / 1e9;
                tempo.seconds_to_tick(tempo.tick_to_seconds(anchor_tick) + delta_secs)
            }
        };

        // Pair note on/off per (channel, pitch) FIFO, collecting controls
        // along the way. Keeping the channel separates MPE member channels
        // and avoids pairing a release on one channel with a note on another.
        let (mut notes, mut controls, last_tick) = pair_phrase(&phrase, tick_of, anchor_tick);
        if notes.is_empty() {
            self.set_status("No complete notes in the captured phrase", true, ui_time);
            return;
        }
        let first_tick = notes
            .iter()
            .map(|n| n.start_tick)
            .min()
            .unwrap_or(anchor_tick);
        let end_tick = notes
            .iter()
            .map(|n| n.start_tick.saturating_add(n.duration_ticks))
            .max()
            .unwrap_or(first_tick + 1)
            .max(last_tick + 1);

        let before = self.project.clone();
        let Some(clip_id) = self.project.add_clip(
            track_id,
            "Captured Phrase",
            first_tick,
            (end_tick - first_tick).max(1),
        ) else {
            self.set_status(
                "Could not create a clip for the captured phrase",
                true,
                ui_time,
            );
            return;
        };
        for note in &mut notes {
            note.id = self.project.allocate_id();
            note.start_tick -= first_tick;
        }
        for point in &mut controls {
            point.id = self.project.allocate_id();
            point.tick = point.tick.saturating_sub(first_tick);
        }
        if let Some(clip) = self.project.clip_mut(track_id, clip_id) {
            clip.notes = notes;
            clip.control_events = controls;
            clip.control_events
                .sort_by_key(|p| (p.tick, p.kind.order_key(), p.channel));
        }
        self.commit_recorded_edit(&before, crate::edit::Sync::NONE);
        self.selected_track_id = Some(track_id);
        self.selected_clip = Some(SelectedClip::Midi(clip_id));
        self.sync_sequence_to_engine();
        self.retro.clear();
        self.set_status("Captured the played phrase as a MIDI clip", false, ui_time);
    }
}

/// Pairs note-ons and -offs per `(channel, pitch)` FIFO, collecting
/// persistable controller points along the way. Returns the notes, controls
/// and the latest event tick (seeded with `anchor_tick`). Notes left open at
/// the end of the phrase are closed at that last tick.
pub(super) fn pair_phrase(
    phrase: &[RetroEvent],
    tick_of: impl Fn(&RetroEvent) -> u64,
    anchor_tick: u64,
) -> (Vec<MidiNote>, Vec<MidiControlPoint>, u64) {
    let mut open = OpenNotes::new();
    let mut notes: Vec<MidiNote> = Vec::new();
    let mut controls: Vec<MidiControlPoint> = Vec::new();
    let mut last_tick = anchor_tick;
    for event in phrase {
        let tick = tick_of(event);
        last_tick = last_tick.max(tick);
        let channel = event.channel;
        match event.event {
            LiveMidiEvent::NoteOn { pitch, velocity } => {
                open.entry((channel, pitch))
                    .or_default()
                    .push((tick, velocity));
            }
            LiveMidiEvent::NoteOff { pitch } => {
                if let Some(stack) = open.get_mut(&(channel, pitch))
                    && let Some((start, velocity)) = stack.first().copied()
                {
                    stack.remove(0);
                    notes.push(MidiNote {
                        id: 0,
                        pitch,
                        velocity: velocity.clamp(1, 127),
                        start_tick: start,
                        duration_ticks: tick.saturating_sub(start).max(1),
                        channel,
                    });
                }
            }
            LiveMidiEvent::ControlChange { cc, value } => {
                let kind = MidiControlKind::ControlChange(cc);
                if kind.is_persistable() {
                    controls.push(MidiControlPoint {
                        id: 0,
                        tick,
                        kind,
                        value: kind.clamp_value(i16::from(value)),
                        channel,
                    });
                }
            }
            LiveMidiEvent::PitchBend(bend) => {
                controls.push(MidiControlPoint {
                    id: 0,
                    tick,
                    kind: MidiControlKind::PitchBend,
                    value: MidiControlKind::PitchBend.clamp_value(bend),
                    channel,
                });
            }
            LiveMidiEvent::ChannelPressure { value }
            | LiveMidiEvent::PolyPressure { value, .. } => {
                let kind = match event.event {
                    LiveMidiEvent::PolyPressure { pitch, .. } => {
                        MidiControlKind::PolyPressure(pitch)
                    }
                    _ => MidiControlKind::ChannelPressure,
                };
                if kind.is_persistable() {
                    controls.push(MidiControlPoint {
                        id: 0,
                        tick,
                        kind,
                        value: kind.clamp_value(i16::from(value)),
                        channel,
                    });
                }
            }
            LiveMidiEvent::AllNotesOff => {
                for ((note_channel, pitch), stack) in open.iter_mut() {
                    for (start, velocity) in stack.drain(..) {
                        notes.push(MidiNote {
                            id: 0,
                            pitch: *pitch,
                            velocity: velocity.clamp(1, 127),
                            start_tick: start,
                            duration_ticks: tick.saturating_sub(start).max(1),
                            channel: *note_channel,
                        });
                    }
                }
            }
        }
    }
    // Close still-open notes at the phrase end.
    for ((channel, pitch), stack) in open {
        for (start, velocity) in stack {
            notes.push(MidiNote {
                id: 0,
                pitch,
                velocity: velocity.clamp(1, 127),
                start_tick: start,
                duration_ticks: last_tick.saturating_sub(start).max(1),
                channel,
            });
        }
    }
    (notes, controls, last_tick)
}
