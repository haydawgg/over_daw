//! The mixer's sequencer sink: note and controller dispatch and per-chunk rendering.

use super::*;

impl NoteSink for TrackMixer {
    fn note_on(
        &mut self,
        track_id: u64,
        pitch: u8,
        velocity: u8,
        source: NoteSource,
        note_id: Option<u64>,
    ) {
        let Some(slot) = self
            .channels
            .iter_mut()
            .find(|slot| slot.in_use && slot.track_id == track_id && !slot.frozen)
        else {
            return;
        };
        if slot.note_fx.has_enabled() {
            let mut out = FxOut::new();
            let tick = slot.note_fx.last_tick();
            slot.note_fx
                .note_on(pitch, velocity, tick, source, note_id, &mut out);
            let has_inst = self.clap_rack.has_active_instrument(track_id);
            for note in out.iter() {
                if note.on {
                    // Record the *transformed* pitch actually dispatched
                    // (raw pitch is replaced, not double-recorded; Chance-
                    // dropped notes emit no `on` and never flash). Inline
                    // field access: `slot` holds the channel borrow.
                    if track_id != 0 && track_id == self.telemetry.get_selected_track_id() {
                        self.telemetry.record_triggered_pitch(note.pitch);
                    }
                    if has_inst {
                        self.clap_rack.queue_note_on(
                            track_id,
                            0,
                            note.pitch,
                            note.velocity,
                            note.note_id,
                        );
                    } else {
                        slot.synth
                            .note_on(note.pitch, note.velocity, note.source, note.note_id);
                    }
                } else if !has_inst {
                    slot.synth.note_off(note.pitch, note.source, note.note_id);
                }
            }
            if has_inst {
                for note in out.iter().filter(|n| !n.on) {
                    self.clap_rack
                        .queue_note_off(track_id, 0, note.pitch, note.note_id);
                }
            }
            // Hardware hears the transformed notes, not the raw input.
            for note in out.iter() {
                self.queue_fx_note_midi_out(track_id, &note);
            }
            return;
        }
        // No Note FX: the raw pitch is the sounded pitch.
        if track_id != 0 && track_id == self.telemetry.get_selected_track_id() {
            self.telemetry.record_triggered_pitch(pitch);
        }
        if self.clap_rack.has_active_instrument(track_id) {
            self.clap_rack
                .queue_note_on(track_id, 0, pitch, velocity, note_id);
        } else {
            slot.synth.note_on(pitch, velocity, source, note_id);
        }
        self.queue_midi_out(track_id, 0x90, pitch, velocity.max(1));
    }

    fn note_off(&mut self, track_id: u64, pitch: u8, source: NoteSource, note_id: Option<u64>) {
        let fx_active = self
            .find_slot_mut(track_id)
            .is_some_and(|slot| slot.note_fx.has_enabled());
        if fx_active {
            let has_inst = self.clap_rack.has_active_instrument(track_id);
            let Some(slot) = self.find_slot_mut(track_id) else {
                return;
            };
            let mut out = FxOut::new();
            slot.note_fx.note_off(pitch, source, note_id, &mut out);
            for note in out.iter() {
                if !has_inst {
                    slot.synth.note_off(note.pitch, note.source, note.note_id);
                }
            }
            if has_inst {
                for note in out.iter() {
                    self.clap_rack
                        .queue_note_off(track_id, 0, note.pitch, note.note_id);
                }
            }
            for note in out.iter() {
                self.queue_fx_note_midi_out(track_id, &note);
            }
            return;
        }
        self.queue_midi_out(track_id, 0x80, pitch, 0);
        if let Some(slot) = self.find_slot_mut(track_id) {
            slot.synth.note_off(pitch, source, note_id);
        }
        self.clap_rack.queue_note_off(track_id, 0, pitch, note_id);
    }

    fn control_change(&mut self, track_id: u64, cc: u8, value: u8, source: NoteSource) {
        self.queue_midi_out(track_id, 0xB0, cc, value);
        if let Some(slot) = self.find_slot_mut(track_id) {
            slot.synth.control_change(cc, value, source);
        }
        self.clap_rack.queue_control_change(track_id, cc, value);
    }

    fn pitch_bend(&mut self, track_id: u64, bend: i16, source: NoteSource) {
        let value = u16::try_from(i32::from(bend.clamp(-8192, 8191)) + 8192).unwrap_or(8192);
        self.queue_midi_out(
            track_id,
            0xE0,
            (value & 0x7F) as u8,
            ((value >> 7) & 0x7F) as u8,
        );
        if let Some(slot) = self.find_slot_mut(track_id) {
            slot.synth.pitch_bend(bend, source);
        }
        self.clap_rack.queue_pitch_bend(track_id, bend);
    }

    fn release_source(&mut self, source: NoteSource) {
        for index in 0..self.channels.len() {
            if !self.channels[index].in_use {
                continue;
            }
            let track_id = self.channels[index].track_id;
            self.channels[index].synth.release_source(source);
            if self.channels[index].note_fx.has_enabled() {
                let mut out = FxOut::new();
                self.channels[index]
                    .note_fx
                    .release_source(source, &mut out);
                for note in out.iter() {
                    self.channels[index]
                        .synth
                        .note_off(note.pitch, note.source, note.note_id);
                }
                // Notes the chain generated may live on a CLAP
                // instrument, which the synth release above cannot
                // reach: send its note-offs too or they stick.
                if self.clap_rack.has_active_instrument(track_id) {
                    for note in out.iter() {
                        if !note.on {
                            self.clap_rack
                                .queue_note_off(track_id, 0, note.pitch, note.note_id);
                        }
                    }
                }
                for note in out.iter() {
                    self.queue_fx_note_midi_out(track_id, &note);
                }
            }
        }
        if source == NoteSource::Sequencer {
            self.clap_rack.release_sequencer_notes();
            // Stop/seek/loop-wrap funnel here: release the damper and hang
            // no notes on external hardware synths either.
            for index in 0..self.channels.len() {
                if self.channels[index].in_use && self.channels[index].midi_out_port.is_some() {
                    let track_id = self.channels[index].track_id;
                    self.queue_midi_out(track_id, 0xB0, 64, 0);
                    self.queue_midi_out(track_id, 0xB0, 123, 0);
                    // Center pitch bend too: a bend latched on hardware
                    // at release would leave every later note detuned.
                    self.queue_midi_out(track_id, 0xE0, 0x00, 0x40);
                }
            }
        }
    }

    fn release_sequencer_voices_except(&mut self, mut keep: impl FnMut(u64, u64, u8) -> bool) {
        for index in 0..self.channels.len() {
            if !self.channels[index].in_use {
                continue;
            }
            let tid = self.channels[index].track_id;
            self.channels[index]
                .synth
                .release_sequencer_voices_except(|nid, pitch| keep(tid, nid, pitch));
            if self.channels[index].note_fx.has_enabled() {
                let mut out = FxOut::new();
                self.channels[index]
                    .note_fx
                    .release_sequencer_except(tid, &mut keep, &mut out);
                for note in out.iter() {
                    self.channels[index]
                        .synth
                        .note_off(note.pitch, note.source, note.note_id);
                }
                if self.clap_rack.has_active_instrument(tid) {
                    for note in out.iter().filter(|note| !note.on) {
                        self.clap_rack
                            .queue_note_off(tid, 0, note.pitch, note.note_id);
                    }
                }
                for note in out.iter() {
                    self.queue_fx_note_midi_out(tid, &note);
                }
            }
        }
        self.clap_rack.release_sequencer_notes_except(&mut keep);
    }

    fn render_chunk(
        &mut self,
        left: &mut [f32],
        right: &mut [f32],
        frames: usize,
        audio_ctx: Option<AudioRenderContext<'_>>,
    ) {
        let frames = frames
            .min(left.len())
            .min(right.len())
            .min(MAX_BLOCK_FRAMES);
        if frames == 0 {
            return;
        }
        if self.stem_taps_active() {
            self.tap_l[..frames].fill(0.0);
            self.tap_r[..frames].fill(0.0);
        }
        self.metronome.render(frames, audio_ctx, &self.signature);
        if self.reference.audio.is_some() && !self.stem_taps_active() {
            self.reference.render_slice(frames, audio_ctx);
        }
        for slot in &mut self.channels {
            slot.chunk_peak_l = 0.0;
            slot.chunk_peak_r = 0.0;
        }
        // Modulators and Note FX tick once per control block, at its start,
        // however callers split the block (host buffers, note events).
        let mut ticks = 0;
        let mut unaccounted = frames;
        loop {
            if self.control_frames_left == 0 {
                self.control_frames_left = CONTROL_BLOCK_FRAMES;
                ticks += 1;
            }
            let step = unaccounted.min(self.control_frames_left);
            self.control_frames_left -= step;
            unaccounted -= step;
            if unaccounted == 0 {
                break;
            }
        }
        if ticks > 0 {
            self.advance_modulation(ticks * CONTROL_BLOCK_FRAMES, audio_ctx);
        }

        let solo_mask = self.solo_mask();
        let any_solo = solo_mask != 0;
        let coeff = self.gain_smooth_coeff;
        let paths = self.path_latencies();
        let max_latency = paths.master as usize;
        let transport = audio_ctx.map(|ctx| transport_event(ctx, &self.signature));

        // Bind each in-use return/group bus to an input buffer for this block.
        for input in &mut self.returns {
            input.track_id = 0;
        }
        let mut bound = 0;
        for slot in self
            .channels
            .iter()
            .filter(|slot| slot.in_use && slot.is_return)
        {
            if let Some(input) = self.returns.get_mut(bound) {
                input.track_id = slot.track_id;
                input.left[..frames].fill(0.0);
                input.right[..frames].fill(0.0);
                bound += 1;
            }
        }
        for input in &mut self.groups {
            input.track_id = 0;
        }
        let mut bound = 0;
        for slot in self
            .channels
            .iter()
            .filter(|slot| slot.in_use && slot.is_group)
        {
            if let Some(input) = self.groups.get_mut(bound) {
                input.track_id = slot.track_id;
                input.left[..frames].fill(0.0);
                input.right[..frames].fill(0.0);
                bound += 1;
            }
        }

        let mut monitored = false;
        // Pass 0: instruments (feed groups, returns, master). Pass 1: groups
        // and returns in routing order (feed their target bus or master).
        for pass in 0..2_u8 {
            // Zero this pass's sidechain taps at its start so skipped/silent
            // slots of this pass tap silence. Later-pass slots keep the
            // previous chunk's rendered audio until their pass runs, so a
            // pass-0 instrument sidechaining from a group bus hears the
            // group's last rendered block rather than fresh silence.
            for slot in &mut self.channels {
                if !slot.in_use {
                    continue;
                }
                let slot_pass = u8::from(slot.is_return || slot.is_group);
                if slot_pass == pass {
                    slot.out_l[..frames].fill(0.0);
                    slot.out_r[..frames].fill(0.0);
                    slot.sc_tap_l[..frames].fill(0.0);
                    slot.sc_tap_r[..frames].fill(0.0);
                    slot.sc_tap_frames = 0;
                }
            }
            // Render in routing dependency order: sidechain sources before
            // consumers, and a bus before the bus/master it feeds. Cycles are
            // broken cleanly. Fixed stack arrays only — this runs on the audio
            // callback. Slot count is bounded by MAX_TRACKS (64).
            let slot_count = self.channels.len().min(64);
            let mut order = [0_usize; 64];
            let mut order_len = slot_count;
            if slot_count == self.channels.len() {
                let mut eligible = [false; 64];
                let mut eligible_count = 0_usize;
                for (idx, slot) in self.channels.iter().enumerate() {
                    let slot_pass = u8::from(slot.is_return || slot.is_group);
                    if slot.in_use && slot_pass == pass {
                        eligible[idx] = true;
                        eligible_count += 1;
                    }
                }
                let mut deps = [0_u64; 64];
                for idx in 0..slot_count {
                    if !eligible[idx] {
                        continue;
                    }
                    let track_id = self.channels[idx].track_id;
                    // A bus feeding another bus (or a send into a return)
                    // must render after its source.
                    for (target_idx, target) in self.channels.iter().enumerate() {
                        if !eligible[target_idx] {
                            continue;
                        }
                        let fed_by_this = self.channels[idx].output_bus == target.track_id
                            || self.channels[idx]
                                .sends
                                .iter()
                                .any(|send| send.0 == target.track_id);
                        if fed_by_this {
                            deps[target_idx] |= 1_u64 << idx;
                        }
                    }
                    for fx in 0..daw_core::MAX_TRACK_EFFECTS {
                        let source = self.clap_rack.sidechain_source(track_id, fx);
                        if source != 0
                            && let Some(src) = self
                                .channels
                                .iter()
                                .position(|c| c.in_use && c.track_id == source)
                            && src != idx
                            && src < 64
                            && eligible[src]
                        {
                            deps[idx] |= 1_u64 << src;
                        }
                    }
                }
                let mut visited = 0_u64;
                order_len = 0;
                while order_len < eligible_count {
                    let mut progressed = false;
                    for idx in 0..slot_count {
                        if !eligible[idx] || visited & (1_u64 << idx) != 0 {
                            continue;
                        }
                        if deps[idx] & !visited == 0 {
                            order[order_len] = idx;
                            order_len += 1;
                            visited |= 1_u64 << idx;
                            progressed = true;
                        }
                    }
                    if !progressed {
                        // Cycle: break it by taking the first remaining slot.
                        for (idx, &is_eligible) in eligible.iter().enumerate().take(slot_count) {
                            if is_eligible && visited & (1_u64 << idx) == 0 {
                                order[order_len] = idx;
                                order_len += 1;
                                visited |= 1_u64 << idx;
                                break;
                            }
                        }
                    }
                }
            } else {
                for (idx, entry) in order.iter_mut().enumerate().take(slot_count) {
                    *entry = idx;
                }
            }
            for &slot_index in &order[..order_len] {
                let (is_return, is_group) = {
                    let slot = &self.channels[slot_index];
                    if !slot.in_use {
                        continue;
                    }
                    (slot.is_return, slot.is_group)
                };
                if u8::from(is_return || is_group) != pass {
                    continue;
                }
                let audible = solo_mask & (1_u64 << slot_index) != 0;
                let (target_gl, target_gr) =
                    self.channels[slot_index].target_gains(any_solo, audible);
                let target_gate = self.channels[slot_index].target_gate(any_solo, audible);
                let track_id = self.channels[slot_index].track_id;
                let return_index = if is_return {
                    self.returns
                        .iter()
                        .position(|input| input.track_id == track_id)
                } else {
                    None
                };
                let group_index = if is_group {
                    self.groups
                        .iter()
                        .position(|input| input.track_id == track_id)
                } else {
                    None
                };
                if is_return && return_index.is_none() {
                    continue;
                }
                if is_group && group_index.is_none() {
                    continue;
                }

                let hears_input = pass == 0
                    && !self.channels[slot_index].frozen
                    && self.monitor.is_some()
                    && track_id == self.monitor_track;
                if pass == 0
                    && !hears_input
                    && max_latency == 0
                    && !self.clap_rack.has_any_plugin(track_id)
                {
                    let slot = &mut self.channels[slot_index];
                    if slot.synth.active_voice_count() == 0
                        && slot.current_gain_l < 1e-6
                        && slot.current_gain_r < 1e-6
                        && target_gl == 0.0
                        && target_gr == 0.0
                        // A live pre-fader send still passing the
                        // mute/solo gate must not be skipped into silence.
                        && !(slot.current_gate >= 1e-4
                            && slot
                                .sends
                                .iter()
                                .any(|&(id, level, pre)| id != 0 && pre && level > 0.0))
                        && !slot.send_current.iter().any(|&s| s >= 1e-6)
                        && !slot.auto_sends.iter().any(Option::is_some)
                    {
                        slot.current_gain_l = 0.0;
                        slot.current_gain_r = 0.0;
                        slot.current_gate = target_gate;
                        slot.send_current = [0.0; MAX_RETURNS];
                        slot.reset_delays();
                        continue;
                    }
                }

                let frozen = self.channels[slot_index].frozen;
                let (instrument_latency, _effect_latency) = if frozen {
                    (0, 0)
                } else {
                    self.clap_rack.track_latencies(track_id)
                };
                if let Some(index) = return_index {
                    self.scratch_l[..frames].copy_from_slice(&self.returns[index].left[..frames]);
                    self.scratch_r[..frames].copy_from_slice(&self.returns[index].right[..frames]);
                } else if let Some(index) = group_index {
                    self.scratch_l[..frames].copy_from_slice(&self.groups[index].left[..frames]);
                    self.scratch_r[..frames].copy_from_slice(&self.groups[index].right[..frames]);
                } else {
                    self.scratch_l[..frames].fill(0.0);
                    self.scratch_r[..frames].fill(0.0);
                    let slot = &mut self.channels[slot_index];
                    if !slot.frozen {
                        slot.synth
                            .render_add(&mut self.scratch_l, &mut self.scratch_r, frames);
                    }
                    if let Some(ctx) = audio_ctx.filter(|ctx| ctx.playing) {
                        render_track_audio_clips(
                            &self.audio_clips,
                            track_id,
                            &mut self.scratch_l,
                            &mut self.scratch_r,
                            frames,
                            ctx,
                        );
                    }
                    if hears_input && let Some(feed) = &mut self.monitor {
                        feed.add_into(&mut self.scratch_l, &mut self.scratch_r, frames);
                        monitored = true;
                    }
                    if !slot.frozen {
                        slot.dry_compensation.process(
                            instrument_latency,
                            &mut self.scratch_l[..frames],
                            &mut self.scratch_r[..frames],
                        );
                        self.clap_rack.process_instrument_add(
                            track_id,
                            &mut self.scratch_l,
                            &mut self.scratch_r,
                            frames,
                            transport.as_ref(),
                        );
                    }
                }
                if !frozen {
                    self.channels[slot_index].filter.process_block(
                        &mut self.scratch_l,
                        &mut self.scratch_r,
                        frames,
                    );
                    // Insert effects, each with an optional sidechain tap read
                    // from the source channel's rendered output this block,
                    // re-timed to this insert's input (`PathLatencies`).
                    let mut applied_main_delay = 0_u32;
                    for fx_index in 0..daw_core::MAX_TRACK_EFFECTS {
                        let source_id = self.clap_rack.sidechain_source(track_id, fx_index);
                        // Main-path delay for early sidechains: apply only
                        // the increment since the previous insert.
                        let want_main = if slot_index < MAX_TRACKS {
                            paths.sc_main_delay[slot_index][fx_index]
                        } else {
                            0
                        };
                        if want_main > applied_main_delay {
                            let delta = (want_main - applied_main_delay) as usize;
                            let slot = &mut self.channels[slot_index];
                            // This insert's own line: advancing a shared
                            // line here (once per sidechained insert)
                            // double-advanced its ring within one block.
                            if slot.inline_growth {
                                slot.sc_main_delays[fx_index].grow_inline(delta, MAX_PATH_LATENCY);
                            }
                            slot.sc_main_delays[fx_index].process(
                                delta,
                                &mut self.scratch_l[..frames],
                                &mut self.scratch_r[..frames],
                            );
                            applied_main_delay = want_main;
                        }
                        let sidechain = if source_id != 0 {
                            match self
                                .channels
                                .iter()
                                .position(|c| c.in_use && c.track_id == source_id)
                            {
                                Some(src_index) => {
                                    {
                                        let consumer = &mut self.channels[slot_index];
                                        if consumer.sc_sources[fx_index] != source_id {
                                            consumer.sc_delays[fx_index].reset();
                                            consumer.sc_sources[fx_index] = source_id;
                                        }
                                    }
                                    // Only the source's latest snapshot is
                                    // valid; past it (a longer current
                                    // sub-slice than the source's last
                                    // rendered slice) the tap buffers hold
                                    // stale tail samples — zero-fill.
                                    let valid = frames.min(self.channels[src_index].sc_tap_frames);
                                    self.sc_scratch_l[..valid].copy_from_slice(
                                        &self.channels[src_index].sc_tap_l[..valid],
                                    );
                                    self.sc_scratch_r[..valid].copy_from_slice(
                                        &self.channels[src_index].sc_tap_r[..valid],
                                    );
                                    self.sc_scratch_l[valid..frames].fill(0.0);
                                    self.sc_scratch_r[valid..frames].fill(0.0);
                                    let delay = if slot_index < MAX_TRACKS {
                                        paths.sc_delay[slot_index][fx_index].max(0) as usize
                                    } else {
                                        0
                                    };
                                    let consumer = &mut self.channels[slot_index];
                                    if consumer.inline_growth {
                                        consumer.sc_delays[fx_index]
                                            .grow_inline(delay, MAX_PATH_LATENCY);
                                    }
                                    consumer.sc_delays[fx_index].process(
                                        delay,
                                        &mut self.sc_scratch_l[..frames],
                                        &mut self.sc_scratch_r[..frames],
                                    );
                                    Some((
                                        &self.sc_scratch_l[..frames] as &[f32],
                                        &self.sc_scratch_r[..frames] as &[f32],
                                    ))
                                }
                                None => {
                                    let consumer = &mut self.channels[slot_index];
                                    if consumer.sc_sources[fx_index] != 0 {
                                        consumer.sc_delays[fx_index].reset();
                                        consumer.sc_sources[fx_index] = 0;
                                    }
                                    None
                                }
                            }
                        } else {
                            let consumer = &mut self.channels[slot_index];
                            if consumer.sc_sources[fx_index] != 0 {
                                consumer.sc_delays[fx_index].reset();
                                consumer.sc_sources[fx_index] = 0;
                            }
                            None
                        };
                        self.clap_rack.process_effect_at(
                            track_id,
                            fx_index,
                            &mut self.scratch_l,
                            &mut self.scratch_r,
                            frames,
                            transport.as_ref(),
                            sidechain,
                        );
                    }
                }
                // Only tracks some effect actually sidechains from pay for
                // the tap copies below.
                let sidechain_tapped = self.clap_rack.is_sidechain_source(track_id);
                // Snapshot the pre-compensation signal for sidechain taps:
                // stage compensation must not shift a sidechain trigger. The
                // utility/fader gains are applied to this copy by the single
                // gain pass below, so no smoothing loop runs twice.
                if sidechain_tapped {
                    let slot = &mut self.channels[slot_index];
                    slot.sc_tap_l[..frames].copy_from_slice(&self.scratch_l[..frames]);
                    slot.sc_tap_r[..frames].copy_from_slice(&self.scratch_r[..frames]);
                    slot.sc_tap_frames = frames;
                }
                // Path model (Plan 5.1): the signal here is this node's
                // output at `out_time`. The fader and every send tap it now;
                // the output edge and each send edge are then delayed to
                // their target's arrival, so no path is compensated twice.
                let (out_time, out_delay, send_delay) = if slot_index < MAX_TRACKS {
                    (
                        paths.out_time[slot_index] as usize,
                        paths.out_delay[slot_index] as usize,
                        paths.send_delay[slot_index],
                    )
                } else {
                    (0, 0, [0; MAX_RETURNS])
                };

                // Where each send goes this block (index into `returns`), its
                // target level, and whether it taps pre-fader.
                let mut send_targets = [(usize::MAX, 0.0_f32, false); MAX_RETURNS];
                if !is_return {
                    for (send_slot, (target, &(id, level, pre_fader))) in send_targets
                        .iter_mut()
                        .zip(&self.channels[slot_index].sends)
                        .enumerate()
                    {
                        if id != 0
                            && let Some(index) =
                                self.returns.iter().position(|input| input.track_id == id)
                        {
                            let level =
                                self.channels[slot_index].auto_sends[send_slot].unwrap_or(level);
                            *target = (index, level, pre_fader);
                        }
                    }
                }
                let has_pre_sends = send_targets
                    .iter()
                    .any(|&(index, _, pre)| index != usize::MAX && pre);
                let output_bus = self.channels[slot_index].output_bus;
                let (group_target, return_target) = if output_bus != 0 {
                    (
                        self.groups
                            .iter()
                            .position(|input| input.track_id == output_bus),
                        self.returns
                            .iter()
                            .position(|input| input.track_id == output_bus),
                    )
                } else {
                    (None, None)
                };
                if !frozen {
                    // Pre-fader utility (trim → phase → M/S width), smoothed
                    // per sample; runs before sends tap and the fader gain.
                    // Frozen renders already carry utility baked in.
                    let slot = &mut self.channels[slot_index];
                    if slot.util_trim_current != slot.util_trim_target
                        || slot.util_phase_current != slot.util_phase_target
                        || slot.util_width_current != slot.util_width_target
                        || slot.util_trim_current != 1.0
                        || slot.util_phase_current != 1.0
                        || slot.util_width_current != 1.0
                    {
                        for i in 0..frames {
                            slot.util_trim_current +=
                                (slot.util_trim_target - slot.util_trim_current) * coeff;
                            slot.util_phase_current +=
                                (slot.util_phase_target - slot.util_phase_current) * coeff;
                            slot.util_width_current +=
                                (slot.util_width_target - slot.util_width_current) * coeff;
                            let l = self.scratch_l[i]
                                * slot.util_trim_current
                                * slot.util_phase_current;
                            let r = self.scratch_r[i]
                                * slot.util_trim_current
                                * slot.util_phase_current;
                            let mid = 0.5 * (l + r);
                            let side = 0.5 * (l - r) * slot.util_width_current;
                            self.scratch_l[i] = mid + side;
                            self.scratch_r[i] = mid - side;
                            if sidechain_tapped {
                                let l = slot.sc_tap_l[i]
                                    * slot.util_trim_current
                                    * slot.util_phase_current;
                                let r = slot.sc_tap_r[i]
                                    * slot.util_trim_current
                                    * slot.util_phase_current;
                                let mid = 0.5 * (l + r);
                                let side = 0.5 * (l - r) * slot.util_width_current;
                                slot.sc_tap_l[i] = mid + side;
                                slot.sc_tap_r[i] = mid - side;
                            }
                        }
                    }
                }
                {
                    let slot = &mut self.channels[slot_index];
                    for i in 0..frames {
                        slot.current_gain_l += (target_gl - slot.current_gain_l) * coeff;
                        slot.current_gain_r += (target_gr - slot.current_gain_r) * coeff;
                        slot.current_gate += (target_gate - slot.current_gate) * coeff;
                        let (pre_l, pre_r) = (
                            self.scratch_l[i] * slot.current_gate,
                            self.scratch_r[i] * slot.current_gate,
                        );
                        if has_pre_sends {
                            // Gated pre-fader copy for pre-fader sends.
                            slot.out_l[i] = pre_l;
                            slot.out_r[i] = pre_r;
                        }
                        self.scratch_l[i] = pre_l * slot.current_gain_l;
                        self.scratch_r[i] = pre_r * slot.current_gain_r;
                        // The sidechain tap is the same post-fader signal
                        // before compensation (snapshotted above).
                        if sidechain_tapped {
                            slot.sc_tap_l[i] *= slot.current_gate * slot.current_gain_l;
                            slot.sc_tap_r[i] *= slot.current_gate * slot.current_gain_r;
                        }
                    }
                    // Sends: tap at `out_time`, scale, delay each edge to its
                    // return's arrival, and sum into the return's input.
                    for (send, &(index, level, pre_fader)) in send_targets.iter().enumerate() {
                        let line = &mut slot.send_delays[send];
                        if index == usize::MAX {
                            // Stale content must not replay if the send returns.
                            line.reset();
                            continue;
                        }
                        let current = &mut slot.send_current[send];
                        for i in 0..frames {
                            *current += (level - *current) * coeff;
                            let (sl, sr) = if pre_fader {
                                (slot.out_l[i], slot.out_r[i])
                            } else {
                                (self.scratch_l[i], self.scratch_r[i])
                            };
                            self.send_scratch_l[i] = sl * *current;
                            self.send_scratch_r[i] = sr * *current;
                        }
                        let delay = send_delay[send] as usize;
                        if slot.inline_growth {
                            line.grow_inline(delay, DELAY_LINE_MAX[3 + send]);
                        }
                        line.process(
                            delay,
                            &mut self.send_scratch_l[..frames],
                            &mut self.send_scratch_r[..frames],
                        );
                        if let Some(input) = self.returns.get_mut(index) {
                            for i in 0..frames {
                                input.left[i] += self.send_scratch_l[i];
                                input.right[i] += self.send_scratch_r[i];
                            }
                        }
                    }
                }
                let bus_bound =
                    output_bus != 0 && (group_target.is_some() || return_target.is_some());
                let tapped = self.stem_tap_count > 0
                    && self.stem_taps[..self.stem_tap_count].contains(&track_id);
                if bus_bound && tapped {
                    // An exported bus-bound node must land on the master
                    // timeline: re-time a copy from `out_time` to `master`.
                    let slot = &mut self.channels[slot_index];
                    let align = max_latency.saturating_sub(out_time);
                    slot.out_l[..frames].copy_from_slice(&self.scratch_l[..frames]);
                    slot.out_r[..frames].copy_from_slice(&self.scratch_r[..frames]);
                    if align > 0 {
                        if slot.inline_growth {
                            slot.return_alignment.grow_inline(align, DELAY_LINE_MAX[2]);
                        }
                        slot.return_alignment.process(
                            align,
                            &mut slot.out_l[..frames],
                            &mut slot.out_r[..frames],
                        );
                    } else {
                        slot.return_alignment.reset();
                    }
                    for i in 0..frames {
                        self.tap_l[i] += slot.out_l[i];
                        self.tap_r[i] += slot.out_r[i];
                    }
                } else {
                    self.channels[slot_index].return_alignment.reset();
                }
                // Output edge: delay to the target's arrival (bus or master).
                self.channels[slot_index].track_compensation.process(
                    out_delay,
                    &mut self.scratch_l[..frames],
                    &mut self.scratch_r[..frames],
                );
                {
                    // Rendered output (post-fader, aligned) for metering.
                    let slot = &mut self.channels[slot_index];
                    slot.out_l[..frames].copy_from_slice(&self.scratch_l[..frames]);
                    slot.out_r[..frames].copy_from_slice(&self.scratch_r[..frames]);
                    for i in 0..frames {
                        let (l, r) = (self.scratch_l[i], self.scratch_r[i]);
                        slot.block_peak_l = slot.block_peak_l.max(l.abs());
                        slot.block_peak_r = slot.block_peak_r.max(r.abs());
                        slot.chunk_peak_l = slot.chunk_peak_l.max(l.abs());
                        slot.chunk_peak_r = slot.chunk_peak_r.max(r.abs());
                    }
                }
                if bus_bound {
                    // Sum into the target bus; when the bus is absent the
                    // node is master-bound (handled below).
                    if let Some(group_idx) = group_target {
                        let input = &mut self.groups[group_idx];
                        for i in 0..frames {
                            input.left[i] += self.scratch_l[i];
                            input.right[i] += self.scratch_r[i];
                        }
                    } else if let Some(return_idx) = return_target {
                        let input = &mut self.returns[return_idx];
                        for i in 0..frames {
                            input.left[i] += self.scratch_l[i];
                            input.right[i] += self.scratch_r[i];
                        }
                    }
                    continue;
                }
                // Master-bound: the output is already on the master timeline.
                if tapped {
                    for i in 0..frames {
                        self.tap_l[i] += self.scratch_l[i];
                        self.tap_r[i] += self.scratch_r[i];
                    }
                }
                if !self.channels[slot_index].dry_muted {
                    for i in 0..frames {
                        left[i] += self.scratch_l[i];
                        right[i] += self.scratch_r[i];
                    }
                }
            }
        }
        // Stem renders never include the master bus: their output is the
        // selected nodes' sum.
        if self.stem_taps_active() {
            self.write_stem_taps(left, right, frames);
        }
        // Append this sub-slice to the master-bus sidechain taps. Track
        // inserts consume `sc_tap_*` inside this same sub-slice, but the
        // master inserts run after the whole outer chunk: reading
        // `sc_tap_*` there would see only the last sub-slice (scrambled to
        // index 0, with stale samples beyond it). Skipped/silent slots
        // contribute silence because their `sc_tap_*` was zeroed at pass
        // start and never rewritten.
        let offset = self.master_sc_frames;
        let copy_frames = frames.min(MAX_BLOCK_FRAMES.saturating_sub(offset));
        if copy_frames > 0 {
            for slot_index in 0..self.channels.len() {
                if !self.channels[slot_index].in_use
                    || !self
                        .clap_rack
                        .is_master_sidechain_source(self.channels[slot_index].track_id)
                {
                    continue;
                }
                let slot = &mut self.channels[slot_index];
                let valid = copy_frames.min(slot.sc_tap_frames);
                slot.master_sc_l[offset..offset + valid].copy_from_slice(&slot.sc_tap_l[..valid]);
                slot.master_sc_r[offset..offset + valid].copy_from_slice(&slot.sc_tap_r[..valid]);
                slot.master_sc_l[offset + valid..offset + copy_frames].fill(0.0);
                slot.master_sc_r[offset + valid..offset + copy_frames].fill(0.0);
            }
            self.master_sc_frames = offset + copy_frames;
        }
        // Selected-track oscilloscope: append this sub-slice's mono
        // post-fader signal (out_* holds the rendered post-fader output) at
        // the running offset. The sequencer splits outer chunks at every
        // note/control/loop event, so publishing here would show only the
        // last fragment rescaled (zero tail); `publish_scope_chunk` emits
        // the accumulated chunk once, from `render_interleaved_with`.
        {
            let selected = self.telemetry.get_selected_track_id();
            let offset = self.scope_offset;
            let copy = frames.min(SCOPE_SAMPLES.saturating_sub(offset));
            if selected != 0
                && let Some(slot) = self
                    .channels
                    .iter()
                    .find(|slot| slot.in_use && slot.track_id == selected)
            {
                for index in 0..copy {
                    self.scope_scratch[offset + index] =
                        (slot.out_l[index] + slot.out_r[index]) * 0.5;
                }
                self.scope_offset = offset + copy;
                // Spectrum analyzer: every frame of the sub-slice, in order.
                self.telemetry.push_analyzer(
                    selected,
                    slot.out_l[..frames]
                        .iter()
                        .zip(&slot.out_r[..frames])
                        .map(|(l, r)| (l + r) * 0.5),
                );
            }
        }
        // Latch this chunk's peaks for next chunk's modulation (env
        // followers read them at chunk start, after the block reset).
        for slot in &mut self.channels {
            slot.last_chunk_peak = slot.chunk_peak_l.max(slot.chunk_peak_r);
        }
        if !monitored && let Some(feed) = &mut self.monitor {
            feed.discard();
        }
        self.last_render_frames = frames;
    }
}
