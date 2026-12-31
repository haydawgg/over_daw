//! Arming, live-input targets, recording state queries, count-in, tick clocks,
//! loop wraps, MIDI event capture and releasing live notes.

use super::*;

impl DawApp {
    pub(super) fn connected_midi_inputs(&self) -> Vec<(u8, String)> {
        // Resolve ports by backend slot, not enabled-list position: after
        // a disconnect/reconnect the backend keeps holes that the enabled
        // lists compact away. Without a live host, enabled order matches
        // fresh-connect slot order, so enumerate it as the fallback.
        self.midi.host.as_ref().map_or_else(
            || {
                self.midi
                    .enabled_ports
                    .iter()
                    .enumerate()
                    .map(|(index, name)| (index as u8, name.clone()))
                    .collect()
            },
            |host| host.connected_ports(),
        )
    }

    #[allow(clippy::type_complexity)]
    /// Moves the record arm to a newly selected track. Several armed tracks are
    /// a deliberate multi-track setup and stay as they are. Like the selection
    /// itself this is not an edit: no undo step, no unsaved change.
    pub(crate) fn arm_selected_track(&mut self) {
        let selected = self.selected_track_id;
        let generation = self.doc.generation;
        // A recording, a take still landing or a drag only delays the
        // follow: leave the selection unhandled so it is armed afterwards.
        if self.recording.arm_follows
            && (self.recording.session.is_some()
                || self.recording.is_finalizing()
                || self.edits.dragging())
        {
            return;
        }
        let previous = self
            .recording
            .followed_selection
            .replace((generation, selected));
        if !self.recording.arm_follows
            || previous.is_none_or(|(was_in, was)| was_in != generation || was == selected)
            || self.project.tracks.iter().filter(|t| t.armed).count() > 1
        {
            return;
        }
        let Some(id) = selected.filter(|&id| {
            self.project
                .track(id)
                .is_some_and(|t| t.accepts_clips() && !t.armed)
        }) else {
            return;
        };
        set_track_armed_exclusive(&mut self.project, id, true);
        self.accept_followed_arming();
        self.sync_armed_track();
    }

    /// Which tracks are armed now, kept across Undo/Redo while the arm
    /// follows the selection (empty when it does not).
    pub(crate) fn followed_arming(&self) -> Vec<(u64, bool)> {
        if !self.recording.arm_follows {
            return Vec::new();
        }
        self.project
            .tracks
            .iter()
            .map(|t| (t.id, t.armed))
            .collect()
    }

    /// Undo/Redo restore whole snapshots, `armed` included. While the arm
    /// follows the selection it is not part of the song, so put back the
    /// arming from before the history step instead of an old track's.
    pub(crate) fn restore_followed_arming(&mut self, arming: &[(u64, bool)]) {
        if !self.recording.arm_follows {
            return;
        }
        // When the armed track itself goes away (undoing the bounce that
        // created it, say), the restored arming is the best guess left.
        let was_armed = |id| arming.iter().any(|&(old, armed)| old == id && armed);
        let none_armed = !arming.iter().any(|&(_, armed)| armed);
        if !none_armed && !self.project.tracks.iter().any(|t| was_armed(t.id)) {
            return;
        }
        // Nothing armed is a choice of its own and stays that way, unless
        // it was an edit that took the arm: a deleted track comes back
        // armed, and so does one that was frozen or bounced.
        let generation = self.doc.generation;
        let rendered = self.recording.disarmed_by_render;
        for track in &mut self.project.tracks {
            let id = track.id;
            let returned = !arming.iter().any(|&(old, _)| old == id);
            let unrendered = rendered == Some((generation, id));
            let handed_back = none_armed && track.armed && (returned || unrendered);
            if handed_back && unrendered {
                self.recording.disarmed_by_render = None;
            }
            let armed = was_armed(id) || handed_back;
            if armed && !track.accepts_clips() {
                // Redone into a frozen track, which cannot record.
                self.recording.disarmed_by_render = Some((generation, id));
            }
            track.armed = armed && track.accepts_clips();
        }
    }

    /// While the arm follows the selection it is not part of the song: carry
    /// the current arming into the saved baseline so it never reads as unsaved.
    pub(crate) fn accept_followed_arming(&mut self) {
        if !self.recording.arm_follows {
            return;
        }
        let tracks = &self.project.tracks;
        self.edits.adjust_saved(|saved| {
            for track in tracks {
                if saved
                    .track(track.id)
                    .is_some_and(|t| t.armed != track.armed)
                    && let Some(old) = saved.track_mut(track.id)
                {
                    old.armed = track.armed;
                }
            }
        });
        self.sync_coproducer_followed_arming();
    }

    pub(crate) fn sync_armed_track(&mut self) {
        if let Some(ch) = &self.audio.engine {
            let monitored = self
                .project
                .tracks
                .iter()
                .find(|t| monitors_live_midi(t))
                .map_or(0, |t| t.id);
            ch.armed_track_id.store(monitored, Ordering::Relaxed);
        }
        let connected_inputs = self.connected_midi_inputs();
        let connected_outputs: Vec<(u8, String)> = self.midi_out.host.as_ref().map_or_else(
            || {
                self.midi_out
                    .enabled_ports
                    .iter()
                    .enumerate()
                    .map(|(index, name)| (index as u8, name.clone()))
                    .collect()
            },
            |host| host.connected_ports(),
        );
        let commands: Vec<Command> = self
            .project
            .tracks
            .iter()
            .flat_map(|track| {
                let track_id = track.id;
                [
                    Command::SetTrackMidiArmed {
                        track_id,
                        armed: monitors_live_midi(track),
                    },
                    Command::SetTrackMidiInput {
                        track_id,
                        port_mask: crate::midi_input::in_port_mask(
                            &connected_inputs,
                            track.midi_input_port.as_deref(),
                        ),
                        channel: track.midi_input_channel,
                    },
                    Command::SetTrackMidiOutput {
                        track_id,
                        port_index: crate::midi_input::out_port_index(
                            &connected_outputs,
                            track.midi_output_port.as_deref(),
                        ),
                        channel: track.midi_output_channel,
                    },
                ]
            })
            .collect();
        for command in commands {
            self.send_command(command);
        }
    }

    /// Local keys feed all armed MIDI tracks. An empty list still records
    /// when every monitor is off. None means there is no MIDI destination.
    pub(crate) fn live_input_targets(&self) -> Option<Vec<u64>> {
        let mut targets = Vec::new();
        let mut armed = false;
        let mut midi = false;
        for track in &self.project.tracks {
            if track.armed && track.accepts_clips() {
                armed = true;
                if track.input_source == daw_core::TrackInputSource::Midi {
                    midi = true;
                    if track.monitor_input {
                        targets.push(track.id);
                    }
                }
            }
        }
        if armed {
            return midi.then_some(targets);
        }
        let track = self.project.track(self.active_track_id()?)?;
        if !track.accepts_clips() || track.input_source != daw_core::TrackInputSource::Midi {
            return None;
        }
        if track.monitor_input {
            targets.push(track.id);
        }
        Some(targets)
    }

    pub(crate) fn is_recording(&self) -> bool {
        matches!(
            self.recording.session.as_ref().map(|s| &s.phase),
            Some(RecordPhase::Recording { .. })
        )
    }

    pub(crate) fn is_recording_audio(&self) -> bool {
        self.recording
            .session
            .as_ref()
            .is_some_and(|session| session.audio.is_some())
    }

    pub(crate) fn count_in_beats_left(&self, ui_time: f64) -> Option<u32> {
        let RecordPhase::CountIn {
            started_at,
            total_beats,
            start_tick,
            ..
        } = &self.recording.session.as_ref()?.phase
        else {
            return None;
        };
        // Prefer the engine's count (it plays the clicks); fall back to the UI clock until
        // the engine has picked up the count-in command.
        let engine_left = self
            .latest_telemetry
            .map_or(0, |telemetry| telemetry.count_in_beats_left);
        let remaining = if engine_left > 0 {
            engine_left
        } else {
            let beat_secs = self
                .project
                .signature_map()
                .at(*start_tick)
                .ticks_per_beat() as f64
                / f64::from(daw_core::PPQ)
                * 60.0
                / self.project.tempo_map().bpm_at_tick(*start_tick);
            let elapsed = ((ui_time - *started_at).max(0.0) / beat_secs).floor() as u32;
            total_beats.saturating_sub(elapsed).max(1)
        };
        Some(remaining)
    }

    /// 1.0 right on each count-in beat, fading to 0 before the next one.
    pub(crate) fn count_in_flash(&self, ui_time: f64) -> f32 {
        let Some(RecordPhase::CountIn {
            started_at,
            start_tick,
            ..
        }) = self
            .recording
            .session
            .as_ref()
            .map(|session| &session.phase)
        else {
            return 0.0;
        };
        let beat_secs = self
            .project
            .signature_map()
            .at(*start_tick)
            .ticks_per_beat() as f64
            / f64::from(daw_core::PPQ)
            * 60.0
            / self.project.tempo_map().bpm_at_tick(*start_tick);
        let phase = ((ui_time - started_at).max(0.0) / beat_secs).fract() as f32;
        (1.0 - phase).powi(3)
    }

    /// Song tick that was audible at `at_ns` on the [`monotonic_ns`] clock.
    ///
    /// Extrapolates from the engine's last published playhead and steps back one audio
    /// block, since the published position is the block being rendered, not the one heard.
    pub(super) fn tick_at_ns(&self, at_ns: u64) -> u64 {
        self.latest_telemetry
            .and_then(|t| heard_tick(&t, at_ns, &self.project.tempo_map()))
            .unwrap_or(self.transport.playhead_tick)
    }

    /// Commits or cancels any recording before the engine is replaced, so a count-in
    /// can't wait forever on an engine that no longer exists.
    pub(crate) fn end_recording_for_engine_restart(&mut self) {
        self.clear_live_cues();
        let ui_time = self.last_ui_time;
        match self
            .recording
            .session
            .as_ref()
            .map(|session| &session.phase)
        {
            Some(RecordPhase::CountIn { .. } | RecordPhase::PreRoll { .. }) => {
                self.recording.session = None;
                self.set_status(
                    "Recording cancelled: the audio output changed",
                    true,
                    ui_time,
                );
            }
            Some(RecordPhase::Recording { .. }) => {
                self.finish_recording_as_edit(ui_time);
            }
            None => {}
        }
    }

    /// Cumulative tick relative to the recording start: loop wraps observed
    /// by per-frame polling advance the base by the loop length so each pass
    /// keeps increasing ticks (pass N = `[N*loop_len, (N+1)*loop_len)`).
    pub(crate) fn record_rel_tick(&mut self, at_ns: u64) -> u64 {
        let raw = self.tick_at_ns(at_ns);
        let Some(session) = &mut self.recording.session else {
            return 0;
        };
        let RecordPhase::Recording {
            start_tick,
            loop_len_ticks,
            wrap_count,
            last_raw_tick,
            ..
        } = &mut session.phase
        else {
            return 0;
        };
        // Wrap counting lives in `poll_loop_wraps` (per-frame playhead
        // polling); event timestamps only sample the current pass here.
        *last_raw_tick = raw;
        (raw + *wrap_count * *loop_len_ticks).saturating_sub(*start_tick)
    }

    pub(super) fn completed_take_loops(&self) -> Option<u64> {
        let baseline = self.recording.wrap_origin?;
        Some(self.latest_telemetry?.loop_wraps.saturating_sub(baseline))
    }

    /// Input can be drained for the first time after one or more wraps.
    /// Preserve the full elapsed capture span instead of trimming to the
    /// fraction of a loop visible in the latest cursor.
    pub(super) fn capture_clock(&self, tempo: &TempoMap) -> Option<TelemetrySnapshot> {
        let mut clock = self.latest_telemetry.filter(|t| t.playing)?;
        let region = self.project.transport.loop_region;
        if region.enabled
            && region.is_valid()
            && let Some(passes) = self.completed_take_loops()
            && passes > 0
        {
            let len = tempo
                .tick_to_sample(region.end_tick, clock.sample_rate)
                .saturating_sub(tempo.tick_to_sample(region.start_tick, clock.sample_rate));
            clock.playhead_sample = clock
                .playhead_sample
                .saturating_add(len.saturating_mul(passes));
        }
        Some(clock)
    }

    /// Stamp every rendered boundary, including complete loops between UI polls.
    pub(super) fn poll_loop_wraps(&mut self) {
        let rendered = self.completed_take_loops();
        let playhead = self.transport.playhead_tick;
        let Some(session) = &mut self.recording.session else {
            return;
        };
        let RecordSession {
            phase,
            audio,
            extra_audio,
            ..
        } = session;
        let RecordPhase::Recording {
            start_tick,
            loop_len_ticks,
            wrap_count,
            last_raw_tick,
            prev_playhead_tick,
            audio_pass_frames,
            ..
        } = phase
        else {
            return;
        };
        let observed = rendered.unwrap_or_else(|| {
            // No engine clock (e.g. an offline input session).
            let crossed = playhead < *last_raw_tick
                && *last_raw_tick - playhead >= (*loop_len_ticks / 8).max(1);
            wrap_count.saturating_add(u64::from(crossed))
        });
        while *loop_len_ticks > 0 && *wrap_count < observed {
            *wrap_count += 1;
            if let Some(primary) = audio {
                // A poll observes a wrap *after* draining input. The drain
                // may already include part of the next pass. Stamp the
                // actual loop edge, using the locked tempo and input rate.
                let region = self.project.transport.loop_region;
                let tempo = self.project.tempo_map();
                let boundary = |take: &AudioTake| {
                    if region.enabled
                        && region.is_valid()
                        && *start_tick < region.end_tick
                        && region.length_ticks() == *loop_len_ticks
                    {
                        // The first pass runs from Record, wherever that
                        // was, to the loop end. Every later one is a cycle.
                        let at = |tick| tempo.tick_to_sample(tick, take.sample_rate);
                        let end = at(region.end_tick);
                        let first = end.saturating_sub(at(*start_tick));
                        let cycle = end.saturating_sub(at(region.start_tick));
                        let frames = first.saturating_add(cycle.saturating_mul(*wrap_count - 1));
                        usize::try_from(frames).unwrap_or(usize::MAX)
                    } else {
                        take.captured_frames() as usize
                    }
                };
                audio_pass_frames.push(boundary(primary));
                for (_, extra) in extra_audio.iter_mut() {
                    extra.pass_frames.push(boundary(extra));
                }
            }
        }
        *last_raw_tick = playhead;
        *prev_playhead_tick = playhead;
    }

    pub(crate) fn record_note_on(&mut self, pitch: u8, velocity: u8, at_ns: u64) {
        self.record_local_event(LiveMidiEvent::NoteOn { pitch, velocity }, at_ns);
    }

    pub(crate) fn record_note_off(&mut self, pitch: u8, at_ns: u64) {
        self.record_local_event(LiveMidiEvent::NoteOff { pitch }, at_ns);
    }

    fn record_local_event(&mut self, event: LiveMidiEvent, at_ns: u64) {
        if self.recording.session.is_none() {
            let tempo = self.project.tempo_map();
            self.remember_played_midi(event, MidiSource::Local, at_ns, &tempo, &[]);
            return;
        }
        // A rendered block can cross Punch In before that part of the block is
        // audible. Do not turn a locally played pickup into a note at tick zero.
        if self.project.transport.punch_region.punch_in
            && let Some(RecordSession {
                phase:
                    RecordPhase::Recording {
                        start_tick,
                        wrap_count: 0,
                        ..
                    },
                ..
            }) = self.recording.session.as_ref()
            && self.tick_at_ns(at_ns) < *start_tick
        {
            return;
        }
        let rel = self.record_rel_tick(at_ns);
        self.record_midi_event(MidiSource::Local, event, rel);
    }

    pub(super) fn record_midi_event(&mut self, source: MidiSource, event: LiveMidiEvent, rel: u64) {
        let Some(RecordSession {
            phase: RecordPhase::Recording { start_tick, .. },
            midi,
            ..
        }) = self.recording.session.as_mut()
        else {
            return;
        };
        if self
            .recording
            .punch_out_tick
            .is_some_and(|end| rel >= end.saturating_sub(*start_tick))
        {
            return;
        }
        for take in midi {
            take.record(source, event, rel);
        }
    }
}

impl MidiRecording {
    pub(super) fn is_empty(&self) -> bool {
        self.active_notes.is_empty() && self.notes.is_empty() && self.control_events.is_empty()
    }

    pub(super) fn record(&mut self, source: MidiSource, event: LiveMidiEvent, rel: u64) {
        let Self {
            active_notes,
            notes,
            control_events,
            ..
        } = self;
        let channel = source.channel();
        let mut finish_note = |pitch, channel, (start, velocity): (u64, u8)| {
            notes.push(MidiNote {
                id: 0,
                pitch,
                velocity: velocity.clamp(1, 127),
                start_tick: start,
                // A tapped key can be shorter than the former 60-tick
                // minimum; punch-out still trims it at landing time.
                duration_ticks: rel.saturating_sub(start).max(1),
                channel,
            });
        };
        let mut control = |kind: MidiControlKind, value| {
            if kind.is_persistable() {
                control_events.push(MidiControlPoint {
                    id: 0,
                    tick: rel,
                    kind,
                    value: kind.clamp_value(value),
                    channel,
                });
            }
        };
        match event {
            LiveMidiEvent::NoteOn { pitch, velocity } => {
                if let Some(previous) = active_notes.insert((source, pitch), (rel, velocity)) {
                    finish_note(pitch, channel, previous);
                }
            }
            LiveMidiEvent::NoteOff { pitch } => {
                if let Some(previous) = active_notes.remove(&(source, pitch)) {
                    finish_note(pitch, channel, previous);
                }
            }
            LiveMidiEvent::AllNotesOff => {
                active_notes.retain(|&(owner, pitch), &mut previous| {
                    if owner == source {
                        finish_note(pitch, owner.channel(), previous);
                    }
                    owner != source
                });
            }
            LiveMidiEvent::ControlChange { cc, value } => {
                control(MidiControlKind::ControlChange(cc), i16::from(value))
            }
            LiveMidiEvent::PitchBend(value) => control(MidiControlKind::PitchBend, value),
            LiveMidiEvent::ChannelPressure { value } => {
                control(MidiControlKind::ChannelPressure, i16::from(value));
            }
            LiveMidiEvent::PolyPressure { pitch, value } => {
                control(MidiControlKind::PolyPressure(pitch), i16::from(value));
            }
        }
    }
}

impl DawApp {
    pub(crate) fn release_all_live_inputs(&mut self) {
        let mut cmds = Vec::new();
        let held = self
            .keys
            .qwerty_held
            .drain()
            .map(|(_, held)| held)
            .chain(self.keys.mouse_held_note.take())
            .collect::<Vec<_>>();
        for (targets, pitch) in held {
            self.record_note_off(pitch, monotonic_ns());
            for track_id in targets {
                cmds.push(Command::NoteOff { track_id, pitch });
            }
        }
        if let Some((track_id, pitch)) = self.piano_roll.cancel_active_drag() {
            cmds.push(Command::NoteOff { track_id, pitch });
        }
        for cmd in cmds {
            self.send_command(cmd);
        }
    }

    pub(crate) fn panic_all_notes(&mut self) {
        self.keys.qwerty_held.clear();
        self.keys.mouse_held_note = None;
        let _ = self.piano_roll.cancel_active_drag();
        self.send_command(Command::AllNotesOff);
    }
}
