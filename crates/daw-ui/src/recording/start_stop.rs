//! Starting and finishing a recording pass.

use super::*;

impl DawApp {
    pub(crate) fn start_recording(&mut self, ui_time: f64) {
        if self.recording.is_finalizing() {
            self.set_status("Finalizing recording…", false, ui_time);
            return;
        }
        // A parked take must be retried/saved/discarded first: recording over
        // it would silently overwrite it when the new take fails to land.
        if !self.recording.unsaved_takes.is_empty() {
            self.set_status("Save or discard the unsaved take first", true, ui_time);
            return;
        }
        if self.recording.session.is_some() {
            self.set_status("Finish the current recording first", true, ui_time);
            return;
        }
        if self.audio.engine.is_none() {
            return;
        }
        let target_track = match recording_target(&self.project, self.active_track_id()) {
            Ok(id) => id,
            Err(message) => {
                self.set_status(message, true, ui_time);
                return;
            }
        };
        self.cancel_desk_gesture();
        self.stop_sample_preview();
        self.clear_live_cues();
        let meter = self.project.signature_map();
        let punch = self.project.transport.punch_region;
        if punch.punch_in && !punch.is_valid() {
            self.set_status(
                "Set a punch range or turn Punch In off before recording",
                true,
                ui_time,
            );
            return;
        }
        let region = self.project.transport.loop_region;
        let loop_len_ticks = if region.enabled && region.is_valid() {
            region.length_ticks()
        } else {
            0
        };
        let punch_in_tick = if punch.punch_in {
            punch.start_tick
        } else {
            self.transport.playhead_tick
        };
        let punch_out_tick =
            (punch.punch_out && punch.end_tick > punch_in_tick).then_some(punch.end_tick);
        let punch_seek = punch
            .punch_in
            .then(|| meter.shift_bars(punch_in_tick, -i64::from(self.recording.pre_roll_bars)));
        let transport_start = punch_seek.unwrap_or(self.transport.playhead_tick);
        // Reject unreachable punches before opening streams or journals.
        // The loop end is exclusive for entering a take, inclusive for leaving it.
        if loop_len_ticks > 0
            && ((punch.punch_in && punch_in_tick >= region.end_tick)
                || (punch.punch_out && punch.end_tick > region.end_tick))
        {
            self.set_status(
                "Punch is outside the active loop. Move the punch or disable Loop.",
                true,
                ui_time,
            );
            return;
        }
        if punch.punch_out && !punch.punch_in && punch_out_tick.is_none() {
            self.set_status(
                "Move the playhead before Punch Out or disable Punch Out.",
                true,
                ui_time,
            );
            return;
        }
        self.stop_take_preview();
        let (midi, audio_tracks) = armed_inputs(&self.project, target_track);
        let mut takes = Vec::new();
        if !audio_tracks.is_empty() {
            if !self.open_live_input(ui_time) {
                return;
            }
            let Some(input) = self.recording.live_input.as_mut() else {
                return;
            };
            // Refuse the entire pass before starting any journals. Falling back
            // to the last available channel could silently record another mic.
            if let Some((id, map)) = audio_tracks
                .iter()
                .find(|(_, map)| !map.available_on(input.capture_channels()))
            {
                let name = &self.project.track(*id).unwrap().name;
                self.set_status(
                    format!(
                        "{} is unavailable for {name}. Check Rec Input.",
                        map.label()
                    ),
                    true,
                    ui_time,
                );
                return;
            }
            input.set_channel_map(audio_tracks[0].1);
            input.discard();
            let sample_rate = input.sample_rate;
            let dropped = input.dropped_frames();
            let errors = input.error_count();
            for (id, map) in audio_tracks {
                let (journal, journal_error) =
                    start_journal(&self.project.track(id).unwrap().name, sample_rate);
                takes.push((
                    id,
                    AudioTake {
                        map,
                        sample_rate,
                        dropped_at_start: dropped,
                        dropped_seen: dropped,
                        errors_at_start: errors,
                        journal,
                        journal_error,
                        ..Default::default()
                    },
                ));
            }
        }
        self.studio.last_takes.clear();
        set_track_armed(&mut self.project, target_track, true);
        self.sync_armed_track();
        let mut takes = takes.into_iter();
        let (track_id, audio) = takes
            .next()
            .map_or((target_track, None), |(id, take)| (id, Some(take)));
        let extra_audio = takes.collect();
        self.recording.wrap_origin = self
            .audio
            .engine
            .as_ref()
            .map(|engine| engine.telemetry.loop_wraps());
        self.recording.punch_out_tick = punch_out_tick;
        self.recording.pending_punch = Some((punch_in_tick, punch_out_tick));
        let sig = meter.at(transport_start);
        let total_beats = u32::from(self.recording.count_in_bars) * u32::from(sig.numerator.max(1));
        self.recording.timing_lock = Some(TimingLock::of(&self.project));
        if total_beats > 0 {
            let cmd_tx = self.audio.engine.as_mut().map(|c| &mut c.cmd_tx);
            if let Some(tick) = punch_seek {
                self.transport
                    .issue_seek_tick(tick, &mut self.project.transport, cmd_tx);
            }
            let generation = self.transport.begin_count_in(
                &mut self
                    .audio
                    .engine
                    .as_mut()
                    .expect("engine checked at arm")
                    .cmd_tx,
                total_beats,
            );
            self.recording.session = Some(RecordSession {
                track_id,
                audio,
                extra_audio,
                midi,
                phase: RecordPhase::CountIn {
                    started_at: ui_time,
                    total_beats,
                    start_tick: transport_start,
                    generation,
                },
            });
            self.set_status(
                format!("Count-in ({} bar)…", self.recording.count_in_bars),
                false,
                ui_time,
            );
        } else if let Some(tick) = punch_seek {
            let generation = self.transport.begin_punch(
                tick,
                &mut self.project.transport,
                &mut self
                    .audio
                    .engine
                    .as_mut()
                    .expect("engine checked at arm")
                    .cmd_tx,
            );
            self.recording.session = Some(RecordSession {
                track_id,
                audio,
                extra_audio,
                midi,
                phase: RecordPhase::PreRoll {
                    punch_in_tick,
                    punch_out_tick,
                    generation,
                },
            });
            self.set_status("Waiting for Punch In…", false, ui_time);
        } else {
            let start_tick = self.transport.playhead_tick;
            let cmd_tx = self.audio.engine.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .set_playing(&mut self.project.transport, true, cmd_tx);
            self.recording.session = Some(RecordSession {
                track_id,
                audio,
                extra_audio,
                midi,
                phase: RecordPhase::Recording {
                    start_tick,
                    loop_len_ticks,
                    wrap_count: 0,
                    last_raw_tick: start_tick,
                    prev_playhead_tick: start_tick,
                    audio_pass_frames: Vec::new(),
                },
            });
            let source = self.recording.session.as_ref().unwrap().source();
            self.set_status(format!("Recording {source}…"), false, ui_time);
        }
    }

    pub(crate) fn finish_recording(&mut self, ui_time: f64, commit: bool) -> bool {
        self.poll_loop_wraps();
        let cum_rel_end = self.record_rel_tick(monotonic_ns());
        let reached_punch_out = self.reached_punch_out();
        let Some(session) = self.recording.session.take() else {
            return false;
        };
        let punch_out = self.recording.punch_out_tick.take();
        self.recording.pending_punch = None;
        let cmd_tx = self.audio.engine.as_mut().map(|c| &mut c.cmd_tx);
        self.transport
            .set_playing(&mut self.project.transport, false, cmd_tx);
        self.send_command(Command::SetLoopEnabled(
            self.project.transport.loop_region.enabled,
        ));
        let RecordSession {
            track_id,
            phase,
            audio,
            extra_audio,
            midi,
        } = session;
        let RecordPhase::Recording {
            start_tick,
            loop_len_ticks,
            audio_pass_frames,
            ..
        } = phase
        else {
            self.recording.timing_lock = None;
            self.send_command(Command::CancelCountIn);
            let message = if matches!(phase, RecordPhase::CountIn { .. }) {
                "Cancelled count-in"
            } else {
                "Cancelled before Punch In"
            };
            self.set_status(message, false, ui_time);
            return false;
        };
        if !commit {
            self.recording.timing_lock = None;
            // The recovery snapshot may hold the notes that were just dropped.
            if !midi.is_empty() {
                self.retire_recovered_take();
            }
            self.set_status("Recording cancelled", false, ui_time);
            return false;
        }
        let punch_limit = punch_out.map(|end| end.saturating_sub(start_tick));
        let rel_end = match punch_limit {
            Some(limit) if reached_punch_out => limit,
            Some(limit) => cum_rel_end.min(limit),
            None => cum_rel_end,
        };
        let midi = StoppedMidi {
            tracks: midi,
            start_tick,
            loop_len_ticks,
            rel_end,
            punch_in: self.punched_in(),
            punch_limit,
            overdub: self.recording.midi_overdub,
        };
        if let Some(mut take) = audio {
            let mut extras = extra_audio;
            let tempo = self.project.tempo_map();
            let max_frames = punch_out.map(|end| {
                let start = tempo.tick_to_sample(start_tick, take.sample_rate);
                let end = tempo.tick_to_sample(end, take.sample_rate);
                usize::try_from(end.saturating_sub(start).max(1)).unwrap_or(usize::MAX)
            });
            // Drain the residual ring (captured since the last poll) once,
            // demuxing it into the primary and every extra take by their
            // own channel maps, so extra tracks keep the final tail.
            let input_counters = self.drain_finish_residual(&mut take, &mut extras, start_tick);
            // Passes become takes over the loop wherever Record was pressed,
            // once playback has wrapped. Without a wrap a recording from
            // elsewhere is one ordinary clip.
            let region = self.project.transport.loop_region;
            // The transport can keep wrapping while a disconnected input
            // delivers nothing. Only count boundaries reached by the audio.
            let captured = take.captured_frames();
            let wrapped = audio_pass_frames.first().is_some_and(|&frame| {
                frame as u64 <= captured && max_frames.is_none_or(|limit| frame < limit)
            });
            let loop_span = (loop_len_ticks > 0
                && region.enabled
                && region.is_valid()
                && region.length_ticks() == loop_len_ticks
                && if region.start_tick == start_tick {
                    let cycle_frames = tempo
                        .tick_to_sample(region.end_tick, take.sample_rate)
                        .saturating_sub(tempo.tick_to_sample(region.start_tick, take.sample_rate));
                    (wrapped || (rel_end >= loop_len_ticks && captured >= cycle_frames))
                        && punch_limit.is_none_or(|limit| limit >= loop_len_ticks)
                } else {
                    wrapped && start_tick < region.end_tick
                })
            .then_some((region.start_tick, loop_len_ticks));
            let loop_lead = loop_span.map_or_else(LoopLead::default, |(loop_start, _)| {
                let from_start =
                    tempo.tick_to_seconds(start_tick) - tempo.tick_to_seconds(loop_start);
                LoopLead {
                    missing_secs: from_start.max(0.0),
                    pickup_secs: (-from_start).max(0.0),
                }
            });
            let stopped = std::iter::once((track_id, take, audio_pass_frames))
                .chain(extras.into_iter().map(|(track, mut take)| {
                    let frames = std::mem::take(&mut take.pass_frames);
                    (track, take, frames)
                }))
                .map(|(track_id, audio, pass_frames)| StoppedTake {
                    track_id,
                    audio,
                    pass_frames,
                    destination: self.recording_destination(track_id),
                })
                .collect();
            let settings = FinalizeSettings {
                max_frames,
                start_tick: match loop_span {
                    Some((loop_start, _)) => start_tick.min(loop_start),
                    None => start_tick,
                },
                offset_ms: self.recording.offset_ms,
                loop_span,
                loop_lead,
                input_counters,
                project_path: self.doc.path.clone(),
            };
            let fallback = self.start_recording_finalization(stopped, settings, midi, ui_time);
            if !self.recording.is_finalizing() {
                // The worker could not start and the take was parked; no
                // later completion will release a timing lock.
                self.recording.timing_lock = None;
            }
            // The UI retains MIDI until the matching audio can land in the
            // same undo step. A worker startup failure must not lose MIDI.
            return fallback.is_some_and(|midi| self.land_midi(midi, ui_time));
        }
        self.recording.timing_lock = None;
        self.land_midi(midi, ui_time)
    }

    pub(super) fn land_midi(&mut self, mut batch: StoppedMidi, ui_time: f64) -> bool {
        if batch.tracks.is_empty() {
            return false;
        }
        let mut landed = 0;
        for take in std::mem::take(&mut batch.tracks) {
            if self.land_midi_track(take, &batch, ui_time) {
                landed += 1;
            }
        }
        if landed > 0 {
            self.sync_sequence_to_engine();
            if landed > 1 {
                self.set_status(format!("Recorded MIDI on {landed} tracks"), false, ui_time);
            }
        } else if self.recording.unsaved_takes.is_empty() {
            self.set_status("Recording stopped (no MIDI notes captured)", false, ui_time);
        }
        landed > 0
    }

    /// A recording started ahead of the loop that then went round it is two
    /// things: a pickup that ends where the loop starts, and loop passes.
    /// `None` when it is not such a recording.
    fn split_loop_pickup(
        project: &Project,
        take: &MidiRecording,
        batch: &StoppedMidi,
    ) -> Option<(MidiRecording, StoppedMidi, MidiRecording, StoppedMidi)> {
        let region = project.transport.loop_region;
        let looped = batch.loop_len_ticks > 0
            && region.enabled
            && region.length_ticks() == batch.loop_len_ticks
            && batch.start_tick < region.start_tick
            && batch.rel_end > region.end_tick - batch.start_tick;
        if !looped {
            return None;
        }
        let edge = region.start_tick - batch.start_tick;
        let mut pickup = MidiRecording {
            track_id: take.track_id,
            ..Default::default()
        };
        let mut passes = MidiRecording {
            track_id: take.track_id,
            ..Default::default()
        };
        let held = take
            .active_notes
            .iter()
            .map(|(&(source, pitch), &(start, velocity))| MidiNote {
                id: 0,
                pitch,
                velocity: velocity.clamp(1, 127),
                start_tick: start,
                duration_ticks: batch.rel_end.saturating_sub(start).max(1),
                channel: source.channel(),
            });
        for note in take.notes.iter().copied().chain(held) {
            // A note held across the loop start sounds on both sides of it.
            if note.start_tick < edge {
                pickup.notes.push(MidiNote {
                    duration_ticks: note.duration_ticks.min(edge - note.start_tick),
                    ..note
                });
            }
            if note.end_tick() > edge {
                let start = note.start_tick.max(edge);
                passes.notes.push(MidiNote {
                    start_tick: start - edge,
                    duration_ticks: note.end_tick() - start,
                    ..note
                });
            }
        }
        for point in &take.control_events {
            if point.tick < edge {
                pickup.control_events.push(*point);
            } else {
                passes.control_events.push(MidiControlPoint {
                    tick: point.tick - edge,
                    ..*point
                });
            }
        }
        let part = |start_tick, rel_end, loop_len_ticks, punch_limit| StoppedMidi {
            tracks: Vec::new(),
            start_tick,
            loop_len_ticks,
            rel_end,
            punch_in: batch.punch_in,
            punch_limit,
            overdub: batch.overdub,
        };
        Some((
            pickup,
            // The limit keeps the pickup's clip from being rounded up into the loop.
            part(batch.start_tick, edge, 0, Some(edge)),
            passes,
            part(
                region.start_tick,
                batch.rel_end - edge,
                batch.loop_len_ticks,
                batch.punch_limit.map(|limit| limit.saturating_sub(edge)),
            ),
        ))
    }

    fn land_midi_track(&mut self, take: MidiRecording, batch: &StoppedMidi, ui_time: f64) -> bool {
        let mut landed = false;
        for placed in Self::place_midi_track(&mut self.project, take, batch) {
            match placed {
                Ok((track_id, clip_id, message)) => {
                    self.selected_track_id = Some(track_id);
                    self.selected_clip = Some(SelectedClip::Midi(clip_id));
                    self.set_status(message, false, ui_time);
                    landed = true;
                }
                Err(message) => self.set_status(message, true, ui_time),
            }
        }
        landed
    }

    /// The song with the MIDI take in progress already placed, for the
    /// recovery snapshot: until Stop the notes exist only in memory. `None`
    /// while nothing has been played.
    pub(crate) fn project_with_midi_take(&self) -> Option<Project> {
        if !self.recording.has_pending_midi() {
            return None;
        }
        if let Some(job) = &self.recording.finalization {
            return self.recover_midi_tracks(&job.midi.tracks, &job.midi);
        }
        let session = self.recording.session.as_ref()?;
        let RecordPhase::Recording {
            start_tick,
            loop_len_ticks,
            wrap_count,
            ..
        } = session.phase
        else {
            return None;
        };
        let punch_limit = self
            .recording
            .punch_out_tick
            .map(|end| end.saturating_sub(start_tick));
        let elapsed = (self.tick_at_ns(monotonic_ns()) + wrap_count * loop_len_ticks)
            .saturating_sub(start_tick);
        let batch = StoppedMidi {
            tracks: Vec::new(),
            start_tick,
            loop_len_ticks,
            rel_end: punch_limit.map_or(elapsed, |limit| elapsed.min(limit)),
            punch_in: self.punched_in(),
            punch_limit,
            overdub: self.recording.midi_overdub,
        };
        self.recover_midi_tracks(&session.midi, &batch)
    }

    fn recover_midi_tracks(
        &self,
        tracks: &[MidiRecording],
        batch: &StoppedMidi,
    ) -> Option<Project> {
        let mut project = self.project.clone();
        let mut placed = false;
        for take in tracks {
            placed |= Self::place_midi_track(&mut project, take.clone(), batch)
                .iter()
                .any(Result::is_ok);
        }
        placed.then_some(project)
    }

    fn punched_in(&self) -> bool {
        self.recording
            .timing_lock
            .as_ref()
            .is_some_and(|lock| lock.punch_region.punch_in)
    }

    /// Puts a new MIDI take in the place of what it was recorded over, and
    /// says what became of that.
    fn replace_under(project: &mut Project, track: u64, clip: u64, span: (u64, u64)) -> String {
        let versions = super::takes::version_count(project, track);
        let replaced = project.replace_midi_under(track, clip, span);
        super::takes::replaced_text(replaced) + &super::takes::kept_text(project, track, versions)
    }

    /// Puts one track's MIDI take into `project`. Each clip it became is
    /// returned as `(track, clip, message)`, or why there was no room for it.
    /// Empty when nothing was played.
    fn place_midi_track(
        project: &mut Project,
        take: MidiRecording,
        batch: &StoppedMidi,
    ) -> Vec<Result<(u64, u64, String), &'static str>> {
        if let Some((pickup, pickup_batch, passes, pass_batch)) =
            Self::split_loop_pickup(project, &take, batch)
        {
            let mut placed = Self::place_midi_track(project, pickup, &pickup_batch);
            placed.extend(Self::place_midi_track(project, passes, &pass_batch));
            return placed;
        }
        let MidiRecording {
            track_id,
            active_notes,
            mut notes,
            mut control_events,
        } = take;
        let StoppedMidi {
            start_tick,
            loop_len_ticks,
            rel_end,
            punch_in,
            punch_limit,
            overdub,
            ..
        } = *batch;
        for ((source, pitch), (note_start, velocity)) in active_notes {
            notes.push(MidiNote {
                id: 0,
                pitch,
                velocity: velocity.clamp(1, 127),
                start_tick: note_start,
                duration_ticks: rel_end.saturating_sub(note_start).max(1),
                channel: source.channel(),
            });
        }
        // The usual minimum note length must not extend a last-moment
        // attack past punch-out (or manufacture a new, empty loop pass).
        if let Some(limit) = punch_limit {
            notes.retain_mut(|note| {
                note.duration_ticks = note
                    .duration_ticks
                    .min(limit.saturating_sub(note.start_tick));
                note.duration_ticks > 0
            });
            control_events.retain(|point| point.tick < limit);
        }
        if notes.is_empty() && control_events.is_empty() {
            return Vec::new();
        }

        // A pass begun partway through the loop is shorter than a full
        // cycle. Keep the existing linear/overdub behavior if all events
        // fit before the first wrap (including a punch ending at the seam).
        let region = project.transport.loop_region;
        let captured_end = notes
            .iter()
            .map(|note| note.end_tick())
            .chain(
                control_events
                    .iter()
                    .map(|point| point.tick.saturating_add(1)),
            )
            .max()
            .unwrap_or(0);
        let loop_takes = loop_len_ticks > 0
            && punch_limit.is_none_or(|limit| limit >= loop_len_ticks)
            && region.enabled
            && region.length_ticks() == loop_len_ticks
            && (region.start_tick..region.end_tick).contains(&start_tick)
            && (captured_end > region.end_tick - start_tick
                || (start_tick == region.start_tick
                    && rel_end.max(captured_end) >= loop_len_ticks));

        // Capture ticks are relative to Record, not to the clip. Restore
        // the partial first pass's offset before splitting at loop edges.
        let meter = project.signature_map();
        let clip_start = if loop_takes {
            region.start_tick
        } else if punch_in {
            start_tick
        } else {
            meter.floor(start_tick, daw_core::GridDivision::Bar)
        };
        let offset = start_tick - clip_start;
        for note in &mut notes {
            note.start_tick = note.start_tick.saturating_add(offset);
        }
        for point in &mut control_events {
            point.tick = point.tick.saturating_add(offset);
        }
        let event_end = captured_end.saturating_add(offset);

        if loop_takes {
            let loop_len = loop_len_ticks;
            // The active take is the last pass with content; stopping just
            // after a wrap must not select the new empty pass.
            let pass_count = (event_end.div_ceil(loop_len)).max(1) as usize;
            let active_pass = pass_count - 1;
            let note_total = notes.len();
            let Some(clip_id) =
                project.add_clip(track_id, "Recorded MIDI", region.start_tick, loop_len)
            else {
                return vec![Err(NO_ROOM_FOR_TAKE)];
            };
            let mut takes = Vec::new();
            for pass in 0..pass_count {
                let base = pass as u64 * loop_len;
                let pass_end = base.saturating_add(loop_len);
                let mut take_notes = Vec::new();
                for note in &notes {
                    // A sustained note belongs to each pass it intersects.
                    // Keep both sides of the seam as independently playable notes.
                    if note.end_tick() <= base || note.start_tick >= pass_end {
                        continue;
                    }
                    let local_start = note.start_tick.saturating_sub(base);
                    let local_end = note.end_tick().min(pass_end) - base;
                    let id = if pass == active_pass {
                        match project.add_note_with_channel(
                            track_id,
                            clip_id,
                            note.pitch,
                            note.velocity,
                            local_start,
                            local_end - local_start,
                            note.channel,
                        ) {
                            Some(id) => id,
                            None => continue,
                        }
                    } else {
                        project.allocate_id()
                    };
                    take_notes.push(MidiNote {
                        id,
                        pitch: note.pitch,
                        velocity: note.velocity,
                        start_tick: local_start,
                        duration_ticks: local_end - local_start,
                        channel: note.channel,
                    });
                }
                let mut take_controls = Vec::new();
                for point in &control_events {
                    if point.tick < base || point.tick >= pass_end {
                        continue;
                    }
                    let local = point.tick - base;
                    let id = if pass == active_pass {
                        match project.add_control_point_with_channel(
                            track_id,
                            clip_id,
                            point.kind,
                            local,
                            point.value,
                            point.channel,
                        ) {
                            Some(id) => id,
                            None => continue,
                        }
                    } else {
                        project.allocate_id()
                    };
                    take_controls.push(MidiControlPoint {
                        id,
                        tick: local,
                        kind: point.kind,
                        value: point.value,
                        channel: point.channel,
                    });
                }
                takes.push(MidiTake {
                    name: format!("Take {}", pass + 1),
                    notes: take_notes,
                    control_events: take_controls,
                });
            }
            if let Some(clip) = project.clip_mut(track_id, clip_id) {
                clip.takes = takes;
                clip.active_take = active_pass;
            }
            let replaced = if overdub {
                String::new()
            } else {
                let span = (region.start_tick, region.end_tick);
                Self::replace_under(project, track_id, clip_id, span)
            };
            let message = format!(
                "Recorded {}{replaced}",
                crate::theme::counted(note_total, "MIDI note")
            );
            return vec![Ok((track_id, clip_id, message))];
        }

        let max_note_end = event_end.max(rel_end.saturating_add(offset));
        // A punch is an explicit edit window. Keep a newly recorded MIDI
        // clip inside it, rather than rounding out to unrelated adjacent bars.
        let clip_len = if punch_in || punch_limit.is_some() {
            max_note_end.max(1)
        } else {
            let last_tick = clip_start.saturating_add(max_note_end.saturating_sub(1));
            meter
                .next(last_tick, daw_core::GridDivision::Bar)
                .saturating_sub(clip_start)
        };
        let note_count = notes.len();
        // Overdub: merge into the existing clip overlapping the take window
        // (committed at take end) instead of creating an overlapping duplicate.
        if overdub {
            // A new clip is padded to bars for arrangement. That padding isn't
            // recorded time and must not select or untrim a neighboring clip.
            let take_end = start_tick.saturating_add(rel_end.max(captured_end));
            // The take window may overlap a clip that starts after
            // some of the performance. Keep the whole take in a new clip
            // when merging would lose a leading note or controller.
            let first_event = notes
                .iter()
                .map(|n| n.start_tick)
                .chain(control_events.iter().map(|p| p.tick))
                .min()
                .unwrap_or(0);
            let first_tick = clip_start.saturating_add(first_event);
            let event_end_tick = clip_start.saturating_add(event_end);
            // A right trim only shortens the clip; the notes past its end stay
            // in the source. Growing such a clip would make them audible again.
            let hides_tail = |clip: &daw_core::Clip| {
                !clip.looped
                    && (clip.notes.iter().any(|n| n.end_tick() > clip.length_ticks)
                        || clip
                            .control_events
                            .iter()
                            .any(|p| p.tick >= clip.length_ticks))
            };
            // A part built from several takes is several clips. Each gets what
            // was played over it.
            let in_song = |tick: u64| clip_start.saturating_add(tick);
            let song_notes: Vec<MidiNote> = notes
                .iter()
                .map(|n| MidiNote {
                    start_tick: in_song(n.start_tick),
                    ..*n
                })
                .collect();
            let song_points: Vec<MidiControlPoint> = control_events
                .iter()
                .map(|p| MidiControlPoint {
                    tick: in_song(p.tick),
                    ..*p
                })
                .collect();
            let window = (start_tick, take_end);
            let comp = project.overdub_midi_comp(track_id, window, &song_notes, &song_points);
            if let OverdubbedComp::Into(clip) = comp {
                let message = format!(
                    "Overdubbed {} into the takes you chose",
                    crate::theme::counted(note_count, "MIDI note")
                );
                return vec![Ok((track_id, clip, message))];
            }
            let existing = project.track(track_id).and_then(|track| {
                if comp == OverdubbedComp::Outside {
                    // Growing one clip of the comp would cover the next.
                    return None;
                }
                track
                    .clips
                    .iter()
                    .filter(|clip| {
                        // A muted guide must stay silent. A Steps clip owns
                        // its generated notes; appending raw notes would make
                        // its editable pattern disagree with playback.
                        !clip.muted
                            && clip.pattern.is_none()
                            && clip.start_tick <= first_tick
                            && clip.start_tick < take_end
                            && clip.start_tick.saturating_add(clip.length_ticks) > start_tick
                            // Played past a trimmed end: keep the take whole in
                            // a new clip rather than reveal the hidden tail.
                            && (!hides_tail(clip)
                                || event_end_tick
                                    <= clip.start_tick.saturating_add(clip.length_ticks))
                            // A trimmed loop can expose less than one cycle.
                            // Keep an overdub outside that window linear.
                            && (!clip.looped
                                || event_end_tick
                                    <= clip.start_tick.saturating_add(clip.editable_midi_ticks()))
                    })
                    .min_by_key(|clip| clip.start_tick)
                    .map(|clip| {
                        (
                            clip.id,
                            clip.start_tick,
                            clip.start_tick.saturating_add(clip.length_ticks),
                            clip.looped || hides_tail(clip),
                        )
                    })
            });
            if let Some((existing_id, existing_start, existing_end, preserve_length)) = existing {
                let local = |tick: u64| clip_start.saturating_add(tick) - existing_start;
                for note in &notes {
                    project.add_note_with_channel(
                        track_id,
                        existing_id,
                        note.pitch,
                        note.velocity,
                        local(note.start_tick),
                        note.duration_ticks,
                        note.channel,
                    );
                }
                for point in &control_events {
                    project.add_control_point_with_channel(
                        track_id,
                        existing_id,
                        point.kind,
                        local(point.tick),
                        point.value,
                        point.channel,
                    );
                }
                if take_end > existing_end && !preserve_length {
                    // Keep the usual bar-aligned extension only when the
                    // recorded pass genuinely outlasts the existing clip.
                    // A trimmed clip keeps its length: its take ends inside.
                    let new_end = clip_start.saturating_add(clip_len);
                    let _ = project.resize_clip(track_id, existing_id, new_end - existing_start);
                }
                if let Some(clip) = project.clip_mut(track_id, existing_id) {
                    clip.notes.sort_by_key(|n| (n.start_tick, n.pitch));
                }
                let message = format!(
                    "Overdubbed {} into clip",
                    crate::theme::counted(note_count, "MIDI note")
                );
                return vec![Ok((track_id, existing_id, message))];
            }
        }
        if let Some(clip_id) = project.add_clip(track_id, "Recorded MIDI", clip_start, clip_len) {
            for note in notes {
                let _ = project.add_note_with_channel(
                    track_id,
                    clip_id,
                    note.pitch,
                    note.velocity,
                    note.start_tick,
                    note.duration_ticks,
                    note.channel,
                );
            }
            for point in control_events {
                let _ = project.add_control_point_with_channel(
                    track_id,
                    clip_id,
                    point.kind,
                    point.tick,
                    point.value,
                    point.channel,
                );
            }
            let replaced = if overdub {
                String::new()
            } else {
                let span = (
                    start_tick,
                    start_tick.saturating_add(rel_end.max(captured_end)),
                );
                Self::replace_under(project, track_id, clip_id, span)
            };
            let message = format!(
                "Recorded {}{replaced}",
                crate::theme::counted(note_count, "MIDI note")
            );
            return vec![Ok((track_id, clip_id, message))];
        }
        vec![Err(NO_ROOM_FOR_TAKE)]
    }
}

/// A pass has one transport clock, with independent destinations per armed track.
pub(super) fn armed_inputs(
    project: &Project,
    target: u64,
) -> (Vec<MidiRecording>, Vec<(u64, daw_engine::InputChannelMap)>) {
    let mut midi = Vec::new();
    let mut audio = Vec::new();
    for track in &project.tracks {
        if !(track.armed || track.id == target) || !track.accepts_clips() {
            continue;
        }
        if let Some(map) = audio_map(track.input_source) {
            audio.push((track.id, map));
        } else {
            midi.push(MidiRecording {
                track_id: track.id,
                ..Default::default()
            });
        }
    }
    (midi, audio)
}
