//! The steps of [`NoteSink::render_chunk`] for the track mixer: chunk setup,
//! bus binding, routing order, and each slot's source → inserts → utility →
//! fader/sends → output pipeline, then the per-chunk taps and latches.
//!
//! Everything here runs on the audio callback: fixed stack arrays only, no
//! allocation, no locks.

use clack_host::events::event_types::TransportEvent;

use super::*;

/// Values fixed for one `render_chunk` call and shared by every slot.
pub(super) struct ChunkContext<'a> {
    pub(super) frames: usize,
    pub(super) audio_ctx: Option<AudioRenderContext<'a>>,
    pub(super) transport: Option<TransportEvent>,
    pub(super) solo_mask: SlotMask,
    pub(super) any_solo: bool,
    /// Per-sample gain smoothing coefficient.
    pub(super) coeff: f32,
    pub(super) paths: PathLatencies,
    /// Arrival of every path at the master bus.
    pub(super) max_latency: usize,
}

/// What one slot renders this chunk, decided before any audio is produced.
struct SlotPlan {
    track_id: u64,
    is_return: bool,
    frozen: bool,
    /// The return/group input buffer this bus reads, if it is one.
    return_index: Option<usize>,
    group_index: Option<usize>,
    target_gl: f32,
    target_gr: f32,
    target_gate: f32,
    /// The live input monitor feeds this track.
    hears_input: bool,
}

/// Where each send goes this block (index into `returns`, `usize::MAX` when
/// unused), its target level, and whether it taps pre-fader.
type SendTargets = [(usize, f32, bool); MAX_RETURNS];

impl TrackMixer {
    /// Clears stem taps, renders the metronome and reference, resets chunk
    /// peaks and ticks modulators/Note FX for every control block started.
    pub(super) fn begin_chunk(&mut self, frames: usize, audio_ctx: Option<AudioRenderContext<'_>>) {
        if let Some(feed) = &mut self.monitor {
            feed.begin_chunk();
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
    }

    /// Binds each in-use return/group bus to a zeroed input buffer for this block.
    pub(super) fn bind_bus_inputs(&mut self, frames: usize) {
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
    }

    /// Zeroes this pass's outputs and sidechain taps at its start so skipped
    /// or silent slots of this pass tap silence. Later-pass slots keep the
    /// previous chunk's rendered audio until their pass runs, so a pass-0
    /// instrument sidechaining from a group bus hears the group's last
    /// rendered block rather than fresh silence.
    pub(super) fn clear_pass_outputs(&mut self, pass: u8, frames: usize) {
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
    }

    /// Slot indices of `pass` in routing dependency order: sidechain sources
    /// before consumers, and a bus before the bus/master it feeds. Cycles are
    /// broken cleanly. Fixed stack arrays only. Slot count is bounded by
    /// `MAX_TRACKS`; a larger rack falls back to index order.
    pub(super) fn pass_render_order(&self, pass: u8) -> ([usize; MAX_TRACKS], usize) {
        let slot_count = self.channels.len().min(MAX_TRACKS);
        let mut order = [0_usize; MAX_TRACKS];
        let mut order_len = slot_count;
        if slot_count == self.channels.len() {
            let mut eligible = [false; MAX_TRACKS];
            let mut eligible_count = 0_usize;
            for (idx, slot) in self.channels.iter().enumerate() {
                let slot_pass = u8::from(slot.is_return || slot.is_group);
                if slot.in_use && slot_pass == pass {
                    eligible[idx] = true;
                    eligible_count += 1;
                }
            }
            let mut deps = [SlotMask::EMPTY; MAX_TRACKS];
            for idx in 0..slot_count {
                if !eligible[idx] {
                    continue;
                }
                let track_id = self.channels[idx].track_id;
                // A bus feeding another bus (or a send into a return)
                // must render after its source. A hardware-direct node
                // bypasses any bus edge.
                let output_bus = if self.channels[idx].hardware_output.is_some() {
                    0
                } else {
                    self.channels[idx].output_bus
                };
                for (target_idx, target) in self.channels.iter().enumerate() {
                    if !eligible[target_idx] {
                        continue;
                    }
                    let fed_by_this = output_bus == target.track_id
                        || self.channels[idx]
                            .sends
                            .iter()
                            .any(|send| send.0 == target.track_id);
                    if fed_by_this {
                        deps[target_idx].insert(idx);
                    }
                }
                let rack_slot = self.clap_rack.resolve_slot(track_id, idx);
                for fx in 0..daw_core::MAX_TRACK_EFFECTS {
                    let source =
                        rack_slot.map_or(0, |slot| self.clap_rack.sidechain_source_in(slot, fx));
                    if source != 0
                        && let Some(src) = self
                            .channels
                            .iter()
                            .position(|c| c.in_use && c.track_id == source)
                        && src != idx
                        && src < MAX_TRACKS
                        && eligible[src]
                    {
                        deps[idx].insert(src);
                    }
                }
            }
            let mut visited = SlotMask::EMPTY;
            order_len = 0;
            while order_len < eligible_count {
                let mut progressed = false;
                for idx in 0..slot_count {
                    if !eligible[idx] || visited.contains(idx) {
                        continue;
                    }
                    if deps[idx].and_not(visited).is_empty() {
                        order[order_len] = idx;
                        order_len += 1;
                        visited.insert(idx);
                        progressed = true;
                    }
                }
                if !progressed {
                    // Cycle: break it by taking the first remaining slot.
                    for (idx, &is_eligible) in eligible.iter().enumerate().take(slot_count) {
                        if is_eligible && !visited.contains(idx) {
                            order[order_len] = idx;
                            order_len += 1;
                            visited.insert(idx);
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
        (order, order_len)
    }

    /// Renders one slot of `pass` into its bus input or the master `left` /
    /// `right`. Returns whether the live input monitor was mixed in.
    pub(super) fn render_slot(
        &mut self,
        slot_index: usize,
        pass: u8,
        chunk: &ChunkContext<'_>,
        left: &mut [f32],
        right: &mut [f32],
    ) -> bool {
        let frames = chunk.frames;
        let Some(plan) = self.plan_slot(slot_index, pass, chunk) else {
            return false;
        };
        let track_id = plan.track_id;
        let monitored = self.render_slot_source(slot_index, &plan, chunk);
        if !plan.frozen {
            self.process_slot_inserts(slot_index, track_id, chunk);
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
                chunk.paths.out_time[slot_index] as usize,
                chunk.paths.out_delay[slot_index] as usize,
                chunk.paths.send_delay[slot_index],
            )
        } else {
            (0, 0, [0; MAX_RETURNS])
        };
        let send_targets = self.send_targets(slot_index, plan.is_return);
        let has_pre_sends = send_targets
            .iter()
            .any(|&(index, _, pre)| index != usize::MAX && pre);
        let hardware_output = self.channels[slot_index]
            .hardware_output
            .filter(|&pair| usize::from(pair) < MAX_OUTPUT_PAIRS);
        // A direct hardware route replaces any output-bus edge.
        let output_bus = if hardware_output.is_some() {
            0
        } else {
            self.channels[slot_index].output_bus
        };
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
        if !plan.frozen {
            // Frozen renders already carry utility baked in.
            self.apply_utility(slot_index, frames, chunk.coeff, sidechain_tapped);
        }
        self.apply_fader_and_sends(
            slot_index,
            &plan,
            chunk,
            &send_targets,
            &send_delay,
            has_pre_sends,
            sidechain_tapped,
        );
        let bus_bound = output_bus != 0 && (group_target.is_some() || return_target.is_some());
        let direct_bound = hardware_output.is_some();
        let tapped =
            self.stem_tap_count > 0 && self.stem_taps[..self.stem_tap_count].contains(&track_id);
        if (bus_bound || direct_bound) && tapped {
            // An exported bus-bound or hardware-direct node must land on the
            // master timeline: re-time a copy from `out_time` to `master`.
            let slot = &mut self.channels[slot_index];
            let align = chunk.max_latency.saturating_sub(out_time);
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
        // Output edge: delay to the target's arrival (bus, master, or a
        // hardware pair aligned with the post-master main output).
        if self.channels[slot_index].inline_growth {
            self.channels[slot_index]
                .track_compensation
                .grow_inline(out_delay, DELAY_LINE_MAX[1]);
        }
        self.channels[slot_index].track_compensation.process(
            out_delay,
            &mut self.scratch_l[..frames],
            &mut self.scratch_r[..frames],
        );
        self.meter_slot_output(slot_index, frames);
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
            return monitored;
        }
        if let Some(pair) = hardware_output {
            // Hardware-direct: append at this sub-slice's offset in the
            // outer chunk. Stem renders tap the re-timed copy above and
            // never write hardware-buffer audio into the stereo stem output.
            if !self.channels[slot_index].dry_muted && !self.stem_taps_active() {
                let offset = self.master_sc_frames;
                let end = offset.saturating_add(frames).min(MAX_BLOCK_FRAMES);
                if end > offset {
                    let count = end - offset;
                    let direct_l = &mut self.direct_l[usize::from(pair)][offset..end];
                    let direct_r = &mut self.direct_r[usize::from(pair)][offset..end];
                    for i in 0..count {
                        direct_l[i] += self.scratch_l[i];
                        direct_r[i] += self.scratch_r[i];
                    }
                }
            }
            return monitored;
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
        monitored
    }

    /// Decides whether and how a slot renders this chunk. `None` skips it:
    /// unused, another pass, an unbound bus, or a silent idle instrument
    /// (whose smoothing state and delay lines are reset instead).
    fn plan_slot(
        &mut self,
        slot_index: usize,
        pass: u8,
        chunk: &ChunkContext<'_>,
    ) -> Option<SlotPlan> {
        let (is_return, is_group) = {
            let slot = &self.channels[slot_index];
            if !slot.in_use {
                return None;
            }
            (slot.is_return, slot.is_group)
        };
        if u8::from(is_return || is_group) != pass {
            return None;
        }
        let audible = chunk.solo_mask.contains(slot_index);
        let (target_gl, target_gr) =
            self.channels[slot_index].target_gains(chunk.any_solo, audible);
        let target_gate = self.channels[slot_index].target_gate(chunk.any_solo, audible);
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
            return None;
        }
        if is_group && group_index.is_none() {
            return None;
        }

        let hears_input = pass == 0
            && !self.channels[slot_index].frozen
            && self.monitor.is_some()
            && self.channels[slot_index].monitor_map.is_some();
        if pass == 0
            && !hears_input
            && chunk.max_latency == 0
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
                return None;
            }
        }
        if pass == 0
            && !hears_input
            && chunk.max_latency == 0
            && !chunk.audio_ctx.is_some_and(|ctx| ctx.playing)
            && !self.stem_taps_active()
            && !self.clap_rack.has_any_plugin(track_id)
        {
            let send_targets = self.send_targets(slot_index, false);
            let frames = chunk.frames;
            let slot = &mut self.channels[slot_index];
            // Stopped, with no plug-ins, no input, no voices and a silent
            // filter, the track can only render zeros: settle its smoothers
            // where rendering would have taken them and skip the work.
            if slot.synth.active_voice_count() == 0 && slot.filter.is_silent() {
                // Advances the idle synth's sustain smoother; writes nothing.
                slot.synth
                    .render_add(&mut self.scratch_l, &mut self.scratch_r, frames);
                slot.filter.settle();
                slot.current_gain_l = target_gl;
                slot.current_gain_r = target_gr;
                slot.current_gate = target_gate;
                slot.util_trim_current = slot.util_trim_target;
                slot.util_phase_current = slot.util_phase_target;
                slot.util_width_current = slot.util_width_target;
                for (current, &(index, level, _)) in slot.send_current.iter_mut().zip(&send_targets)
                {
                    *current = if index == usize::MAX { 0.0 } else { level };
                }
                slot.reset_delays();
                return None;
            }
        }

        Some(SlotPlan {
            track_id,
            is_return,
            frozen: self.channels[slot_index].frozen,
            return_index,
            group_index,
            target_gl,
            target_gr,
            target_gate,
            hears_input,
        })
    }

    /// Fills `scratch_*` with the slot's input: a bus's summed input, or an
    /// instrument track's synth, audio clips, live monitor and CLAP
    /// instrument (after dry-path compensation). Returns whether the live
    /// monitor was mixed in.
    fn render_slot_source(
        &mut self,
        slot_index: usize,
        plan: &SlotPlan,
        chunk: &ChunkContext<'_>,
    ) -> bool {
        let frames = chunk.frames;
        let track_id = plan.track_id;
        let mut monitored = false;
        let (instrument_latency, _effect_latency) = if plan.frozen {
            (0, 0)
        } else {
            self.clap_rack.track_latencies_hinted(track_id, slot_index)
        };
        if let Some(index) = plan.return_index {
            self.scratch_l[..frames].copy_from_slice(&self.returns[index].left[..frames]);
            self.scratch_r[..frames].copy_from_slice(&self.returns[index].right[..frames]);
        } else if let Some(index) = plan.group_index {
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
            if let Some(ctx) = chunk.audio_ctx.filter(|ctx| ctx.playing) {
                render_track_audio_clips(
                    &self.audio_clips,
                    track_id,
                    &mut self.scratch_l,
                    &mut self.scratch_r,
                    frames,
                    ctx,
                );
            }
            if plan.hears_input
                && let Some(feed) = &mut self.monitor
                && let Some(map) = slot.monitor_map
            {
                feed.mix_route(map, &mut self.scratch_l, &mut self.scratch_r, frames);
                monitored = true;
            }
            if !slot.frozen {
                if slot.inline_growth {
                    slot.dry_compensation
                        .grow_inline(instrument_latency, DELAY_LINE_MAX[0]);
                }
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
                    chunk.transport.as_ref(),
                );
            }
        }
        monitored
    }

    /// The track filter, then each insert effect with an optional sidechain
    /// tap read from the source channel's rendered output this block,
    /// re-timed to this insert's input (`PathLatencies`).
    fn process_slot_inserts(&mut self, slot_index: usize, track_id: u64, chunk: &ChunkContext<'_>) {
        let frames = chunk.frames;
        self.channels[slot_index].filter.process_block(
            &mut self.scratch_l,
            &mut self.scratch_r,
            frames,
        );
        // Resolve the rack slot once for the whole chain; an empty chain
        // with no sidechain state left to clear does no per-insert work.
        let rack_slot = self.clap_rack.resolve_slot(track_id, slot_index);
        let mounted = rack_slot.map_or(0, |slot| self.clap_rack.effect_mask_in(slot));
        let mut applied_main_delay = 0_u32;
        for fx_index in 0..daw_core::MAX_TRACK_EFFECTS {
            let source_id =
                rack_slot.map_or(0, |slot| self.clap_rack.sidechain_source_in(slot, fx_index));
            // Main-path delay for early sidechains: apply only
            // the increment since the previous insert.
            let want_main = if slot_index < MAX_TRACKS {
                chunk.paths.sc_main_delay[slot_index][fx_index]
            } else {
                0
            };
            if mounted & (1 << fx_index) == 0
                && source_id == 0
                && want_main <= applied_main_delay
                && self.channels[slot_index].sc_sources[fx_index] == 0
            {
                continue;
            }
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
            let sidechain = if self.prepare_sidechain(slot_index, fx_index, source_id, chunk) {
                Some((
                    &self.sc_scratch_l[..frames] as &[f32],
                    &self.sc_scratch_r[..frames] as &[f32],
                ))
            } else {
                None
            };
            let Some(rack_slot) = rack_slot else {
                continue;
            };
            self.clap_rack.process_effect_in(
                rack_slot,
                fx_index,
                &mut self.scratch_l,
                &mut self.scratch_r,
                frames,
                chunk.transport.as_ref(),
                sidechain,
            );
        }
    }

    /// Fills `sc_scratch_*` with insert `fx_index`'s sidechain input, re-timed
    /// to the insert. Returns `false` (and forgets any previous source) when
    /// the insert has no sidechain or its source is not mounted.
    fn prepare_sidechain(
        &mut self,
        slot_index: usize,
        fx_index: usize,
        source_id: u64,
        chunk: &ChunkContext<'_>,
    ) -> bool {
        let frames = chunk.frames;
        let source = if source_id != 0 {
            self.channels
                .iter()
                .position(|c| c.in_use && c.track_id == source_id)
        } else {
            None
        };
        let Some(src_index) = source else {
            let consumer = &mut self.channels[slot_index];
            if consumer.sc_sources[fx_index] != 0 {
                consumer.sc_delays[fx_index].reset();
                consumer.sc_sources[fx_index] = 0;
            }
            return false;
        };
        {
            let consumer = &mut self.channels[slot_index];
            if consumer.sc_sources[fx_index] != source_id {
                consumer.sc_delays[fx_index].reset();
                consumer.sc_sources[fx_index] = source_id;
            }
        }
        let consumer = &self.channels[slot_index];
        let src = &self.channels[src_index];
        if self.offline_sidechains
            && (src.is_group || src.is_return)
            && !(consumer.is_group || consumer.is_return)
        {
            // Keep a constant offset even across partial control blocks.
            for (dst, history) in [&mut self.sc_scratch_l, &mut self.sc_scratch_r]
                .into_iter()
                .zip(&src.sc_history)
            {
                if history.is_empty() {
                    dst[..frames].fill(0.0);
                } else {
                    dst[..frames].copy_from_slice(&history[..frames]);
                }
            }
        } else {
            // Only the source's latest snapshot is
            // valid; past it (a longer current
            // sub-slice than the source's last
            // rendered slice) the tap buffers hold
            // stale tail samples — zero-fill.
            let valid = frames.min(self.channels[src_index].sc_tap_frames);
            self.sc_scratch_l[..valid].copy_from_slice(&self.channels[src_index].sc_tap_l[..valid]);
            self.sc_scratch_r[..valid].copy_from_slice(&self.channels[src_index].sc_tap_r[..valid]);
            self.sc_scratch_l[valid..frames].fill(0.0);
            self.sc_scratch_r[valid..frames].fill(0.0);
        }
        let delay = if slot_index < MAX_TRACKS {
            chunk.paths.sc_delay[slot_index][fx_index].max(0) as usize
        } else {
            0
        };
        let consumer = &mut self.channels[slot_index];
        if consumer.inline_growth {
            consumer.sc_delays[fx_index].grow_inline(delay, MAX_PATH_LATENCY);
        }
        consumer.sc_delays[fx_index].process(
            delay,
            &mut self.sc_scratch_l[..frames],
            &mut self.sc_scratch_r[..frames],
        );
        true
    }

    /// Where each send goes this block, its level (automation first) and
    /// whether it taps pre-fader. Returns never send.
    fn send_targets(&self, slot_index: usize, is_return: bool) -> SendTargets {
        let mut send_targets = [(usize::MAX, 0.0_f32, false); MAX_RETURNS];
        if !is_return {
            for (send_slot, (target, &(id, level, pre_fader))) in send_targets
                .iter_mut()
                .zip(&self.channels[slot_index].sends)
                .enumerate()
            {
                if id != 0
                    && let Some(index) = self.returns.iter().position(|input| input.track_id == id)
                {
                    let level = self.channels[slot_index].auto_sends[send_slot].unwrap_or(level);
                    *target = (index, level, pre_fader);
                }
            }
        }
        send_targets
    }

    /// Pre-fader utility (trim → phase → M/S width), smoothed per sample;
    /// runs before sends tap and the fader gain, on the signal and on the
    /// sidechain tap snapshot alike.
    fn apply_utility(
        &mut self,
        slot_index: usize,
        frames: usize,
        coeff: f32,
        sidechain_tapped: bool,
    ) {
        let slot = &mut self.channels[slot_index];
        // Settled at unity (one more smoothing step changes nothing): the
        // stage is an exact pass-through.
        let unity = |current: f32, target: f32| current == 1.0 && settled(current, target, coeff);
        if !(unity(slot.util_trim_current, slot.util_trim_target)
            && unity(slot.util_phase_current, slot.util_phase_target)
            && unity(slot.util_width_current, slot.util_width_target))
        {
            for i in 0..frames {
                slot.util_trim_current += (slot.util_trim_target - slot.util_trim_current) * coeff;
                slot.util_phase_current +=
                    (slot.util_phase_target - slot.util_phase_current) * coeff;
                slot.util_width_current +=
                    (slot.util_width_target - slot.util_width_current) * coeff;
                let l = self.scratch_l[i] * slot.util_trim_current * slot.util_phase_current;
                let r = self.scratch_r[i] * slot.util_trim_current * slot.util_phase_current;
                let mid = 0.5 * (l + r);
                let side = 0.5 * (l - r) * slot.util_width_current;
                self.scratch_l[i] = mid + side;
                self.scratch_r[i] = mid - side;
                if sidechain_tapped {
                    let l = slot.sc_tap_l[i] * slot.util_trim_current * slot.util_phase_current;
                    let r = slot.sc_tap_r[i] * slot.util_trim_current * slot.util_phase_current;
                    let mid = 0.5 * (l + r);
                    let side = 0.5 * (l - r) * slot.util_width_current;
                    slot.sc_tap_l[i] = mid + side;
                    slot.sc_tap_r[i] = mid - side;
                }
            }
        }
    }

    /// The mute/solo gate and fader, smoothed per sample (keeping a gated
    /// pre-fader copy in `out_*` for pre-fader sends), then each send: tap
    /// at `out_time`, scale, delay the edge to its return's arrival and sum
    /// into the return's input.
    #[allow(clippy::too_many_arguments)]
    fn apply_fader_and_sends(
        &mut self,
        slot_index: usize,
        plan: &SlotPlan,
        chunk: &ChunkContext<'_>,
        send_targets: &SendTargets,
        send_delay: &[u32; MAX_RETURNS],
        has_pre_sends: bool,
        sidechain_tapped: bool,
    ) {
        let frames = chunk.frames;
        let coeff = chunk.coeff;
        let (target_gl, target_gr, target_gate) =
            (plan.target_gl, plan.target_gr, plan.target_gate);
        let slot = &mut self.channels[slot_index];
        snap_smoother(&mut slot.current_gain_l, target_gl);
        snap_smoother(&mut slot.current_gain_r, target_gr);
        snap_smoother(&mut slot.current_gate, target_gate);
        // Once a smoother sits at its fixed point (one more step leaves it
        // unchanged), every step this chunk would too: apply the constant
        // gains in a loop the compiler can vectorize. Bit-identical.
        if settled(slot.current_gain_l, target_gl, coeff)
            && settled(slot.current_gain_r, target_gr, coeff)
            && settled(slot.current_gate, target_gate, coeff)
        {
            let (gate, gain_l, gain_r) =
                (slot.current_gate, slot.current_gain_l, slot.current_gain_r);
            let (pre_l, pre_r) = (&mut self.scratch_l[..frames], &mut self.scratch_r[..frames]);
            for (l, r) in pre_l.iter_mut().zip(pre_r.iter_mut()) {
                *l *= gate;
                *r *= gate;
            }
            if has_pre_sends {
                slot.out_l[..frames].copy_from_slice(pre_l);
                slot.out_r[..frames].copy_from_slice(pre_r);
            }
            for (l, r) in pre_l.iter_mut().zip(pre_r.iter_mut()) {
                *l *= gain_l;
                *r *= gain_r;
            }
            if sidechain_tapped {
                let (tap_gain_l, tap_gain_r) = (gate * gain_l, gate * gain_r);
                for (l, r) in slot.sc_tap_l[..frames]
                    .iter_mut()
                    .zip(slot.sc_tap_r[..frames].iter_mut())
                {
                    *l *= tap_gain_l;
                    *r *= tap_gain_r;
                }
            }
        } else {
            self.ramp_fader(slot_index, plan, chunk, has_pre_sends, sidechain_tapped);
        }
        let slot = &mut self.channels[slot_index];
        for (send, &(index, level, pre_fader)) in send_targets.iter().enumerate() {
            let line = &mut slot.send_delays[send];
            if index == usize::MAX {
                // Stale content must not replay if the send returns.
                line.reset();
                continue;
            }
            let current = &mut slot.send_current[send];
            snap_smoother(current, level);
            let (src_l, src_r) = if pre_fader {
                (&slot.out_l[..frames], &slot.out_r[..frames])
            } else {
                (&self.scratch_l[..frames], &self.scratch_r[..frames])
            };
            if settled(*current, level, coeff) {
                let gain = *current;
                for i in 0..frames {
                    self.send_scratch_l[i] = src_l[i] * gain;
                    self.send_scratch_r[i] = src_r[i] * gain;
                }
            } else {
                for i in 0..frames {
                    *current += (level - *current) * coeff;
                    self.send_scratch_l[i] = src_l[i] * *current;
                    self.send_scratch_r[i] = src_r[i] * *current;
                }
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

    /// The per-sample fader and gate ramp of [`Self::apply_fader_and_sends`].
    fn ramp_fader(
        &mut self,
        slot_index: usize,
        plan: &SlotPlan,
        chunk: &ChunkContext<'_>,
        has_pre_sends: bool,
        sidechain_tapped: bool,
    ) {
        let (frames, coeff) = (chunk.frames, chunk.coeff);
        let (target_gl, target_gr, target_gate) =
            (plan.target_gl, plan.target_gr, plan.target_gate);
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
    }

    /// Stores the rendered output (post-fader, aligned) in `out_*` and
    /// updates the slot's block and chunk peaks.
    fn meter_slot_output(&mut self, slot_index: usize, frames: usize) {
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

    /// Appends this sub-slice to the master-bus sidechain taps. Track
    /// inserts consume `sc_tap_*` inside this same sub-slice, but the
    /// master inserts run after the whole outer chunk: reading `sc_tap_*`
    /// there would see only the last sub-slice (scrambled to index 0, with
    /// stale samples beyond it). Skipped/silent slots contribute silence
    /// because their `sc_tap_*` was zeroed at pass start and never rewritten.
    pub(super) fn append_master_sidechain_taps(&mut self, frames: usize) {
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
    }

    /// Selected-track oscilloscope: appends this sub-slice's mono post-fader
    /// signal (`out_*` holds the rendered post-fader output) at the running
    /// offset, and feeds every frame to the spectrum analyzer. The sequencer
    /// splits outer chunks at every note/control/loop event, so publishing
    /// here would show only the last fragment rescaled (zero tail);
    /// `publish_scope_chunk` emits the accumulated chunk once, from
    /// `render_interleaved_with`.
    pub(super) fn append_scope(&mut self, frames: usize) {
        if self.telemetry.field_bands_wanted() {
            let tracks = self.channels.iter().enumerate();
            for (index, slot) in tracks.filter(|(_, slot)| slot.in_use && !slot.is_vca) {
                let (left, right) = (&slot.out_l[..frames], &slot.out_r[..frames]);
                self.field_bands
                    .measure(index, slot.track_id, left, right, &self.telemetry);
            }
        }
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
                self.scope_scratch[offset + index] = (slot.out_l[index] + slot.out_r[index]) * 0.5;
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

    /// Latches this chunk's peaks for next chunk's modulation (env followers
    /// read them at chunk start, after the block reset), discards unheard
    /// monitor input and records the chunk length.
    pub(super) fn finish_chunk(&mut self, frames: usize, monitored: bool) {
        for slot in &mut self.channels {
            slot.last_chunk_peak = slot.chunk_peak_l.max(slot.chunk_peak_r);
        }
        if !monitored && let Some(feed) = &mut self.monitor {
            feed.discard();
        }
        self.last_render_frames = frames;
    }
}

/// Whether one more one-pole smoothing step leaves `current` unchanged, so
/// every later step in the chunk would too.
#[inline]
fn settled(current: f32, target: f32, coeff: f32) -> bool {
    current + (target - current) * coeff == current
}
