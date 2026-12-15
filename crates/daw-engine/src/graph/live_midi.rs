//! Hardware MIDI input routing to armed and monitored tracks.

use super::*;

impl AudioEngine {
    /// Mixer slots monitoring this hardware input.
    fn midi_targets(&self, port: u8, channel: u8) -> SlotMask {
        let bit = 1_u8 << port;
        let fallback = self.armed_track_id.load(Ordering::Relaxed);
        let mut use_fallback = !self.explicit_midi_arming;
        let mut fallback_mask = SlotMask::EMPTY;
        let mut targets = SlotMask::EMPTY;
        for (index, slot) in self.mixer.channels.iter().enumerate() {
            if !slot.in_use {
                continue;
            }
            // An explicit filter miss must not fall through to a legacy track.
            use_fallback &= !slot.midi_armed;
            if slot.midi_in_port_mask & bit != 0
                && slot.midi_in_channel.is_none_or(|filter| filter == channel)
            {
                if slot.midi_armed {
                    targets.insert(index);
                }
                if slot.track_id == fallback {
                    fallback_mask.insert(index);
                }
            }
        }
        if use_fallback { fallback_mask } else { targets }
    }

    fn update_live_key(&mut self, source: usize, pitch: u8, velocity: u8, targets: SlotMask) {
        let pitch = pitch.min(127);
        let (off, on) = change_midi_owners(&mut self.midi_held[pitch as usize], source, targets);
        for slot in midi_slots(off) {
            let id = self.mixer.channels[slot].track_id;
            self.mixer.note_off(id, pitch, None, NoteSource::Live, None);
        }
        for slot in midi_slots(on) {
            let id = self.mixer.channels[slot].track_id;
            self.mixer
                .note_on(id, pitch, velocity, None, NoteSource::Live, None);
        }
    }

    fn update_live_pedal(&mut self, source: usize, value: u8, targets: SlotMask) {
        let (off, on) = change_midi_owners(&mut self.live_damper, source, targets);
        for slot in midi_slots(off.union(on)) {
            let id = self.mixer.channels[slot].track_id;
            let level = if on.contains(slot) { value } else { 0 };
            self.mixer
                .control_change(id, 64, level, None, NoteSource::Live);
        }
    }

    /// Retire hardware input before disabling monitoring or reusing this
    /// slot. Sequencer voices on the same track keep playing.
    pub(super) fn release_live_slot(&mut self, slot: usize) {
        let id = self.mixer.channels[slot].track_id;
        let clear = |owners: &mut MidiOwners| {
            let mut held = false;
            for mask in owners {
                held |= mask.remove(slot);
            }
            held
        };
        if clear(&mut self.live_damper) {
            self.mixer.control_change(id, 64, 0, None, NoteSource::Live);
        }
        for (pitch, owners) in self.midi_held.iter_mut().enumerate() {
            if clear(owners) {
                self.mixer
                    .note_off(id, pitch as u8, None, NoteSource::Live, None);
            }
        }
    }

    pub(super) fn handle_live_midi(&mut self, port: u8, channel: u8, event: LiveMidiEvent) {
        if usize::from(port) >= MAX_MIDI_IN_PORTS || usize::from(channel) >= MIDI_CHANNELS {
            return;
        }
        let source = usize::from(port) * MIDI_CHANNELS + usize::from(channel);
        let targets = self.midi_targets(port, channel);
        match event {
            LiveMidiEvent::NoteOn { pitch, velocity } => {
                self.update_live_key(source, pitch, velocity, targets);
            }
            LiveMidiEvent::NoteOff { pitch } => {
                self.update_live_key(source, pitch, 0, SlotMask::EMPTY);
            }
            LiveMidiEvent::ControlChange { cc, value } => {
                let cc = cc.min(127);
                let consumed = (self.consumed_midi_ccs[usize::from(channel)][usize::from(cc) / 64]
                    >> (cc % 64))
                    & 1
                    != 0;
                if consumed {
                    return;
                }
                if cc == 64 {
                    // Include keys held before a filter change. Remember
                    // pedal owners even after the physical key is lifted.
                    let recipients = if value >= 64 {
                        self.midi_held
                            .iter()
                            .fold(targets, |mask, row| mask.union(row[source]))
                    } else {
                        SlotMask::EMPTY
                    };
                    self.update_live_pedal(source, value, recipients);
                } else {
                    for slot in midi_slots(targets) {
                        let id = self.mixer.channels[slot].track_id;
                        self.mixer
                            .control_change(id, cc, value, None, NoteSource::Live);
                    }
                }
            }
            LiveMidiEvent::PitchBend(bend) => {
                for slot in midi_slots(targets) {
                    let id = self.mixer.channels[slot].track_id;
                    self.mixer.pitch_bend(id, bend, None, NoteSource::Live);
                }
            }
            LiveMidiEvent::ChannelPressure { value } => {
                for slot in midi_slots(targets) {
                    let id = self.mixer.channels[slot].track_id;
                    self.mixer
                        .channel_pressure(id, value, None, NoteSource::Live);
                }
            }
            LiveMidiEvent::PolyPressure { pitch, value } => {
                for slot in midi_slots(targets) {
                    let id = self.mixer.channels[slot].track_id;
                    self.mixer
                        .poly_pressure(id, pitch, value, None, NoteSource::Live);
                }
            }
            LiveMidiEvent::AllNotesOff => {
                self.update_live_pedal(source, 0, SlotMask::EMPTY);
                for pitch in 0..self.midi_held.len() {
                    if !self.midi_held[pitch][source].is_empty() {
                        self.update_live_key(source, pitch as u8, 0, SlotMask::EMPTY);
                    }
                }
            }
        }
    }
}
