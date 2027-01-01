//! Per-frame recording poll: timing lock, MIDI batches, punch-out and hardware ticks.

use super::*;

impl DawApp {
    /// Keeps punch, loop, tempo and meter at their record-start values while a take is in
    /// progress or its asynchronous finalization is still placing the file.
    /// Engine commands are already pinned in `send_command`; this restores
    /// the model if any editor (ruler drag, Ctrl+L, tempo lane, …) changed
    /// it, so the take is never measured against a moved loop or a different
    /// tempo, and the UI shows what the engine plays.
    pub(crate) fn enforce_timing_lock(&mut self, ui_time: f64) {
        if !self.recording.timing_locked() {
            self.recording.timing_lock = None;
            return;
        }
        let current = TimingLock::of(&self.project);
        let Some(lock) = &self.recording.timing_lock else {
            self.recording.timing_lock = Some(current);
            return;
        };
        if *lock == current {
            return;
        }
        let lock = lock.clone();
        let edited_tempo = self.project.tempo_map();
        self.project.transport.loop_region = lock.loop_region;
        self.project.transport.punch_region = lock.punch_region;
        self.project.transport.bpm = lock.bpm;
        self.project.tempo_points = lock.tempo_points;
        self.project.transport.time_signature = lock.signature;
        self.project.signature_points = lock.signature_points;
        // A tempo edit retimed audio clips; undo that against the restored map.
        self.project.retime_audio_for_tempo(&edited_tempo);
        self.sync_project_to_engine(false, Some(ui_time));
        self.update_dirty_state();
        self.set_status(
            "Punch, loop, tempo and meter are locked while recording",
            true,
            ui_time,
        );
    }

    pub(crate) fn poll_recording(&mut self, ctx: &egui::Context, ui_time: f64) {
        self.poll_midi_learn_gesture(ui_time);
        self.sync_midi_control();
        self.update_live_input(ui_time);
        self.enforce_timing_lock(ui_time);
        if self.recording.live_input.is_some() {
            // Keep the input drained and its meter moving.
            ctx.request_repaint_after(Duration::from_millis(33));
        }
        if let Some(output) = &mut self.midi_out.host {
            output.poll();
        }
        let mut hw_events = Vec::new();
        if let Some(midi_host) = &mut self.midi.host {
            midi_host.drain_recorded_events(&mut hw_events);
        }

        let crossed_loop = self.completed_take_loops().is_some_and(|wraps| wraps > 0);
        let mut finish_count_in = None;
        if let Some(session) = &mut self.recording.session {
            ctx.request_repaint_after(Duration::from_millis(16));
            if let RecordPhase::CountIn {
                start_tick,
                generation,
                ..
            } = session.phase
                && self.latest_telemetry.is_some_and(|t| {
                    t.applied_seek_generation >= generation
                        && t.playing
                        && t.count_in_beats_left == 0
                })
            {
                finish_count_in = Some((start_tick, generation));
            }
        }

        if let Some((start_tick, generation)) = finish_count_in
            && let Some(session) = &mut self.recording.session
        {
            let loop_len_ticks = {
                let region = self.project.transport.loop_region;
                if region.enabled && region.is_valid() {
                    region.length_ticks()
                } else {
                    0
                }
            };
            let (punch_in_tick, punch_out_tick) = self
                .recording
                .pending_punch
                .take()
                .unwrap_or((start_tick, None));
            if punch_in_tick > start_tick {
                session.phase = RecordPhase::PreRoll {
                    punch_in_tick,
                    punch_out_tick,
                    generation,
                };
                self.set_status("Pre-roll…", false, ui_time);
            } else {
                session.phase = RecordPhase::Recording {
                    start_tick: punch_in_tick,
                    loop_len_ticks,
                    wrap_count: 0,
                    last_raw_tick: punch_in_tick,
                    prev_playhead_tick: punch_in_tick,
                    audio_pass_frames: Vec::new(),
                };
                self.recording.punch_out_tick = punch_out_tick;
                let source = session.source();
                self.set_status(format!("Recording {source}…"), false, ui_time);
            }
        }
        // Pre-roll ends exactly at the punch-in tick; punch-out stops the take.
        let playhead = self.transport.playhead_tick;
        if let Some(session) = &mut self.recording.session
            && let RecordPhase::PreRoll {
                punch_in_tick,
                punch_out_tick,
                generation,
            } = session.phase
            && self
                .latest_telemetry
                .is_some_and(|t| t.playing && t.applied_seek_generation >= generation)
            && (playhead >= punch_in_tick || crossed_loop)
        {
            let loop_len_ticks = {
                let region = self.project.transport.loop_region;
                if region.enabled && region.is_valid() {
                    region.length_ticks()
                } else {
                    0
                }
            };
            session.phase = RecordPhase::Recording {
                start_tick: punch_in_tick,
                loop_len_ticks,
                wrap_count: 0,
                last_raw_tick: punch_in_tick,
                prev_playhead_tick: punch_in_tick,
                audio_pass_frames: Vec::new(),
            };
            self.recording.punch_out_tick = punch_out_tick;
            let source = session.source();
            self.set_status(format!("Recording {source}…"), false, ui_time);
        }
        self.capture_audio_input();
        self.stop_if_pending_audio_exceeds(super::MAX_PENDING_TAKE_BYTES, ui_time);
        self.process_recording_batch(&mut hw_events, ui_time);
        // Drain both inputs first so the last block and simultaneous MIDI
        // events land in the same edit, even if the interface disappeared.
        if self
            .recording
            .live_input
            .as_mut()
            .is_some_and(daw_engine::AudioInput::input_lost)
        {
            self.handle_input_loss(ui_time);
        }
        // After the batch: transport and learning saw these events first.
        self.drain_midi_control_feedback(ui_time);
    }

    pub(super) fn handle_input_loss(&mut self, ui_time: f64) {
        let recording = self.is_recording_audio();
        if recording {
            self.finish_recording_as_edit(ui_time);
        }
        self.abandon_live_input();
        self.recording.input_level = 0.;
        self.recording.input_testing = false;
        self.recording.monitor_audio = false;
        self.recording.input_failure = Some((
            self.recording.input_device.clone(),
            self.audio.selected_host_id,
            self.audio.host.as_ref().map(|host| host.sample_rate),
        ));
        let message = if recording {
            "Recording stopped because the audio input was lost. Check the take and reconnect the input."
        } else {
            "Audio input lost. Reconnect the input and re-enable monitoring or input testing."
        };
        self.set_status(message, true, ui_time);
    }

    /// Stops the recording, keeping its takes, once the audio not yet on
    /// disk passes `limit` bytes across all of its takes.
    pub(super) fn stop_if_pending_audio_exceeds(&mut self, limit: usize, ui_time: f64) {
        let Some(session) = &self.recording.session else {
            return;
        };
        let pending: usize = session
            .audio
            .iter()
            .chain(session.extra_audio.iter().map(|(_, take)| take))
            .map(|take| take.samples.len() * size_of::<f32>())
            .sum();
        if pending <= limit {
            return;
        }
        self.finish_recording_as_edit(ui_time);
        self.set_status(
            "Recording stopped: the take couldn't be written to disk fast enough and \
             filled the memory set aside for it. Everything recorded so far was kept.",
            true,
            ui_time,
        );
    }

    /// Each port drains into its own run. Process in time order, including
    /// any events just before a punch-out or a learned transport command.
    pub(crate) fn process_recording_batch(
        &mut self,
        events: &mut [(TaggedMidiEvent, u64)],
        ui_time: f64,
    ) {
        self.poll_loop_wraps();
        if !events.is_empty() {
            events.sort_by_key(|&(_, at_ns)| at_ns);
            let connected = self.connected_midi_inputs();
            let tempo = self.project.tempo_map();
            for &(tagged, at_ns) in events.iter() {
                let consumed = self.handle_hardware_midi_control(&tagged, ui_time);
                // Match the engine's learned-CC suppression for normal and
                // retrospective capture. Unmapped channels still reach takes.
                if consumed {
                    continue;
                }
                let Some(RecordSession {
                    phase:
                        RecordPhase::Recording {
                            start_tick,
                            wrap_count,
                            loop_len_ticks,
                            ..
                        },
                    midi,
                    ..
                }) = self.recording.session.as_ref()
                else {
                    if self.recording.session.is_none() {
                        self.remember_played_midi(
                            tagged.event,
                            MidiSource::Hardware {
                                port: tagged.port_index,
                                channel: tagged.channel,
                            },
                            at_ns,
                            &tempo,
                            &connected,
                        );
                    }
                    continue;
                };
                if midi.is_empty() {
                    continue;
                }
                let tick = self.hardware_midi_tick(at_ns, &tempo, *wrap_count, *loop_len_ticks);
                let Some(rel) = tick.checked_sub(*start_tick) else {
                    continue;
                };
                if self.recording.punch_out_tick.is_some_and(|end| tick >= end) {
                    continue;
                }
                let bit = 1_u8.checked_shl(u32::from(tagged.port_index)).unwrap_or(0);
                let source = MidiSource::Hardware {
                    port: tagged.port_index,
                    channel: tagged.channel,
                };
                for take in &mut self.recording.session.as_mut().unwrap().midi {
                    let Some(track) = self.project.track(take.track_id) else {
                        continue;
                    };
                    if accepts_midi_input(track, &connected, bit, tagged.channel) {
                        take.record(source, tagged.event, rel);
                    }
                }
            }
        }
        if self.reached_punch_out() {
            self.finish_recording_as_edit(ui_time);
        }
    }

    pub(super) fn reached_punch_out(&self) -> bool {
        let Some(end) = self.recording.punch_out_tick else {
            return false;
        };
        let Some(RecordPhase::Recording {
            wrap_count,
            loop_len_ticks,
            ..
        }) = self
            .recording
            .session
            .as_ref()
            .map(|session| &session.phase)
        else {
            return false;
        };
        self.transport
            .playhead_tick
            .saturating_add(wrap_count.saturating_mul(*loop_len_ticks))
            >= end
    }

    /// Extrapolate backwards on the *previous* pass if the engine wrapped
    /// during this UI frame. Convert to ticks only after restoring the
    /// sample position so tempo changes inside the loop remain accurate.
    pub(super) fn hardware_midi_tick(
        &self,
        at_ns: u64,
        tempo: &TempoMap,
        mut pass: u64,
        loop_len: u64,
    ) -> u64 {
        let raw = if let Some(t) = self.latest_telemetry
            && let Some(mut sample) = heard_sample(&t, at_ns)
        {
            if pass > 0 {
                let region = t.held_section.unwrap_or(self.project.transport.loop_region);
                let start = tempo.tick_to_sample(region.start_tick, t.sample_rate) as f64;
                let span = tempo.tick_to_sample(region.end_tick, t.sample_rate) as f64 - start;
                if sample < start && span > 0.0 {
                    let back = (((start - sample) / span).ceil() as u64).min(pass);
                    sample += back as f64 * span;
                    pass -= back;
                }
            }
            let sample = sample.max(0.0) as u64;
            let nearest = tempo.sample_to_tick(sample, t.sample_rate);
            // Use the same rounded frame as playback for the exclusive
            // punch end. Flooring fractional ticks can admit that frame.
            if self.recording.punch_out_tick
                == Some(nearest.saturating_add(pass.saturating_mul(loop_len)))
                && sample < tempo.tick_to_sample(nearest, t.sample_rate)
            {
                nearest.saturating_sub(1)
            } else {
                nearest
            }
        } else {
            self.transport.playhead_tick
        };
        raw.saturating_add(pass.saturating_mul(loop_len))
    }
}
