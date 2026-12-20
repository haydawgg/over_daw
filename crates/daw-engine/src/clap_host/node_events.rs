//! Note, controller and pitch-bend events queued for an audio node.

use super::*;

impl ClapAudioNode {
    /// Queues a real-time allocation-free note-on event for the next `process_block` call.
    pub fn queue_note_on(
        &mut self,
        sample_offset: u32,
        pitch: u8,
        velocity: u8,
        channel: Option<u8>,
        note_id: Option<u64>,
    ) {
        if !self.has_room() {
            return;
        }
        if note_id.is_some() && self.held_seq_notes.iter().all(Option::is_some) {
            return;
        }
        if self.bypassed {
            return;
        }
        let channel = channel.unwrap_or(self.midi_channel).min(15);
        let pitch = pitch.min(127);
        let vel_byte = velocity.min(127);
        let clap_id = match note_id {
            Some(nid) => {
                self.sequencer_channels |= 1 << channel;
                let clap_id = self.next_clap_note_id;
                self.next_clap_note_id = (clap_id + 1) & CLAP_NOTE_ID_MASK;
                if let Some(slot) = self.held_seq_notes.iter_mut().find(|s| s.is_none()) {
                    *slot = Some(HeldNote {
                        note_id: nid,
                        pitch,
                        clap_id,
                        channel,
                    });
                }
                clap_id
            }
            None => 0x4000_0000 + 128 * u32::from(channel) + u32::from(pitch),
        };
        if self.supports_clap_notes {
            let ev = NoteOnEvent::new(
                sample_offset,
                Pckn::new(
                    0_u16,
                    u16::from(channel),
                    u16::from(pitch),
                    Match::Specific(clap_id),
                ),
                f64::from(vel_byte) / 127.0,
            );
            self.input_events.push(&ev);
        } else if self.supports_midi_notes {
            let ev = MidiEvent::new(sample_offset, 0, [0x90 | channel, pitch, vel_byte]);
            self.input_events.push(&ev);
        }
        self.mirror_isolation_event(
            crate::plugin_isolation::EVENT_NOTE_ON,
            sample_offset,
            u32::from(pitch),
            u32::from(vel_byte),
            0.0,
            note_id,
            Some(channel),
        );
    }

    /// Queues a real-time allocation-free note-off event for the next `process_block` call.
    pub fn queue_note_off(
        &mut self,
        sample_offset: u32,
        pitch: u8,
        channel: Option<u8>,
        note_id: Option<u64>,
    ) {
        if self.bypassed {
            return;
        }
        if !self.has_release_room() {
            // Even the release reserve is exhausted: a choke is the only
            // way left to guarantee nothing sticks.
            self.queue_all_notes_off();
            return;
        }
        let pitch = pitch.min(127);
        let default_channel = channel.unwrap_or(self.midi_channel).min(15);
        let (clap_match, channel) = match note_id {
            Some(nid) => {
                let held = self
                    .held_seq_notes
                    .iter_mut()
                    .find(|slot| slot.is_some_and(|h| h.note_id == nid && h.pitch == pitch));
                match held.and_then(Option::take) {
                    Some(held) => (Some(held.clap_id), held.channel),
                    // A note that never started (dropped at note-on) yields
                    // `None`: nothing to stop on a CLAP-dialect plug-in, and
                    // stopping the whole key would cut other same-pitch voices.
                    None => (None, default_channel),
                }
            }
            None => (
                Some(0x4000_0000 + 128 * u32::from(default_channel) + u32::from(pitch)),
                default_channel,
            ),
        };
        self.push_note_off(sample_offset, pitch, clap_match, channel, note_id);
    }

    /// Pushes a note-off in the plug-in's dialect. `clap_id` is the CLAP
    /// note ID to stop; `None` means the sequenced note-on was refused
    /// (held-note table full) and never started, so nothing is pushed in
    /// either dialect — a MIDI note-off would cut an earlier held voice on
    /// the same pitch. `channel` is the channel the matching note-on used.
    fn push_note_off(
        &mut self,
        sample_offset: u32,
        pitch: u8,
        clap_id: Option<u32>,
        channel: u8,
        note_id: Option<u64>,
    ) {
        if !self.has_release_room() {
            self.queue_all_notes_off();
            return;
        }
        let mut pushed = false;
        if self.supports_clap_notes {
            if let Some(id) = clap_id {
                let ev = NoteOffEvent::new(
                    sample_offset,
                    Pckn::new(
                        0_u16,
                        u16::from(channel),
                        u16::from(pitch),
                        Match::Specific(id),
                    ),
                    0.0,
                );
                self.input_events.push(&ev);
                pushed = true;
            }
        } else if self.supports_midi_notes && clap_id.is_some() {
            let ev = MidiEvent::new(sample_offset, 0, [0x80 | channel, pitch, 0]);
            self.input_events.push(&ev);
            pushed = true;
        }
        if pushed {
            self.mirror_isolation_event(
                crate::plugin_isolation::EVENT_NOTE_OFF,
                sample_offset,
                u32::from(pitch),
                0,
                0.0,
                note_id,
                Some(channel),
            );
        }
    }

    /// Queues a sequenced/live CC event (allocation-free). No-op without MIDI support.
    pub fn queue_control_change(
        &mut self,
        sample_offset: u32,
        cc: u8,
        value: u8,
        channel: Option<u8>,
    ) {
        if self.bypassed || !(self.supports_midi_notes || self.supports_clap_notes && cc == 74) {
            return;
        }
        // Pedal-up / all-notes-off are releases and may use the reserve.
        let release = (cc == 64 && value < 64) || matches!(cc, 120 | 123);
        if !(self.has_room() || release && self.has_release_room()) {
            return;
        }
        let channel = channel.unwrap_or(self.midi_channel).min(15);
        if self.supports_midi_notes {
            let ev = MidiEvent::new(
                sample_offset,
                0,
                [0xB0 | channel, cc.min(127), value.min(127)],
            );
            self.input_events.push(&ev);
        } else {
            self.queue_expression(
                sample_offset,
                channel,
                NoteExpressionType::Brightness,
                f64::from(value.min(127)) / 127.,
            );
        }
        self.mirror_isolation_event(
            crate::plugin_isolation::EVENT_CC,
            sample_offset,
            u32::from(cc.min(127)),
            u32::from(value.min(127)),
            0.0,
            None,
            Some(channel),
        );
    }

    /// Queues a sequenced/live pitch-bend event (allocation-free, `-8192..=8191`).
    pub fn queue_pitch_bend(&mut self, sample_offset: u32, bend: i16, channel: Option<u8>) {
        self.queue_bend_with_range(sample_offset, bend, channel, 2);
    }

    fn queue_expression(&mut self, offset: u32, channel: u8, kind: NoteExpressionType, value: f64) {
        let ev = NoteExpressionEvent::new(
            offset,
            Pckn::new(
                0_u16,
                u16::from(channel),
                Match::<u16>::All,
                Match::<u32>::All,
            ),
            kind,
            value,
        );
        self.input_events.push(&ev);
    }

    pub(crate) fn queue_bend_with_range(
        &mut self,
        sample_offset: u32,
        bend: i16,
        channel: Option<u8>,
        range: u8,
    ) {
        if self.bypassed || !(self.supports_midi_notes || self.supports_clap_notes) {
            return;
        }
        if !(self.has_room() || bend == 0 && self.has_release_room()) {
            return;
        }
        let channel = channel.unwrap_or(self.midi_channel).min(15);
        let raw = (i32::from(bend.clamp(-8192, 8191)) + 8192) as u16;
        if self.supports_midi_notes {
            let ev = MidiEvent::new(
                sample_offset,
                0,
                [0xE0 | channel, (raw & 127) as u8, ((raw >> 7) & 127) as u8],
            );
            self.input_events.push(&ev);
        } else {
            self.queue_expression(
                sample_offset,
                channel,
                NoteExpressionType::Tuning,
                f64::from(bend.clamp(-8192, 8191)) * f64::from(range.min(96)) / 8192.,
            );
        }
        self.mirror_isolation_event(
            crate::plugin_isolation::EVENT_PITCH_BEND,
            sample_offset,
            bend.clamp(-8192, 8191) as u32,
            u32::from(range),
            0.0,
            None,
            Some(channel),
        );
    }

    /// Queues channel pressure (aftertouch, `0..=127`), allocation-free.
    /// MIDI-dialect plug-ins get a `0xDn` message; CLAP-note-only plug-ins
    /// get a pressure note expression addressed to every key on the channel.
    pub fn queue_channel_pressure(&mut self, sample_offset: u32, value: u8, channel: Option<u8>) {
        self.queue_pressure(sample_offset, None, value, channel);
    }

    /// A MIDI patch selection has no CLAP-note expression equivalent.
    /// The child must retain the offset and explicit channel of the event.
    pub(crate) fn queue_program_change(
        &mut self,
        sample_offset: u32,
        program: u8,
        channel: Option<u8>,
    ) {
        if self.bypassed || !self.supports_midi_notes || !self.has_room() {
            return;
        }
        let ch = channel.unwrap_or(self.midi_channel).min(15);
        self.input_events.push(&MidiEvent::new(
            sample_offset,
            0,
            [0xC0 | ch, program.min(127), 0],
        ));
    }

    /// Queues polyphonic key pressure for `pitch` (`0..=127`), allocation-free.
    pub fn queue_poly_pressure(
        &mut self,
        sample_offset: u32,
        pitch: u8,
        value: u8,
        channel: Option<u8>,
    ) {
        self.queue_pressure(sample_offset, Some(pitch.min(127)), value, channel);
    }

    fn queue_pressure(
        &mut self,
        sample_offset: u32,
        pitch: Option<u8>,
        value: u8,
        channel: Option<u8>,
    ) {
        if self.bypassed || !(self.supports_midi_notes || self.supports_clap_notes) {
            return;
        }
        if !self.has_room() {
            return;
        }
        let channel = channel.unwrap_or(self.midi_channel).min(15);
        let value = value.min(127);
        if self.supports_midi_notes {
            let bytes = match pitch {
                Some(pitch) => [0xA0 | channel, pitch, value],
                None => [0xD0 | channel, value, 0],
            };
            self.input_events
                .push(&MidiEvent::new(sample_offset, 0, bytes));
        } else {
            let key = pitch.map_or(Match::All, |pitch| Match::Specific(u16::from(pitch)));
            let ev = NoteExpressionEvent::new(
                sample_offset,
                Pckn::new(0_u16, u16::from(channel), key, Match::<u32>::All),
                NoteExpressionType::Pressure,
                f64::from(value) / 127.0,
            );
            self.input_events.push(&ev);
        }
        self.mirror_isolation_event(
            if pitch.is_some() {
                crate::plugin_isolation::EVENT_POLY_PRESSURE
            } else {
                crate::plugin_isolation::EVENT_CHANNEL_PRESSURE
            },
            sample_offset,
            u32::from(pitch.unwrap_or(0)),
            u32::from(value),
            0.0,
            None,
            Some(channel),
        );
    }

    /// Releases all currently held sequencer notes without disturbing live keyboard notes.
    pub fn release_sequencer_notes(&mut self) {
        // Reset controllers on every channel this node sounded on, not only
        // the track default: a multi-channel clip may have left a pedal or
        // bend latched on a member channel.
        let channels =
            std::mem::take(&mut self.sequencer_channels) | (1_u16 << self.midi_channel.min(15));
        for i in 0..self.held_seq_notes.len() {
            if let Some(held) = self.held_seq_notes[i].take() {
                self.push_note_off(
                    0,
                    held.pitch,
                    Some(held.clap_id),
                    held.channel,
                    Some(held.note_id),
                );
            }
        }
        // Never leave a sequencer pedal or bend latched across a stop/wrap.
        for channel in 0..16_u8 {
            if channels & (1_u16 << channel) != 0 {
                self.queue_control_change(0, 64, 0, Some(channel));
                self.queue_pitch_bend(0, 0, Some(channel));
            }
        }
    }

    /// Releases held sequencer notes that fail `keep(track_id, note_id, pitch)`.
    pub fn release_sequencer_notes_except(
        &mut self,
        track_id: u64,
        keep: &mut impl FnMut(u64, u64, u8) -> bool,
    ) {
        for i in 0..self.held_seq_notes.len() {
            if let Some(held) = self.held_seq_notes[i]
                && !keep(track_id, held.note_id, held.pitch)
            {
                self.held_seq_notes[i] = None;
                self.push_note_off(
                    0,
                    held.pitch,
                    Some(held.clap_id),
                    held.channel,
                    Some(held.note_id),
                );
            }
        }
    }

    /// Queues an all-notes choke / MIDI all-notes-off event (allocation-free).
    pub fn queue_all_notes_off(&mut self) {
        if self.supports_clap_notes || self.supports_midi_notes {
            self.mirror_isolation_event(
                crate::plugin_isolation::EVENT_CHOKE,
                0,
                0,
                0,
                0.0,
                None,
                None,
            );
        }
        self.held_seq_notes.fill(None);
        // Keep queued parameter changes; only make room when the buffer is saturated, since a
        // choke must always get through to avoid stuck notes.
        // Room for the choke, all-notes-off and sustain-pedal release on
        // every channel (16 + 16 messages for a MIDI-dialect plug-in).
        if (self.input_events.len() as usize) + 32 > CLAP_EVENT_CAPACITY {
            self.input_events.clear();
        }
        if self.supports_clap_notes {
            let choke = NoteChokeEvent::new(0, Pckn::match_all());
            self.input_events.push(&choke);
        } else if self.supports_midi_notes {
            // Explicit channels may have sounded notes on any channel.
            for channel in 0..16_u8 {
                let cc = MidiEvent::new(0, 0, [0xB0 | channel, 123, 0]);
                self.input_events.push(&cc);
            }
        }
        if self.supports_midi_notes {
            // A held sustain pedal would keep the released notes ringing.
            for channel in 0..16_u8 {
                let damper_up = MidiEvent::new(0, 0, [0xB0 | channel, 64, 0]);
                self.input_events.push(&damper_up);
            }
        }
    }

    pub(super) fn acknowledge_params(&mut self) {
        let host_sent = std::mem::take(&mut self.param_pending);
        let plugin_sent = std::mem::take(&mut self.plugin_param_output);
        if host_sent || plugin_sent {
            match &self.processor {
                AudioInstance::Local(p) => {
                    p.access_shared_handler(|h| h.params_applied.store(true, Ordering::Release))
                }
                #[cfg(plugin_bridge)]
                AudioInstance::Remote(_) => (),
                AudioInstance::Child(dirty) => dirty.store(true, Ordering::Release),
            }
        }
    }
}
