//! The audio callback: rendering, delay growth, telemetry and previews.

use super::*;

impl AudioEngine {
    /// Renders interleaved audio into an arbitrary sample type `T` using `convert`.
    ///
    /// Strictly real-time safe: performs zero heap allocations, zero deallocations,
    /// zero locks, and zero logging.
    pub fn render_interleaved_with<T: Copy>(
        &mut self,
        output: &mut [T],
        channels: usize,
        convert: impl FnMut(f32) -> T,
    ) {
        let started_ns = monotonic_ns();
        self.flush_garbage_overflow();
        self.drain_commands();
        self.drain_clap_commands();
        self.flush_midi_control_rejections();
        self.drain_midi_events();
        // Routing is settled for this callback: cache the plan until it ends.
        self.mixer.plan.begin();
        self.render_drained(output, channels, convert, started_ns);
        self.mixer.plan.end();
    }

    fn render_drained<T: Copy>(
        &mut self,
        output: &mut [T],
        channels: usize,
        mut convert: impl FnMut(f32) -> T,
        started_ns: u64,
    ) {
        self.mixer.reset_block_peaks();

        // A fresh play resets the integrated loudness measurement.
        let playing_now = self.sequencer.is_playing();
        if playing_now && !self.loudness_was_playing {
            self.loudness.reset();
        }
        self.loudness_was_playing = playing_now;

        if channels == 0 || output.is_empty() {
            self.publish_telemetry(0.0, 0.0, started_ns);
            return;
        }

        let total_frames = output.len() / channels;
        if total_frames == 0 {
            self.publish_telemetry(0.0, 0.0, started_ns);
            return;
        }

        if let Some(feed) = &mut self.mixer.monitor {
            feed.begin_output_callback(total_frames);
        }

        let mut peak_left = 0.0_f32;
        let mut peak_right = 0.0_f32;
        let mut monitor_peak = 0.0_f32;
        let mut frame_offset = 0_usize;
        let mut remaining = total_frames;

        while remaining > 0 {
            // Chunks never cross the control grid; automation is evaluated
            // at each control block start (see CONTROL_BLOCK_FRAMES).
            // Split at the cue boundary before processing any destination samples.
            let until_cue = self.frames_until_cue();
            let block_start = self.mixer.control_frames_left == 0;
            let grid_left = if block_start {
                CONTROL_BLOCK_FRAMES
            } else {
                self.mixer.control_frames_left
            };
            let chunk_frames = remaining.min(grid_left).min(until_cue);
            if block_start {
                let sequencer = &self.sequencer;
                self.mixer
                    .apply_automation(sequencer.automation(), |delay| {
                        sequencer.tick_delayed_by(delay)
                    });
                self.mixer
                    .apply_master_automation(sequencer.master_param_automation(), |delay| {
                        sequencer.tick_delayed_by(delay)
                    });
                let master_volume = sequencer.master_volume_automation();
                self.auto_master_volume =
                    if self.mixer.stem_taps_active() || master_volume.is_empty() {
                        None
                    } else {
                        daw_core::automation_value(
                            master_volume,
                            sequencer.tick_delayed_by(self.output_latency_frames() as u64),
                        )
                        .map(sanitize_volume)
                    };
            }
            let target_master = if self.mixer.stem_taps_active() {
                1.0
            } else {
                self.auto_master_volume.unwrap_or(self.target_master_gain)
            };
            self.scratch_left[..chunk_frames].fill(0.0);
            self.scratch_right[..chunk_frames].fill(0.0);
            self.mixer.metronome.begin_block(chunk_frames);
            self.mixer.reference.offset = 0;
            // Chunk-start transport for master inserts (whole-chunk stage).
            let master_transport =
                transport_event(self.sequencer.render_context(), &self.mixer.signature);

            // Master sidechain taps accumulate across this chunk's
            // sub-slices (note/control/loop splits and count-in splits).
            self.mixer.begin_master_sidechain_chunk(chunk_frames);
            self.mixer.begin_scope_chunk();
            // A count-in ends on an exact frame: split the chunk there and start playback.
            let mut rendered = 0_usize;
            while rendered < chunk_frames {
                let todo = chunk_frames - rendered;
                let frames = self
                    .mixer
                    .metronome
                    .count_in_remaining()
                    .map_or(todo, |left| (left as usize).clamp(1, todo));
                self.sequencer.process_block(
                    &mut self.mixer,
                    &mut self.scratch_left[rendered..],
                    &mut self.scratch_right[rendered..],
                    frames,
                );
                rendered += frames;
                if self.mixer.metronome.take_count_in_finished() {
                    self.sequencer.set_playing(true, &mut self.mixer);
                }
            }
            // One scope publish per outer chunk (accumulated across the
            // sub-slices above; silence when muted/absent/unselected).
            self.mixer.publish_scope_chunk();

            if !self.mixer.stem_taps_active() {
                // Master-bus inserts run before the master gain, so the click (mixed in below, delayed
                // by the full output latency) is never colored by them.
                // Master inserts get the same sidechain tap treatment as
                // track inserts: their source track's tap is copied before
                // the effect consumes it. The tap is the per-channel
                // accumulation across this chunk's sub-slices (`master_sc_*`),
                // not `sc_tap_*`, which holds only the last sub-slice.
                //
                // The tap is captured at the source's output time. Delay it
                // to this insert's input (the compensated master arrival plus
                // every earlier master insert) with one line per master slot,
                // so a compressor's detector hears the same audio it ducks.
                // Only a master insert with a sidechain needs the path plan.
                let mut master_paths: Option<PathLatencies> = None;
                for fx_index in 0..daw_core::MAX_TRACK_EFFECTS {
                    let source_id = self
                        .mixer
                        .clap_rack
                        .sidechain_source(daw_core::MASTER_BUS_ID, fx_index);
                    let src_index = (source_id != 0).then(|| {
                        self.mixer
                            .channels
                            .iter()
                            .position(|c| c.in_use && c.track_id == source_id)
                    });
                    match src_index.flatten() {
                        Some(src_index) => {
                            let master_paths =
                                master_paths.get_or_insert_with(|| self.mixer.path_latencies());
                            let source_delay = master_paths
                                .master
                                .saturating_sub(master_paths.out_time[src_index])
                                as usize;
                            let insert_delay = self
                                .mixer
                                .clap_rack
                                .effect_input_latency(daw_core::MASTER_BUS_ID, fx_index);
                            let align = source_delay.saturating_add(insert_delay);
                            if self.mixer.master_sc_sources[fx_index] != source_id {
                                // A routing change must not replay the
                                // previous source's samples.
                                self.mixer.master_sc_delays[fx_index].reset();
                                self.mixer.master_sc_sources[fx_index] = source_id;
                            }
                            self.mixer.sc_scratch_l[..chunk_frames].copy_from_slice(
                                &self.mixer.channels[src_index].master_sc_l[..chunk_frames],
                            );
                            self.mixer.sc_scratch_r[..chunk_frames].copy_from_slice(
                                &self.mixer.channels[src_index].master_sc_r[..chunk_frames],
                            );
                            self.mixer.master_sc_delays[fx_index].process(
                                align,
                                &mut self.mixer.sc_scratch_l[..chunk_frames],
                                &mut self.mixer.sc_scratch_r[..chunk_frames],
                            );
                            self.mixer.clap_rack.process_effect_at(
                                daw_core::MASTER_BUS_ID,
                                fx_index,
                                &mut self.scratch_left,
                                &mut self.scratch_right,
                                chunk_frames,
                                Some(&master_transport),
                                Some((
                                    &self.mixer.sc_scratch_l[..chunk_frames],
                                    &self.mixer.sc_scratch_r[..chunk_frames],
                                )),
                            );
                        }
                        None => {
                            // Do not replay an old source's delayed samples
                            // after the sidechain is cleared or its track is
                            // removed.
                            if self.mixer.master_sc_sources[fx_index] != 0 {
                                self.mixer.master_sc_delays[fx_index].reset();
                                self.mixer.master_sc_sources[fx_index] = 0;
                            }
                            self.mixer.clap_rack.process_effect_at(
                                daw_core::MASTER_BUS_ID,
                                fx_index,
                                &mut self.scratch_left,
                                &mut self.scratch_right,
                                chunk_frames,
                                Some(&master_transport),
                                None,
                            )
                        }
                    }
                }
            }

            // Master-bus selection: feed the analyzer and scope from the
            // final post-FX, post-gain master signal (the per-channel
            // scope path only knows track channels, never the master).
            let master_selected = self.telemetry.get_selected_track_id() == daw_core::MASTER_BUS_ID
                && !self.mixer.stem_taps_active();
            let mut master_analyzer_buf = [0.0_f32; 128];
            let mut master_analyzer_len = 0_usize;
            if master_selected {
                let scope_len = self.mixer.scope_scratch.len();
                self.mixer.scope_scratch[..chunk_frames.min(scope_len)].fill(0.0);
            }

            // Master fader and mono check apply to the instrument mix only:
            // the metronome and sample preview are monitor signals and must
            // not move LUFS, master peaks, the fader reading, or mono.
            let mono_target = if self.master_mono && !self.mixer.stem_taps_active() {
                1.0
            } else {
                0.0
            };
            snap_smoother(&mut self.current_master_gain, target_master);
            snap_smoother(&mut self.master_mono_current, mono_target);
            for i in 0..chunk_frames {
                self.current_master_gain +=
                    (target_master - self.current_master_gain) * self.gain_smooth_coeff;
                let l = self.scratch_left[i] * self.current_master_gain;
                let r = self.scratch_right[i] * self.current_master_gain;
                self.master_mono_current +=
                    (mono_target - self.master_mono_current) * self.gain_smooth_coeff;
                let (l, r) = if self.master_mono_current > 0.0 {
                    let m = 0.5 * (l + r);
                    let a = self.master_mono_current;
                    (l + (m - l) * a, r + (m - r) * a)
                } else {
                    (l, r)
                };
                peak_left = peak_left.max(l.abs());
                peak_right = peak_right.max(r.abs());
                if master_selected {
                    let mono = 0.5 * (l + r);
                    if i < self.mixer.scope_scratch.len() {
                        self.mixer.scope_scratch[i] = mono;
                    }
                    master_analyzer_buf[master_analyzer_len] = mono;
                    master_analyzer_len += 1;
                    if master_analyzer_len == master_analyzer_buf.len() {
                        self.telemetry.push_analyzer(
                            daw_core::MASTER_BUS_ID,
                            master_analyzer_buf.iter().copied(),
                        );
                        master_analyzer_len = 0;
                    }
                }
                self.loudness.push_frame(l, r);
                self.scratch_left[i] = l;
                self.scratch_right[i] = r;
            }
            if !self.mixer.stem_taps_active() {
                let latency = self.output_latency_frames();
                self.mixer.reference.monitor(
                    &mut self.scratch_left[..chunk_frames],
                    &mut self.scratch_right[..chunk_frames],
                    latency,
                    self.sample_rate,
                );
                self.mixer.metronome.mix_into(
                    &mut self.scratch_left,
                    &mut self.scratch_right,
                    chunk_frames,
                    latency,
                );
                if self.preview_active && self.preview_pos == 0.0 {
                    self.telemetry
                        .preview_started_ns
                        .store(started_ns, std::sync::atomic::Ordering::Release);
                }
                self.render_preview(chunk_frames);
            }

            let out_slice =
                &mut output[frame_offset * channels..(frame_offset + chunk_frames) * channels];

            let direct_active = self.include_hardware_monitor
                && !self.mixer.stem_taps_active()
                && self
                    .mixer
                    .channels
                    .iter()
                    .any(|slot| slot.in_use && slot.hardware_output.is_some());
            let direct_l = &self.mixer.direct_l;
            let direct_r = &self.mixer.direct_r;
            // Output-pair test tone: never during stem/offline taps.
            let mut test_tone = self
                .output_test
                .filter(|_| self.include_hardware_monitor && !self.mixer.stem_taps_active());
            let tone_pair = test_tone.map_or(usize::MAX, |tone| tone.pair);
            for i in 0..chunk_frames {
                let tone = test_tone.as_mut().map_or(0.0, |tone| tone.next_sample());
                let (master_l, master_r) = (self.scratch_left[i], self.scratch_right[i]);
                let (d0_l, d0_r) = if direct_active {
                    (direct_l[0][i], direct_r[0][i])
                } else {
                    (0.0, 0.0)
                };
                let (d0_l, d0_r) = if tone_pair == 0 {
                    (d0_l + tone, d0_r + tone)
                } else {
                    (d0_l, d0_r)
                };
                // Out 1/2 shares the main speakers, not the master bus.
                // Direct audio and test tones belong only in the monitor peak.
                let (l, r) = (master_l + d0_l, master_r + d0_r);
                let (l, r) = if self.output_soft_clip && !self.mixer.stem_taps_active() {
                    (soft_clip(l), soft_clip(r))
                } else {
                    (l, r)
                };
                let base = i * channels;
                if channels == 1 {
                    let mono = 0.5 * (l + r);
                    monitor_peak = monitor_peak.max(mono.abs());
                    out_slice[base] = convert(mono);
                } else {
                    monitor_peak = monitor_peak.max(l.abs()).max(r.abs());
                    out_slice[base] = convert(l);
                    out_slice[base + 1] = convert(r);
                    if direct_active || tone_pair < MAX_OUTPUT_PAIRS {
                        for pair in 1..MAX_OUTPUT_PAIRS {
                            let channel = pair * 2;
                            if channel >= channels {
                                break;
                            }
                            let (mut dl, mut dr) = if direct_active {
                                (direct_l[pair][i], direct_r[pair][i])
                            } else {
                                (0.0, 0.0)
                            };
                            if pair == tone_pair {
                                dl += tone;
                                dr += tone;
                            }
                            if self.output_soft_clip {
                                dl = soft_clip(dl);
                                dr = soft_clip(dr);
                            }
                            out_slice[base + channel] = convert(dl);
                            monitor_peak = monitor_peak.max(dl.abs());
                            if channel + 1 < channels {
                                out_slice[base + channel + 1] = convert(dr);
                                monitor_peak = monitor_peak.max(dr.abs());
                            }
                        }
                        for extra in (MAX_OUTPUT_PAIRS * 2)..channels {
                            out_slice[base + extra] = convert(0.0);
                        }
                    } else {
                        for extra in 2..channels {
                            out_slice[base + extra] = convert(0.0);
                        }
                    }
                }
            }

            if let Some(tone) = test_tone {
                self.output_test = (!tone.finished()).then_some(tone);
            }

            if master_selected {
                if master_analyzer_len > 0 {
                    self.telemetry.push_analyzer(
                        daw_core::MASTER_BUS_ID,
                        master_analyzer_buf[..master_analyzer_len].iter().copied(),
                    );
                }
                // Replace the (empty) per-channel scope publish with the
                // master signal for this chunk.
                self.mixer.publish_scope_chunk();
            }

            self.sample_position = self.sample_position.saturating_add(chunk_frames as u64);
            frame_offset += chunk_frames;
            remaining -= chunk_frames;
        }

        self.last_block_frames = u32::try_from(total_frames).unwrap_or(u32::MAX);
        let budget_ns = total_frames as f64 * 1e9 / f64::from(self.sample_rate.max(1));
        self.publish_telemetry(peak_left, peak_right, started_ns);
        let growing = self.request_delay_growth();
        let used_ns = monotonic_ns().saturating_sub(started_ns);
        self.telemetry.publish_monitor_peak(monitor_peak);
        self.telemetry.record_callback(used_ns, growing);
        self.telemetry
            .record_dsp_load((used_ns as f64 / budget_ns) as f32);
    }

    /// Asks the host for larger buffers for delay lines that had to clamp
    /// their delay this block (growable engines; allocation-free here).
    fn request_delay_growth(&mut self) -> bool {
        // The queue only fills through the pushes below (its consumer only
        // drains it), so check it once up front and after each push rather
        // than with an atomic load per delay line.
        if self.delay_grow_tx.is_full() {
            return true;
        }
        let mut growing = false;
        for (slot, channel) in self.mixer.channels.iter_mut().enumerate() {
            if !channel.in_use {
                continue;
            }
            for (line, max) in DELAY_LINE_MAX.iter().enumerate() {
                let Some(delay) = channel.delay_line_mut(line as u8) else {
                    continue;
                };
                growing |= delay.awaiting_growth(*max);
                if let Some(frames) = delay.growth_request(*max) {
                    // Round up so small latency changes don't re-grow.
                    let frames = frames.next_power_of_two().min(*max);
                    if self
                        .delay_grow_tx
                        .push(DelayGrowRequest {
                            slot: slot as u16,
                            line: line as u8,
                            frames: frames as u32,
                        })
                        .is_err()
                    {
                        // Ring full: let the same request retry next callback.
                        delay.cancel_growth_request();
                        return true;
                    }
                    if self.delay_grow_tx.is_full() {
                        return true;
                    }
                }
            }
        }
        growing
    }

    pub(super) fn publish_telemetry(&self, peak_left: f32, peak_right: f32, started_ns: u64) {
        // Consumers subtract the block length from the end playhead. Anchor
        // that first frame to callback entry so DSP cost cannot shift MIDI.
        let timing = (
            self.mixer.metronome.count_in_beats_left(),
            started_ns,
            self.last_block_frames,
        );
        let mut track_peaks = [TrackPeakSnapshot::default(); MAX_TRACKS];
        self.mixer.collect_track_peaks(&mut track_peaks);
        for (slot, channel) in self.mixer.channels.iter().enumerate().take(MAX_TRACKS) {
            let (id, mask) = if channel.in_use {
                (
                    channel.track_id,
                    self.mixer
                        .clap_rack
                        .failed_mask_hinted(channel.track_id, slot),
                )
            } else {
                (0, 0)
            };
            self.telemetry.publish_plugin_failures(slot, id, mask);
        }
        self.telemetry
            .publish_master_plugin_failures(self.mixer.clap_rack.master_failed_mask());
        self.telemetry.publish(
            self.sample_position,
            self.sequencer.playhead_sample(),
            self.sequencer.playhead_tick_display(),
            self.sequencer.is_playing(),
            self.sequencer.is_loop_enabled(),
            self.sequencer.bpm(),
            self.sample_rate,
            peak_left,
            peak_right,
            self.mixer.active_voice_count(),
            self.sequencer.applied_seek_generation(),
            &track_peaks,
            timing,
            daw_core::TelemetryBlockExtras {
                cue_retired: self.cues.retired,
                cue_launched: self.cues.launched,
                held_section: self
                    .cues
                    .original_loop
                    .map(|_| self.sequencer.render_context().loop_region),
                loop_wraps: self.sequencer.loop_wraps,
                output_latency_frames: u32::try_from(self.output_latency_frames())
                    .unwrap_or(u32::MAX),
                latency_capped: self.mixer.latency_capped() || self.mixer.master_latency_capped(),
                momentary_lufs: self.loudness.momentary_lufs(),
                short_term_lufs: self.loudness.short_term_lufs(),
                integrated_lufs: self.loudness.integrated_lufs(),
            },
        );
    }

    /// Mixes the audition preview into the scratch buffers (band-limited downsampling, linear
    /// resampling from the buffer's rate to the engine rate). A finished
    /// preview retires its buffer through the garbage queue — dropping it
    /// here could deallocate on the audio thread.
    fn render_preview(&mut self, frames: usize) {
        if !self.preview_active {
            return;
        }
        let Some(buffer) = self.preview.as_ref() else {
            self.preview_active = false;
            return;
        };
        let total = buffer.frame_count();
        if total == 0 {
            self.preview_active = false;
            return;
        }
        let step = f64::from(buffer.sample_rate.max(1)) / f64::from(self.sample_rate.max(1));
        let mut finished = false;
        let (left, right) = (buffer.left_slice(), buffer.right_slice());
        for i in 0..frames {
            // Waiting for the bar.
            if self.preview_pos < 0.0 {
                let next = self.preview_pos + step;
                self.preview_pos = if next > -0.5 * step { 0.0 } else { next };
                continue;
            }
            let index = self.preview_pos.floor() as usize;
            if index + 1 >= total {
                finished = true;
                break;
            }
            let (l, r) = if step > 1.0 {
                sinc_at_stereo(left, right, self.preview_pos, step)
            } else {
                let frac = (self.preview_pos - index as f64) as f32;
                (
                    left[index] * (1.0 - frac) + left[index + 1] * frac,
                    right[index] * (1.0 - frac) + right[index + 1] * frac,
                )
            };
            self.scratch_left[i] += l * self.preview_gain;
            self.scratch_right[i] += r * self.preview_gain;
            self.preview_pos += step;
        }
        if finished || self.preview_pos >= total as f64 {
            self.preview_active = false;
            if let Some(old) = self.preview.take() {
                self.retire_garbage(Garbage::PreviewAudio(old));
            }
        }
    }

    fn drain_midi_events(&mut self) {
        for port in 0..MAX_MIDI_IN_PORTS {
            while let Ok(tagged) = self.midi_in_rxs[port].pop() {
                self.handle_live_midi(tagged.port_index, tagged.channel, tagged.event);
            }
        }
    }
}
