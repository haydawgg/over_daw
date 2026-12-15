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
        if let Some(track) = self.project.track_mut(target_track)
            && !track.armed
        {
            track.armed = true;
        }
        let track_id = target_track;
        if self
            .project
            .track(track_id)
            .is_some_and(daw_core::Track::is_return)
        {
            if let Some(track) = self.project.track_mut(track_id) {
                track.armed = false;
            }
            self.set_status(
                "Return tracks can't record: select or arm an instrument track",
                true,
                ui_time,
            );
            return;
        }
        if self
            .project
            .track(track_id)
            .is_some_and(daw_core::Track::is_frozen)
        {
            if let Some(track) = self.project.track_mut(track_id) {
                track.armed = false;
            }
            self.set_status("Unfreeze the track before recording", true, ui_time);
            return;
        }
        let audio = if self.recording.record_audio {
            if !self.open_live_input(ui_time) {
                return;
            }
            let Some(input) = self.recording.live_input.as_mut() else {
                return;
            };
            if let Some(track) = self.project.track(track_id) {
                let map = match track.input_source {
                    daw_core::TrackInputSource::AudioMono(channel) => {
                        daw_engine::InputChannelMap::Mono(channel)
                    }
                    daw_core::TrackInputSource::AudioStereo(channel) => {
                        daw_engine::InputChannelMap::StereoPair(channel)
                    }
                    daw_core::TrackInputSource::Midi => self.recording.input_channel_map,
                };
                input.set_channel_map(map);
            }
            input.discard();
            let sample_rate = input.sample_rate;
            let track_name = self
                .project
                .track(track_id)
                .map_or("Take", |track| track.name.as_str());
            let (journal, journal_error) = start_journal(track_name, sample_rate);
            Some(AudioTake {
                samples: Vec::new(),
                started: false,
                sample_rate,
                dropped_at_start: input.dropped_frames(),
                dropped_seen: input.dropped_frames(),
                errors_at_start: input.error_count(),
                pass_frames: Vec::new(),
                journal,
                journal_error,
                ..Default::default()
            })
        } else {
            None
        };
        self.recording.extra_audio.clear();
        if let Some(input) = &self.recording.live_input {
            let sample_rate = input.sample_rate;
            let dropped_at_start = input.dropped_frames();
            let errors_at_start = input.error_count();
            self.recording.extra_audio = self
                .project
                .tracks
                .iter()
                .filter(|track| {
                    track.id != track_id
                        && track.armed
                        && track.accepts_clips()
                        && track.input_source != daw_core::TrackInputSource::Midi
                })
                .map(|track| {
                    let (journal, journal_error) = start_journal(&track.name, sample_rate);
                    (
                        track.id,
                        AudioTake {
                            samples: Vec::new(),
                            started: false,
                            sample_rate,
                            dropped_at_start,
                            dropped_seen: dropped_at_start,
                            errors_at_start,
                            pass_frames: Vec::new(),
                            journal,
                            journal_error,
                            ..Default::default()
                        },
                    )
                })
                .collect();
        }
        let source = if audio.is_some() { "audio" } else { "MIDI" };
        self.sync_armed_track();
        // Loop stays enabled in the engine so loop recordings capture one
        // take per pass (finish_recording re-syncs the flag either way).
        let loop_len_ticks = {
            let region = self.project.transport.loop_region;
            if region.enabled && region.is_valid() {
                region.length_ticks()
            } else {
                0
            }
        };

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
        let punch_in_tick = if punch.punch_in {
            punch.start_tick
        } else {
            self.transport.playhead_tick
        };
        let punch_out_tick =
            (punch.punch_out && punch.end_tick > punch_in_tick).then_some(punch.end_tick);
        let pre_roll_start =
            meter.shift_bars(punch_in_tick, -i64::from(self.recording.pre_roll_bars));
        let needs_pre_roll = punch.punch_in
            && (pre_roll_start < punch_in_tick || self.transport.playhead_tick < punch_in_tick);
        self.recording.punch_out_tick = punch_out_tick;
        self.recording.pending_punch = Some((punch_in_tick, punch_out_tick));
        let sig = meter.at(if needs_pre_roll {
            pre_roll_start
        } else {
            self.transport.playhead_tick
        });
        let total_beats = u32::from(self.recording.count_in_bars) * u32::from(sig.numerator.max(1));
        if total_beats > 0 {
            let cmd_tx = self.audio.engine.as_mut().map(|c| &mut c.cmd_tx);
            if needs_pre_roll {
                self.transport
                    .issue_seek_tick(pre_roll_start, &mut self.project.transport, cmd_tx);
            }
            let cmd_tx = self.audio.engine.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .set_playing(&mut self.project.transport, false, cmd_tx);
            self.send_command(Command::StartCountIn { beats: total_beats });
            self.recording.timing_lock = Some(TimingLock::of(&self.project));
            self.recording.session = Some(RecordSession {
                track_id,
                audio,
                phase: RecordPhase::CountIn {
                    started_at: ui_time,
                    total_beats,
                    start_tick: if needs_pre_roll {
                        pre_roll_start
                    } else {
                        self.transport.playhead_tick
                    },
                    seen_stopped: false,
                },
            });
            self.set_status(
                format!("Count-in ({} bar)…", self.recording.count_in_bars),
                false,
                ui_time,
            );
        } else if needs_pre_roll {
            let cmd_tx = self.audio.engine.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .issue_seek_tick(pre_roll_start, &mut self.project.transport, cmd_tx);
            let cmd_tx = self.audio.engine.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .set_playing(&mut self.project.transport, true, cmd_tx);
            self.recording.session = Some(RecordSession {
                track_id,
                audio,
                phase: RecordPhase::PreRoll {
                    punch_in_tick,
                    punch_out_tick,
                },
            });
            self.set_status("Pre-roll…", false, ui_time);
        } else {
            let start_tick = self.transport.playhead_tick;
            let cmd_tx = self.audio.engine.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .set_playing(&mut self.project.transport, true, cmd_tx);
            self.recording.timing_lock = Some(TimingLock::of(&self.project));
            self.recording.session = Some(RecordSession {
                track_id,
                audio,
                phase: RecordPhase::Recording {
                    start_tick,
                    active_notes: HashMap::new(),
                    notes: Vec::new(),
                    control_events: Vec::new(),
                    loop_len_ticks,
                    wrap_count: 0,
                    last_raw_tick: start_tick,
                    prev_playhead_tick: start_tick,
                    audio_pass_frames: Vec::new(),
                },
            });
            self.set_status(format!("Recording {source}…"), false, ui_time);
        }
    }

    pub(crate) fn finish_recording(&mut self, ui_time: f64, commit: bool) -> bool {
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
        } = session;
        let RecordPhase::Recording {
            start_tick,
            active_notes,
            mut notes,
            mut control_events,
            loop_len_ticks,
            audio_pass_frames,
            ..
        } = phase
        else {
            self.recording.timing_lock = None;
            self.send_command(Command::CancelCountIn);
            self.set_status("Cancelled count-in", false, ui_time);
            return false;
        };
        if !commit {
            self.recording.timing_lock = None;
            self.recording.extra_audio.clear();
            self.set_status("Recording cancelled", false, ui_time);
            return false;
        }
        if let Some(mut take) = audio {
            let mut extras = std::mem::take(&mut self.recording.extra_audio);
            // Drain the residual ring (captured since the last poll) once,
            // demuxing it into the primary and every extra take by their
            // own channel maps, so extra tracks keep the final tail.
            let input_counters =
                self.drain_finish_residual(&mut take, &mut extras, track_id, start_tick);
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
            let region = self.project.transport.loop_region;
            let settings = FinalizeSettings {
                start_tick,
                offset_ms: self.recording.offset_ms,
                loop_span: (loop_len_ticks > 0
                    && region.enabled
                    && region.is_valid()
                    && region.start_tick == start_tick
                    && region.length_ticks() == loop_len_ticks)
                    .then_some((region.start_tick, loop_len_ticks)),
                input_counters,
                project_path: self.doc.path.clone(),
            };
            self.start_recording_finalization(stopped, settings, ui_time);
            if !self.recording.is_finalizing() {
                // The worker could not start and the take was parked; no
                // later completion will release a timing lock.
                self.recording.timing_lock = None;
            }
            // Audio lands asynchronously with its own undo entry.
            return false;
        }
        self.recording.timing_lock = None;
        self.recording.extra_audio.clear();

        let punch_limit = punch_out.map(|end| end.saturating_sub(start_tick));
        let rel_end = match punch_limit {
            Some(limit) if reached_punch_out => limit,
            Some(limit) => cum_rel_end.min(limit),
            None => cum_rel_end,
        };
        for ((_, pitch), (note_start, velocity)) in active_notes {
            notes.push(MidiNote {
                id: 0,
                pitch,
                velocity: velocity.clamp(1, 127),
                start_tick: note_start,
                duration_ticks: rel_end.saturating_sub(note_start).max(60),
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
            self.set_status("Recording stopped (no MIDI notes captured)", false, ui_time);
            return false;
        }

        // Loop recording: partition cumulative ticks into passes and keep
        // each as a take on a clip spanning exactly the loop region.
        let region = self.project.transport.loop_region;
        if loop_len_ticks > 0
            && region.enabled
            && region.is_valid()
            && region.start_tick == start_tick
            && region.length_ticks() == loop_len_ticks
        {
            let loop_len = loop_len_ticks;
            let max_cum_end = notes.iter().map(|n| n.end_tick()).max().unwrap_or(0).max(
                control_events
                    .iter()
                    .map(|p| p.tick.saturating_add(1))
                    .max()
                    .unwrap_or(0),
            );
            // The active take is the last pass with content; stopping just
            // after a wrap must not select the new empty pass.
            let pass_count = (max_cum_end.div_ceil(loop_len)).max(1) as usize;
            let active_pass = pass_count - 1;
            let note_total = notes.len();
            let Some(clip_id) =
                self.project
                    .add_clip(track_id, "Recorded MIDI", region.start_tick, loop_len)
            else {
                self.set_status(
                    "Recording target can no longer accept clips — the take could not be placed",
                    true,
                    ui_time,
                );
                return false;
            };
            let mut takes = Vec::new();
            for pass in 0..pass_count {
                let base = pass as u64 * loop_len;
                let mut take_notes = Vec::new();
                for note in &notes {
                    if note.start_tick < base || note.start_tick >= base + loop_len {
                        continue;
                    }
                    let local_start = note.start_tick - base;
                    let local_end =
                        (note.end_tick().min(base + loop_len) - base).max(local_start + 1);
                    let id = if pass == active_pass {
                        match self.project.add_note(
                            track_id,
                            clip_id,
                            note.pitch,
                            note.velocity,
                            local_start,
                            local_end - local_start,
                        ) {
                            Some(id) => id,
                            None => continue,
                        }
                    } else {
                        self.project.allocate_id()
                    };
                    take_notes.push(MidiNote {
                        id,
                        pitch: note.pitch,
                        velocity: note.velocity,
                        start_tick: local_start,
                        duration_ticks: local_end - local_start,
                    });
                }
                let mut take_controls = Vec::new();
                for point in &control_events {
                    if point.tick < base || point.tick >= base + loop_len {
                        continue;
                    }
                    let local = point.tick - base;
                    let id = if pass == active_pass {
                        match self.project.add_control_point(
                            track_id,
                            clip_id,
                            point.kind,
                            local,
                            point.value,
                        ) {
                            Some(id) => id,
                            None => continue,
                        }
                    } else {
                        self.project.allocate_id()
                    };
                    take_controls.push(MidiControlPoint {
                        id,
                        tick: local,
                        kind: point.kind,
                        value: point.value,
                    });
                }
                takes.push(MidiTake {
                    name: format!("Take {}", pass + 1),
                    notes: take_notes,
                    control_events: take_controls,
                });
            }
            if let Some(clip) = self.project.clip_mut(track_id, clip_id) {
                clip.takes = takes;
                clip.active_take = active_pass;
            }
            self.selected_track_id = Some(track_id);
            self.selected_clip = Some(SelectedClip::Midi(clip_id));
            self.sync_sequence_to_engine();
            self.set_status(
                format!("Recorded {note_total} MIDI note(s) into clip"),
                false,
                ui_time,
            );
            return true;
        }

        let meter = self.project.signature_map();
        let clip_start = meter.floor(start_tick, daw_core::GridDivision::Bar);
        let offset = start_tick - clip_start;
        let mut max_note_end = rel_end.saturating_add(offset);
        for note in &mut notes {
            note.start_tick = note.start_tick.saturating_add(offset);
            max_note_end = max_note_end.max(note.end_tick());
        }
        for point in &mut control_events {
            point.tick = point.tick.saturating_add(offset);
            max_note_end = max_note_end.max(point.tick.saturating_add(1));
        }
        let last_tick = clip_start.saturating_add(max_note_end.saturating_sub(1));
        let clip_len = meter
            .next(last_tick, daw_core::GridDivision::Bar)
            .saturating_sub(clip_start);
        let note_count = notes.len();
        // Overdub: merge into the existing clip overlapping the take window
        // (committed at take end) instead of creating an overlapping duplicate.
        if self.recording.midi_overdub {
            let take_end = clip_start.saturating_add(clip_len);
            // The bar-rounded take may overlap a clip that starts after
            // some of the performance. Keep the whole take in a new clip
            // when merging would lose a leading note or controller.
            let first_event = notes
                .iter()
                .map(|n| n.start_tick)
                .chain(control_events.iter().map(|p| p.tick))
                .min()
                .unwrap_or(0);
            let first_tick = clip_start.saturating_add(first_event);
            let existing = self.project.track(track_id).and_then(|track| {
                track
                    .clips
                    .iter()
                    .filter(|clip| {
                        clip.start_tick <= first_tick
                            && clip.start_tick < take_end
                            && clip.start_tick.saturating_add(clip.length_ticks) > clip_start
                    })
                    .min_by_key(|clip| clip.start_tick)
                    .map(|clip| {
                        (
                            clip.id,
                            clip.start_tick,
                            clip.start_tick.saturating_add(clip.length_ticks),
                        )
                    })
            });
            if let Some((existing_id, existing_start, existing_end)) = existing {
                let local = |tick: u64| clip_start.saturating_add(tick) - existing_start;
                for note in &notes {
                    self.project.add_note(
                        track_id,
                        existing_id,
                        note.pitch,
                        note.velocity,
                        local(note.start_tick),
                        note.duration_ticks,
                    );
                }
                for point in &control_events {
                    self.project.add_control_point(
                        track_id,
                        existing_id,
                        point.kind,
                        local(point.tick),
                        point.value,
                    );
                }
                let needed_end = existing_end.max(take_end);
                if needed_end > existing_end {
                    let _ = self.project.resize_clip(
                        track_id,
                        existing_id,
                        needed_end - existing_start,
                    );
                }
                if let Some(clip) = self.project.clip_mut(track_id, existing_id) {
                    clip.notes.sort_by_key(|n| (n.start_tick, n.pitch));
                }
                self.selected_track_id = Some(track_id);
                self.selected_clip = Some(SelectedClip::Midi(existing_id));
                self.sync_sequence_to_engine();
                self.set_status(
                    format!("Overdubbed {note_count} MIDI note(s) into clip"),
                    false,
                    ui_time,
                );
                return true;
            }
        }
        if let Some(clip_id) =
            self.project
                .add_clip(track_id, "Recorded MIDI", clip_start, clip_len)
        {
            for note in notes {
                let _ = self.project.add_note(
                    track_id,
                    clip_id,
                    note.pitch,
                    note.velocity,
                    note.start_tick,
                    note.duration_ticks,
                );
            }
            for point in control_events {
                let _ = self.project.add_control_point(
                    track_id,
                    clip_id,
                    point.kind,
                    point.tick,
                    point.value,
                );
            }
            self.selected_track_id = Some(track_id);
            self.selected_clip = Some(SelectedClip::Midi(clip_id));
            self.sync_sequence_to_engine();
            self.set_status(
                format!("Recorded {note_count} MIDI note(s) into clip"),
                false,
                ui_time,
            );
            return true;
        }
        self.set_status(
            "Recording target can no longer accept clips — the take could not be placed",
            true,
            ui_time,
        );
        false
    }
}
