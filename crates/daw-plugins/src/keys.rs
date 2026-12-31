//! OverDAW FM Keys: an eight-voice, two-operator FM synth tuned for electric pianos and bells.

use std::f32::consts::TAU;

use clack_plugin::plugin::features::{INSTRUMENT, STEREO, SYNTHESIZER};

use crate::dsp::{Declick, Smoothed, db_to_gain, decay_coefficient, midi_to_hz};
use crate::framework::{Kernel, ParamSpec, PluginInfo, Unit};

const RATIO: usize = 0;
const BRIGHTNESS: usize = 1;
const MOD_DECAY: usize = 2;
const ATTACK: usize = 3;
const DECAY: usize = 4;
const SUSTAIN: usize = 5;
const RELEASE: usize = 6;
const VELOCITY: usize = 7;
const DETUNE: usize = 8;
const LEVEL: usize = 9;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "Ratio", 1.0, 8.0, 1.0, Unit::Multiplier).stepped(),
    ParamSpec::new(1, "Brightness", 0.0, 1.0, 0.45, Unit::Percent),
    ParamSpec::new(2, "Tine Decay", 0.05, 4.0, 0.7, Unit::Seconds),
    ParamSpec::new(3, "Attack", 1.0, 2000.0, 2.0, Unit::Milliseconds),
    ParamSpec::new(4, "Decay", 0.05, 8.0, 1.8, Unit::Seconds),
    ParamSpec::new(5, "Sustain", 0.0, 1.0, 0.3, Unit::Percent),
    ParamSpec::new(6, "Release", 5.0, 5000.0, 380.0, Unit::Milliseconds),
    ParamSpec::new(7, "Velocity", 0.0, 1.0, 0.7, Unit::Percent),
    ParamSpec::new(8, "Detune", 0.0, 25.0, 5.0, Unit::Cents),
    ParamSpec::new(9, "Level", -24.0, 6.0, -4.0, Unit::Decibels),
];

const VOICES: usize = 32;
const MAX_INDEX: f32 = 6.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Idle,
    Attack,
    Decay,
    Release,
}

#[derive(Clone, Copy)]
struct Voice {
    key: u8,
    note_id: Option<u32>,
    stage: Stage,
    age: u64,
    velocity: f32,
    freq: f32,
    env: f32,
    tine: f32,
    phase_mod: f32,
    phase_l: f32,
    phase_r: f32,
    /// What the voice last added to the mix, to round it off if it is stolen.
    last: [f32; 2],
}

impl Voice {
    const IDLE: Self = Self {
        key: 0,
        note_id: None,
        stage: Stage::Idle,
        age: 0,
        velocity: 0.0,
        freq: 0.0,
        env: 0.0,
        tine: 0.0,
        phase_mod: 0.0,
        phase_l: 0.0,
        phase_r: 0.0,
        last: [0.0; 2],
    };
}

pub struct FmKeys {
    sample_rate: f32,
    voices: [Voice; VOICES],
    clock: u64,
    bend: f32,
    bend_smooth: Smoothed,
    level_smooth: Smoothed,
    declick: Declick,
}

impl FmKeys {
    fn pick_voice(&self, key: u8, note_id: Option<u32>) -> usize {
        if let Some(index) = self
            .voices
            .iter()
            .position(|v| v.stage != Stage::Idle && v.key == key && v.note_id == note_id)
        {
            return index;
        }
        if let Some(index) = self.voices.iter().position(|v| v.stage == Stage::Idle) {
            return index;
        }
        // Steal the quietest released voice, or failing that the oldest held one.
        let released = self
            .voices
            .iter()
            .enumerate()
            .filter(|(_, v)| v.stage == Stage::Release)
            .min_by(|a, b| a.1.env.total_cmp(&b.1.env))
            .map(|(index, _)| index);
        released.unwrap_or_else(|| {
            self.voices
                .iter()
                .enumerate()
                .min_by_key(|(_, v)| v.age)
                .map_or(0, |(index, _)| index)
        })
    }
}

impl Kernel for FmKeys {
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.fm-keys",
        name: "OverDAW FM Keys",
        description: "Eight-voice FM electric piano and bell synth",
        features: &[INSTRUMENT, SYNTHESIZER, STEREO],
        instrument: true,
        has_sidechain: false,
        params: PARAMS,
    };

    fn new(sample_rate: f32, _max_frames: usize) -> Self {
        Self {
            sample_rate,
            voices: [Voice::IDLE; VOICES],
            clock: 0,
            bend: 0.0,
            bend_smooth: Smoothed::new(0.01, sample_rate),
            level_smooth: Smoothed::new(0.02, sample_rate),
            declick: Declick::default(),
        }
    }

    fn reset(&mut self) {
        self.voices = [Voice::IDLE; VOICES];
        self.bend = 0.0;
        self.bend_smooth.reset();
        self.level_smooth.reset();
        self.declick = Declick::default();
    }

    fn note_on(&mut self, key: u8, velocity: f32) {
        self.note_on_with_id(key, velocity, None);
    }

    fn note_on_with_id(&mut self, key: u8, velocity: f32, note_id: Option<u32>) {
        let index = self.pick_voice(key, note_id);
        self.clock += 1;
        let previous = self.voices[index];
        let retrigger =
            previous.stage != Stage::Idle && previous.key == key && previous.note_id == note_id;
        if previous.stage != Stage::Idle && !retrigger {
            self.declick.cut(previous.last, self.sample_rate);
        }
        self.voices[index] = Voice {
            key,
            note_id,
            stage: Stage::Attack,
            age: self.clock,
            velocity: velocity.clamp(0.0, 1.0),
            freq: midi_to_hz(f32::from(key)),
            // Keep the current level on retrigger so repeated notes don't click.
            env: if retrigger { previous.env } else { 0.0 },
            tine: 1.0,
            phase_mod: if retrigger { previous.phase_mod } else { 0.0 },
            phase_l: if retrigger { previous.phase_l } else { 0.0 },
            phase_r: if retrigger { previous.phase_r } else { 0.25 },
            last: if retrigger { previous.last } else { [0.0; 2] },
        };
    }

    fn note_off(&mut self, key: u8) {
        self.note_off_with_id(key, None);
    }

    fn note_off_with_id(&mut self, key: u8, note_id: Option<u32>) {
        for voice in self.voices.iter_mut().filter(|v| {
            v.key == key
                && note_id.is_none_or(|id| v.note_id == Some(id))
                && matches!(v.stage, Stage::Attack | Stage::Decay)
        }) {
            voice.stage = Stage::Release;
        }
    }

    fn pitch_bend(&mut self, semitones: f32) {
        self.bend = semitones;
    }

    fn tail_frames(&self, params: &[f32]) -> u32 {
        // Release is an exponential decay calibrated to -60 dB over the
        // Release parameter (see `decay_coefficient`), so voices rung
        // out at song end need exactly that many frames of tail.
        let release_secs = params.get(RELEASE).copied().unwrap_or(0.38) * 0.001;
        (release_secs * self.sample_rate).ceil() as u32
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        let sr = self.sample_rate;
        let ratio = params[RATIO].round().max(1.0);
        let brightness = params[BRIGHTNESS];
        let attack_step = 1.0 / (params[ATTACK] * 0.001 * sr).max(1.0);
        let decay_coef = decay_coefficient(params[DECAY], sr);
        let sustain = params[SUSTAIN];
        let release_coef = decay_coefficient(params[RELEASE] * 0.001, sr);
        let tine_coef = decay_coefficient(params[MOD_DECAY], sr);
        let sensitivity = params[VELOCITY];
        let detune = 2.0_f32.powf(params[DETUNE] / 2400.0);
        let level_target = db_to_gain(params[LEVEL]) * 0.3;
        let declick_decay = Declick::decay(sr);

        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let bend = 2.0_f32.powf(self.bend_smooth.next(self.bend) / 12.0);
            let level = self.level_smooth.next(level_target);
            let [mut sum_l, mut sum_r] = self.declick.next(declick_decay);
            for voice in self.voices.iter_mut().filter(|v| v.stage != Stage::Idle) {
                match voice.stage {
                    Stage::Attack => {
                        voice.env += attack_step;
                        if voice.env >= 1.0 {
                            voice.env = 1.0;
                            voice.stage = Stage::Decay;
                        }
                    }
                    Stage::Decay => voice.env = sustain + (voice.env - sustain) * decay_coef,
                    Stage::Release => {
                        voice.env *= release_coef;
                        if voice.env < 1e-4 {
                            voice.stage = Stage::Idle;
                            continue;
                        }
                    }
                    Stage::Idle => {}
                }
                let velocity_gain = 1.0 - sensitivity + sensitivity * voice.velocity;
                // Harder hits and higher brightness drive the modulator further ("bark").
                let index = brightness
                    * MAX_INDEX
                    * (0.35 + 0.65 * voice.velocity)
                    * (0.15 + 0.85 * voice.tine);
                voice.tine *= tine_coef;

                let freq = voice.freq * bend / sr;
                voice.phase_mod = (voice.phase_mod + freq * ratio).fract();
                voice.phase_l = (voice.phase_l + freq * detune).fract();
                voice.phase_r = (voice.phase_r + freq / detune).fract();
                let modulation = (voice.phase_mod * TAU).sin() * index;
                let gain = voice.env * velocity_gain;
                // Low notes lean left, high notes right, like sitting at a keyboard.
                let pan = ((f32::from(voice.key) - 64.0) / 64.0).clamp(-1.0, 1.0) * 0.25;
                voice.last = [
                    (voice.phase_l * TAU + modulation).sin() * gain * (1.0 - pan.max(0.0)),
                    (voice.phase_r * TAU + modulation).sin() * gain * (1.0 + pan.min(0.0)),
                ];
                sum_l += voice.last[0];
                sum_r += voice.last[1];
            }
            *l = (sum_l * level).tanh();
            *r = (sum_r * level).tanh();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_same_key_ids_release_independently() {
        let mut keys = FmKeys::new(48_000.0, 512);
        keys.note_on_with_id(60, 1.0, Some(1));
        keys.note_on_with_id(60, 1.0, Some(2));
        assert_eq!(
            keys.voices
                .iter()
                .filter(|voice| voice.stage != Stage::Idle && voice.key == 60)
                .count(),
            2,
            "distinct IDs must take distinct voices"
        );

        keys.note_off_with_id(60, Some(1));
        assert!(
            keys.voices
                .iter()
                .any(|voice| voice.note_id == Some(2) && voice.stage != Stage::Release),
            "the first note-off must not release the second ID"
        );
        keys.note_off_with_id(60, Some(2));
        assert!(
            keys.voices
                .iter()
                .filter(|voice| voice.note_id == Some(2))
                .all(|voice| voice.stage == Stage::Release)
        );
    }

    #[test]
    fn stealing_a_held_voice_does_not_click() {
        let mut params: Vec<f32> = PARAMS.iter().map(|s| s.default as f32).collect();
        params[BRIGHTNESS] = 0.;
        params[SUSTAIN] = 1.;
        params[VELOCITY] = 1.;
        params[LEVEL] = 0.;
        // Steal at different points of the low note's cycle.
        for held in (4_800..5_600).step_by(80) {
            let mut keys = FmKeys::new(48_000., 512);
            // The oldest note is the only one heard, and the one stolen.
            keys.note_on_with_id(36, 1., Some(0));
            for id in 1..VOICES as u32 {
                keys.note_on_with_id(60, 0., Some(id));
            }
            let (mut l, mut r) = (vec![0.; held + 960], vec![0.; held + 960]);
            assert_no_alloc::assert_no_alloc(|| {
                keys.render(&params, &mut l[..held], &mut r[..held]);
                keys.note_on_with_id(72, 0., Some(VOICES as u32));
                keys.render(&params, &mut l[held..], &mut r[held..]);
            });
            assert!(l[..held].iter().any(|s| s.abs() > 0.2), "it was sounding");
            for out in [&l, &r] {
                let step = out[held - 1..]
                    .windows(2)
                    .map(|w| (w[1] - w[0]).abs())
                    .fold(0., f32::max);
                assert!(step < 0.02, "stolen after {held} frames: {step}");
                assert!(out[held + 720..].iter().all(|&s| s == 0.), "then silent");
            }
        }
    }
}
