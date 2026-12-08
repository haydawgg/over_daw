//! OverDAW Sampler: a polyphonic chromatic sampler over a PCM payload.
//!
//! The sample itself travels in the plug-in's extra state section (see
//! [`pack_sample_state`]): hosts load it through the normal state mechanism,
//! the framework hands it to the kernel at activation, and `process` only
//! ever reads the pre-allocated buffer — zero allocation on the audio thread.

use clack_plugin::plugin::features::{INSTRUMENT, SAMPLER, STEREO};

use crate::dsp::{Svf, db_to_gain};
use crate::framework::{Kernel, ParamSpec, PluginInfo, Unit};

const ROOT_KEY: usize = 0;
const TUNE: usize = 1;
const START: usize = 2;
const END: usize = 3;
const LOOP: usize = 4;
const ONE_SHOT: usize = 5;
const ATTACK: usize = 6;
const DECAY: usize = 7;
const SUSTAIN: usize = 8;
const RELEASE: usize = 9;
const CUTOFF: usize = 10;
const RESONANCE: usize = 11;
const LEVEL: usize = 12;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "Root Key", 0.0, 127.0, 60.0, Unit::Plain).stepped(),
    ParamSpec::new(1, "Tune", -100.0, 100.0, 0.0, Unit::Cents),
    ParamSpec::new(2, "Start", 0.0, 1.0, 0.0, Unit::Percent),
    ParamSpec::new(3, "End", 0.0, 1.0, 1.0, Unit::Percent),
    ParamSpec::new(4, "Loop", 0.0, 1.0, 0.0, Unit::Percent).stepped(),
    ParamSpec::new(5, "One-Shot", 0.0, 1.0, 0.0, Unit::Percent).stepped(),
    ParamSpec::new(6, "Attack", 0.0, 1.0, 0.005, Unit::Seconds),
    ParamSpec::new(7, "Decay", 0.01, 2.0, 0.2, Unit::Seconds),
    ParamSpec::new(8, "Sustain", 0.0, 1.0, 0.8, Unit::Percent),
    ParamSpec::new(9, "Release", 0.01, 2.0, 0.25, Unit::Seconds),
    ParamSpec::new(10, "Filter Cutoff", 40.0, 20000.0, 18000.0, Unit::Hertz),
    ParamSpec::new(11, "Filter Res", 0.0, 0.9, 0.2, Unit::Plain),
    ParamSpec::new(12, "Level", -24.0, 6.0, 0.0, Unit::Decibels),
];

/// Magic prefix of a packed sample payload (inside the extra state section).
pub const SAMPLE_MAGIC: &[u8; 4] = b"ODS1";
/// Upper bound on sample frames accepted from a state blob (~85 s at 48 kHz stereo).
const MAX_SAMPLE_FRAMES: usize = 4_000_000;
const MAX_VOICES: usize = 12;

/// Packs decoded stereo PCM into the sampler's extra-state payload format:
/// magic, sample rate (u32 LE), frame count (u32 LE), interleaved f32 LE.
#[must_use]
pub fn pack_sample_state(sample_rate: u32, left: &[f32], right: &[f32]) -> Vec<u8> {
    let frames = left.len().min(right.len());
    let mut out = Vec::with_capacity(12 + frames * 8);
    out.extend_from_slice(SAMPLE_MAGIC);
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(frames as u32).to_le_bytes());
    for index in 0..frames {
        out.extend_from_slice(&left[index].to_le_bytes());
        out.extend_from_slice(&right[index].to_le_bytes());
    }
    out
}

/// Packs a sample into a complete framework state blob (`ODP1` params plus
/// an `ODX1` extra section holding [`pack_sample_state`]). Parameter values
/// are preserved from `existing_state` when it is a valid `ODP1` blob
/// (unknown/garbage input falls back to spec defaults), so loading a sample
/// never resets the sampler's other settings. This is the form hosts must
/// store as the plug-in's `state_blob` — a bare `ODS1` payload is rejected
/// by the framework loader.
#[must_use]
pub fn pack_full_state(
    existing_state: &[u8],
    sample_rate: u32,
    left: &[f32],
    right: &[f32],
) -> Vec<u8> {
    let mut existing: Vec<(u32, f64)> = Vec::new();
    if existing_state.len() >= 8 && &existing_state[..4] == b"ODP1" {
        let count = u32::from_le_bytes(existing_state[4..8].try_into().unwrap_or([0; 4])).min(1024)
            as usize;
        for index in 0..count {
            let offset = 8 + index * 12;
            if offset + 12 > existing_state.len() {
                break;
            }
            let id = u32::from_le_bytes(
                existing_state[offset..offset + 4]
                    .try_into()
                    .unwrap_or([0; 4]),
            );
            let value = f64::from_le_bytes(
                existing_state[offset + 4..offset + 12]
                    .try_into()
                    .unwrap_or([0; 8]),
            );
            existing.push((id, value));
        }
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"ODP1");
    out.extend_from_slice(&(PARAMS.len() as u32).to_le_bytes());
    for spec in PARAMS {
        let value = existing
            .iter()
            .find(|(id, _)| *id == spec.id)
            .map_or(spec.default, |(_, value)| *value);
        let value = if value.is_finite() {
            value.clamp(spec.min, spec.max)
        } else {
            spec.default
        };
        out.extend_from_slice(&spec.id.to_le_bytes());
        out.extend_from_slice(&value.to_le_bytes());
    }
    let sample = pack_sample_state(sample_rate, left, right);
    out.extend_from_slice(b"ODX1");
    out.extend_from_slice(&(sample.len() as u32).to_le_bytes());
    out.extend_from_slice(&sample);
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Idle,
    Attack,
    Decay,
    Sustain,
    Release,
}

#[derive(Clone)]
struct Voice {
    active: bool,
    key: u8,
    pos: f64,
    vel: f32,
    env: f32,
    stage: Stage,
    filter_l: Svf,
    filter_r: Svf,
}

impl Voice {
    fn new() -> Self {
        Self {
            active: false,
            key: 0,
            pos: 0.0,
            vel: 0.0,
            env: 0.0,
            stage: Stage::Idle,
            filter_l: Svf::default(),
            filter_r: Svf::default(),
        }
    }
}

/// Warm synthesized fallback (a decaying electric-bass pluck) so the sampler
/// sounds musical before any file is loaded.
fn fallback_pcm(sample_rate: f32) -> (u32, Box<[f32]>) {
    let frames = (sample_rate as usize).max(1);
    let mut pcm = vec![0.0_f32; frames * 2];
    let root = 55.0_f32; // A1
    for frame in 0..frames {
        let t = frame as f32 / sample_rate;
        let decay = (-3.0 * t).exp();
        let mut value = 0.0_f32;
        for (harmonic, gain) in [(1.0_f32, 0.6_f32), (2.0, 0.3), (3.0, 0.15), (4.0, 0.06)] {
            value += gain * (2.0 * std::f32::consts::PI * root * harmonic * t).sin();
        }
        let sample = value * decay * 0.7;
        pcm[frame * 2] = sample;
        pcm[frame * 2 + 1] = sample;
    }
    (sample_rate as u32, pcm.into_boxed_slice())
}

pub struct Sampler {
    sample_rate: f32,
    pcm: Box<[f32]>,
    pcm_rate: u32,
    voices: [Voice; MAX_VOICES],
    bend_semitones: f32,
}

impl Sampler {
    /// Interleaved PCM frame count currently loaded.
    pub fn frame_count(&self) -> usize {
        self.pcm.len() / 2
    }

    fn hermite(pcm: &[f32], frame: usize, frac: f64, channel: usize) -> f32 {
        let get = |index: isize| -> f32 {
            if index < 0 {
                return 0.0;
            }
            pcm.get(index as usize * 2 + channel)
                .copied()
                .unwrap_or(0.0)
        };
        let i = frame as isize;
        let (y0, y1, y2, y3) = (get(i - 1), get(i), get(i + 1), get(i + 2));
        let x = frac as f32;
        let c0 = y1;
        let c1 = 0.5 * (y2 - y0);
        let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
        let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
        ((c3 * x + c2) * x + c1) * x + c0
    }
}

impl Kernel for Sampler {
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.sampler",
        name: "OverDAW Sampler",
        description: "Polyphonic sampler: load any WAV/FLAC/MP3/OGG and play it chromatically",
        features: &[INSTRUMENT, SAMPLER, STEREO],
        instrument: true,
        has_sidechain: false,
        params: PARAMS,
    };

    fn new(sample_rate: f32, _max_frames: usize) -> Self {
        let (pcm_rate, pcm) = fallback_pcm(sample_rate);
        Self {
            sample_rate,
            pcm,
            pcm_rate,
            voices: std::array::from_fn(|_| Voice::new()),
            bend_semitones: 0.0,
        }
    }

    fn reset(&mut self) {
        for voice in &mut self.voices {
            voice.active = false;
            voice.stage = Stage::Idle;
            voice.env = 0.0;
            voice.filter_l.reset();
            voice.filter_r.reset();
        }
        self.bend_semitones = 0.0;
    }

    fn load_extra(&mut self, data: &[u8]) {
        if data.len() < 12 || &data[..4] != SAMPLE_MAGIC {
            return;
        }
        let rate = u32::from_le_bytes(data[4..8].try_into().unwrap()).max(1);
        let frames = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;
        if frames == 0 || frames > MAX_SAMPLE_FRAMES {
            return;
        }
        let needed = 12 + frames * 8;
        if data.len() < needed {
            return;
        }
        let mut pcm = vec![0.0_f32; frames * 2];
        for (chunk, out) in data[12..needed]
            .as_chunks::<4>()
            .0
            .iter()
            .zip(pcm.iter_mut())
        {
            // Crafted/corrupt blobs must not poison voice filters forever.
            let value = f32::from_le_bytes(*chunk);
            *out = if value.is_finite() { value } else { 0.0 };
        }
        self.pcm = pcm.into_boxed_slice();
        self.pcm_rate = rate;
        self.reset();
    }

    fn note_on(&mut self, key: u8, velocity: f32) {
        let key = key.min(127);
        // Retrigger a voice already on this key.
        let target = self
            .voices
            .iter()
            .position(|voice| voice.active && voice.key == key)
            .or_else(|| self.voices.iter().position(|voice| !voice.active))
            .or_else(|| {
                self.voices
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| a.env.total_cmp(&b.env))
                    .map(|(index, _)| index)
            });
        if let Some(index) = target {
            let voice = &mut self.voices[index];
            voice.active = true;
            voice.key = key;
            // -1.0 = "not yet positioned": render() snaps to the Start frame
            // (Start is a render-time param the kernel does not see here).
            voice.pos = -1.0;
            voice.vel = velocity.clamp(0.0, 1.0);
            voice.env = 0.0;
            voice.stage = Stage::Attack;
            voice.filter_l.reset();
            voice.filter_r.reset();
        }
    }

    fn note_off(&mut self, key: u8) {
        // One-shot voices ignore note-off (handled in render via params, but
        // the stage transition is deferred there for the same reason).
        for voice in &mut self.voices {
            if voice.active && voice.key == key && voice.stage != Stage::Release {
                voice.stage = Stage::Release;
            }
        }
    }

    fn pitch_bend(&mut self, semitones: f32) {
        self.bend_semitones = semitones.clamp(-12.0, 12.0);
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        let frames_total = self.frame_count();
        if frames_total == 0 {
            return;
        }
        let root = params[ROOT_KEY].round().clamp(0.0, 127.0);
        let tune_semitones = params[TUNE] / 100.0;
        let start_frame = (params[START].clamp(0.0, 1.0) * frames_total as f32) as usize;
        let mut end_frame = (params[END].clamp(0.0, 1.0) * frames_total as f32) as usize;
        if end_frame <= start_frame {
            end_frame = (start_frame + 1).min(frames_total);
        }
        let looping = params[LOOP] >= 0.5;
        let one_shot = params[ONE_SHOT] >= 0.5;
        let attack = params[ATTACK].max(0.0);
        let decay = params[DECAY].max(0.001);
        let sustain_level = params[SUSTAIN].clamp(0.0, 1.0);
        let release = params[RELEASE].max(0.001);
        let cutoff = params[CUTOFF];
        let resonance = params[RESONANCE];
        let level = db_to_gain(params[LEVEL]);
        let dt = 1.0 / self.sample_rate.max(1.0);
        let rate_ratio =
            f64::from(self.pcm_rate.max(1)) / f64::from(self.sample_rate.max(1.0) as u32);

        for voice in &mut self.voices {
            if !voice.active {
                continue;
            }
            voice
                .filter_l
                .set(cutoff, 0.707 + resonance, self.sample_rate);
            voice
                .filter_r
                .set(cutoff, 0.707 + resonance, self.sample_rate);
        }

        for frame in 0..left.len().min(right.len()) {
            let mut mix_l = 0.0_f32;
            let mut mix_r = 0.0_f32;
            for voice in &mut self.voices {
                if !voice.active {
                    continue;
                }
                // Envelope.
                match voice.stage {
                    Stage::Attack => {
                        voice.env += dt / attack.max(0.0001);
                        if voice.env >= 1.0 {
                            voice.env = 1.0;
                            voice.stage = Stage::Decay;
                        }
                    }
                    Stage::Decay => {
                        voice.env += (sustain_level - voice.env) * (dt / decay).min(1.0);
                        if (voice.env - sustain_level).abs() < 0.001 {
                            voice.stage = Stage::Sustain;
                        }
                    }
                    Stage::Sustain => {}
                    Stage::Release => {
                        if one_shot {
                            voice.stage = Stage::Sustain;
                        } else {
                            voice.env -= dt / release;
                            if voice.env <= 0.0 {
                                voice.env = 0.0;
                                voice.active = false;
                                voice.stage = Stage::Idle;
                                continue;
                            }
                        }
                    }
                    Stage::Idle => {}
                }
                let semitones =
                    (f32::from(voice.key) - root) + tune_semitones + self.bend_semitones;
                let ratio = 2.0_f64.powf(f64::from(semitones) / 12.0) * rate_ratio;
                if voice.pos < 0.0 {
                    voice.pos = start_frame as f64;
                }
                let frame_index = voice.pos.floor() as usize;
                let frac = voice.pos - frame_index as f64;
                let raw_l = Self::hermite(&self.pcm, frame_index, frac, 0);
                let raw_r = Self::hermite(&self.pcm, frame_index, frac, 1);
                let env = voice.env * voice.vel * level;
                mix_l += voice.filter_l.process(raw_l).low * env.max(0.0);
                mix_r += voice.filter_r.process(raw_r).low * env.max(0.0);
                voice.pos += ratio;
                if voice.pos >= end_frame as f64 {
                    if looping && !one_shot && end_frame > start_frame {
                        let span = (end_frame - start_frame) as f64;
                        voice.pos = start_frame as f64 + (voice.pos - start_frame as f64) % span;
                    } else {
                        voice.active = false;
                        voice.stage = Stage::Idle;
                    }
                }
            }
            left[frame] += mix_l;
            right[frame] += mix_r;
        }
    }
}

#[cfg(test)]
mod tests {
    use assert_no_alloc::assert_no_alloc;

    use super::*;

    fn sine_pcm(frames: usize) -> (Vec<f32>, Vec<f32>) {
        let left: Vec<f32> = (0..frames)
            .map(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin() * 0.5)
            .collect();
        let right = left.clone();
        (left, right)
    }

    #[test]
    fn sampler_plays_chords_bends_loops_and_one_shots_without_allocating() {
        let mut params: Vec<f32> = PARAMS.iter().map(|spec| spec.default as f32).collect();
        let (left_data, right_data) = sine_pcm(48_000);
        let packed = pack_sample_state(48_000, &left_data, &right_data);
        let mut sampler = Sampler::new(48_000.0, 512);
        sampler.load_extra(&packed);
        let (mut left, mut right) = (vec![0.0_f32; 512], vec![0.0_f32; 512]);
        let mut chord_peak = 0.0_f32;
        assert_no_alloc(|| {
            for key in [60_u8, 64, 67] {
                sampler.note_on(key, 0.9);
            }
            sampler.pitch_bend(1.0);
            params[END] = 0.25; // first quarter of the sample
            for _ in 0..24 {
                left.fill(0.0);
                right.fill(0.0);
                sampler.render(&params, &mut left, &mut right);
                chord_peak = chord_peak.max(
                    left.iter()
                        .chain(&right)
                        .fold(0.0_f32, |peak, s| peak.max(s.abs())),
                );
            }
        });
        let peak = chord_peak;
        assert!(peak > 0.05 && peak < 2.0, "chord peak {peak}");

        // Looping holds the region; notes release normally.
        params[LOOP] = 1.0;
        sampler.note_off(60);
        assert_no_alloc(|| {
            for _ in 0..8 {
                left.fill(0.0);
                right.fill(0.0);
                sampler.render(&params, &mut left, &mut right);
            }
        });
        // One-shot ignores note-off and plays to the region end, then stops.
        params[ONE_SHOT] = 1.0;
        params[LOOP] = 0.0;
        sampler.note_on(72, 0.9);
        sampler.note_off(72);
        for _ in 0..40 {
            left.fill(0.0);
            right.fill(0.0);
            sampler.render(&params, &mut left, &mut right);
        }
        let tail = left.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
        assert!(tail < 1e-3, "one-shot voice never finished: {tail}");
    }

    #[test]
    fn sample_state_round_trips_pcm_and_rate() {
        let (left_data, right_data) = sine_pcm(1_000);
        let packed = pack_sample_state(44_100, &left_data, &right_data);
        let mut sampler = Sampler::new(48_000.0, 512);
        let fallback_frames = sampler.frame_count();
        sampler.load_extra(&packed);
        assert_eq!(sampler.frame_count(), 1_000);
        assert_eq!(sampler.pcm_rate, 44_100);
        assert_ne!(sampler.frame_count(), fallback_frames);
        assert_eq!(sampler.pcm[0], left_data[0]);
        assert_eq!(sampler.pcm[1], right_data[0]);
        // Garbage payloads are ignored.
        sampler.load_extra(b"garbage");
        assert_eq!(sampler.frame_count(), 1_000);
    }
}
