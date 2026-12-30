//! Draining UI commands and CLAP swaps, and retiring garbage off the audio thread.

use super::*;

impl AudioEngine {
    pub(super) fn drain_commands(&mut self) {
        let mut processed = 0_usize;
        while processed < self.command_budget {
            let Ok(cmd) = self.cmd_rx.pop() else {
                break;
            };
            processed += 1;
            if matches!(
                &cmd,
                Command::UpsertTrack { .. }
                    | Command::RemoveTrack { .. }
                    | Command::SetTrackMute { .. }
                    | Command::SetTrackSolo { .. }
                    | Command::SetTrackRouting { .. }
                    | Command::SetTrackVca { .. }
                    | Command::SetTrackMidiOutput { .. }
            ) {
                self.mixer.hardware_gate_dirty = true;
            }
            // Normal transport always wins, including count-in, external seeks,
            // project replacement and record start. Never leak a temporary loop.
            match &cmd {
                Command::StopAndRewind { .. }
                | Command::SeekTick { .. }
                | Command::SetPlaying(false)
                | Command::SetPlayingAcknowledged { playing: false, .. }
                | Command::StartCountIn { .. }
                | Command::SetLoopEnabled(_)
                | Command::SetLoopRange { .. } => self.end_cue_session(),
                // A changed clock invalidates the old absolute-frame deadline.
                Command::SetBpm(_) | Command::SwapTempoMap(_) | Command::SwapSignatureMap(_) => {
                    self.cancel_cue()
                }
                _ => {}
            }
            match cmd {
                Command::QueueSection { token, start, end } => self.queue_cue(token, start, end),
                Command::CancelSection => self.cancel_cue(),
                Command::HoldSection(range) => self.hold_cue(range),
                Command::NoteOn {
                    track_id,
                    pitch,
                    velocity,
                } => {
                    self.mixer
                        .note_on(track_id, pitch, velocity, None, NoteSource::Live, None);
                }
                Command::NoteOff { track_id, pitch } => {
                    self.mixer
                        .note_off(track_id, pitch, None, NoteSource::Live, None);
                }
                Command::AllNotesOff => {
                    self.midi_held.fill([SlotMask::EMPTY; MIDI_SOURCES]);
                    self.live_damper.fill(SlotMask::EMPTY);
                    self.mixer.all_notes_off();
                }
                Command::SetPlaying(playing) => {
                    if playing && let Some(tone) = &mut self.output_test {
                        tone.stop();
                    }
                    self.mixer.metronome.cancel_count_in();
                    let stopping = !playing && self.sequencer.is_playing();
                    self.sequencer.set_playing(playing, &mut self.mixer);
                    if stopping {
                        self.mixer.reset_hardware_outputs();
                    }
                    // Start automation/modulation on the play/seek frame, not
                    // at whatever remainder an idle host buffer left.
                    self.mixer.control_frames_left = 0;
                }
                Command::SetPlayingAcknowledged {
                    playing,
                    generation,
                } => {
                    if playing && let Some(tone) = &mut self.output_test {
                        tone.stop();
                    }
                    self.mixer.metronome.cancel_count_in();
                    let stopping = !playing && self.sequencer.is_playing();
                    self.sequencer.set_playing(playing, &mut self.mixer);
                    if stopping {
                        self.mixer.reset_hardware_outputs();
                    }
                    self.sequencer.acknowledge_transport(generation);
                    self.mixer.control_frames_left = 0;
                }
                Command::SetMetronome { enabled, gain } => {
                    self.mixer.metronome.set_params(enabled, gain);
                }
                Command::StartCountIn { beats } => {
                    if let Some(tone) = &mut self.output_test {
                        tone.stop();
                    }
                    if beats == 0 {
                        self.sequencer.set_playing(true, &mut self.mixer);
                    } else {
                        self.sequencer.set_playing(false, &mut self.mixer);
                        self.mixer.metronome.start_count_in(
                            beats,
                            self.sequencer.bpm(),
                            self.mixer.signature.at(self.sequencer.playhead_tick()),
                        );
                    }
                }
                Command::CancelCountIn => {
                    self.mixer.metronome.cancel_count_in();
                }
                Command::StopAndRewind { generation } => {
                    self.mixer.metronome.cancel_count_in();
                    let stopping = self.sequencer.is_playing();
                    self.sequencer.stop_and_rewind(generation, &mut self.mixer);
                    if stopping {
                        self.mixer.reset_hardware_outputs();
                    }
                    self.mixer.reset_compensation();
                    self.mixer.control_frames_left = 0;
                }
                Command::SeekTick { tick, generation } => {
                    self.sequencer.seek_tick(tick, generation, &mut self.mixer);
                    self.mixer.reset_compensation();
                    self.mixer.control_frames_left = 0;
                }
                Command::SetBpm(bpm) => {
                    self.sequencer.set_bpm(bpm);
                    self.mixer
                        .sync_note_fx_tempo(self.sample_rate, self.sequencer.bpm());
                }
                Command::SwapTempoMap(tempo_map) => {
                    let old = self.sequencer.swap_tempo_map(tempo_map);
                    self.retire_garbage(Garbage::TempoMap(old));
                    self.mixer
                        .sync_note_fx_tempo(self.sample_rate, self.sequencer.bpm());
                }
                Command::SwapSignatureMap(signature) => {
                    let old = std::mem::replace(&mut self.mixer.signature, signature);
                    self.retire_garbage(Garbage::SignatureMap(old));
                }
                Command::SetLoopEnabled(enabled) => {
                    self.sequencer.set_loop_enabled(enabled);
                }
                Command::SetLoopRange {
                    start_tick,
                    end_tick,
                } => {
                    self.sequencer.set_loop_range(start_tick, end_tick);
                }
                Command::SetMasterVolume(vol) => {
                    if vol.is_finite() {
                        self.target_master_gain = vol.clamp(0.0, 1.5);
                    }
                }
                Command::UpsertTrack {
                    track_id,
                    frozen,
                    patch,
                    volume,
                    pan,
                    muted,
                    solo,
                    filter,
                } => {
                    if let Some(index) = self.mixer.channels.iter().position(|s| {
                        s.in_use && s.track_id == track_id && s.synth.zone != patch.mpe
                    }) {
                        self.release_live_slot(index);
                    }
                    self.mixer.upsert_track(TrackParams {
                        track_id,
                        frozen,
                        patch,
                        volume,
                        pan,
                        muted,
                        solo,
                        filter,
                    });
                }
                Command::SetTrackRouting {
                    track_id,
                    kind,
                    output_bus,
                    hardware_output,
                    sends,
                } => {
                    self.mixer
                        .set_routing(track_id, kind, output_bus, hardware_output, *sends);
                    self.retire_garbage(Garbage::Sends(sends));
                }
                Command::SetTrackVca { track_id, vca } => {
                    self.mixer.set_vca(track_id, vca);
                }
                Command::RemoveTrack { track_id } => {
                    if let Some(slot_idx) = self
                        .mixer
                        .channels
                        .iter()
                        .position(|slot| slot.in_use && slot.track_id == track_id)
                    {
                        self.release_live_slot(slot_idx);
                    }
                    self.mixer.remove_track(track_id);
                    let (old_inst, old_fx) = self.mixer.clap_rack.take_track(track_id);
                    for node in old_inst.into_iter().chain(old_fx.into_iter().flatten()) {
                        self.retire_clap_garbage(ClapPluginGarbage::Node(node));
                    }
                }
                Command::SetTrackVolume { track_id, volume } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.volume = sanitize_volume(volume);
                    }
                }
                Command::SetTrackPan { track_id, pan } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.pan = sanitize_pan(pan);
                    }
                }
                Command::SetTrackMute { track_id, muted } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.muted = muted;
                    }
                }
                Command::SetTrackSolo { track_id, solo } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.solo = solo;
                    }
                }
                Command::SetTrackMidiInput {
                    track_id,
                    port_mask,
                    channel,
                } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.midi_in_port_mask = port_mask;
                        slot.midi_in_channel = channel.map(|channel| channel.min(15));
                    }
                }
                Command::SetTrackMidiOutput {
                    track_id,
                    port_index,
                    channel,
                } => {
                    let port = port_index.filter(|port| *port < 8);
                    let channel = channel.min(15);
                    if let Some(index) = self.mixer.channels.iter().position(|slot| {
                        slot.in_use
                            && slot.track_id == track_id
                            && (slot.midi_out_port != port || slot.midi_out_channel != channel)
                    }) {
                        // The old device owns the sounding notes, not the new route.
                        self.mixer.release_hardware_slot(index);
                        self.mixer.channels[index].midi_out_port = port;
                        self.mixer.channels[index].midi_out_channel = channel;
                    }
                    // The track's MIDI channel also addresses its CLAP
                    // instrument (multi-timbral plug-ins listen per channel).
                    self.mixer
                        .clap_rack
                        .set_instrument_midi_channel(track_id, channel);
                }
                Command::SetTrackMidiArmed { track_id, armed } => {
                    self.explicit_midi_arming = true;
                    if let Some(index) = self
                        .mixer
                        .channels
                        .iter()
                        .position(|slot| slot.in_use && slot.track_id == track_id)
                    {
                        if self.mixer.channels[index].midi_armed && !armed {
                            self.release_live_slot(index);
                        }
                        self.mixer.channels[index].midi_armed = armed;
                    }
                }
                Command::SetMidiControlTable(table) => {
                    if table.document_generation != self.midi_control.document_generation() {
                        self.midi_control_rejected = 0;
                    }
                    self.midi_control.install(&table);
                    self.retire_garbage(Garbage::MidiControlTable(table));
                }
                Command::SetMidiLearnArmed(armed) => self.midi_control.set_learn_armed(armed),
                Command::SetTrackWaveform { track_id, waveform } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.synth.set_waveform(waveform);
                    }
                }
                Command::SetTrackAdsr { track_id, adsr } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.synth.set_adsr(adsr);
                    }
                }
                Command::SetTrackGain { track_id, gain } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.synth.set_voice_gain(gain);
                    }
                }
                Command::SetTrackFilter { track_id, filter } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.filter.set_params(filter);
                    }
                }
                Command::SetTrackUtility {
                    track_id,
                    trim_db,
                    phase_invert,
                    stereo_width,
                } => {
                    self.mixer
                        .set_utility(track_id, trim_db, phase_invert, stereo_width);
                }
                Command::SetMasterMono(mono) => {
                    self.master_mono = mono;
                }
                Command::SetOutputTestTone(pair) => match (pair, &mut self.output_test) {
                    (Some(pair), Some(tone))
                        if tone.pair == usize::from(pair) && !tone.finished() =>
                    {
                        *tone = output_test::OutputTestTone::new(tone.pair, self.sample_rate);
                    }
                    (Some(pair), _) if usize::from(pair) < MAX_OUTPUT_PAIRS => {
                        self.output_test = Some(output_test::OutputTestTone::new(
                            usize::from(pair),
                            self.sample_rate,
                        ));
                    }
                    (Some(_), _) => {}
                    (None, Some(tone)) => tone.stop(),
                    (None, None) => {}
                },
                Command::SetTrackModulators {
                    track_id,
                    modulators,
                } => {
                    self.mixer.set_modulators(track_id, &modulators);
                    self.retire_garbage(Garbage::Modulators(modulators));
                }
                Command::SetTrackNoteFx { track_id, note_fx } => {
                    self.mixer.set_note_fx(track_id, &note_fx);
                    self.mixer
                        .sync_note_fx_tempo(self.sample_rate, self.sequencer.bpm());
                }
                Command::GrowDelayLine {
                    slot,
                    line,
                    mut buffer,
                } => {
                    if let Some(delay) = self
                        .mixer
                        .channels
                        .get_mut(usize::from(slot))
                        .and_then(|channel| channel.delay_line_mut(line))
                    {
                        delay.install_buffer(&mut buffer);
                    }
                    // `buffer` now holds the replaced allocation.
                    self.retire_garbage(Garbage::DelayBuffer(buffer));
                }
                Command::SwapSequence(new_seq) => {
                    let old = self.sequencer.swap_sequence(new_seq, &mut self.mixer);
                    self.retire_garbage(Garbage::Sequence(old));
                    // Lanes may have been re-enabled or edited: send every value again.
                    self.mixer.forget_all_sent_params();
                }
                Command::SwapPreparedSequence(mut new_seq) => {
                    // Swap in place: the box comes back holding the old
                    // sequence and is retired without freeing here.
                    self.sequencer
                        .swap_prepared_sequence(&mut new_seq, &mut self.mixer);
                    self.retire_garbage(Garbage::PreparedSequence(new_seq));
                    self.mixer.forget_all_sent_params();
                    self.mixer.control_frames_left = 0;
                }
                Command::SwapAudioClips(new_schedule) => {
                    let old = std::mem::replace(
                        &mut self.mixer.audio_clips,
                        AudioClips::Legacy(new_schedule),
                    );
                    self.retire_garbage(old.into_garbage());
                }
                Command::SwapPreparedAudioClips(new_schedule) => {
                    let old = std::mem::replace(
                        &mut self.mixer.audio_clips,
                        AudioClips::Prepared(new_schedule),
                    );
                    self.retire_garbage(old.into_garbage());
                }
                Command::SetReference {
                    audio,
                    listen,
                    gain,
                } => {
                    let monitor = &mut self.mixer.reference;
                    let old = std::mem::replace(&mut monitor.audio, audio);
                    let same =
                        matches!((&old, &monitor.audio), (Some(a), Some(b)) if Arc::ptr_eq(a,b));
                    if !same {
                        monitor.delay.reset();
                        monitor.blend = 0.0;
                    }
                    monitor.listen = listen && monitor.audio.is_some();
                    monitor.gain = if gain.is_finite() {
                        gain.clamp(0.0, 4.0)
                    } else {
                        1.0
                    };
                    if let Some(old) = old {
                        self.retire_garbage(Garbage::ReferenceAudio(old));
                    }
                }
                Command::SetPreviewGain(gain) => {
                    if gain.is_finite() {
                        self.preview_gain = gain.clamp(0.0, 1.5);
                    }
                }
                Command::SwitchPreview(audio) => {
                    if !self.preview_active
                        || self.preview.as_ref().is_none_or(|old| {
                            old.sample_rate != audio.sample_rate
                                || old.frame_count() != audio.frame_count()
                        })
                    {
                        self.preview_pos = 0.;
                    }
                    if let Some(old) = self.preview.replace(audio) {
                        self.retire_garbage(Garbage::ReplacedPreview(old));
                    }
                    self.preview_active = true;
                }
                Command::PreviewOnBar(audio) => {
                    if let Some(old) = self.preview.take() {
                        self.retire_garbage(Garbage::PreviewAudio(old));
                    }
                    let step =
                        f64::from(audio.sample_rate.max(1)) / f64::from(self.sample_rate.max(1));
                    self.preview_pos = -(self.frames_to_next_bar() as f64) * step;
                    self.preview_active = true;
                    self.preview = Some(audio);
                }
                Command::PreviewAudio(audio) => {
                    if let Some(old) = self.preview.take() {
                        self.retire_garbage(Garbage::PreviewAudio(old));
                    }
                    self.preview_active = audio.is_some();
                    self.preview = audio;
                    self.preview_pos = 0.0;
                }
            }
        }
        self.mixer.refresh_hardware_gates();
    }

    /// Frames until a new bar of the playing song is heard; `0` when stopped.
    fn frames_to_next_bar(&self) -> u64 {
        let song = self.sequencer.render_context();
        if !song.playing {
            return 0;
        }
        let bars = &self.mixer.signature;
        let bar = bars.bar_index(self.sequencer.playhead_tick());
        // The current bar's own start still counts on its first sample.
        let mut next = [bar, bar + 1]
            .map(|bar| song.tick_to_sample(bars.bar_tick(bar)))
            .into_iter()
            .find(|&at| at >= song.start_sample)
            .unwrap_or(song.start_sample);
        if let Some((_, end)) = song
            .loop_samples()
            .filter(|&(_, end)| song.start_sample < end)
        {
            next = next.min(end);
        }
        // The song leaves the mixer this much after its playhead.
        next - song.start_sample + self.output_latency_frames() as u64
    }

    pub(super) fn drain_clap_commands(&mut self) {
        // Mounting/retiring a node runs plug-in lifecycle code
        // (`stop_processing`, first `start_processing`), so a project switch
        // that queues dozens of swaps must not run them all in one callback.
        // Past the budget, the swap and everything behind it stay queued in
        // order for the next callback.
        let mut swaps = 0_usize;
        let mut processed = 0_usize;
        loop {
            if processed >= self.clap_commands_per_callback {
                break;
            }
            match self.clap_cmd_rx.peek() {
                Ok(ClapTrackCommand::SetNode { .. }) if swaps >= self.clap_swaps_per_callback => {
                    break;
                }
                Ok(ClapTrackCommand::SetNode { .. }) => swaps += 1,
                Ok(_) => {}
                Err(_) => break,
            }
            let Ok(cmd) = self.clap_cmd_rx.pop() else {
                break;
            };
            processed += 1;
            match cmd {
                ClapTrackCommand::SetNode {
                    track_id,
                    role,
                    node,
                } => {
                    let was_instrument = self.mixer.clap_rack.has_active_instrument(track_id);
                    let replacing = node.is_some();
                    // Track removal runs on the main command queue and can overtake a queued mount.
                    // The master bus has no channel slot, but its rack slot always exists.
                    let result = if node.is_some()
                        && track_id != daw_core::MASTER_BUS_ID
                        && self.mixer.find_slot_mut(track_id).is_none()
                    {
                        node.map_or(Ok(None), Err)
                    } else {
                        self.mixer.clap_rack.swap_node(track_id, role, node)
                    };
                    if result.is_ok() && role == ClapPluginRole::Instrument {
                        let channel = self
                            .mixer
                            .find_slot_mut(track_id)
                            .map_or(0, |slot| slot.midi_out_channel);
                        self.mixer
                            .clap_rack
                            .set_instrument_midi_channel(track_id, channel);
                        let now_instrument = self.mixer.clap_rack.has_active_instrument(track_id);
                        if was_instrument != now_instrument || (replacing && now_instrument) {
                            self.refresh_instrument_notes(track_id, now_instrument);
                        }
                    }
                    if let Ok(Some(retired)) | Err(retired) = result {
                        self.retire_clap_garbage(ClapPluginGarbage::Node(retired));
                    }
                    // A freshly mounted plug-in starts from its saved state: resend automation.
                    self.mixer.forget_sent_params(track_id);
                }
                ClapTrackCommand::SetBypassed {
                    track_id,
                    role,
                    bypassed,
                } => {
                    let before = self.mixer.clap_rack.has_active_instrument(track_id);
                    self.mixer.clap_rack.set_bypassed(track_id, role, bypassed);
                    let after = self.mixer.clap_rack.has_active_instrument(track_id);
                    if before != after {
                        self.refresh_instrument_notes(track_id, after);
                    }
                }
                ClapTrackCommand::SetParam {
                    track_id,
                    role,
                    param_id,
                    value,
                } => {
                    self.mixer
                        .clap_rack
                        .queue_param_value(track_id, role, param_id, value);
                    // A hand edit moved the plug-in away from its lane; the lane wins again.
                    self.mixer.forget_sent_params(track_id);
                    let slot = match role {
                        ClapPluginRole::Instrument => 0,
                        ClapPluginRole::Effect(index) => index.saturating_add(1),
                    };
                    self.midi_control
                        .note_param_value(track_id, slot, param_id, value);
                }
                ClapTrackCommand::SetSidechain {
                    track_id,
                    role,
                    source_track_id,
                } => {
                    if let ClapPluginRole::Effect(index) = role {
                        self.mixer.clap_rack.set_sidechain_source(
                            track_id,
                            usize::from(index),
                            source_track_id.unwrap_or(0),
                        );
                    }
                }
                ClapTrackCommand::SetMonitor { feed } => {
                    if let Some(old) = std::mem::replace(&mut self.mixer.monitor, feed)
                        && let Err(rtrb::PushError::Full(old)) = self.monitor_garbage_tx.push(old)
                    {
                        // Only happens if the UI stops draining; never free on this thread.
                        self.telemetry.record_leaked_garbage();
                        std::mem::forget(old);
                    }
                }
                ClapTrackCommand::SetMonitorTrack { track_id } => {
                    for slot in &mut self.mixer.channels {
                        slot.monitor_map =
                            (slot.in_use && slot.track_id == track_id && track_id != 0)
                                .then_some(crate::InputChannelMap::default());
                    }
                }
                ClapTrackCommand::SetMonitorRoute { track_id, map } => {
                    if let Some(slot) = self.mixer.find_slot_mut(track_id) {
                        slot.monitor_map = map;
                    }
                }
            }
        }
    }

    fn refresh_instrument_notes(&mut self, track_id: u64, clap_active: bool) {
        if clap_active && let Some(track) = self.mixer.find_slot_mut(track_id) {
            track.synth.release_source(NoteSource::Sequencer);
        }
        self.sequencer
            .restore_track_notes(track_id, &mut self.mixer);
    }

    pub(super) fn retire_garbage(&mut self, item: Garbage) {
        if let Err(rtrb::PushError::Full(rejected)) = self.garbage_tx.push(item) {
            for slot in &mut self.garbage_overflow {
                if slot.is_none() {
                    *slot = Some(rejected);
                    return;
                }
            }
            self.telemetry.record_leaked_garbage();
            std::mem::forget(rejected);
        }
    }

    fn retire_clap_garbage(&mut self, mut item: ClapPluginGarbage) {
        let ClapPluginGarbage::Node(node) = &mut item;
        node.stop_processing();
        if let Err(rtrb::PushError::Full(rejected)) = self.clap_garbage_tx.push(item) {
            for slot in &mut self.clap_garbage_overflow {
                if slot.is_none() {
                    *slot = Some(rejected);
                    return;
                }
            }
            self.telemetry.record_leaked_garbage();
            std::mem::forget(rejected);
        }
    }

    pub(super) fn flush_garbage_overflow(&mut self) {
        for slot in &mut self.garbage_overflow {
            if let Some(garbage) = slot.take()
                && let Err(rtrb::PushError::Full(rejected)) = self.garbage_tx.push(garbage)
            {
                *slot = Some(rejected);
                break;
            }
        }
        for slot in &mut self.clap_garbage_overflow {
            if let Some(garbage) = slot.take()
                && let Err(rtrb::PushError::Full(rejected)) = self.clap_garbage_tx.push(garbage)
            {
                *slot = Some(rejected);
                break;
            }
        }
    }
}
