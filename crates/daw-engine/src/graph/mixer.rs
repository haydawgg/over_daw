//! Track mixer setup and bookkeeping: slot lifecycle, solo, routing, stem taps,
//! MIDI-out queues, peaks and voice counts.

use super::*;

impl TrackMixer {
    pub(super) fn new(
        sample_rate: u32,
        midi_out_tx: Producer<MidiOutPacket>,
        growable: bool,
        telemetry: Arc<SharedTelemetry>,
    ) -> Self {
        let channels = (0..MAX_TRACKS)
            .map(|_| TrackChannel::new(sample_rate, growable))
            .collect();
        Self {
            channels,
            returns: (0..MAX_RETURNS)
                .map(|_| ReturnInput {
                    track_id: 0,
                    left: vec![0.0; MAX_BLOCK_FRAMES],
                    right: vec![0.0; MAX_BLOCK_FRAMES],
                })
                .collect(),
            groups: (0..daw_core::MAX_GROUPS)
                .map(|_| ReturnInput {
                    track_id: 0,
                    left: vec![0.0; MAX_BLOCK_FRAMES],
                    right: vec![0.0; MAX_BLOCK_FRAMES],
                })
                .collect(),
            sc_scratch_l: vec![0.0; MAX_BLOCK_FRAMES],
            send_scratch_l: vec![0.0; MAX_BLOCK_FRAMES],
            send_scratch_r: vec![0.0; MAX_BLOCK_FRAMES],
            sc_scratch_r: vec![0.0; MAX_BLOCK_FRAMES],
            master_sc_frames: 0,
            offline_sidechains: false,
            last_render_frames: 0,
            plan: plan_cache::PlanCache::new(),
            // Sized for the longest path plus the whole master insert rack;
            // allocated with the engine, never on the audio callback.
            master_sc_delays: std::array::from_fn(|_| {
                CompensationDelay::new(MAX_PATH_LATENCY + MAX_CHAIN_LATENCY)
            }),
            master_sc_sources: [0; daw_core::MAX_TRACK_EFFECTS],
            clap_rack: ClapPluginRack::new(MAX_BLOCK_FRAMES),
            audio_clips: AudioClips::Prepared(Box::default()),
            scratch_l: vec![0.0; MAX_BLOCK_FRAMES],
            scratch_r: vec![0.0; MAX_BLOCK_FRAMES],
            direct_l: std::array::from_fn(|_| vec![0.0; MAX_BLOCK_FRAMES]),
            direct_r: std::array::from_fn(|_| vec![0.0; MAX_BLOCK_FRAMES]),
            stem_taps: [0; MAX_TRACKS],
            stem_tap_count: 0,
            tap_l: vec![0.0; MAX_BLOCK_FRAMES],
            tap_r: vec![0.0; MAX_BLOCK_FRAMES],
            gain_smooth_coeff: compute_gain_smooth_coeff(sample_rate),
            signature: SignatureMap::new(Default::default(), &[]),
            // Four latency stages (instrument + group + return + master)
            // can each contribute up to MAX_CHAIN_LATENCY.
            reference: ReferenceMonitor::new(),
            metronome: Metronome::new(sample_rate, MAX_BLOCK_FRAMES, MAX_CHAIN_LATENCY * 4),
            param_sent: vec![
                (u64::MAX, 0, 0, f64::NAN);
                (MAX_TRACKS + 1) * daw_core::MAX_PARAM_LANES
            ],
            monitor: None,
            pending_fx: vec![(0, FxOut::new()); MAX_TRACKS].into_boxed_slice(),
            pending_fx_count: 0,
            pending_mods: vec![
                (
                    0,
                    0.0,
                    [ModTarget {
                        plugin_uid: 0,
                        slot: 0,
                        param_id: 0,
                        depth: 0.0,
                    }; MAX_MOD_TARGETS],
                    0,
                );
                MAX_TRACKS * MAX_MODULATORS
            ]
            .into_boxed_slice(),
            pending_mods_count: 0,
            hardware_gate_dirty: false,
            midi_out_tx,
            control_frames_left: 0,
            telemetry,
            field_bands: super::bands::BandMeters::new(sample_rate),
            scope_scratch: [0.0; SCOPE_SAMPLES],
            scope_offset: 0,
        }
    }

    /// Starts a new outer chunk's scope accumulation (zeroes the buffer).
    pub(super) fn begin_scope_chunk(&mut self) {
        self.scope_scratch.fill(0.0);
        self.scope_offset = 0;
    }

    /// Publishes the accumulated scope once per outer chunk (silence when
    /// no selected track rendered during the chunk).
    pub(super) fn publish_scope_chunk(&mut self) {
        self.telemetry.publish_scope(&self.scope_scratch[..]);
        self.scope_offset = 0;
    }

    /// Records a triggered pitch for the UI's selected-track flash (lock-free).
    pub(super) fn record_triggered_pitch(&self, track_id: u64, pitch: u8) {
        if track_id != 0 && track_id == self.telemetry.get_selected_track_id() {
            self.telemetry.record_triggered_pitch(pitch);
        }
    }

    /// Starts a new outer chunk's master-sidechain accumulation: zeroes the
    /// per-channel `master_sc_*` buffers for this chunk's span and resets
    /// the sub-slice offset. `render_chunk` appends each sub-slice's
    /// `sc_tap_*` at the running offset; the master effect loop reads the
    /// accumulated buffers once the whole chunk has rendered.
    pub(super) fn begin_master_sidechain_chunk(&mut self, frames: usize) {
        let frames = frames.min(MAX_BLOCK_FRAMES);
        for slot in &mut self.channels {
            slot.master_sc_l[..frames].fill(0.0);
            slot.master_sc_r[..frames].fill(0.0);
        }
        for pair in 0..MAX_OUTPUT_PAIRS {
            self.direct_l[pair][..frames].fill(0.0);
            self.direct_r[pair][..frames].fill(0.0);
        }
        self.master_sc_frames = 0;
    }

    /// Makes the next automation pass resend every parameter lane.
    pub(super) fn forget_all_sent_params(&mut self) {
        for sent in &mut self.param_sent {
            sent.0 = u64::MAX;
        }
    }

    /// Makes the next automation pass resend every parameter lane on `track_id`.
    pub(super) fn forget_sent_params(&mut self, track_id: u64) {
        for sent in &mut self.param_sent {
            if sent.0 == track_id {
                sent.0 = u64::MAX;
            }
        }
    }

    fn any_solo(&self) -> bool {
        self.channels
            .iter()
            .any(|c| c.in_use && c.solo && !c.is_return)
    }

    /// Compute the audible slots once per mix slice. Two passes so soloing one
    /// member of a group never un-mutes its siblings:
    /// 1. downward from explicitly soloed buses to all their descendants;
    /// 2. upward from that set through `output_bus` and active sends to the
    ///    ancestor buses/returns that must render it.
    ///
    /// Allocation-free bit set over channel slots, so this can run on the
    /// audio control path.
    pub(super) fn solo_mask(&self) -> SlotMask {
        const {
            assert!(MAX_TRACKS <= SlotMask::EMPTY.0.len() * u64::BITS as usize);
        }
        let slots = &self.channels[..self.channels.len().min(MAX_TRACKS)];
        let mut audible = SlotMask::EMPTY;
        for (index, channel) in slots.iter().enumerate() {
            if channel.in_use && channel.solo && !channel.is_return {
                audible.insert(index);
            }
        }
        if audible.is_empty() {
            return audible;
        }

        // Track ids are unique and nonzero for occupied slots. Index them
        // once so neither traversal has to scan the rack for each edge.
        let mut indexed = [(0, 0); MAX_TRACKS];
        let mut occupied = 0;
        for (idx, channel) in slots.iter().enumerate() {
            if channel.in_use {
                indexed[occupied] = (channel.track_id, idx);
                occupied += 1;
            }
        }
        let indexed = &mut indexed[..occupied];
        indexed.sort_unstable_by_key(|&(id, _)| id);
        let slot_of = |track_id: u64| {
            if track_id == 0 {
                return None;
            }
            indexed
                .binary_search_by_key(&track_id, |&(id, _)| id)
                .ok()
                .map(|pos| indexed[pos].1)
        };

        // Descend from explicitly soloed buses. Don't descend again after
        // opening an output target, or soloing a member opens its siblings.
        let mut children = [SlotMask::EMPTY; MAX_TRACKS];
        for (idx, channel) in slots.iter().enumerate() {
            if channel.in_use
                && let Some(parent) = slot_of(channel.output_bus)
            {
                children[parent].insert(idx);
            }
        }
        let mut pending = audible;
        while let Some(idx) = pending.take_first() {
            let found = children[idx].and_not(audible);
            audible = audible.union(found);
            pending = pending.union(found);
        }

        // Walk upstream by following edges out of already audible slots.
        // Mark a slot before enqueuing it so cycles cannot grow this worklist.
        pending = audible;
        while let Some(idx) = pending.take_first() {
            let channel = &slots[idx];
            let sends = channel.sends.iter().zip(&channel.auto_sends).filter_map(
                |(&(id, level, _), automated)| (level > 0.0 || automated.is_some()).then_some(id),
            );
            for id in std::iter::once(channel.output_bus).chain(sends) {
                if let Some(target) = slot_of(id)
                    && !audible.contains(target)
                {
                    audible.insert(target);
                    pending.insert(target);
                }
            }
        }
        audible
    }

    pub(super) fn set_routing(
        &mut self,
        track_id: u64,
        kind: daw_core::TrackKind,
        output_bus: Option<u64>,
        hardware_output: Option<u8>,
        sends: [(u64, f32, bool); MAX_RETURNS],
    ) {
        if let Some(slot) = self.find_slot_mut(track_id) {
            let is_return = kind == daw_core::TrackKind::Return;
            let is_group = kind == daw_core::TrackKind::Group;
            slot.is_vca = kind == daw_core::TrackKind::Vca;
            if slot.is_return != is_return || slot.is_group != is_group {
                slot.synth.hard_reset();
            }
            slot.is_return = is_return;
            slot.is_group = is_group;
            slot.hardware_output =
                hardware_output.filter(|&pair| usize::from(pair) < MAX_OUTPUT_PAIRS);
            slot.output_bus = if slot.hardware_output.is_some() {
                0
            } else {
                output_bus.unwrap_or(0)
            };
            for (index, (current, (id, level, pre_fader))) in
                slot.sends.iter_mut().zip(sends).enumerate()
            {
                let level = if level.is_finite() {
                    level.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                if current.0 != id {
                    // A different bus in this slot starts from silence rather than gliding.
                    slot.send_current[index] = 0.0;
                    // Its delay line still holds the previous return's
                    // re-timing history; replaying it into the new return
                    // would smear stale samples across the switch.
                    slot.send_delays[index].reset();
                }
                *current = (id, level, pre_fader);
            }
        }
    }

    /// Offline stem renders: replace the master mix with the sum of the
    /// selected nodes' outputs (empty = normal master render).
    pub(super) fn set_stem_taps(&mut self, ids: &[u64]) {
        self.stem_tap_count = 0;
        for &id in ids {
            if id == 0
                || self.stem_tap_count >= MAX_TRACKS
                || self.stem_taps[..self.stem_tap_count].contains(&id)
            {
                continue;
            }
            self.stem_taps[self.stem_tap_count] = id;
            self.stem_tap_count += 1;
        }
        // Master inserts (and therefore their sidechain taps) are skipped
        // during stem renders; do not replay stale taps when they resume.
        for line in &mut self.master_sc_delays {
            line.reset();
        }
        self.master_sc_sources = [0; daw_core::MAX_TRACK_EFFECTS];
        if self.stem_tap_count > 0 {
            // Offline stem renders need the bus/direct alignment line; grow it
            // here (off the render path) rather than inside the first callback.
            for slot in &mut self.channels {
                if slot.in_use && slot.inline_growth {
                    slot.return_alignment = CompensationDelay::new(DELAY_LINE_MAX[2]);
                }
            }
        }
    }

    pub(super) fn stem_taps_active(&self) -> bool {
        self.stem_tap_count > 0
    }

    /// Replaces `left`/`right` with the captured taps for this block.
    pub(super) fn write_stem_taps(&mut self, left: &mut [f32], right: &mut [f32], frames: usize) {
        left[..frames].copy_from_slice(&self.tap_l[..frames]);
        right[..frames].copy_from_slice(&self.tap_r[..frames]);
    }

    pub(super) fn reset_compensation(&mut self) {
        for channel in &mut self.channels {
            channel.reset_delays();
        }
        for line in &mut self.master_sc_delays {
            line.reset();
        }
        self.master_sc_sources = [0; daw_core::MAX_TRACK_EFFECTS];
        self.metronome.clear_delay();
        self.reference.delay.reset();
    }

    /// Queue only to the configured hardware route, tracking the live
    /// and sequenced sources independently.
    pub(super) fn queue_source_midi_out(
        &mut self,
        track_id: u64,
        channel: Option<u8>,
        kind: u8,
        data1: u8,
        data2: u8,
        source: NoteSource,
    ) {
        self.queue_tracked_midi_out(track_id, channel, [kind, data1, data2], source, None);
    }

    /// Reconcile only after audibility/routing changes, not for every
    /// MIDI note. The member fader (including zero) isn't a mute button.
    pub(super) fn refresh_hardware_gates(&mut self) {
        if !std::mem::take(&mut self.hardware_gate_dirty)
            || !self
                .channels
                .iter()
                .any(|s| s.in_use && s.midi_out_port.is_some())
        {
            return;
        }
        let solo = self.solo_mask();
        for index in 0..self.channels.len() {
            let slot = &self.channels[index];
            if !slot.in_use || slot.midi_out_port.is_none() {
                continue;
            }
            let vca_muted = slot.vca != 0
                && self
                    .channels
                    .iter()
                    .any(|v| v.in_use && v.is_vca && v.track_id == slot.vca && v.muted);
            let suppressed = slot.muted
                || vca_muted
                || (!slot.is_return && !solo.is_empty() && !solo.contains(index));
            if suppressed && !slot.hardware_sequence_suppressed {
                self.release_hardware_source(index, NoteSource::Sequencer);
            }
            self.channels[index].hardware_sequence_suppressed = suppressed;
        }
    }

    pub(super) fn queue_tracked_midi_out(
        &mut self,
        track_id: u64,
        channel: Option<u8>,
        [kind, data1, data2]: [u8; 3],
        source: NoteSource,
        direct_on_id: Option<u64>,
    ) {
        self.refresh_hardware_gates();
        let Some(slot) = self
            .channels
            .iter_mut()
            .find(|slot| slot.in_use && slot.track_id == track_id && !slot.frozen)
        else {
            return;
        };
        let Some(port_index) = slot.midi_out_port else {
            return;
        };
        let channel = channel.unwrap_or(slot.midi_out_channel).min(15);
        let bytes = [kind | channel, data1.min(127), data2.min(127)];
        if match source {
            NoteSource::Live => slot.hardware_live.unmatched_release(bytes),
            NoteSource::Sequencer => {
                slot.hardware_sequence_suppressed
                    || (kind == 0x80 && slot.hardware_sequenced.sent.unmatched_release(bytes))
            }
        } {
            return;
        }
        let packet = MidiOutPacket {
            port_index,
            bytes,
            // Program change and channel pressure are 2-byte messages.
            len: if matches!(kind, 0xC0 | 0xD0) { 2 } else { 3 },
        };
        if self.midi_out_tx.push(packet).is_err() {
            return;
        }
        match source {
            NoteSource::Live => slot.hardware_live.record(bytes),
            NoteSource::Sequencer => {
                slot.hardware_sequenced.record(bytes);
                if let Some(id) = direct_on_id {
                    slot.hardware_sequenced.direct[usize::from(channel)] |= 1_u128 << bytes[1];
                    slot.hardware_note_ids[usize::from(channel)][usize::from(bytes[1])] = id;
                }
            }
        }
    }

    /// Transport stop: silence every hardware output outright (damper off,
    /// All Notes Off, bend centred on all 16 channels), like a stop button
    /// on hardware. Loop wraps and seeks use the narrower release below.
    pub(super) fn reset_hardware_outputs(&mut self) {
        let mut reset_ports = 0_u8;
        for index in 0..self.channels.len() {
            let slot = &mut self.channels[index];
            slot.hardware_live = HardwareMidiState::default();
            slot.hardware_sequenced = HardwareSequenced::default();
            if !slot.in_use || slot.frozen {
                continue;
            }
            let Some(port_index) = slot.midi_out_port else {
                continue;
            };
            // Multiple tracks can address one device. Keep the panic
            // bounded by the number of physical ports, not track count.
            if reset_ports & (1 << port_index) != 0 {
                continue;
            }
            reset_ports |= 1 << port_index;
            for channel in 0..16_u8 {
                for bytes in [
                    [0xB0 | channel, 64, 0],
                    [0xB0 | channel, 123, 0],
                    [0xE0 | channel, 0x00, 0x40],
                ] {
                    let _ = self.midi_out_tx.push(MidiOutPacket {
                        port_index,
                        bytes,
                        len: 3,
                    });
                }
            }
        }
    }

    /// Releases what the sequencer left on hardware outputs: its notes, a
    /// sustain it pressed and a bend it left off centre. Live keys and a
    /// live pedal on the same synth keep sounding.
    pub(super) fn release_hardware_sequenced(&mut self) {
        for index in 0..self.channels.len() {
            self.release_hardware_source(index, NoteSource::Sequencer);
        }
    }

    /// Before rerouting, freezing or removing a track, silence both
    /// sources on their old output. Leave other tracks and ports alone.
    pub(super) fn release_hardware_slot(&mut self, index: usize) {
        self.release_hardware_source(index, NoteSource::Sequencer);
        self.release_hardware_source(index, NoteSource::Live);
    }

    fn release_hardware_source(&mut self, index: usize, source: NoteSource) {
        let slot = &mut self.channels[index];
        if !slot.in_use || slot.frozen {
            return;
        }
        let Some(port_index) = slot.midi_out_port else {
            return;
        };
        let state = match source {
            NoteSource::Live => std::mem::take(&mut slot.hardware_live),
            NoteSource::Sequencer => std::mem::take(&mut slot.hardware_sequenced).sent,
        };
        // Another track (or the player's keyboard) may own the same
        // hardware key/pedal. Releasing this source must not cut it.
        let mut others = HardwareMidiState::default();
        for peer in self
            .channels
            .iter()
            .filter(|s| s.in_use && s.midi_out_port == Some(port_index))
        {
            for remain in [&peer.hardware_live, &peer.hardware_sequenced.sent] {
                others.damper |= remain.damper;
                others.bent |= remain.bent;
                for (acc, bits) in others.notes.iter_mut().zip(&remain.notes) {
                    *acc |= *bits;
                }
            }
        }
        for channel in 0..16_u8 {
            let status = |kind: u8| kind | channel;
            let bit = 1_u16 << channel;
            let mut packets = [None; 2];
            if (state.damper & !others.damper) & bit != 0 {
                packets[0] = Some([status(0xB0), 64, 0]);
            }
            if (state.bent & !others.bent) & bit != 0 {
                packets[1] = Some([status(0xE0), 0x00, 0x40]);
            }
            let mut notes = state.notes[usize::from(channel)] & !others.notes[usize::from(channel)];
            while notes != 0 {
                let pitch = notes.trailing_zeros() as u8;
                notes &= notes - 1;
                let _ = self.midi_out_tx.push(MidiOutPacket {
                    port_index,
                    bytes: [status(0x80), pitch, 0],
                    len: 3,
                });
            }
            for bytes in packets.into_iter().flatten() {
                let _ = self.midi_out_tx.push(MidiOutPacket {
                    port_index,
                    bytes,
                    len: 3,
                });
            }
        }
    }

    /// A sequence edit may remove the only future NoteOff for an already
    /// sounding key. Reconcile only direct sequencer voices: NoteFX handles
    /// its own transformed note IDs, and live keys are not in this mask.
    /// A key that another track or a held live key also sounds on the same
    /// port and channel is left to that owner to release.
    pub(super) fn release_edited_hardware_notes(
        &mut self,
        mut keep: impl FnMut(u64, u64, u8) -> bool,
    ) {
        for slot_index in 0..self.channels.len() {
            let slot = &self.channels[slot_index];
            let Some(port_index) = slot.midi_out_port else {
                continue;
            };
            if !slot.in_use || slot.frozen {
                continue;
            }
            for channel in 0..16_u8 {
                let index = usize::from(channel);
                let mut keys = self.channels[slot_index].hardware_sequenced.direct[index];
                while keys != 0 {
                    let pitch = keys.trailing_zeros() as u8;
                    keys &= keys - 1;
                    let slot = &self.channels[slot_index];
                    let id = slot.hardware_note_ids[index][usize::from(pitch)];
                    if keep(slot.track_id, id, pitch) {
                        continue;
                    }
                    let key = 1_u128 << pitch;
                    let shared = self.channels.iter().enumerate().any(|(other, peer)| {
                        peer.in_use
                            && peer.midi_out_port == Some(port_index)
                            && (peer.hardware_live.notes[index] & key != 0
                                || (other != slot_index
                                    && peer.hardware_sequenced.sent.notes[index] & key != 0))
                    });
                    let bytes = [0x80 | channel, pitch, 0];
                    if shared
                        || self
                            .midi_out_tx
                            .push(MidiOutPacket {
                                port_index,
                                bytes,
                                len: 3,
                            })
                            .is_ok()
                    {
                        self.channels[slot_index].hardware_sequenced.record(bytes);
                    }
                }
            }
        }
    }

    /// Emits the hardware equivalent of one post-NoteFX note.
    pub(super) fn queue_fx_note_midi_out(&mut self, track_id: u64, note: &FxNote) {
        if note.on {
            self.queue_source_midi_out(
                track_id,
                note.channel,
                0x90,
                note.pitch,
                note.velocity.max(1),
                note.source,
            );
        } else {
            self.queue_source_midi_out(track_id, note.channel, 0x80, note.pitch, 0, note.source);
        }
    }

    pub(super) fn find_slot_mut(&mut self, track_id: u64) -> Option<&mut TrackChannel> {
        self.channels
            .iter_mut()
            .find(|c| c.in_use && c.track_id == track_id)
    }

    pub(super) fn upsert_track(&mut self, params: TrackParams) {
        self.upsert_track_with_mode(params, false);
    }

    pub(super) fn upsert_track_immediate(&mut self, params: TrackParams) {
        self.upsert_track_with_mode(params, true);
    }

    fn upsert_track_with_mode(&mut self, params: TrackParams, immediate: bool) {
        if params.track_id == 0 {
            return;
        }
        if let Some(index) = self
            .channels
            .iter()
            .position(|s| s.in_use && s.track_id == params.track_id)
        {
            if params.frozen && !self.channels[index].frozen {
                self.release_hardware_slot(index);
            }
            let slot = &mut self.channels[index];
            if slot.frozen != params.frozen {
                slot.synth.hard_reset();
                slot.filter.reset();
                slot.reset_delays();
                slot.frozen = params.frozen;
            }
            if immediate {
                slot.synth.apply_patch_immediate(params.patch);
                slot.filter.set_params_immediate(params.filter);
            } else {
                slot.synth.apply_patch(params.patch);
                slot.filter.set_params(params.filter);
            }
            slot.volume = sanitize_volume(params.volume);
            slot.pan = sanitize_pan(params.pan);
            slot.muted = params.muted;
            slot.solo = params.solo;
            return;
        }

        let any_solo = self.any_solo() || params.solo;
        if let Some(empty) = self.channels.iter_mut().find(|c| !c.in_use) {
            empty.activate(params, any_solo, immediate);
        }
    }

    /// Links `track_id` to the VCA `vca` (`None` = no VCA).
    pub(super) fn set_vca(&mut self, track_id: u64, vca: Option<u64>) {
        if let Some(slot) = self.find_slot_mut(track_id) {
            slot.vca = vca.filter(|&id| id != track_id).unwrap_or(0);
        }
    }

    pub(super) fn snap_all_gains(&mut self) {
        let solo_mask = self.solo_mask();
        let any_solo = !solo_mask.is_empty();
        for index in 0..self.channels.len() {
            if self.channels[index].in_use {
                let audible = solo_mask.contains(index);
                let (gl, gr) = self.channels[index].target_gains(any_solo, audible);
                let gate = self.channels[index].target_gate(any_solo, audible);
                let slot = &mut self.channels[index];
                slot.current_gain_l = gl;
                slot.current_gain_r = gr;
                slot.current_gate = gate;
                // Offline renders start from snapped send levels, not a
                // slow ramp from whatever the live engine last smoothed to.
                for i in 0..MAX_RETURNS {
                    slot.send_current[i] = slot.auto_sends[i].unwrap_or(slot.sends[i].1);
                }
            }
        }
    }

    pub(super) fn remove_track(&mut self, track_id: u64) {
        // Release note-FX-held pitches first: the synth reset below covers
        // synth voices, but CLAP-held notes need explicit offs queued.
        let mut fx_out = FxOut::new();
        if let Some(index) = self
            .channels
            .iter()
            .position(|s| s.in_use && s.track_id == track_id)
        {
            self.release_hardware_slot(index);
            let slot = &mut self.channels[index];
            slot.synth.hard_reset();
            slot.filter.reset();
            if slot.note_fx.has_enabled() {
                slot.note_fx.release_all(&mut fx_out);
            }
            // Clear slot-reuse state so the next track upserted here starts
            // clean (activate also resets, belt and braces).
            slot.modulators = [None; MAX_MODULATORS];
            slot.mod_runtime = [ModRuntime::default(); MAX_MODULATORS];
            slot.note_fx = TrackNoteFxChain::new(slot.sample_rate);
            slot.last_chunk_peak = 0.0;
            slot.util_trim_target = 1.0;
            slot.util_trim_current = 1.0;
            slot.util_phase_target = 1.0;
            slot.util_phase_current = 1.0;
            slot.util_width_target = 1.0;
            slot.util_width_current = 1.0;
            slot.in_use = false;
            slot.track_id = 0;
            slot.is_vca = false;
            slot.vca = 0;
            slot.vca_gain = 1.0;
            slot.vca_muted = false;
            slot.block_peak_l = 0.0;
            slot.block_peak_r = 0.0;
        }
        if fx_out.len > 0 && self.clap_rack.has_active_instrument(track_id) {
            for note in fx_out.iter().filter(|note| !note.on) {
                self.clap_rack
                    .queue_note_off(track_id, 0, note.pitch, note.channel, note.note_id);
            }
        }
    }

    pub(super) fn all_notes_off(&mut self) {
        // This is an explicit global panic, not a per-track mute. MIDI
        // All Notes Off alone may leave notes sounding under a held damper.
        self.reset_hardware_outputs();
        for index in 0..self.channels.len() {
            if !self.channels[index].in_use {
                continue;
            }
            let track_id = self.channels[index].track_id;
            self.channels[index].synth.all_notes_off();
            // Held/arpeggiated pitches must not re-sound after the panic.
            let mut out = FxOut::new();
            self.channels[index].note_fx.release_all(&mut out);
            for note in out.iter() {
                self.channels[index]
                    .synth
                    .note_off(note.pitch, note.source, note.note_id);
            }
            if self.clap_rack.has_active_instrument(track_id) {
                for note in out.iter().filter(|note| !note.on) {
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
        self.clap_rack.queue_all_notes_off();
    }

    pub(super) fn reset_block_peaks(&mut self) {
        for slot in &mut self.channels {
            slot.block_peak_l = 0.0;
            slot.block_peak_r = 0.0;
        }
    }

    pub(super) fn collect_track_peaks(&self, out: &mut [TrackPeakSnapshot; MAX_TRACKS]) {
        // Keep a 1-to-1 mapping with `self.channels` indices so removing an earlier
        // track never shifts later tracks into different `SharedTelemetry` atomic slots.
        for (idx, slot) in self.channels.iter().enumerate().take(MAX_TRACKS) {
            out[idx] = if slot.in_use {
                TrackPeakSnapshot {
                    track_id: slot.track_id,
                    peak_left: slot.block_peak_l,
                    peak_right: slot.block_peak_r,
                }
            } else {
                TrackPeakSnapshot::default()
            };
        }
    }

    pub(super) fn active_voice_count(&self) -> u16 {
        self.channels
            .iter()
            .filter(|c| c.in_use)
            .map(|c| u16::from(c.synth.active_voice_count()))
            .sum()
    }
}
