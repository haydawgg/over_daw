//! Pre-allocated polyphonic subtractive synthesizer with click-free ADSR
//! envelopes, smoothed sustain, note_id tracking, and PolyBLEP anti-aliased waveforms.

use core::f64::consts::TAU;

use daw_core::{AdsrParams, SynthPatch, Waveform};

/// Fixed voice capacity pre-allocated per track inside [`Synth`].
pub const MAX_VOICES: usize = 16;

/// Distinguishes live interactive triggers from sequencer-scheduled triggers so
/// loop wraps and transport stops never cut off held live keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteSource {
    Live,
    Sequencer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnvStage {
    Idle,
    Attack,
    Decay,
    Sustain,
    Release,
}

#[derive(Debug, Clone, Copy)]
struct Voice {
    active: bool,
    pitch: u8,
    note_id: u64,
    velocity_gain: f32,
    source: NoteSource,
    age: u64,
    phase: f64,
    phase_inc: f64,
    env_level: f32,
    release_start_level: f32,
    last_sample: f32,
    declick_level: f32,
    stage: EnvStage,
    /// This voice's note-off was latched by the sustain pedal and is waiting
    /// for pedal-up. Per-voice so an older pedal-held note on the same pitch
    /// is never released early by a re-strike.
    sustained: bool,
}

impl Voice {
    const fn empty() -> Self {
        Self {
            active: false,
            pitch: 0,
            note_id: 0,
            velocity_gain: 0.0,
            source: NoteSource::Live,
            age: 0,
            phase: 0.0,
            phase_inc: 0.0,
            env_level: 0.0,
            release_start_level: 0.0,
            last_sample: 0.0,
            declick_level: 0.0,
            stage: EnvStage::Idle,
            sustained: false,
        }
    }
}

/// Converts a MIDI note number (`0..=127`) to frequency in Hz (A4 = 440 Hz).
#[must_use]
pub fn midi_note_to_freq(pitch: u8) -> f64 {
    440.0 * 2.0_f64.powf((f64::from(pitch) - 69.0) / 12.0)
}

/// PolyBLEP anti-aliasing residual around phase discontinuities at `0.0` / `1.0`.
#[inline]
fn poly_blep(t: f64, dt: f64) -> f64 {
    if dt <= 0.0 {
        return 0.0;
    }
    if t < dt {
        let x = t / dt;
        x + x - x * x - 1.0
    } else if t > 1.0 - dt {
        let x = (t - 1.0) / dt;
        x * x + x + x + 1.0
    } else {
        0.0
    }
}

/// Real-time safe polyphonic synthesizer with zero heap allocations.
pub struct Synth {
    voices: [Voice; MAX_VOICES],
    sample_rate: u32,
    waveform: Waveform,
    adsr: AdsrParams,
    smoothed_sustain: f32,
    sustain_smooth_coeff: f32,
    declick_decay: f32,
    voice_gain: f32,
    live_damper: bool,
    live_bend_ratio: f64,
    seq_damper: bool,
    seq_bend_ratio: f64,
    trigger_counter: u64,
}

impl Synth {
    /// Creates a synth pre-populated with `MAX_VOICES` idle voices.
    #[must_use]
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(1);
        let adsr = AdsrParams::default().sanitized();
        Self {
            voices: [Voice::empty(); MAX_VOICES],
            sample_rate: sr,
            waveform: Waveform::Saw,
            adsr,
            smoothed_sustain: adsr.sustain_level,
            sustain_smooth_coeff: compute_smooth_coeff(0.01, sr),
            declick_decay: compute_decay_factor(0.003, sr),
            voice_gain: 0.25,
            live_damper: false,
            live_bend_ratio: 1.0,
            seq_damper: false,
            seq_bend_ratio: 1.0,
            trigger_counter: 0,
        }
    }

    /// Updates the sample rate and rescales active voice phase increments and smoothing filters.
    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let sr = sample_rate.max(1);
        self.sample_rate = sr;
        self.sustain_smooth_coeff = compute_smooth_coeff(0.01, sr);
        self.declick_decay = compute_decay_factor(0.003, sr);
        let inv_sr = 1.0 / f64::from(sr);
        for voice in &mut self.voices {
            if voice.active {
                let ratio = match voice.source {
                    NoteSource::Live => self.live_bend_ratio,
                    NoteSource::Sequencer => self.seq_bend_ratio,
                };
                voice.phase_inc = midi_note_to_freq(voice.pitch) * ratio * inv_sr;
            }
        }
    }

    /// Sets the active oscillator waveform.
    pub fn set_waveform(&mut self, waveform: Waveform) {
        self.waveform = waveform;
    }

    /// Returns the active oscillator waveform.
    #[must_use]
    pub const fn waveform(&self) -> Waveform {
        self.waveform
    }

    /// Updates ADSR envelope parameters, clamping to click-free minimums.
    pub fn set_adsr(&mut self, adsr: AdsrParams) {
        self.adsr = adsr.sanitized();
    }

    /// Returns the current sanitized ADSR parameters.
    #[must_use]
    pub const fn adsr(&self) -> AdsrParams {
        self.adsr
    }

    /// Updates per-voice synth patch gain (`0.0..=1.0`).
    pub fn set_voice_gain(&mut self, gain: f32) {
        self.voice_gain = if gain.is_finite() {
            gain.clamp(0.0, 1.0)
        } else {
            0.25
        };
    }

    /// Applies an entire [`SynthPatch`] (waveform, ADSR, and voice gain).
    pub fn apply_patch(&mut self, patch: SynthPatch) {
        self.set_waveform(patch.waveform);
        self.set_adsr(patch.adsr);
        self.set_voice_gain(patch.gain);
    }

    /// Applies an entire [`SynthPatch`] immediately without parameter smoothing.
    ///
    /// Intended for offline/startup initialization so block 0 has zero gain/sustain ramp.
    pub fn apply_patch_immediate(&mut self, patch: SynthPatch) {
        self.apply_patch(patch);
        self.smoothed_sustain = self.adsr.sustain_level;
    }

    /// Triggers a note on an idle, releasing, or de-clicked stolen voice.
    ///
    /// For [`NoteSource::Sequencer`], `note_id` distinguishes overlapping notes on the same pitch.
    /// For [`NoteSource::Live`], held voices are matched by `pitch`.
    pub fn note_on(&mut self, pitch: u8, velocity: u8, source: NoteSource, note_id: Option<u64>) {
        let pitch = pitch.min(127);
        let resolved_note_id = note_id.unwrap_or_else(|| u64::from(pitch));
        let vel = velocity.clamp(1, 127);
        let velocity_gain = f32::from(vel) / 127.0;
        let mut phase_inc = midi_note_to_freq(pitch) / f64::from(self.sample_rate);
        match source {
            NoteSource::Live => phase_inc *= self.live_bend_ratio,
            NoteSource::Sequencer => phase_inc *= self.seq_bend_ratio,
        }
        self.trigger_counter = self.trigger_counter.saturating_add(1);
        let age = self.trigger_counter;

        // 1. Retrigger an already-held voice smoothly from its current amplitude.
        let existing_idx = self.voices.iter().position(|v| {
            v.active
                && v.source == source
                && v.stage != EnvStage::Release
                && v.stage != EnvStage::Idle
                && match source {
                    NoteSource::Sequencer => v.note_id == resolved_note_id,
                    NoteSource::Live => v.pitch == pitch,
                }
        });
        if let Some(idx) = existing_idx {
            let v = &mut self.voices[idx];
            v.pitch = pitch;
            v.note_id = resolved_note_id;
            v.velocity_gain = velocity_gain;
            v.phase_inc = phase_inc;
            v.age = age;
            v.stage = EnvStage::Attack;
            v.sustained = false;
            return;
        }

        // 2. Prefer an idle voice; else steal quietest releasing voice; else steal quietest active voice.
        let target_idx = if let Some(idx) = self.voices.iter().position(|v| !v.active) {
            let v = &mut self.voices[idx];
            v.phase = 0.0;
            v.env_level = 0.0;
            v.declick_level = 0.0;
            v.last_sample = 0.0;
            idx
        } else if let Some((idx, _)) = self
            .voices
            .iter()
            .enumerate()
            .filter(|(_, v)| v.stage == EnvStage::Release)
            .min_by(|(_, a), (_, b)| {
                a.env_level
                    .total_cmp(&b.env_level)
                    .then_with(|| a.age.cmp(&b.age))
            })
        {
            let v = &mut self.voices[idx];
            v.declick_level += v.last_sample;
            v.phase = 0.0;
            v.env_level = 0.0;
            v.last_sample = 0.0;
            idx
        } else {
            let idx = self
                .voices
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| {
                    a.env_level
                        .total_cmp(&b.env_level)
                        .then_with(|| a.age.cmp(&b.age))
                })
                .map_or(0, |(idx, _)| idx);
            let v = &mut self.voices[idx];
            v.declick_level += v.last_sample;
            v.phase = 0.0;
            v.env_level = 0.0;
            v.last_sample = 0.0;
            idx
        };

        let v = &mut self.voices[target_idx];
        v.active = true;
        v.pitch = pitch;
        v.note_id = resolved_note_id;
        v.velocity_gain = velocity_gain;
        v.source = source;
        v.age = age;
        v.phase_inc = phase_inc;
        v.release_start_level = 0.0;
        v.stage = EnvStage::Attack;
        v.sustained = false;
    }

    /// Releases active voices matching `(source, note_id)` for sequencer or `(source, pitch)` for live.
    pub fn note_off(&mut self, pitch: u8, source: NoteSource, note_id: Option<u64>) {
        let pitch = pitch.min(127);
        let damper = match source {
            NoteSource::Live => self.live_damper,
            NoteSource::Sequencer => self.seq_damper,
        };
        if damper {
            for v in &mut self.voices {
                if !v.active || v.source != source || v.stage == EnvStage::Idle {
                    continue;
                }
                let matches = match (source, note_id) {
                    (NoteSource::Sequencer, Some(id)) => v.note_id == id,
                    _ => v.pitch == pitch,
                };
                if matches {
                    v.sustained = true;
                }
            }
            return;
        }
        for v in &mut self.voices {
            if !v.active
                || v.source != source
                || v.stage == EnvStage::Release
                || v.stage == EnvStage::Idle
            {
                continue;
            }
            let matches = match (source, note_id) {
                (NoteSource::Sequencer, Some(id)) => v.note_id == id,
                _ => v.pitch == pitch,
            };
            if matches {
                v.sustained = false;
                v.release_start_level = v.env_level.max(1e-5);
                v.stage = EnvStage::Release;
            }
        }
    }

    /// Releases all voices owned by `source` (used on transport stop and loop wraps).
    pub fn release_source(&mut self, source: NoteSource) {
        for v in &mut self.voices {
            if v.active
                && v.source == source
                && v.stage != EnvStage::Release
                && v.stage != EnvStage::Idle
            {
                v.sustained = false;
                v.release_start_level = v.env_level.max(1e-5);
                v.stage = EnvStage::Release;
            }
        }
        if source == NoteSource::Sequencer {
            // Transport stop / loop wrap must never leave a sequencer pedal or
            // bend latched — and must not touch the live player's state.
            self.seq_damper = false;
            self.seq_bend_ratio = 1.0;
        }
    }

    /// Releases active sequencer voices unless `keep(voice.note_id, voice.pitch)` returns `true`.
    pub fn release_sequencer_voices_except(&mut self, mut keep: impl FnMut(u64, u8) -> bool) {
        for v in &mut self.voices {
            if v.active
                && v.source == NoteSource::Sequencer
                && v.stage != EnvStage::Release
                && v.stage != EnvStage::Idle
                && !keep(v.note_id, v.pitch)
            {
                v.sustained = false;
                v.release_start_level = v.env_level.max(1e-5);
                v.stage = EnvStage::Release;
            }
        }
    }

    /// Live sustain pedal (CC 64 from a keyboard): only live voices are held.
    pub fn set_damper(&mut self, pressed: bool) {
        self.live_damper = pressed;
        if !pressed {
            // Release exactly the voices whose note-off the pedal latched.
            for v in &mut self.voices {
                if v.active && v.source == NoteSource::Live && v.sustained {
                    v.sustained = false;
                    if v.stage != EnvStage::Release && v.stage != EnvStage::Idle {
                        v.release_start_level = v.env_level.max(1e-5);
                        v.stage = EnvStage::Release;
                    }
                }
            }
        }
    }

    /// Sequencer sustain pedal (CC 64 from clip automation): only sequencer
    /// voices are held, so stopping playback never strands a live key.
    pub fn set_sequencer_damper(&mut self, pressed: bool) {
        self.seq_damper = pressed;
        if !pressed {
            for v in &mut self.voices {
                if v.active && v.source == NoteSource::Sequencer && v.sustained {
                    v.sustained = false;
                    if v.stage != EnvStage::Release && v.stage != EnvStage::Idle {
                        v.release_start_level = v.env_level.max(1e-5);
                        v.stage = EnvStage::Release;
                    }
                }
            }
        }
    }

    fn bend_ratio(bend: i16) -> f64 {
        2.0_f64.powf(f64::from(bend) / (8192.0 * 6.0))
    }

    pub fn set_live_bend(&mut self, bend: i16) {
        self.live_bend_ratio = Self::bend_ratio(bend);
        for v in &mut self.voices {
            if v.active && v.source == NoteSource::Live {
                v.phase_inc =
                    midi_note_to_freq(v.pitch) * self.live_bend_ratio / f64::from(self.sample_rate);
            }
        }
    }

    /// Sequencer pitch bend: retunes sounding sequencer voices, leaves live alone.
    pub fn set_sequencer_bend(&mut self, bend: i16) {
        self.seq_bend_ratio = Self::bend_ratio(bend);
        for v in &mut self.voices {
            if v.active && v.source == NoteSource::Sequencer {
                v.phase_inc =
                    midi_note_to_freq(v.pitch) * self.seq_bend_ratio / f64::from(self.sample_rate);
            }
        }
    }

    /// Applies a controller change for `source` (only CC 64 shapes the synth).
    pub fn control_change(&mut self, cc: u8, value: u8, source: NoteSource) {
        if cc == 64 {
            match source {
                NoteSource::Live => self.set_damper(value >= 64),
                NoteSource::Sequencer => self.set_sequencer_damper(value >= 64),
            }
        }
    }

    /// Applies pitch bend (`-8192..=8191`) for `source`.
    pub fn pitch_bend(&mut self, bend: i16, source: NoteSource) {
        match source {
            NoteSource::Live => self.set_live_bend(bend),
            NoteSource::Sequencer => self.set_sequencer_bend(bend),
        }
    }

    /// Releases every active voice regardless of source.
    pub fn all_notes_off(&mut self) {
        // Release the sustain pedals too, or later note-offs would stay latched.
        self.live_damper = false;
        self.seq_damper = false;
        self.live_bend_ratio = 1.0;
        self.seq_bend_ratio = 1.0;
        for v in &mut self.voices {
            if v.active && v.stage != EnvStage::Release && v.stage != EnvStage::Idle {
                v.sustained = false;
                v.release_start_level = v.env_level.max(1e-5);
                v.stage = EnvStage::Release;
            }
        }
    }

    /// Immediately clears all voices and envelope state (zero allocation).
    ///
    /// Used when resetting or reassigning a channel strip so stale release tails never bleed
    /// onto a new track reusing the slot.
    pub fn hard_reset(&mut self) {
        self.live_damper = false;
        self.seq_damper = false;
        self.live_bend_ratio = 1.0;
        self.seq_bend_ratio = 1.0;
        self.voices = [Voice::empty(); MAX_VOICES];
        self.trigger_counter = 0;
        self.smoothed_sustain = self.adsr.sustain_level;
    }

    /// Counts currently sounding (non-idle) voices.
    #[must_use]
    pub fn active_voice_count(&self) -> u8 {
        self.voices.iter().filter(|v| v.active).count() as u8
    }

    /// Renders `frames` samples of polyphonic audio and adds them into `left` and `right`.
    pub fn render_add(&mut self, left: &mut [f32], right: &mut [f32], frames: usize) {
        let frames = frames.min(left.len()).min(right.len());
        if frames == 0 {
            return;
        }

        let target_sustain = self.adsr.sustain_level;
        let sustain_coeff = self.sustain_smooth_coeff;

        let mut active_indices = [0_usize; MAX_VOICES];
        let mut active_count = 0_usize;
        for (idx, v) in self.voices.iter().enumerate() {
            if v.active {
                active_indices[active_count] = idx;
                active_count += 1;
            }
        }

        if active_count == 0 {
            // Advance one-pole sustain smoother even during silence without per-sample loops.
            let decay = (1.0 - sustain_coeff).powi(frames.min(i32::MAX as usize) as i32);
            self.smoothed_sustain =
                target_sustain + (self.smoothed_sustain - target_sustain) * decay;
            return;
        }

        let sr = self.sample_rate as f32;
        let attack_step = 1.0 / (self.adsr.attack_secs * sr).max(1.0);
        let decay_denom = (self.adsr.decay_secs * sr).max(1.0);
        let release_denom = (self.adsr.release_secs * sr).max(1.0);
        let waveform = self.waveform;
        let voice_gain = self.voice_gain;
        let declick_decay = self.declick_decay;

        for i in 0..frames {
            self.smoothed_sustain += (target_sustain - self.smoothed_sustain) * sustain_coeff;
            let sustain = self.smoothed_sustain;
            let decay_step = ((1.0 - sustain).max(0.0) / decay_denom).max(1e-9);
            let mut mix = 0.0_f32;

            for &idx in &active_indices[..active_count] {
                let voice = &mut self.voices[idx];
                if !voice.active {
                    continue;
                }

                match voice.stage {
                    EnvStage::Idle => {
                        voice.env_level = 0.0;
                    }
                    EnvStage::Attack => {
                        voice.env_level += attack_step;
                        if voice.env_level >= 1.0 {
                            voice.env_level = 1.0;
                            voice.stage = if (1.0 - sustain) <= f32::EPSILON {
                                EnvStage::Sustain
                            } else {
                                EnvStage::Decay
                            };
                        }
                    }
                    EnvStage::Decay => {
                        voice.env_level -= decay_step;
                        if voice.env_level <= sustain {
                            voice.env_level = sustain;
                            voice.stage = EnvStage::Sustain;
                        }
                    }
                    EnvStage::Sustain => {
                        voice.env_level = sustain;
                    }
                    EnvStage::Release => {
                        let release_step = (voice.release_start_level / release_denom).max(1e-9);
                        voice.env_level -= release_step;
                        if voice.env_level <= 0.0 {
                            voice.env_level = 0.0;
                            voice.stage = EnvStage::Idle;
                        }
                    }
                }

                let voice_sample = if voice.stage == EnvStage::Idle {
                    0.0
                } else {
                    let osc = match waveform {
                        Waveform::Sine => (voice.phase * TAU).sin(),
                        Waveform::Saw => {
                            (2.0 * voice.phase - 1.0) - poly_blep(voice.phase, voice.phase_inc)
                        }
                        Waveform::Square => {
                            let raw = if voice.phase < 0.5 { 1.0 } else { -1.0 };
                            let shifted = if voice.phase + 0.5 >= 1.0 {
                                voice.phase - 0.5
                            } else {
                                voice.phase + 0.5
                            };
                            raw + poly_blep(voice.phase, voice.phase_inc)
                                - poly_blep(shifted, voice.phase_inc)
                        }
                    };
                    voice.phase += voice.phase_inc;
                    if voice.phase >= 1.0 {
                        voice.phase -= 1.0;
                    }
                    (osc as f32) * voice.env_level * voice.velocity_gain * voice_gain
                };

                let out = voice_sample + voice.declick_level;
                voice.last_sample = out;
                voice.declick_level *= declick_decay;
                if voice.declick_level.abs() < 1e-6 {
                    voice.declick_level = 0.0;
                }

                if voice.stage == EnvStage::Idle && voice.declick_level == 0.0 {
                    voice.active = false;
                }

                mix += out;
            }

            left[i] += mix;
            right[i] += mix;
        }
    }
}

fn compute_smooth_coeff(tau_secs: f32, sample_rate: u32) -> f32 {
    let tau_samples = (tau_secs * sample_rate as f32).max(1.0);
    1.0 - (-1.0 / tau_samples).exp()
}

fn compute_decay_factor(tau_secs: f32, sample_rate: u32) -> f32 {
    let tau_samples = (tau_secs * sample_rate as f32).max(1.0);
    (-1.0 / tau_samples).exp()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_notes_off_releases_the_sustain_pedal() {
        let mut synth = Synth::new(48_000);
        synth.set_adsr(AdsrParams {
            attack_secs: 0.001,
            decay_secs: 0.001,
            sustain_level: 0.8,
            release_secs: 0.001,
        });
        synth.set_damper(true);
        synth.all_notes_off();
        // With the pedal still latched this note-off would be held back.
        synth.note_on(60, 100, NoteSource::Live, None);
        synth.note_off(60, NoteSource::Live, None);
        let (mut left, mut right) = ([0.0_f32; 512], [0.0_f32; 512]);
        for _ in 0..4 {
            synth.render_add(&mut left, &mut right, 512);
        }
        assert_eq!(synth.active_voice_count(), 0);
    }

    #[test]
    fn repeated_notes_under_sustain_release_cleanly() {
        // Audit #10: the old per-pitch sustain arrays leaked every earlier
        // repeated note; the per-voice flag must release all of them.
        let mut synth = Synth::new(48_000);
        synth.set_adsr(AdsrParams {
            attack_secs: 0.001,
            decay_secs: 0.001,
            sustain_level: 0.8,
            release_secs: 0.002,
        });
        synth.control_change(64, 127, NoteSource::Sequencer);
        let (mut left, mut right) = ([0.0_f32; 256], [0.0_f32; 256]);
        for id in 0..4_u64 {
            synth.note_on(60, 100, NoteSource::Sequencer, Some(id));
            synth.render_add(&mut left, &mut right, 256);
            synth.note_off(60, NoteSource::Sequencer, Some(id));
            left.fill(0.0);
            right.fill(0.0);
        }
        // Pedal up while the last note is still held, then its own note-off.
        synth.control_change(64, 0, NoteSource::Sequencer);
        synth.note_off(60, NoteSource::Sequencer, Some(3));
        for _ in 0..8 {
            left.fill(0.0);
            right.fill(0.0);
            synth.render_add(&mut left, &mut right, 256);
        }
        assert_eq!(synth.active_voice_count(), 0);
    }

    #[test]
    fn polyphonic_synth_produces_audio_and_clears_after_release() {
        let mut synth = Synth::new(48_000);
        synth.set_adsr(AdsrParams {
            attack_secs: 0.005,
            decay_secs: 0.05,
            sustain_level: 0.6,
            release_secs: 0.02,
        });

        synth.note_on(60, 100, NoteSource::Live, None);
        synth.note_on(64, 100, NoteSource::Live, None);
        synth.note_on(67, 100, NoteSource::Live, None);
        assert_eq!(synth.active_voice_count(), 3);

        let mut left = [0.0_f32; 512];
        let mut right = [0.0_f32; 512];
        synth.render_add(&mut left, &mut right, 512);

        let peak = left.iter().fold(0.0_f32, |acc, &x| acc.max(x.abs()));
        assert!(peak > 0.01, "expected audible synth output, got {peak}");

        synth.release_source(NoteSource::Live);
        for _ in 0..20 {
            left.fill(0.0);
            right.fill(0.0);
            synth.render_add(&mut left, &mut right, 512);
        }
        assert_eq!(synth.active_voice_count(), 0);
    }

    #[test]
    fn overlapping_same_pitch_sequencer_notes_release_independently_by_note_id() {
        let mut synth = Synth::new(48_000);
        synth.set_adsr(AdsrParams {
            attack_secs: 0.002,
            decay_secs: 0.01,
            sustain_level: 0.8,
            release_secs: 0.005,
        });

        synth.note_on(60, 100, NoteSource::Sequencer, Some(1));
        synth.note_on(60, 100, NoteSource::Sequencer, Some(2));
        assert_eq!(synth.active_voice_count(), 2);

        // Release note 1 only and advance past its 5 ms release tail.
        synth.note_off(60, NoteSource::Sequencer, Some(1));
        let mut left = [0.0_f32; 512];
        let mut right = [0.0_f32; 512];
        for _ in 0..4 {
            left.fill(0.0);
            right.fill(0.0);
            synth.render_add(&mut left, &mut right, 512);
        }

        // Note 2 must still be actively sustaining on pitch 60.
        assert_eq!(synth.active_voice_count(), 1);
        let peak = left.iter().fold(0.0_f32, |acc, &x| acc.max(x.abs()));
        assert!(peak > 0.05, "expected sustaining second note, got {peak}");

        // Now release note 2 and verify clean silence.
        synth.note_off(60, NoteSource::Sequencer, Some(2));
        for _ in 0..4 {
            left.fill(0.0);
            right.fill(0.0);
            synth.render_add(&mut left, &mut right, 512);
        }
        assert_eq!(synth.active_voice_count(), 0);
    }

    #[test]
    fn voice_stealing_remains_declicked_when_exceeding_max_voices() {
        let mut synth = Synth::new(48_000);
        let mut left = [0.0_f32; 256];
        let mut right = [0.0_f32; 256];

        for n in 0..MAX_VOICES {
            synth.note_on((36 + n as u8).min(127), 110, NoteSource::Live, None);
        }
        synth.render_add(&mut left, &mut right, 256);
        let prev_end = left[255];

        // Trigger one more voice to force stealing an active voice.
        synth.note_on(84, 110, NoteSource::Live, None);
        left.fill(0.0);
        right.fill(0.0);
        synth.render_add(&mut left, &mut right, 256);

        let jump = (left[0] - prev_end).abs();
        assert!(
            jump < 0.25,
            "voice stealing produced excessive sample discontinuity: {jump}"
        );
    }
}
