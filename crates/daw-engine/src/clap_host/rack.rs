//! The audio-thread plug-in rack: slot lookup, latency, event routing and processing.

use super::*;

impl ClapPluginRack {
    /// Pre-allocates `MAX_TRACKS` empty CLAP slots and scratch buffers on non-RT setup.
    #[must_use]
    pub fn new(max_frames: usize) -> Self {
        let frames = max_frames.max(1);
        let slots = (0..MAX_TRACKS).map(|_| ClapTrackSlot::default()).collect();
        Self {
            slots,
            master_slot: ClapTrackSlot {
                track_id: daw_core::MASTER_BUS_ID,
                instrument: None,
                effects: Default::default(),
                sidechain_sources: [0; MAX_TRACK_EFFECTS],
            },
            scratch_l: vec![0.0_f32; frames],
            scratch_r: vec![0.0_f32; frames],
        }
    }

    fn find_slot_mut(&mut self, track_id: u64) -> Option<&mut ClapTrackSlot> {
        if track_id == daw_core::MASTER_BUS_ID {
            return Some(&mut self.master_slot);
        }
        if track_id == 0 {
            return None;
        }
        self.slots.iter_mut().find(|s| s.track_id == track_id)
    }

    fn find_slot(&self, track_id: u64) -> Option<&ClapTrackSlot> {
        if track_id == daw_core::MASTER_BUS_ID {
            return Some(&self.master_slot);
        }
        if track_id == 0 {
            return None;
        }
        self.slots.iter().find(|s| s.track_id == track_id)
    }

    /// Latency in front of insert effect `index` on `track_id`: the instrument plus every
    /// earlier insert.
    pub(crate) fn effect_input_latency(&self, track_id: u64, index: usize) -> usize {
        self.find_slot(track_id).map_or(0, |slot| {
            slot.instrument.as_ref().map_or(0, |node| node.latency())
                + slot
                    .effects
                    .iter()
                    .take(index)
                    .flatten()
                    .map(|node| node.latency())
                    .sum::<usize>()
        })
    }

    /// `(instrument, effect chain)` latency of `track_id`'s slot, trying slot `hint` first
    /// (see [`Self::resolve_slot`]).
    pub(crate) fn track_latencies_hinted(&self, track_id: u64, hint: usize) -> (usize, usize) {
        self.resolve_slot(track_id, hint)
            .map(|slot| self.slot_at(slot))
            .map_or((0, 0), |slot| {
                (
                    slot.instrument.as_ref().map_or(0, |node| node.latency()),
                    slot.effect_latency(),
                )
            })
    }

    pub(crate) fn processed_local_tail(
        &mut self,
        track_id: u64,
        role: ClapPluginRole,
    ) -> Option<u32> {
        self.find_slot_mut(track_id)?
            .node_mut(role)?
            .as_mut()?
            .processed_local_tail()
    }

    /// Whether the node currently mounted at `(track_id, role)` runs out-of-process.
    pub(crate) fn is_node_isolated(&self, track_id: u64, role: ClapPluginRole) -> bool {
        self.find_slot(track_id)
            .and_then(|slot| slot.node(role))
            .and_then(Option::as_ref)
            .is_some_and(|node| node.is_isolated())
    }

    /// Failed-start bitmask for `track_id` (see `ClapTrackSlot::failed_mask`).
    #[cfg(test)]
    pub(crate) fn failed_mask(&self, track_id: u64) -> u32 {
        self.failed_mask_hinted(track_id, usize::MAX)
    }

    /// [`Self::failed_mask`], trying slot `hint` first (see [`Self::resolve_slot`]).
    pub(crate) fn failed_mask_hinted(&self, track_id: u64, hint: usize) -> u32 {
        self.resolve_slot(track_id, hint)
            .map_or(0, |slot| self.slot_at(slot).failed_mask())
    }

    /// Failed-start bitmask of the master inserts (bit n = insert n).
    pub(crate) fn master_failed_mask(&self) -> u32 {
        self.master_slot.failed_mask() >> 1
    }

    /// First active (non-bypassed) plug-in reporting a processing
    /// failure, as `(track_id, plugin_id)` — used by offline export to
    /// fail the render instead of writing passthrough/silence audio
    /// produced by a dead plug-in. Master inserts report
    /// [`daw_core::MASTER_BUS_ID`].
    pub(crate) fn first_failed_plugin(&self) -> Option<(u64, String)> {
        for slot in &self.slots {
            if slot.track_id != 0
                && let Some((_, plugin_id)) = slot.first_failed_plugin()
            {
                return Some((slot.track_id, plugin_id.to_owned()));
            }
        }
        self.master_slot
            .first_failed_plugin()
            .map(|(_, plugin_id)| (daw_core::MASTER_BUS_ID, plugin_id.to_owned()))
    }

    /// Total latency of the master-bus insert chain, in samples.
    #[must_use]
    pub fn master_latency(&self) -> usize {
        self.master_slot.effect_latency()
    }

    fn ensure_slot_mut(&mut self, track_id: u64) -> Option<&mut ClapTrackSlot> {
        if track_id == daw_core::MASTER_BUS_ID {
            return Some(&mut self.master_slot);
        }
        if track_id == 0 {
            return None;
        }
        if let Some(pos) = self.slots.iter().position(|s| s.track_id == track_id) {
            return Some(&mut self.slots[pos]);
        }
        if let Some(empty) = self.slots.iter_mut().find(|s| s.track_id == 0) {
            empty.track_id = track_id;
            return Some(empty);
        }
        None
    }

    /// Mounts `new_node` into `(track_id, role)` and returns any displaced node so the caller
    /// can push it onto a non-RT garbage queue instead of dropping it on the audio thread.
    pub fn swap_node(
        &mut self,
        track_id: u64,
        role: ClapPluginRole,
        new_node: Option<Box<ClapAudioNode>>,
    ) -> Result<Option<Box<ClapAudioNode>>, Box<ClapAudioNode>> {
        if new_node.is_none() {
            let Some(slot) = self.find_slot_mut(track_id) else {
                return Ok(None);
            };
            let prev = slot.node_mut(role).and_then(Option::take);
            // A detached effect must not keep its sidechain routing.
            if let ClapPluginRole::Effect(index) = role
                && let Some(source) = slot.sidechain_sources.get_mut(usize::from(index))
            {
                *source = 0;
            }
            if slot.is_empty() {
                slot.sidechain_sources = [0; MAX_TRACK_EFFECTS];
            }
            if slot.is_empty() && track_id != daw_core::MASTER_BUS_ID {
                slot.track_id = 0;
            }
            return Ok(prev);
        }

        let Some(slot) = self.ensure_slot_mut(track_id) else {
            return Err(new_node.expect("checked Some above"));
        };
        // A newly mounted effect starts with no sidechain source; the host
        // re-sends routing explicitly after mount.
        if let ClapPluginRole::Effect(index) = role
            && let Some(source) = slot.sidechain_sources.get_mut(usize::from(index))
        {
            *source = 0;
        }
        let Some(target) = slot.node_mut(role) else {
            return Err(new_node.expect("checked Some above"));
        };
        Ok(std::mem::replace(target, new_node))
    }

    /// Detaches and returns `(instrument, effects)` for `track_id` without dropping them.
    pub fn take_track(
        &mut self,
        track_id: u64,
    ) -> (
        Option<Box<ClapAudioNode>>,
        [Option<Box<ClapAudioNode>>; MAX_TRACK_EFFECTS],
    ) {
        let Some(slot) = self.find_slot_mut(track_id) else {
            return (None, Default::default());
        };
        let inst = slot.instrument.take();
        let fx = std::mem::take(&mut slot.effects);
        slot.sidechain_sources = [0; MAX_TRACK_EFFECTS];
        slot.track_id = 0;
        (inst, fx)
    }

    /// Updates bypass state on `(track_id, role)` in place (zero allocation).
    pub fn set_bypassed(&mut self, track_id: u64, role: ClapPluginRole, bypassed: bool) {
        if let Some(slot) = self.find_slot_mut(track_id)
            && let Some(Some(node)) = slot.node_mut(role)
        {
            if bypassed && !node.is_bypassed() {
                node.reset();
            }
            node.set_bypassed(bypassed);
        }
    }

    /// Queues a real-time parameter value change on `(track_id, role)` (zero allocation).
    pub fn queue_param_value(
        &mut self,
        track_id: u64,
        role: ClapPluginRole,
        param_id: u32,
        value: f64,
    ) {
        if let Some(slot) = self.find_slot_mut(track_id)
            && let Some(Some(node)) = slot.node_mut(role)
        {
            node.queue_param_value(param_id, value);
        }
    }

    /// Queues a non-destructive PARAM_MOD delta on `(track_id, role)`.
    pub fn queue_param_mod(
        &mut self,
        track_id: u64,
        role: ClapPluginRole,
        param_id: u32,
        amount: f64,
    ) -> bool {
        if let Some(slot) = self.find_slot_mut(track_id)
            && let Some(Some(node)) = slot.node_mut(role)
        {
            node.queue_param_mod(param_id, amount)
        } else {
            false
        }
    }

    /// `(min, max)` range of a parameter on `(track_id, role)`, if mounted.
    #[must_use]
    pub fn param_range(
        &self,
        track_id: u64,
        role: ClapPluginRole,
        param_id: u32,
    ) -> Option<(f64, f64)> {
        self.find_slot(track_id)
            .and_then(|slot| slot.node(role))
            .and_then(|node| node.as_ref())
            .and_then(|node| node.param_range(param_id))
    }

    /// Queues an automation value on `(track_id, role)` (zero allocation; see
    /// [`ClapAudioNode::queue_automation_value`]).
    pub fn queue_automation_value(
        &mut self,
        track_id: u64,
        role: ClapPluginRole,
        param_id: u32,
        value: f64,
    ) -> bool {
        if let Some(slot) = self.find_slot_mut(track_id)
            && let Some(Some(node)) = slot.node_mut(role)
        {
            node.queue_automation_value(param_id, value)
        } else {
            false
        }
    }

    /// Returns `true` when `track_id` currently has an active (non-bypassed) CLAP instrument.
    #[must_use]
    pub fn has_active_instrument(&self, track_id: u64) -> bool {
        self.find_slot(track_id)
            .and_then(|s| s.instrument.as_ref())
            .is_some_and(|n| !n.is_bypassed())
    }

    /// Returns `true` when `track_id` currently has a mounted (non-bypassed) CLAP effect.
    #[must_use]
    pub fn has_active_effect(&self, track_id: u64) -> bool {
        self.find_slot(track_id)
            .is_some_and(|s| s.effects.iter().flatten().any(|n| !n.is_bypassed()))
    }

    /// Returns `true` when `track_id` has either a CLAP instrument or effect mounted.
    #[must_use]
    pub fn has_any_plugin(&self, track_id: u64) -> bool {
        self.find_slot(track_id).is_some_and(|s| !s.is_empty())
    }

    /// Releases all held sequencer notes across mounted CLAP instruments.
    pub fn release_sequencer_notes(&mut self) {
        for slot in &mut self.slots {
            if slot.track_id != 0
                && let Some(inst) = &mut slot.instrument
            {
                inst.release_sequencer_notes();
            }
        }
    }

    /// Releases sequencer notes on mounted CLAP instruments that fail `keep(track_id, note_id, pitch)`.
    pub fn release_sequencer_notes_except(&mut self, keep: &mut impl FnMut(u64, u64, u8) -> bool) {
        for slot in &mut self.slots {
            let tid = slot.track_id;
            if tid != 0
                && let Some(inst) = &mut slot.instrument
            {
                inst.release_sequencer_notes_except(tid, keep);
            }
        }
    }

    /// Queues a live or sequenced NoteOn on `track_id`'s CLAP instrument (and effect if present).
    pub fn queue_note_on(
        &mut self,
        track_id: u64,
        sample_offset: u32,
        pitch: u8,
        velocity: u8,
        channel: Option<u8>,
        note_id: Option<u64>,
    ) {
        if let Some(slot) = self.find_slot_mut(track_id)
            && let Some(inst) = &mut slot.instrument
        {
            inst.queue_note_on(sample_offset, pitch, velocity, channel, note_id);
        }
    }

    /// Queues a live or sequenced NoteOff on `track_id`'s CLAP instrument.
    pub fn queue_note_off(
        &mut self,
        track_id: u64,
        sample_offset: u32,
        pitch: u8,
        channel: Option<u8>,
        note_id: Option<u64>,
    ) {
        if let Some(slot) = self.find_slot_mut(track_id)
            && let Some(inst) = &mut slot.instrument
        {
            inst.queue_note_off(sample_offset, pitch, channel, note_id);
        }
    }

    /// Queues a sequenced/live CC on `track_id`'s CLAP instrument.
    pub fn queue_control_change(&mut self, track_id: u64, channel: Option<u8>, cc: u8, value: u8) {
        self.queue_control_change_from(
            track_id,
            channel,
            cc,
            value,
            crate::synth::NoteSource::Live,
        );
    }

    pub(crate) fn queue_control_change_from(
        &mut self,
        track_id: u64,
        channel: Option<u8>,
        cc: u8,
        value: u8,
        source: crate::synth::NoteSource,
    ) {
        if let Some(slot) = self.find_slot_mut(track_id)
            && let Some(inst) = &mut slot.instrument
        {
            if source == crate::synth::NoteSource::Sequencer
                && cc == 64
                && value >= 64
                && !inst.is_bypassed()
            {
                inst.sequencer_channels |= 1 << channel.unwrap_or(inst.midi_channel).min(15);
            }
            inst.queue_control_change(0, cc, value, channel);
        }
    }

    /// Queues a sequenced/live pitch bend on `track_id`'s CLAP instrument.
    pub fn queue_pitch_bend(&mut self, track_id: u64, channel: Option<u8>, bend: i16) {
        self.queue_bend_with_range(track_id, channel, bend, 2, crate::synth::NoteSource::Live);
    }

    pub(crate) fn queue_bend_with_range(
        &mut self,
        track_id: u64,
        channel: Option<u8>,
        bend: i16,
        range: u8,
        source: crate::synth::NoteSource,
    ) {
        if let Some(slot) = self.find_slot_mut(track_id)
            && let Some(inst) = &mut slot.instrument
        {
            if source == crate::synth::NoteSource::Sequencer && bend != 0 && !inst.is_bypassed() {
                inst.sequencer_channels |= 1 << channel.unwrap_or(inst.midi_channel).min(15);
            }
            inst.queue_bend_with_range(0, bend, channel, range);
        }
    }

    /// Queues sequenced/live channel pressure on `track_id`'s CLAP instrument.
    pub fn queue_channel_pressure(&mut self, track_id: u64, channel: Option<u8>, value: u8) {
        if let Some(slot) = self.find_slot_mut(track_id)
            && let Some(inst) = &mut slot.instrument
        {
            inst.queue_channel_pressure(0, value, channel);
        }
    }

    /// Queues sequenced/live poly key pressure on `track_id`'s CLAP instrument.
    pub fn queue_poly_pressure(
        &mut self,
        track_id: u64,
        channel: Option<u8>,
        pitch: u8,
        value: u8,
    ) {
        if let Some(slot) = self.find_slot_mut(track_id)
            && let Some(inst) = &mut slot.instrument
        {
            inst.queue_poly_pressure(0, pitch, value, channel);
        }
    }

    pub fn queue_live_midi(&mut self, track_id: u64, bytes: [u8; 3]) {
        if let Some(inst) = self
            .find_slot_mut(track_id)
            .and_then(|s| s.instrument.as_mut())
            && inst.supports_midi_notes
            && !inst.is_bypassed()
            && (inst.has_room() || Self::is_release_message(bytes) && inst.has_release_room())
        {
            inst.input_events.push(&MidiEvent::new(0, 0, bytes));
            // Mirror for an isolated child (raw live MIDI, offset 0):
            // note on/off, CC and pitch bend are representable. Preserve
            // the message's channel instead of folding it onto the node's.
            let channel = Some(bytes[0] & 0x0F);
            match bytes[0] & 0xF0 {
                0x90 if bytes[2] > 0 => inst.mirror_isolation_event(
                    crate::plugin_isolation::EVENT_NOTE_ON,
                    0,
                    u32::from(bytes[1]),
                    u32::from(bytes[2]),
                    0.0,
                    None,
                    channel,
                ),
                0x80 | 0x90 => inst.mirror_isolation_event(
                    crate::plugin_isolation::EVENT_NOTE_OFF,
                    0,
                    u32::from(bytes[1]),
                    0,
                    0.0,
                    None,
                    channel,
                ),
                0xB0 => inst.mirror_isolation_event(
                    crate::plugin_isolation::EVENT_CC,
                    0,
                    u32::from(bytes[1]),
                    u32::from(bytes[2]),
                    0.0,
                    None,
                    channel,
                ),
                0xE0 => inst.mirror_isolation_event(
                    crate::plugin_isolation::EVENT_PITCH_BEND,
                    0,
                    (((i32::from(bytes[2]) << 7) | i32::from(bytes[1])) - 8192) as u32,
                    0,
                    0.0,
                    None,
                    channel,
                ),
                0xA0 => inst.mirror_isolation_event(
                    crate::plugin_isolation::EVENT_POLY_PRESSURE,
                    0,
                    u32::from(bytes[1]),
                    u32::from(bytes[2]),
                    0.0,
                    None,
                    channel,
                ),
                0xC0 => inst.mirror_isolation_event(
                    crate::plugin_isolation::EVENT_PROGRAM_CHANGE,
                    0,
                    u32::from(bytes[1] & 0x7f),
                    0,
                    0.0,
                    None,
                    channel,
                ),
                0xD0 => inst.mirror_isolation_event(
                    crate::plugin_isolation::EVENT_CHANNEL_PRESSURE,
                    0,
                    0,
                    u32::from(bytes[1]),
                    0.0,
                    None,
                    channel,
                ),
                _ => {}
            }
        }
    }

    /// Note-off, note-on velocity 0, sustain-up and all-notes-off may use the
    /// event buffer's release reserve.
    fn is_release_message(bytes: [u8; 3]) -> bool {
        match bytes[0] & 0xF0 {
            0x80 => true,
            0x90 => bytes[2] == 0,
            0xB0 => bytes[2] == 0 && matches!(bytes[1], 64 | 123),
            _ => false,
        }
    }

    /// Sets the MIDI channel `track_id`'s instrument receives events on.
    pub fn set_instrument_midi_channel(&mut self, track_id: u64, channel: u8) {
        if let Some(slot) = self.find_slot_mut(track_id)
            && let Some(inst) = &mut slot.instrument
        {
            inst.set_midi_channel(channel);
        }
    }

    /// Queues all-notes-off on every mounted CLAP instrument across all tracks.
    pub fn queue_all_notes_off(&mut self) {
        for slot in &mut self.slots {
            if slot.track_id != 0
                && let Some(inst) = &mut slot.instrument
            {
                inst.queue_all_notes_off();
            }
        }
    }

    /// Renders `track_id`'s CLAP instrument additively into `(out_l, out_r)` when active.
    /// Returns `true` if a non-bypassed CLAP instrument processed the block.
    pub fn process_instrument_add(
        &mut self,
        track_id: u64,
        out_l: &mut [f32],
        out_r: &mut [f32],
        frames: usize,
        transport: Option<&TransportEvent>,
    ) -> bool {
        let frames = frames
            .min(out_l.len())
            .min(out_r.len())
            .min(self.scratch_l.len())
            .min(self.scratch_r.len());
        if frames == 0 {
            return false;
        }
        let Some(idx) = self.slots.iter().position(|s| s.track_id == track_id) else {
            return false;
        };
        let Some(inst) = &mut self.slots[idx].instrument else {
            return false;
        };
        if inst.is_bypassed() && !inst.is_isolated() {
            inst.flush_bypassed();
            return false;
        }

        self.scratch_l[..frames].fill(0.0);
        self.scratch_r[..frames].fill(0.0);
        inst.process_block(
            &[],
            &[],
            &mut self.scratch_l[..frames],
            &mut self.scratch_r[..frames],
            frames,
            transport,
        );
        for i in 0..frames {
            out_l[i] += self.scratch_l[i];
            out_r[i] += self.scratch_r[i];
        }
        !inst.is_bypassed()
    }

    /// Processes `(io_l, io_r)` in-place through `track_id`'s mounted CLAP insert effect.
    pub fn process_effect_in_place(
        &mut self,
        track_id: u64,
        io_l: &mut [f32],
        io_r: &mut [f32],
        frames: usize,
        transport: Option<&TransportEvent>,
    ) {
        for index in 0..MAX_TRACK_EFFECTS {
            self.process_effect_at(track_id, index, io_l, io_r, frames, transport, None);
        }
    }

    /// Processes one insert effect in place, optionally feeding a sidechain
    /// signal into its second input port.
    #[allow(clippy::too_many_arguments)]
    pub fn process_effect_at(
        &mut self,
        track_id: u64,
        effect_index: usize,
        io_l: &mut [f32],
        io_r: &mut [f32],
        frames: usize,
        transport: Option<&TransportEvent>,
        sidechain: Option<(&[f32], &[f32])>,
    ) {
        let Some(slot) = self.resolve_slot(track_id, usize::MAX) else {
            return;
        };
        self.process_effect_in(slot, effect_index, io_l, io_r, frames, transport, sidechain);
    }

    /// Finds `track_id`'s slot once, so a caller walking a whole insert chain
    /// does not repeat the linear slot search per insert. `hint` is the
    /// index to try first (the mixer passes its own channel index, which
    /// usually matches because both racks fill the first free slot).
    pub(crate) fn resolve_slot(&self, track_id: u64, hint: usize) -> Option<RackSlotRef> {
        if track_id == daw_core::MASTER_BUS_ID {
            return Some(RackSlotRef::Master);
        }
        if track_id == 0 {
            return None;
        }
        if self.slots.get(hint).is_some_and(|s| s.track_id == track_id) {
            return Some(RackSlotRef::Track(hint));
        }
        self.slots
            .iter()
            .position(|s| s.track_id == track_id)
            .map(RackSlotRef::Track)
    }

    fn slot_at(&self, slot: RackSlotRef) -> &ClapTrackSlot {
        match slot {
            RackSlotRef::Master => &self.master_slot,
            RackSlotRef::Track(idx) => &self.slots[idx],
        }
    }

    /// Bitmask of the insert positions that hold an effect (bit n = insert n).
    pub(crate) fn effect_mask_in(&self, slot: RackSlotRef) -> u32 {
        self.slot_at(slot)
            .effects
            .iter()
            .enumerate()
            .fold(0, |mask, (idx, fx)| {
                if fx.is_some() {
                    mask | (1 << idx)
                } else {
                    mask
                }
            })
    }

    /// [`Self::sidechain_source`] for an already resolved slot.
    pub(crate) fn sidechain_source_in(&self, slot: RackSlotRef, effect_index: usize) -> u64 {
        self.slot_at(slot)
            .sidechain_sources
            .get(effect_index)
            .copied()
            .unwrap_or(0)
    }

    /// [`Self::process_effect_at`] for an already resolved slot.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn process_effect_in(
        &mut self,
        slot: RackSlotRef,
        effect_index: usize,
        io_l: &mut [f32],
        io_r: &mut [f32],
        frames: usize,
        transport: Option<&TransportEvent>,
        sidechain: Option<(&[f32], &[f32])>,
    ) {
        let frames = frames
            .min(io_l.len())
            .min(io_r.len())
            .min(self.scratch_l.len())
            .min(self.scratch_r.len());
        if frames == 0 {
            return;
        }
        let slot = match slot {
            RackSlotRef::Master => &mut self.master_slot,
            RackSlotRef::Track(idx) => &mut self.slots[idx],
        };
        let Some(Some(fx)) = slot.effects.get_mut(effect_index) else {
            return;
        };
        if fx.is_bypassed() && !fx.is_isolated() {
            fx.flush_bypassed();
            return;
        }
        let frames = frames.min(fx.max_frames);
        fx.process_block_sc(
            &io_l[..frames],
            &io_r[..frames],
            sidechain,
            &mut self.scratch_l[..frames],
            &mut self.scratch_r[..frames],
            frames,
            transport,
        );
        io_l[..frames].copy_from_slice(&self.scratch_l[..frames]);
        io_r[..frames].copy_from_slice(&self.scratch_r[..frames]);
    }

    /// Sets the sidechain source track for one effect slot (0 clears).
    pub fn set_sidechain_source(&mut self, track_id: u64, effect_index: usize, source: u64) {
        if let Some(slot) = self.find_slot_mut(track_id)
            && let Some(slot_source) = slot.sidechain_sources.get_mut(effect_index)
        {
            *slot_source = source;
        }
    }

    /// A track might need path alignment due to plug-in latency or a stale
    /// sidechain tap. Read live node latency: bypass and isolated failure can
    /// change it even though the node is still mounted.
    pub(crate) fn has_track_latency_or_sidechain(&self) -> bool {
        self.slots.iter().any(|slot| {
            slot.track_id != 0
                && (slot.sidechain_sources.iter().any(|&id| id != 0)
                    || slot
                        .instrument
                        .as_ref()
                        .is_some_and(|node| node.latency() > 0)
                    || slot.effects.iter().flatten().any(|node| node.latency() > 0))
        })
    }

    /// Whether any track-mounted insert has a sidechain source configured.
    #[must_use]
    pub fn has_track_sidechain_sources(&self) -> bool {
        self.slots
            .iter()
            .any(|slot| slot.track_id != 0 && slot.sidechain_sources.iter().any(|&id| id != 0))
    }

    /// Whether any mounted effect uses `track_id` as its sidechain source.
    #[must_use]
    pub fn is_sidechain_source(&self, track_id: u64) -> bool {
        track_id != 0
            && (self.is_master_sidechain_source(track_id)
                || self
                    .slots
                    .iter()
                    .any(|slot| slot.track_id != 0 && slot.sidechain_sources.contains(&track_id)))
    }

    /// Whether a master-bus effect uses `track_id` as its sidechain source.
    /// Master inserts run after the whole chunk, so their taps accumulate
    /// across the chunk's sub-slices (see `TrackMixer::render_chunk`).
    #[must_use]
    pub fn is_master_sidechain_source(&self, track_id: u64) -> bool {
        track_id != 0 && self.master_slot.sidechain_sources.contains(&track_id)
    }

    /// Sidechain source track configured for one effect slot (0 = none).
    #[must_use]
    pub fn sidechain_source(&self, track_id: u64, effect_index: usize) -> u64 {
        self.find_slot(track_id)
            .and_then(|slot| {
                slot.sidechain_sources
                    .get(effect_index)
                    .copied()
                    .filter(|source| *source != 0)
            })
            .unwrap_or(0)
    }
}
