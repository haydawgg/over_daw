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
    channel: u8,
    pressure: f32,
    key_pressure: f32,
    timbre: f32,
    bend: f64,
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
            channel: 0,
            pressure: 0.,
            key_pressure: 0.,
            timbre: 0.,
            bend: 1.,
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

#[derive(Clone, Copy, Default)]
struct Expression {
    pressure: u8,
    slide: Option<u8>,
    bend: i16,
    rpn_hi: Option<u8>,
    rpn_lo: Option<u8>,
    range: Option<u8>,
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
    /// Sustain pedal state per (source, channel): MPE member channels hold
    /// and release their own damper independently.
    damper: [[bool; 16]; 2],
    live_bend_ratio: f64,
    seq_bend_ratio: f64,
    trigger_counter: u64,
    pub(crate) zone: daw_core::model::MpeZone,
    expression: [[Expression; 16]; 2],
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
            damper: [[false; 16]; 2],
            live_bend_ratio: 1.0,
            seq_bend_ratio: 1.0,
            trigger_counter: 0,
            zone: Default::default(),
            expression: Default::default(),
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
                voice.phase_inc =
                    (midi_note_to_freq(voice.pitch) * ratio * voice.bend * inv_sr).min(0.49);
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
        if self.zone != patch.mpe {
            self.zone = patch.mpe;
            self.refresh_expression(NoteSource::Live);
            self.refresh_expression(NoteSource::Sequencer);
        }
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
        self.note_on_channel(pitch, velocity, source, note_id, None);
    }

    pub(crate) fn note_on_channel(
        &mut self,
        pitch: u8,
        velocity: u8,
        source: NoteSource,
        note_id: Option<u64>,
        channel: Option<u8>,
    ) {
        let channel = channel.unwrap_or(self.zone.manager()).min(15);
        let (bend, pressure, timbre) = self.expression_for(source, channel);
        let pitch = pitch.min(127);
        let resolved_note_id = note_id.unwrap_or_else(|| u64::from(pitch));
        let vel = velocity.clamp(1, 127);
        let velocity_gain = f32::from(vel) / 127.0;
        let mut phase_inc = midi_note_to_freq(pitch) * bend / f64::from(self.sample_rate);
        match source {
            NoteSource::Live => phase_inc *= self.live_bend_ratio,
            NoteSource::Sequencer => phase_inc *= self.seq_bend_ratio,
        }
        phase_inc = phase_inc.min(0.49);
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
                    NoteSource::Live => v.pitch == pitch && v.channel == channel,
                }
        });
        if let Some(idx) = existing_idx {
            let v = &mut self.voices[idx];
            v.pitch = pitch;
            v.note_id = resolved_note_id;
            v.velocity_gain = velocity_gain;
            v.channel = channel;
            v.pressure = pressure;
            v.key_pressure = 0.;
            v.timbre = timbre;
            v.bend = bend;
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
        v.channel = channel;
        v.pressure = pressure;
        v.key_pressure = 0.;
        v.timbre = timbre;
        v.bend = bend;
        v.source = source;
        v.age = age;
        v.phase_inc = phase_inc;
        v.release_start_level = 0.0;
        v.stage = EnvStage::Attack;
        v.sustained = false;
    }

    /// Releases active voices matching `(source, note_id)` for sequencer or `(source, pitch)` for live.
    pub fn note_off(&mut self, pitch: u8, source: NoteSource, note_id: Option<u64>) {
        self.note_off_channel(pitch, source, note_id, None);
    }

    pub(crate) fn note_off_channel(
        &mut self,
        pitch: u8,
        source: NoteSource,
        note_id: Option<u64>,
        channel: Option<u8>,
    ) {
        let pitch = pitch.min(127);
        let damper_channel = channel.unwrap_or(self.zone.manager()).min(15) as usize;
        let damper = self.damper[source as usize][damper_channel];
        if damper {
            for v in &mut self.voices {
                if !v.active || v.source != source || v.stage == EnvStage::Idle {
                    continue;
                }
                let matches = match (source, note_id) {
                    (NoteSource::Sequencer, Some(id)) => v.note_id == id,
                    _ => v.pitch == pitch && channel.is_none_or(|ch| v.channel == ch),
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
                _ => v.pitch == pitch && channel.is_none_or(|ch| v.channel == ch),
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
        self.expression[source as usize] = Default::default();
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
            self.damper[NoteSource::Sequencer as usize].fill(false);
            self.seq_bend_ratio = 1.0;
        }
    }

    /// Releases active sequencer voices unless `keep(voice.note_id, voice.pitch)` returns `true`.
    pub fn release_sequencer_voices_except(&mut self, keep: impl FnMut(u64, u8) -> bool) {
        self.release_sequencer_voices(true, keep);
    }

    /// The same for voices whose note is still held: one that only the
    /// sustain pedal keeps sounding is left for the pedal.
    pub(crate) fn release_held_sequencer_voices_except(
        &mut self,
        keep: impl FnMut(u64, u8) -> bool,
    ) {
        self.release_sequencer_voices(false, keep);
    }

    fn release_sequencer_voices(&mut self, sustained: bool, mut keep: impl FnMut(u64, u8) -> bool) {
        for v in &mut self.voices {
            if v.active
                && v.source == NoteSource::Sequencer
                && v.stage != EnvStage::Release
                && v.stage != EnvStage::Idle
                && (sustained || !v.sustained)
                && !keep(v.note_id, v.pitch)
            {
                v.sustained = false;
                v.release_start_level = v.env_level.max(1e-5);
                v.stage = EnvStage::Release;
            }
        }
    }

    fn release_sustained_for(&mut self, source: NoteSource, channel: Option<u8>) {
        for v in &mut self.voices {
            if v.active
                && v.source == source
                && v.sustained
                && channel.is_none_or(|ch| v.channel == ch.min(15))
            {
                v.sustained = false;
                if v.stage != EnvStage::Release && v.stage != EnvStage::Idle {
                    v.release_start_level = v.env_level.max(1e-5);
                    v.stage = EnvStage::Release;
                }
            }
        }
    }

    fn set_damper_channel(&mut self, source: NoteSource, channel: Option<u8>, pressed: bool) {
        match channel {
            Some(ch) => {
                let ch = ch.min(15);
                self.damper[source as usize][usize::from(ch)] = pressed;
                if !pressed {
                    self.release_sustained_for(source, Some(ch));
                }
            }
            None => {
                self.damper[source as usize].fill(pressed);
                if !pressed {
                    self.release_sustained_for(source, None);
                }
            }
        }
    }

    /// Live sustain pedal (CC 64 from a keyboard): only live voices are held.
    pub fn set_damper(&mut self, pressed: bool) {
        self.set_damper_channel(NoteSource::Live, None, pressed);
    }

    /// Sequencer sustain pedal (CC 64 from clip automation): only sequencer
    /// voices are held, so stopping playback never strands a live key.
    pub fn set_sequencer_damper(&mut self, pressed: bool) {
        self.set_damper_channel(NoteSource::Sequencer, None, pressed);
    }

    fn expression_for(&self, source: NoteSource, channel: u8) -> (f64, f32, f32) {
        let row = &self.expression[source as usize];
        let e = row[channel as usize];
        let member = self.zone.member(channel);
        let manager = if member {
            row[self.zone.manager() as usize]
        } else {
            Expression::default()
        };
        let bend = if member && e.bend != 0 {
            let span = e.range.unwrap_or(self.zone.bend_semitones).min(96);
            2f64.powf(f64::from(e.bend) * f64::from(span) / (8192. * 12.))
        } else {
            1.
        };
        let pressure = f32::from(e.pressure.max(manager.pressure)) / 127.;
        let slide = if member {
            (f32::from(e.slide.or(manager.slide).unwrap_or(64)) - 64.) / 64.
        } else {
            0.
        };
        (bend, pressure, slide)
    }

    fn refresh_expression(&mut self, source: NoteSource) {
        let global = match source {
            NoteSource::Live => self.live_bend_ratio,
            NoteSource::Sequencer => self.seq_bend_ratio,
        };
        for i in 0..MAX_VOICES {
            let v = &self.voices[i];
            if !v.active || v.source != source || v.stage == EnvStage::Release {
                continue;
            }
            let (bend, pressure, timbre) = self.expression_for(source, v.channel);
            let v = &mut self.voices[i];
            v.bend = bend;
            v.phase_inc = (midi_note_to_freq(v.pitch) * global * bend
                / f64::from(self.sample_rate))
            .min(0.49);
            v.pressure = pressure;
            v.timbre = timbre;
        }
    }

    pub(crate) fn pressure(
        &mut self,
        source: NoteSource,
        channel: Option<u8>,
        pitch: Option<u8>,
        value: u8,
    ) {
        let ch = channel.unwrap_or(self.zone.manager()).min(15);
        if let Some(pitch) = pitch {
            for v in &mut self.voices {
                if v.active && v.source == source && v.channel == ch && v.pitch == pitch {
                    v.key_pressure = f32::from(value.min(127)) / 127.;
                }
            }
        } else {
            self.expression[source as usize][ch as usize].pressure = value.min(127);
            self.refresh_expression(source);
        }
    }

    pub(crate) fn channel_cc(
        &mut self,
        cc: u8,
        value: u8,
        source: NoteSource,
        channel: Option<u8>,
    ) {
        let ch = channel.unwrap_or(self.zone.manager()).min(15);
        let e = &mut self.expression[source as usize][ch as usize];
        match cc {
            101 => e.rpn_hi = Some(value),
            100 => e.rpn_lo = Some(value),
            6 if (e.rpn_hi, e.rpn_lo) == (Some(0), Some(0)) => e.range = Some(value.min(96)),
            74 if self.zone.members != 0 => e.slide = Some(value),
            64 => {
                self.set_damper_channel(source, Some(ch), value >= 64);
            }
            121 => {
                *e = Expression::default();
                for v in &mut self.voices {
                    if v.active && v.source == source && v.channel == ch {
                        v.key_pressure = 0.;
                    }
                }
                self.set_damper_channel(source, Some(ch), false);
                if ch == self.zone.manager() {
                    self.pitch_bend(0, source);
                }
            }
            _ => {
                self.control_change(cc, value, source);
                return;
            }
        }
        self.refresh_expression(source);
    }

    pub(crate) fn bend_range(&self, source: NoteSource, channel: Option<u8>) -> u8 {
        let ch = channel.unwrap_or(self.zone.manager()).min(15);
        self.expression[source as usize][ch as usize]
            .range
            .unwrap_or(if self.zone.member(ch) {
                self.zone.bend_semitones
            } else {
                2
            })
            .min(96)
    }

    pub(crate) fn channel_bend(&mut self, bend: i16, source: NoteSource, channel: Option<u8>) {
        if let Some(ch) = channel.filter(|ch| self.zone.member(*ch)) {
            self.expression[source as usize][ch as usize].bend = bend;
            self.refresh_expression(source);
        } else {
            self.pitch_bend(bend, source);
        }
    }

    fn bend_ratio(&self, bend: i16, source: NoteSource) -> f64 {
        let range = self.bend_range(source, None);
        2.0_f64.powf(f64::from(bend) * f64::from(range) / (8192.0 * 12.0))
    }

    pub fn set_live_bend(&mut self, bend: i16) {
        self.live_bend_ratio = self.bend_ratio(bend, NoteSource::Live);
        for v in &mut self.voices {
            if v.active && v.source == NoteSource::Live {
                v.phase_inc = (midi_note_to_freq(v.pitch) * self.live_bend_ratio * v.bend
                    / f64::from(self.sample_rate))
                .min(0.49);
            }
        }
    }

    /// Sequencer pitch bend: retunes sounding sequencer voices, leaves live alone.
    pub fn set_sequencer_bend(&mut self, bend: i16) {
        self.seq_bend_ratio = self.bend_ratio(bend, NoteSource::Sequencer);
        for v in &mut self.voices {
            if v.active && v.source == NoteSource::Sequencer {
                v.phase_inc = (midi_note_to_freq(v.pitch) * self.seq_bend_ratio * v.bend
                    / f64::from(self.sample_rate))
                .min(0.49);
            }
        }
    }

    /// Applies a controller change for `source` (only CC 64 shapes the synth).
    pub fn control_change(&mut self, cc: u8, value: u8, source: NoteSource) {
        if cc == 64 {
            self.set_damper_channel(source, None, value >= 64);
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
        self.damper = [[false; 16]; 2];
        self.expression = Default::default();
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
        self.damper = [[false; 16]; 2];
        self.expression = Default::default();
        self.live_bend_ratio = 1.0;
        self.seq_bend_ratio = 1.0;
        self.voices = [Voice::empty(); MAX_VOICES];
        self.trigger_counter = 0;
        self.smoothed_sustain = self.adsr.sustain_level;
    }

    /// Conservative native envelope remaining if transport stops now. A voice
    /// already releasing contributes only its remaining level, not a full ADSR.
    pub(crate) fn pending_release_frames(&self) -> u64 {
        let duration = (self.adsr.release_secs * self.sample_rate as f32).max(1.);
        self.voices
            .iter()
            .filter(|v| v.active && v.stage != EnvStage::Idle)
            .map(|v| {
                let start = if v.stage == EnvStage::Release {
                    v.release_start_level
                } else {
                    v.env_level.max(1e-5)
                };
                // Bound each rounded f32 subtraction conservatively, including
                // multi-second patches rendered at high rates; the level only falls.
                let step = (start / duration).max(1e-9);
                let min_step =
                    f64::from(step) - f64::from(v.env_level) * f64::from(f32::EPSILON) * 0.5;
                (f64::from(v.env_level) / min_step).ceil() as u64
            })
            .max()
            .unwrap_or(0)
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
            // Earlier releases can change the voice-slot order of later chords.
            // Accumulate with guard bits so intermediate rounding doesn't leak
            // those changes into an otherwise identical verse.
            let mut mix = 0.0_f64;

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
                    let tone = if voice.timbre != 0. && voice.phase_inc < 0.24 {
                        osc as f32 + 0.28 * voice.timbre * (voice.phase * TAU * 2.).sin() as f32
                    } else {
                        osc as f32
                    };
                    tone * voice.env_level
                        * voice.velocity_gain
                        * voice_gain
                        * (1. + 0.5 * voice.pressure.max(voice.key_pressure))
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

                mix += f64::from(out);
            }

            let mix = mix as f32;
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
    fn simultaneous_chord_is_stable_across_voice_slot_orders() {
        let render = |pitches: [u8; 5]| {
            let mut synth = Synth::new(48_000);
            for pitch in pitches {
                synth.note_on(pitch, 88, NoteSource::Sequencer, Some(u64::from(pitch)));
            }
            let (mut left, mut right) = ([0.0; 4096], [0.0; 4096]);
            synth.render_add(&mut left, &mut right, 4096);
            assert!(left.iter().any(|&x| x != 0.));
            assert_eq!(left, right);
            left
        };
        let a = render([45, 57, 60, 64, 67]);
        let b = render([64, 60, 45, 67, 57]);
        assert!(a == b);
    }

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

#[cfg(test)]
mod expression_tests {
    use super::*;
    #[test]
    fn key_pressure_survives_expression_until_key_reuse_or_reset() {
        let mut s = Synth::new(48000);
        s.zone.members = 3;
        let src = NoteSource::Live;
        s.note_on_channel(60, 100, src, None, Some(1));
        s.pressure(src, Some(1), Some(60), 127);
        s.channel_bend(2048, src, Some(2));
        s.channel_cc(74, 120, src, Some(1));
        assert_eq!(s.voices[0].key_pressure, 1.);
        s.channel_cc(121, 0, src, Some(1));
        assert_eq!(s.voices[0].key_pressure, 0.);
        s.pressure(src, Some(1), Some(60), 127);
        s.note_on_channel(60, 100, src, None, Some(1));
        assert_eq!(s.voices[0].key_pressure, 0.);
        for (cc, value) in [(101, 0), (100, 0), (6, 24)] {
            s.channel_cc(cc, value, src, Some(0));
        }
        s.channel_bend(4096, src, Some(0));
        assert_eq!(s.live_bend_ratio, 2.);
    }
    #[test]
    fn upper_and_lower_zone_pressure_bend_and_slide_are_independent() {
        for upper in [false, true] {
            let mut s = Synth::new(48000);
            s.zone.members = 4;
            s.zone.upper = upper;
            let (a, b) = if upper { (14, 13) } else { (1, 2) };
            let src = NoteSource::Live;
            for ch in [a, b] {
                s.note_on_channel(60, 100, src, None, Some(ch));
            }
            s.channel_bend(2048, src, Some(a));
            s.pressure(src, Some(b), None, 127);
            s.channel_cc(74, 110, src, Some(b));
            assert_eq!(s.active_voice_count(), 2);
            assert!((s.voices[0].phase_inc / s.voices[1].phase_inc - 2.).abs() < 1e-7);
            assert_eq!(s.voices[0].pressure, 0.);
            assert_eq!(s.voices[1].pressure, 1.);
            assert!(s.voices[1].timbre > 0.);
            s.note_off_channel(60, src, None, Some(a));
            assert_eq!(s.voices[0].stage, EnvStage::Release);
            assert_ne!(s.voices[1].stage, EnvStage::Release);
        }
    }
}
