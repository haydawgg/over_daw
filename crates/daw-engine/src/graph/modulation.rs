//! Track utility, host modulators and Note FX for the track mixer.

use super::*;

impl TrackMixer {
    pub(super) fn set_utility(
        &mut self,
        track_id: u64,
        trim_db: f32,
        phase_invert: bool,
        stereo_width: f32,
    ) {
        if let Some(slot) = self.find_slot_mut(track_id) {
            slot.util_trim_target = db_to_gain_sanitized(trim_db);
            slot.util_phase_target = if phase_invert { -1.0 } else { 1.0 };
            slot.util_width_target = if stereo_width.is_finite() {
                stereo_width.clamp(0.0, 2.0)
            } else {
                1.0
            };
        }
    }

    pub(super) fn set_modulators(
        &mut self,
        track_id: u64,
        modulators: &[Option<FixedTrackModulator>; MAX_MODULATORS],
    ) {
        // Zero any previously targeted parameter that this update no longer
        // drives, so removed/retargeted modulators cannot leave a stale
        // PARAM_MOD offset summed into the plug-in forever.
        let mut old_targets: [(u8, u32); MAX_MODULATORS * MAX_MOD_TARGETS] =
            [(0, 0); MAX_MODULATORS * MAX_MOD_TARGETS];
        let mut old_len = 0_usize;
        if let Some(slot) = self.find_slot_mut(track_id) {
            for compiled in slot.modulators.iter().flatten() {
                for target in compiled.targets[..compiled.target_count].iter() {
                    if old_len < old_targets.len() {
                        old_targets[old_len] = (target.slot, target.param_id);
                        old_len += 1;
                    }
                }
            }
        }
        for &(target_slot, param_id) in &old_targets[..old_len] {
            let still_driven = modulators.iter().flatten().any(|modulator| {
                modulator.targets[..modulator.target_count as usize]
                    .iter()
                    .any(|target| target.slot == target_slot && target.param_id == param_id)
            });
            if !still_driven {
                let role = if target_slot == 0 {
                    ClapPluginRole::Instrument
                } else {
                    ClapPluginRole::Effect(target_slot - 1)
                };
                self.clap_rack
                    .queue_param_mod(track_id, role, param_id, 0.0);
            }
        }
        if let Some(slot) = self.find_slot_mut(track_id) {
            slot.modulators = [None; MAX_MODULATORS];
            for (dst, src) in slot.modulators.iter_mut().zip(modulators.iter()) {
                let Some(src) = src else {
                    continue;
                };
                let mut compiled = CompiledModulator {
                    source: src.source,
                    ..CompiledModulator::default()
                };
                compiled.target_count = usize::from(src.target_count).min(MAX_MOD_TARGETS);
                for (dt, st) in compiled.targets[..compiled.target_count]
                    .iter_mut()
                    .zip(src.targets[..compiled.target_count].iter())
                {
                    *dt = *st;
                }
                *dst = Some(compiled);
            }
        }
    }

    /// Syncs every channel's note-FX arp clock to the current tempo so a
    /// note-on landing before the next chunk's `tick` sizes its first step
    /// at the right rate/BPM.
    pub(super) fn sync_note_fx_tempo(&mut self, sample_rate: u32, bpm: f64) {
        let bpm = bpm as f32;
        for slot in &mut self.channels {
            if slot.in_use {
                slot.note_fx.set_tempo(sample_rate, bpm);
            }
        }
    }

    pub(super) fn set_note_fx(
        &mut self,
        track_id: u64,
        note_fx: &[Option<NoteFxConfig>; daw_core::MAX_NOTE_FX],
    ) {
        // Flatten the fixed array into a stack slice for the chain (no alloc).
        let mut flat = [NoteFxConfig::NoteChance {
            enabled: false,
            probability: 0.0,
        }; daw_core::MAX_NOTE_FX];
        let mut flat_len = 0_usize;
        for config in note_fx.iter().flatten() {
            flat[flat_len] = *config;
            flat_len += 1;
        }
        // Collect release offs first (the chain mutates under the slot borrow).
        let (out, found) = {
            let Some(slot) = self.find_slot_mut(track_id) else {
                return;
            };
            let mut out = FxOut::new();
            slot.note_fx.set_configs(&flat[..flat_len], &mut out);
            (out, true)
        };
        if found {
            self.dispatch_fx_out(track_id, &out);
        }
    }

    /// Dispatches chain-emitted notes to the synth or CLAP instrument,
    /// preserving each note's originating source and ID.
    fn dispatch_fx_out(&mut self, track_id: u64, out: &FxOut) {
        for note in out.iter() {
            self.queue_fx_note_midi_out(track_id, &note);
            if note.on {
                self.record_triggered_pitch(track_id, note.pitch);
                if self.clap_rack.has_active_instrument(track_id) {
                    self.clap_rack.queue_note_on(
                        track_id,
                        0,
                        note.pitch,
                        note.velocity,
                        note.channel,
                        note.note_id,
                    );
                } else if let Some(slot) = self.find_slot_mut(track_id) {
                    slot.synth.note_on_channel(
                        note.pitch,
                        note.velocity,
                        note.source,
                        note.note_id,
                        note.channel,
                    );
                }
            } else if let Some(slot) = self.find_slot_mut(track_id) {
                slot.synth
                    .note_off_channel(note.pitch, note.source, note.note_id, note.channel);
            }
            if !note.on {
                self.clap_rack
                    .queue_note_off(track_id, 0, note.pitch, note.channel, note.note_id);
            }
        }
    }

    /// Advances host modulators and note-FX arpeggiator clocks for this chunk.
    pub(super) fn advance_modulation(
        &mut self,
        frames: usize,
        audio_ctx: Option<AudioRenderContext<'_>>,
    ) {
        let sample_rate = audio_ctx.map_or(48_000, |ctx| ctx.sample_rate.max(1)) as f32;
        let now_tick = audio_ctx.map_or(0, |ctx| {
            ctx.tempo_map
                .sample_to_tick(ctx.start_sample, ctx.sample_rate)
        });
        let bpm = audio_ctx.map_or(120.0, |ctx| {
            ctx.tempo_map
                .bpm_at_sample(ctx.start_sample, ctx.sample_rate)
        });
        let dt = frames as f32 / sample_rate;
        let mut peaks: [(u64, f32); MAX_TRACKS] = [(0, 0.0); MAX_TRACKS];
        let mut peak_count = 0_usize;
        for slot in self.channels.iter().filter(|s| s.in_use) {
            if peak_count < MAX_TRACKS {
                // Previous chunk's peak: block peaks were just reset for
                // this chunk and render_chunk has not run yet.
                peaks[peak_count] = (slot.track_id, slot.last_chunk_peak);
                peak_count += 1;
            }
        }
        for slot in self.channels.iter_mut().filter(|s| s.in_use) {
            let track_id = slot.track_id;
            // Frozen/return/group channels never play instruments live;
            // their note-FX clocks must not generate voices or stale events.
            if slot.note_fx.has_enabled() && !slot.frozen && !slot.is_return && !slot.is_group {
                let mut out = FxOut::new();
                slot.note_fx.tick(
                    frames,
                    sample_rate.max(1.0) as u32,
                    bpm as f32,
                    self.signature.at(now_tick),
                    now_tick,
                    &mut out,
                );
                if out.len > 0 {
                    for note in out.iter() {
                        if !self.clap_rack.has_active_instrument(track_id) {
                            if note.on {
                                slot.synth.note_on_channel(
                                    note.pitch,
                                    note.velocity,
                                    note.source,
                                    note.note_id,
                                    note.channel,
                                );
                            } else {
                                slot.synth.note_off_channel(
                                    note.pitch,
                                    note.source,
                                    note.note_id,
                                    note.channel,
                                );
                            }
                        }
                    }
                    if self.pending_fx_count < self.pending_fx.len() {
                        self.pending_fx[self.pending_fx_count] = (track_id, out);
                        self.pending_fx_count += 1;
                    }
                }
            }
            for (mod_idx, compiled) in slot.modulators.iter().enumerate() {
                let Some(compiled) = compiled else {
                    continue;
                };
                if compiled.target_count == 0 {
                    continue;
                }
                let runtime = &mut slot.mod_runtime[mod_idx];
                let value = match compiled.source {
                    ModSource::Lfo {
                        shape,
                        rate_hz,
                        sync_beats,
                        phase,
                    } => {
                        let cycles = match sync_beats {
                            Some(beats) if beats > 0.0 => dt * (bpm as f32 / 60.0) / beats,
                            _ => dt * rate_hz,
                        };
                        runtime.phase = (runtime.phase + cycles).rem_euclid(1.0);
                        let p = (runtime.phase + phase).rem_euclid(1.0);
                        match shape {
                            daw_core::LfoShape::Sine => (2.0 * core::f32::consts::PI * p).sin(),
                            daw_core::LfoShape::Triangle => triangle_lfo(p),
                            daw_core::LfoShape::Square => {
                                if p < 0.5 {
                                    1.0
                                } else {
                                    -1.0
                                }
                            }
                            daw_core::LfoShape::Saw => 2.0 * p - 1.0,
                        }
                    }
                    ModSource::EnvFollower {
                        source_track_id,
                        attack_ms,
                        release_ms,
                    } => {
                        let level = match source_track_id {
                            Some(src) => peaks[..peak_count]
                                .iter()
                                .find(|(id, _)| *id == src)
                                .map_or(0.0, |(_, peak)| *peak),
                            None => slot.last_chunk_peak,
                        };
                        let secs = if level > runtime.env {
                            attack_ms * 0.001
                        } else {
                            release_ms * 0.001
                        };
                        // Closed-form one-pole over the whole chunk (the
                        // per-sample loop this replaces was equivalent);
                        // output is unipolar so silence rests at 0.0.
                        let alpha = 1.0 - (-dt / secs.max(1e-5)).exp();
                        runtime.env += (level - runtime.env) * alpha;
                        runtime.env.clamp(0.0, 1.0)
                    }
                    ModSource::Macro { value } => value * 2.0 - 1.0,
                };
                if self.pending_mods_count < self.pending_mods.len() {
                    let idx = self.pending_mods_count;
                    self.pending_mods[idx] =
                        (track_id, value, compiled.targets, compiled.target_count);
                    self.pending_mods_count += 1;
                }
            }
        }
        // Replay rack-side note-FX notes (synth-direct ones already played).
        // Hardware output is emitted here, once per generated note, covering
        // both the synth-direct and CLAP replay paths above.
        for idx in 0..self.pending_fx_count {
            let (track_id, out) = self.pending_fx[idx];
            for note in out.iter() {
                if note.on {
                    self.record_triggered_pitch(track_id, note.pitch);
                }
                self.queue_fx_note_midi_out(track_id, &note);
            }
            if self.clap_rack.has_active_instrument(track_id) {
                for note in out.iter() {
                    if note.on {
                        self.clap_rack.queue_note_on(
                            track_id,
                            0,
                            note.pitch,
                            note.velocity,
                            note.channel,
                            note.note_id,
                        );
                    } else {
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
        }
        self.pending_fx_count = 0;
        // Replay modulation deltas, summing amounts that target the same
        // (track, slot, param) first — the plug-in stores one offset per
        // parameter, so separate events would overwrite instead of sum.
        // Always emit the combined amount (even 0.0) so a modulator that
        // crosses zero clears the plug-in's offset cleanly.
        let mut summed: [(u64, u8, u32, f64); 256] = [(0, 0, 0, 0.0); 256];
        let mut summed_count = 0_usize;
        for idx in 0..self.pending_mods_count {
            let (track_id, value, targets, count) = self.pending_mods[idx];
            for target in targets.iter().take(count) {
                let role = if target.slot == 0 {
                    crate::clap_host::ClapPluginRole::Instrument
                } else {
                    crate::clap_host::ClapPluginRole::Effect(target.slot - 1)
                };
                if let Some((min, max)) =
                    self.clap_rack.param_range(track_id, role, target.param_id)
                {
                    let amount = f64::from(value * target.depth) * (max - min);
                    let existing_idx = summed[..summed_count].iter().position(|(t, s, p, _)| {
                        *t == track_id && *s == target.slot && *p == target.param_id
                    });
                    match existing_idx {
                        Some(index) => summed[index].3 += amount,
                        None if summed_count < summed.len() => {
                            summed[summed_count] = (track_id, target.slot, target.param_id, amount);
                            summed_count += 1;
                        }
                        None => {
                            self.clap_rack
                                .queue_param_mod(track_id, role, target.param_id, amount);
                        }
                    }
                }
            }
        }
        for &(track_id, slot, param_id, amount) in &summed[..summed_count] {
            let role = if slot == 0 {
                crate::clap_host::ClapPluginRole::Instrument
            } else {
                crate::clap_host::ClapPluginRole::Effect(slot - 1)
            };
            self.clap_rack
                .queue_param_mod(track_id, role, param_id, amount);
        }
        self.pending_mods_count = 0;
    }
}
