//! Hardware MIDI input routing to armed and monitored tracks, and MIDI
//! Learn mappings applied on the audio thread.

use daw_core::{
    MidiControlAction, MidiControlResult, MidiControlScope, MidiControlStep, MidiControlTarget,
};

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
            let zone = slot.synth.zone;
            if zone.members > 0 && channel != zone.manager() && !zone.member(channel) {
                continue;
            }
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
        let owners = &mut self.midi_held[pitch as usize];
        let previous = owners[source];
        let (mut off, mut on) = change_midi_owners(owners, source, targets);
        // In MPE the same key on another member channel is an independent
        // voice. Ports feeding the same member still share ownership.
        let channel = source % MIDI_CHANNELS;
        for slot in midi_slots(previous.union(targets)) {
            if self.mixer.channels[slot].synth.zone.members == 0 {
                continue;
            }
            off.remove(slot);
            on.remove(slot);
            if (channel..MIDI_SOURCES)
                .step_by(MIDI_CHANNELS)
                .any(|s| s != source && owners[s].contains(slot))
            {
                continue;
            }
            if targets.contains(slot) {
                on.insert(slot);
            } else {
                off.insert(slot);
            }
        }
        for slot in midi_slots(off) {
            let id = self.mixer.channels[slot].track_id;
            let ch = (self.mixer.channels[slot].synth.zone.members > 0).then_some(channel as u8);
            self.mixer.note_off(id, pitch, ch, NoteSource::Live, None);
        }
        for slot in midi_slots(on) {
            let id = self.mixer.channels[slot].track_id;
            let ch = (self.mixer.channels[slot].synth.zone.members > 0).then_some(channel as u8);
            self.mixer
                .note_on(id, pitch, velocity, ch, NoteSource::Live, None);
        }
    }

    fn update_live_pedal(&mut self, source: usize, value: u8, targets: SlotMask) {
        let (off, on) = change_midi_owners(&mut self.live_damper, source, targets);
        let source_channel = (source % MIDI_CHANNELS) as u8;
        for slot in midi_slots(off.union(on)) {
            let id = self.mixer.channels[slot].track_id;
            let level = if on.contains(slot) { value } else { 0 };
            let channel =
                (self.mixer.channels[slot].synth.zone.members > 0).then_some(source_channel);
            self.mixer
                .control_change(id, 64, level, channel, NoteSource::Live);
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
        let mut pedal_channels = 0_u16;
        for (source, mask) in self.live_damper.iter_mut().enumerate() {
            if mask.remove(slot) {
                pedal_channels |= 1 << (source % MIDI_CHANNELS);
            }
        }
        if pedal_channels != 0 {
            let mpe = self.mixer.channels[slot].synth.zone.members > 0;
            for ch in 0..16_u8 {
                if pedal_channels & (1 << ch) != 0 {
                    self.mixer
                        .control_change(id, 64, 0, mpe.then_some(ch), NoteSource::Live);
                }
            }
        }
        for (pitch, owners) in self.midi_held.iter_mut().enumerate() {
            if self.mixer.channels[slot].synth.zone.members > 0 {
                let mut channels = 0u16;
                for (s, mask) in owners.iter_mut().enumerate() {
                    if mask.remove(slot) {
                        channels |= 1 << (s % MIDI_CHANNELS);
                    }
                }
                for ch in 0..16 {
                    if channels & (1 << ch) != 0 {
                        self.mixer
                            .note_off(id, pitch as u8, Some(ch), NoteSource::Live, None);
                    }
                }
            } else if clear(owners) {
                self.mixer
                    .note_off(id, pitch as u8, None, NoteSource::Live, None);
            }
        }
    }

    pub(super) fn handle_live_midi(&mut self, port: u8, channel: u8, event: LiveMidiEvent) {
        if usize::from(port) >= MAX_MIDI_IN_PORTS || usize::from(channel) >= MIDI_CHANNELS {
            return;
        }
        if self.apply_midi_control(port, channel, event) {
            // A learned or mapped CC drives its mappings, not instruments.
            return;
        }
        let source = usize::from(port) * MIDI_CHANNELS + usize::from(channel);
        let targets = self.midi_targets(port, channel);
        let expression_channel = |mixer: &TrackMixer, slot: usize| {
            (mixer.channels[slot].synth.zone.members > 0).then_some(channel)
        };
        match event {
            LiveMidiEvent::NoteOn { pitch, velocity } => {
                self.update_live_key(source, pitch, velocity, targets);
            }
            LiveMidiEvent::NoteOff { pitch } => {
                self.update_live_key(source, pitch, 0, SlotMask::EMPTY);
            }
            LiveMidiEvent::ControlChange { cc, value } => {
                let cc = cc.min(127);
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
                        self.mixer.control_change(
                            id,
                            cc,
                            value,
                            expression_channel(&self.mixer, slot),
                            NoteSource::Live,
                        );
                    }
                }
            }
            LiveMidiEvent::PitchBend(bend) => {
                for slot in midi_slots(targets) {
                    let id = self.mixer.channels[slot].track_id;
                    self.mixer.pitch_bend(
                        id,
                        bend,
                        expression_channel(&self.mixer, slot),
                        NoteSource::Live,
                    );
                }
            }
            LiveMidiEvent::ChannelPressure { value } => {
                for slot in midi_slots(targets) {
                    let id = self.mixer.channels[slot].track_id;
                    self.mixer.channel_pressure(
                        id,
                        value,
                        expression_channel(&self.mixer, slot),
                        NoteSource::Live,
                    );
                }
            }
            LiveMidiEvent::PolyPressure { pitch, value } => {
                for slot in midi_slots(targets) {
                    let id = self.mixer.channels[slot].track_id;
                    self.mixer.poly_pressure(
                        id,
                        pitch,
                        value,
                        expression_channel(&self.mixer, slot),
                        NoteSource::Live,
                    );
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

    /// Learns or applies MIDI Learn mappings for one hardware event and
    /// reports what happened to the UI. Returns whether the event is
    /// consumed (a learned or mapped CC); notes always reach instruments.
    pub(super) fn apply_midi_control(
        &mut self,
        port: u8,
        channel: u8,
        event: LiveMidiEvent,
    ) -> bool {
        let is_cc = matches!(event, LiveMidiEvent::ControlChange { .. });
        let learning = self.midi_control.learn_armed();
        match self.midi_control.begin(port, channel, event, learning) {
            MidiControlStep::Ignored => false,
            MidiControlStep::Held => true,
            MidiControlStep::Learned(source) => {
                // The UI learns from its own raw event even if no feedback slot is free.
                let _ = self
                    .midi_control_tx
                    .push(MidiControlFeedback::Learned { source });
                is_cc
            }
            MidiControlStep::Input(input) => {
                let generation = self.midi_control.generation();
                for index in 0..self.midi_control.len() {
                    let Some(action) =
                        self.midi_control
                            .action(index, &input, MidiControlScope::Engine)
                    else {
                        continue;
                    };
                    // This thread is the sole producer; the UI can only free slots.
                    // Reserve room for the result before changing any target, including
                    // its toggle state or Touch baseline. Rejected actions still consume
                    // a mapped CC, and begin() still saw its physical press/release.
                    if self.midi_control_tx.is_full() {
                        self.midi_control_rejected = self.midi_control_rejected.saturating_add(1);
                        continue;
                    }
                    let result = if self.midi_control.is_deferred(index) {
                        None
                    } else {
                        self.apply_midi_action(&action)
                    };
                    if result.is_none() {
                        // Leave this mapping to the UI until the next table,
                        // so its values never arrive from both sides.
                        self.midi_control.defer(index);
                    }
                    let sent = self.midi_control_tx.push(MidiControlFeedback::Applied {
                        generation,
                        document_generation: self.midi_control.document_generation(),
                        target: action.target,
                        value: action.value,
                        rising: action.rising,
                        result,
                    });
                    debug_assert!(sent.is_ok(), "the feedback slot was reserved");
                }
                input.consumed
            }
        }
    }

    /// Moves one mapped control. `None` when the engine cannot apply it.
    fn apply_midi_action(&mut self, action: &MidiControlAction) -> Option<MidiControlResult> {
        let value = action.value;
        match action.target {
            MidiControlTarget::TransportPlay
            | MidiControlTarget::TransportStop
            | MidiControlTarget::TransportRecord => None,
            MidiControlTarget::MasterVolume => {
                self.target_master_gain = sanitize_volume(value * 1.5);
                Some(MidiControlResult::Value(self.target_master_gain))
            }
            MidiControlTarget::TrackVolume { track_id } => {
                let slot = self.mixer.find_slot_mut(track_id)?;
                slot.volume = sanitize_volume(value * 1.5);
                Some(MidiControlResult::Value(slot.volume))
            }
            MidiControlTarget::TrackPan { track_id } => {
                let slot = self.mixer.find_slot_mut(track_id)?;
                slot.pan = sanitize_pan(value * 2.0 - 1.0);
                Some(MidiControlResult::Value(slot.pan))
            }
            MidiControlTarget::TrackMute { track_id } => {
                let slot = self.mixer.find_slot_mut(track_id)?;
                slot.muted = !slot.muted;
                let on = slot.muted;
                // External synths follow mute and solo too (as automation does).
                self.mixer.hardware_gate_dirty = true;
                Some(MidiControlResult::Switch(on))
            }
            MidiControlTarget::TrackSolo { track_id } => {
                let slot = self.mixer.find_slot_mut(track_id)?;
                slot.solo = !slot.solo;
                let on = slot.solo;
                // External synths follow mute and solo too (as automation does).
                self.mixer.hardware_gate_dirty = true;
                Some(MidiControlResult::Switch(on))
            }
            MidiControlTarget::TrackSend {
                track_id,
                return_id,
                ready,
            } => {
                if !ready {
                    return None;
                }
                let slot = self.mixer.find_slot_mut(track_id)?;
                let send = slot.sends.iter_mut().find(|send| send.0 == return_id)?;
                send.1 = value.clamp(0.0, 1.0);
                Some(MidiControlResult::Value(send.1))
            }
            MidiControlTarget::TrackMacro {
                track_id,
                mod_index,
            } => {
                let slot = self.mixer.find_slot_mut(track_id)?;
                let modulator = slot.modulators.get_mut(usize::from(mod_index))?.as_mut()?;
                let ModSource::Macro { value: macro_value } = &mut modulator.source else {
                    return None;
                };
                *macro_value = value;
                Some(MidiControlResult::Value(value))
            }
            MidiControlTarget::ClapParam {
                track_id,
                slot,
                param_id,
                bounds,
            } => {
                let bounds = bounds?;
                if track_id != daw_core::MASTER_BUS_ID {
                    self.mixer.find_slot_mut(track_id)?;
                }
                let role = if slot == 0 {
                    ClapPluginRole::Instrument
                } else {
                    ClapPluginRole::Effect(slot - 1)
                };
                self.mixer.clap_rack.queue_param_value(
                    track_id,
                    role,
                    param_id,
                    bounds.plain(value),
                );
                // Same as a hand edit: the plug-in left its lane; the lane wins again.
                self.mixer.forget_sent_params(track_id);
                let previous = self.midi_control.replace_baseline(action.index, value);
                Some(MidiControlResult::Param { previous })
            }
        }
    }

    /// Report pressure on the next callback with room, even if the performer
    /// has stopped playing. Never wait or allocate in the audio callback.
    pub(super) fn flush_midi_control_rejections(&mut self) {
        if self.midi_control_rejected != 0
            && self
                .midi_control_tx
                .push(MidiControlFeedback::Rejected {
                    document_generation: self.midi_control.document_generation(),
                    count: self.midi_control_rejected,
                })
                .is_ok()
        {
            self.midi_control_rejected = 0;
        }
    }
}
