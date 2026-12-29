//! The mixer's sequencer sink: note and controller dispatch and per-chunk rendering.

use super::chunk::ChunkContext;
use super::*;

impl NoteSink for TrackMixer {
    fn note_on(
        &mut self,
        track_id: u64,
        pitch: u8,
        velocity: u8,
        channel: Option<u8>,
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
                .note_on(pitch, velocity, channel, tick, source, note_id, &mut out);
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
                            note.channel,
                            note.note_id,
                        );
                    } else {
                        slot.synth.note_on_channel(
                            note.pitch,
                            note.velocity,
                            note.source,
                            note.note_id,
                            note.channel,
                        );
                    }
                } else if !has_inst {
                    slot.synth.note_off_channel(
                        note.pitch,
                        note.source,
                        note.note_id,
                        note.channel,
                    );
                }
            }
            if has_inst {
                for note in out.iter().filter(|n| !n.on) {
                    self.clap_rack.queue_note_off(
                        track_id,
                        0,
                        note.pitch,
                        note.channel,
                        note.note_id,
                    );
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
                .queue_note_on(track_id, 0, pitch, velocity, channel, note_id);
        } else {
            slot.synth
                .note_on_channel(pitch, velocity, source, note_id, channel);
        }
        self.queue_tracked_midi_out(
            track_id,
            channel,
            [0x90, pitch, velocity.max(1)],
            source,
            note_id,
        );
    }

    fn note_off(
        &mut self,
        track_id: u64,
        pitch: u8,
        channel: Option<u8>,
        source: NoteSource,
        note_id: Option<u64>,
    ) {
        let fx_active = self
            .find_slot_mut(track_id)
            .is_some_and(|slot| slot.note_fx.has_enabled());
        if fx_active {
            let has_inst = self.clap_rack.has_active_instrument(track_id);
            let Some(slot) = self.find_slot_mut(track_id) else {
                return;
            };
            let mut out = FxOut::new();
            slot.note_fx
                .note_off(pitch, channel, source, note_id, &mut out);
            for note in out.iter() {
                if !has_inst {
                    slot.synth.note_off_channel(
                        note.pitch,
                        note.source,
                        note.note_id,
                        note.channel,
                    );
                }
            }
            if has_inst {
                for note in out.iter() {
                    self.clap_rack.queue_note_off(
                        track_id,
                        0,
                        note.pitch,
                        note.channel,
                        note.note_id,
                    );
                }
            }
            for note in out.iter() {
                self.queue_fx_note_midi_out(track_id, &note);
            }
            return;
        }
        self.queue_source_midi_out(track_id, channel, 0x80, pitch, 0, source);
        if let Some(slot) = self.find_slot_mut(track_id) {
            slot.synth.note_off_channel(pitch, source, note_id, channel);
        }
        self.clap_rack
            .queue_note_off(track_id, 0, pitch, channel, note_id);
    }

    fn control_change(
        &mut self,
        track_id: u64,
        cc: u8,
        value: u8,
        channel: Option<u8>,
        source: NoteSource,
    ) {
        self.queue_source_midi_out(track_id, channel, 0xB0, cc, value, source);
        if let Some(slot) = self.find_slot_mut(track_id) {
            slot.synth.channel_cc(cc, value, source, channel);
        }
        self.clap_rack
            .queue_control_change_from(track_id, channel, cc, value, source);
    }

    fn pitch_bend(&mut self, track_id: u64, bend: i16, channel: Option<u8>, source: NoteSource) {
        let value = u16::try_from(i32::from(bend.clamp(-8192, 8191)) + 8192).unwrap_or(8192);
        self.queue_source_midi_out(
            track_id,
            channel,
            0xE0,
            (value & 0x7F) as u8,
            ((value >> 7) & 0x7F) as u8,
            source,
        );
        let mut range = 2;
        if let Some(slot) = self.find_slot_mut(track_id) {
            slot.synth.channel_bend(bend, source, channel);
            range = slot.synth.bend_range(source, channel);
        }
        self.clap_rack
            .queue_bend_with_range(track_id, channel, bend, range, source);
    }

    fn default_midi_channel(&self, track_id: u64) -> u8 {
        self.channels
            .iter()
            .find(|slot| slot.in_use && slot.track_id == track_id)
            .map_or(0, |slot| slot.midi_out_channel)
    }

    fn program_change(&mut self, track_id: u64, program: u8, channel: Option<u8>) {
        let Some(slot) = self.find_slot_mut(track_id) else {
            return;
        };
        let channel = channel.unwrap_or(slot.midi_out_channel).min(15);
        self.queue_source_midi_out(
            track_id,
            Some(channel),
            0xc0,
            program,
            0,
            NoteSource::Sequencer,
        );
        // Program change has no CLAP-note equivalent. The existing raw MIDI
        // queue targets MIDI-capable in-process instruments, including GM.
        self.clap_rack
            .queue_live_midi(track_id, [0xc0 | channel, program, 0]);
    }

    fn channel_pressure(
        &mut self,
        track_id: u64,
        value: u8,
        channel: Option<u8>,
        source: NoteSource,
    ) {
        if let Some(slot) = self.find_slot_mut(track_id) {
            slot.synth.pressure(source, channel, None, value);
        }
        self.queue_source_midi_out(track_id, channel, 0xD0, value.min(127), 0, source);
        self.clap_rack
            .queue_channel_pressure(track_id, channel, value);
    }

    fn poly_pressure(
        &mut self,
        track_id: u64,
        pitch: u8,
        value: u8,
        channel: Option<u8>,
        source: NoteSource,
    ) {
        if let Some(slot) = self.find_slot_mut(track_id) {
            slot.synth.pressure(source, channel, Some(pitch), value);
        }
        self.queue_source_midi_out(
            track_id,
            channel,
            0xA0,
            pitch.min(127),
            value.min(127),
            source,
        );
        self.clap_rack
            .queue_poly_pressure(track_id, channel, pitch, value);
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
                    self.channels[index].synth.note_off_channel(
                        note.pitch,
                        note.source,
                        note.note_id,
                        note.channel,
                    );
                }
                // Notes the chain generated may live on a CLAP
                // instrument, which the synth release above cannot
                // reach: send its note-offs too or they stick.
                if self.clap_rack.has_active_instrument(track_id) {
                    for note in out.iter() {
                        if !note.on {
                            self.clap_rack.queue_note_off(
                                track_id,
                                0,
                                note.pitch,
                                note.channel,
                                note.note_id,
                            );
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
            // Stop/seek/loop-wrap funnel here: hang no sequenced notes, held
            // sustain or bend on external hardware synths either, on any
            // channel they used (imported clips and MPE takes carry their
            // own). A blanket All Notes Off would also cut the keys the
            // player is holding through to the same synth.
            self.release_hardware_sequenced();
        }
    }

    fn release_sequencer_voices_except(&mut self, mut keep: impl FnMut(u64, u64, u8) -> bool) {
        for index in 0..self.channels.len() {
            if !self.channels[index].in_use {
                continue;
            }
            let tid = self.channels[index].track_id;
            // A Note FX track's voices carry the transformed pitch (chord
            // tones, scale snaps, arp steps), which the new sequence cannot
            // match by note id and pitch. The chain still holds each note by
            // its source identity, so it alone decides which of its voices
            // stop. Notes from before Note FX was switched on sound raw and
            // are matched like any other.
            if self.channels[index].note_fx.has_enabled() {
                let slot = &mut self.channels[index];
                let chain = &slot.note_fx;
                slot.synth
                    .release_held_sequencer_voices_except(|nid, pitch| {
                        chain.sounds(nid, pitch) || keep(tid, nid, pitch)
                    });
            } else {
                self.channels[index]
                    .synth
                    .release_sequencer_voices_except(|nid, pitch| keep(tid, nid, pitch));
            }
            if self.channels[index].note_fx.has_enabled() {
                let mut out = FxOut::new();
                self.channels[index]
                    .note_fx
                    .release_sequencer_except(tid, &mut keep, &mut out);
                for note in out.iter() {
                    self.channels[index].synth.note_off_channel(
                        note.pitch,
                        note.source,
                        note.note_id,
                        note.channel,
                    );
                }
                if self.clap_rack.has_active_instrument(tid) {
                    for note in out.iter().filter(|note| !note.on) {
                        self.clap_rack.queue_note_off(
                            tid,
                            0,
                            note.pitch,
                            note.channel,
                            note.note_id,
                        );
                    }
                }
                for note in out.iter() {
                    self.queue_fx_note_midi_out(tid, &note);
                }
            }
        }
        // The chain has released its own notes above.
        let channels = &self.channels;
        let chain_sounds = |track_id: u64, nid: u64, pitch: u8| {
            channels.iter().any(|c| {
                c.in_use
                    && c.track_id == track_id
                    && c.note_fx.has_enabled()
                    && c.note_fx.sounds(nid, pitch)
            })
        };
        self.clap_rack
            .release_sequencer_notes_except(&mut |tid, nid, pitch| {
                chain_sounds(tid, nid, pitch) || keep(tid, nid, pitch)
            });
        self.release_edited_hardware_notes(keep);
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
        self.begin_chunk(frames, audio_ctx);

        let solo_mask = self.solo_mask();
        let paths = self.chunk_path_latencies();
        let chunk = ChunkContext {
            frames,
            audio_ctx,
            transport: audio_ctx.map(|ctx| transport_event(ctx, &self.signature)),
            solo_mask,
            any_solo: !solo_mask.is_empty(),
            coeff: self.gain_smooth_coeff,
            max_latency: paths.master as usize,
            paths,
        };
        self.bind_bus_inputs(frames);

        let mut monitored = false;
        // Pass 0: instruments (feed groups, returns, master). Pass 1: groups
        // and returns in routing order (feed their target bus or master).
        for pass in 0..2_u8 {
            self.clear_pass_outputs(pass, frames);
            let order_len = self.refresh_render_order(pass);
            for position in 0..order_len {
                let slot_index = self.render_order_at(pass, position);
                monitored |= self.render_slot(slot_index, pass, &chunk, left, right);
            }
        }
        // Stem renders never include the master bus: their output is the
        // selected nodes' sum.
        if self.stem_taps_active() {
            self.write_stem_taps(left, right, frames);
        }
        self.append_master_sidechain_taps(frames);
        if self.offline_sidechains {
            let delay = super::CONTROL_BLOCK_FRAMES;
            for slot in self
                .channels
                .iter_mut()
                .filter(|s| s.in_use && (s.is_group || s.is_return))
            {
                for (history, tap) in slot
                    .sc_history
                    .iter_mut()
                    .zip([&slot.sc_tap_l, &slot.sc_tap_r])
                {
                    history.resize(delay, 0.0);
                    history.copy_within(frames..delay, 0);
                    history[delay - frames..].copy_from_slice(&tap[..frames]);
                }
            }
        }
        self.append_scope(frames);
        self.finish_chunk(frames, monitored);
    }
}
