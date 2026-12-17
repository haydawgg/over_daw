//! OverDAW Drums: a fully synthesized drum machine laid out on the General MIDI drum map.

use clack_plugin::plugin::features::{DRUM, DRUM_MACHINE, INSTRUMENT, STEREO, SYNTHESIZER};

use crate::dsp::{Noise, Svf, db_to_gain, decay_coefficient, sine};
use crate::framework::{Kernel, ParamSpec, PluginInfo, Unit};

const KICK_TUNE: usize = 0;
const KICK_DECAY: usize = 1;
const SNARE_TONE: usize = 2;
const SNARE_DECAY: usize = 3;
const HAT_DECAY: usize = 4;
const TOM_TUNE: usize = 5;
const DRIVE: usize = 6;
const LEVEL: usize = 7;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "Kick Tune", 35.0, 90.0, 50.0, Unit::Hertz),
    ParamSpec::new(1, "Kick Decay", 0.1, 1.5, 0.45, Unit::Seconds),
    ParamSpec::new(2, "Snare Snap", 0.0, 1.0, 0.55, Unit::Percent),
    ParamSpec::new(3, "Snare Decay", 0.05, 0.6, 0.2, Unit::Seconds),
    ParamSpec::new(4, "Open Hat Decay", 0.1, 1.5, 0.45, Unit::Seconds),
    ParamSpec::new(5, "Tom Tune", 0.5, 2.0, 1.0, Unit::Multiplier),
    ParamSpec::new(6, "Drive", 0.0, 1.0, 0.15, Unit::Percent),
    ParamSpec::new(7, "Level", -24.0, 6.0, 0.0, Unit::Decibels),
];

/// Square-wave partials of an analog-style metallic cymbal (Hz).
const METAL: [f32; 6] = [205.3, 304.4, 369.6, 522.7, 540.0, 800.0];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Piece {
    Kick,
    Snare,
    Clap,
    Rim,
    ClosedHat,
    OpenHat,
    TomLow,
    TomMid,
    TomHigh,
    Crash,
    Ride,
    Cowbell,
}

const PIECES: [Piece; 12] = [
    Piece::Kick,
    Piece::Snare,
    Piece::Clap,
    Piece::Rim,
    Piece::ClosedHat,
    Piece::OpenHat,
    Piece::TomLow,
    Piece::TomMid,
    Piece::TomHigh,
    Piece::Crash,
    Piece::Ride,
    Piece::Cowbell,
];

impl Piece {
    /// Maps a General MIDI drum key to a piece and its base pitch in Hz.
    fn for_key(key: u8) -> Option<(Self, f32)> {
        Some(match key {
            35 | 36 => (Self::Kick, 0.0),
            37 => (Self::Rim, 1700.0),
            38 | 40 => (Self::Snare, 185.0),
            39 => (Self::Clap, 1150.0),
            42 | 44 => (Self::ClosedHat, 1.0),
            46 => (Self::OpenHat, 1.0),
            41 => (Self::TomLow, 78.0),
            43 => (Self::TomLow, 96.0),
            45 => (Self::TomMid, 118.0),
            47 => (Self::TomMid, 140.0),
            48 => (Self::TomHigh, 165.0),
            50 => (Self::TomHigh, 195.0),
            49 | 52 | 55 | 57 => (Self::Crash, 1.0),
            51 | 53 | 59 => (Self::Ride, 1.3),
            56 => (Self::Cowbell, 1.0),
            _ => return None,
        })
    }

    fn index(self) -> usize {
        PIECES.iter().position(|&piece| piece == self).unwrap_or(0)
    }

    fn pan(self) -> f32 {
        match self {
            Self::ClosedHat | Self::OpenHat => 0.25,
            Self::TomLow => -0.35,
            Self::TomHigh => 0.35,
            Self::Crash => -0.3,
            Self::Ride => 0.3,
            Self::Cowbell => 0.15,
            _ => 0.0,
        }
    }
}

#[derive(Clone, Copy)]
struct Voice {
    piece: Piece,
    active: bool,
    elapsed: u32,
    level: f32,
    freq: f32,
    phases: [f32; 6],
    amp: f32,
    amp_coef: f32,
    noise_amp: f32,
    noise_coef: f32,
    pitch_env: f32,
    pitch_coef: f32,
    /// Smooth choke gain (1.0 until a closed hat chokes this voice, then an
    /// ~8 ms exponential decay instead of a hard cut).
    choke_gain: f32,
    choke_coef: f32,
    filter_a: Svf,
    filter_b: Svf,
}

impl Voice {
    fn idle(piece: Piece) -> Self {
        Self {
            piece,
            active: false,
            elapsed: 0,
            level: 0.0,
            freq: 0.0,
            phases: [0.0; 6],
            amp: 0.0,
            amp_coef: 0.0,
            noise_amp: 0.0,
            noise_coef: 0.0,
            pitch_env: 0.0,
            pitch_coef: 0.0,
            choke_gain: 1.0,
            choke_coef: 1.0,
            filter_a: Svf::default(),
            filter_b: Svf::default(),
        }
    }
}

pub struct Drums {
    sample_rate: f32,
    voices: [Voice; 12],
    noise: Noise,
    params: [f32; 8],
}

impl Drums {
    fn trigger(&mut self, piece: Piece, base: f32, velocity: f32) {
        let sr = self.sample_rate;
        let p = self.params;
        let mut voice = Voice::idle(piece);
        voice.active = true;
        voice.level = 0.2 + 0.8 * velocity.clamp(0.0, 1.0);
        voice.amp = 1.0;
        match piece {
            Piece::Kick => {
                voice.freq = p[KICK_TUNE];
                voice.amp_coef = decay_coefficient(p[KICK_DECAY], sr);
                voice.pitch_env = 1.0;
                voice.pitch_coef = decay_coefficient(0.09, sr);
                voice.noise_amp = 0.35;
                voice.noise_coef = decay_coefficient(0.006, sr);
            }
            Piece::Snare => {
                voice.freq = base;
                voice.amp_coef = decay_coefficient(0.14, sr);
                voice.pitch_env = 1.0;
                voice.pitch_coef = decay_coefficient(0.03, sr);
                voice.noise_amp = 1.0;
                voice.noise_coef = decay_coefficient(p[SNARE_DECAY], sr);
                voice.filter_a = Svf::new(1800.0, 0.6, sr);
            }
            Piece::Clap => {
                voice.amp_coef = decay_coefficient(0.004, sr);
                voice.noise_amp = 1.0;
                voice.noise_coef = decay_coefficient(0.22, sr);
                voice.filter_a = Svf::new(base, 1.6, sr);
            }
            Piece::Rim => {
                voice.freq = base;
                voice.amp_coef = decay_coefficient(0.035, sr);
                voice.noise_amp = 0.6;
                voice.noise_coef = decay_coefficient(0.012, sr);
                voice.filter_a = Svf::new(3000.0, 0.8, sr);
            }
            Piece::ClosedHat | Piece::OpenHat | Piece::Crash | Piece::Ride => {
                let decay = match piece {
                    Piece::ClosedHat => 0.07,
                    Piece::OpenHat => p[HAT_DECAY],
                    Piece::Crash => 1.8,
                    _ => 1.2,
                };
                voice.freq = base;
                voice.amp_coef = decay_coefficient(decay, sr);
                voice.noise_amp = 1.0;
                voice.noise_coef = voice.amp_coef;
                let (band, high) = match piece {
                    Piece::Crash => (7000.0, 4500.0),
                    Piece::Ride => (5200.0, 3500.0),
                    _ => (10_000.0, 7000.0),
                };
                voice.filter_a = Svf::new(band, 0.9, sr);
                voice.filter_b = Svf::new(high, 0.707, sr);
                if piece == Piece::ClosedHat {
                    // Smooth ~8 ms exponential choke of a ringing open hat
                    // (allocation-free; previously a hard cut that clicked).
                    let open = &mut self.voices[Piece::OpenHat.index()];
                    if open.active {
                        open.choke_coef = decay_coefficient(0.008, sr);
                    }
                }
            }
            Piece::TomLow | Piece::TomMid | Piece::TomHigh => {
                voice.freq = base * p[TOM_TUNE];
                let decay = if piece == Piece::TomLow { 0.55 } else { 0.4 };
                voice.amp_coef = decay_coefficient(decay, sr);
                voice.pitch_env = 1.0;
                voice.pitch_coef = decay_coefficient(0.12, sr);
                voice.noise_amp = 0.25;
                voice.noise_coef = decay_coefficient(0.01, sr);
            }
            Piece::Cowbell => {
                voice.amp_coef = decay_coefficient(0.35, sr);
                voice.filter_a = Svf::new(900.0, 2.5, sr);
            }
        }
        self.voices[piece.index()] = voice;
    }

    fn render_voice(voice: &mut Voice, noise: &mut Noise, p: &[f32; 8], sr: f32) -> f32 {
        let white = noise.sample();
        let out = match voice.piece {
            Piece::Kick => {
                let freq = voice.freq * (1.0 + 2.8 * voice.pitch_env * voice.pitch_env);
                voice.phases[0] = (voice.phases[0] + freq / sr).fract();
                sine(voice.phases[0]) * voice.amp + white * voice.noise_amp * 0.5
            }
            Piece::Snare => {
                let bend = 1.0 + 0.4 * voice.pitch_env;
                voice.phases[0] = (voice.phases[0] + voice.freq * bend / sr).fract();
                voice.phases[1] = (voice.phases[1] + voice.freq * 1.78 * bend / sr).fract();
                let body =
                    (sine(voice.phases[0]) * 0.65 + sine(voice.phases[1]) * 0.35) * voice.amp;
                let snap = voice.filter_a.process(white).high * voice.noise_amp;
                let mix = p[SNARE_TONE];
                body * (1.0 - mix) * 1.1 + snap * mix * 1.3
            }
            Piece::Clap => {
                let burst = (sr * 0.011) as u32;
                // Three quick hand claps, then a diffuse room tail.
                let env = if voice.elapsed < burst * 3 {
                    if voice.elapsed.is_multiple_of(burst) {
                        voice.amp = 1.0;
                    }
                    voice.amp
                } else {
                    voice.noise_amp * 0.7
                };
                voice.filter_a.process(white).band * env * 2.2
            }
            Piece::Rim => {
                voice.phases[0] = (voice.phases[0] + voice.freq / sr).fract();
                sine(voice.phases[0]) * voice.amp * 0.6
                    + voice.filter_a.process(white).high * voice.noise_amp
            }
            Piece::ClosedHat | Piece::OpenHat | Piece::Crash | Piece::Ride => {
                let mut metal = 0.0;
                for (phase, partial) in voice.phases.iter_mut().zip(METAL) {
                    *phase = (*phase + partial * 1.7 * voice.freq / sr).fract();
                    metal += if *phase < 0.5 { 1.0 } else { -1.0 };
                }
                let noise_share = if matches!(voice.piece, Piece::Crash) {
                    0.45
                } else {
                    0.25
                };
                let source = metal / 6.0 * (1.0 - noise_share) + white * noise_share;
                let band = voice.filter_a.process(source).band;
                voice.filter_b.process(band).high * voice.amp * 2.5
            }
            Piece::TomLow | Piece::TomMid | Piece::TomHigh => {
                let freq = voice.freq * (1.0 + 0.5 * voice.pitch_env);
                voice.phases[0] = (voice.phases[0] + freq / sr).fract();
                sine(voice.phases[0]) * voice.amp + white * voice.noise_amp * 0.4
            }
            Piece::Cowbell => {
                voice.phases[0] = (voice.phases[0] + 540.0 / sr).fract();
                voice.phases[1] = (voice.phases[1] + 800.0 / sr).fract();
                let square = |phase: f32| if phase < 0.5 { 1.0 } else { -1.0 };
                let tone = square(voice.phases[0]) + square(voice.phases[1]);
                // A fast initial drop gives the stick attack before the ring.
                let attack = if voice.elapsed < (sr * 0.02) as u32 {
                    1.6
                } else {
                    1.0
                };
                voice.filter_a.process(tone).band * voice.amp * attack * 0.9
            }
        };
        voice.amp *= voice.amp_coef;
        voice.noise_amp *= voice.noise_coef;
        voice.pitch_env *= voice.pitch_coef;
        voice.choke_gain *= voice.choke_coef;
        voice.elapsed = voice.elapsed.saturating_add(1);
        let clap_bursting = voice.piece == Piece::Clap && voice.elapsed < (sr * 0.033) as u32;
        let choked_out = voice.choke_coef < 1.0 && voice.choke_gain < 1e-4;
        if choked_out || (voice.amp < 1e-4 && voice.noise_amp < 1e-4 && !clap_bursting) {
            voice.active = false;
        }
        out * voice.choke_gain * voice.level
    }
}

impl Kernel for Drums {
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.drums",
        name: "OverDAW Drums",
        description: "Synthesized drum machine on the General MIDI drum map (kick C2, snare D2, clap D#2, hats F#2/A#2)",
        features: &[INSTRUMENT, DRUM_MACHINE, DRUM, SYNTHESIZER, STEREO],
        instrument: true,
        has_sidechain: false,
        params: PARAMS,
    };

    fn new(sample_rate: f32, _max_frames: usize) -> Self {
        Self {
            sample_rate,
            voices: PIECES.map(Voice::idle),
            noise: Noise::new(0x0D0D_2024),
            params: std::array::from_fn(|index| PARAMS[index].default as f32),
        }
    }

    fn reset(&mut self) {
        for voice in &mut self.voices {
            voice.active = false;
        }
    }

    fn note_on(&mut self, key: u8, velocity: f32) {
        if let Some((piece, base)) = Piece::for_key(key) {
            self.trigger(piece, base, velocity);
        }
    }

    fn sync_params(&mut self, params: &[f32]) {
        // Triggers read the cached copy, so keep it current before events
        // (e.g. a tick-0 hit right after a preset load).
        let count = params.len().min(PARAMS.len());
        self.params[..count].copy_from_slice(&params[..count]);
    }

    fn publish_meter(&self) -> u32 {
        // Bitmask of voices sounding right now (1 << piece index), for pad
        // flashes. Encoded as f32 bits like every other meter: the host
        // decodes with `f32::from_bits`, so a raw mask would read as ~0.
        let mask = self
            .voices
            .iter()
            .enumerate()
            .fold(0_u32, |mask, (idx, voice)| {
                if voice.active {
                    mask | (1 << idx)
                } else {
                    mask
                }
            });
        (mask as f32).to_bits()
    }

    fn tail_frames(&self, params: &[f32]) -> u32 {
        // Longest voice decay among the pieces (all calibrated to
        // −60 dB over their decay time): crash is fixed at 1.8 s and
        // dominates unless kick/hat decays are dialed past it.
        let secs = params
            .get(KICK_DECAY)
            .copied()
            .unwrap_or(0.45)
            .max(params.get(SNARE_DECAY).copied().unwrap_or(0.2))
            .max(params.get(HAT_DECAY).copied().unwrap_or(0.45))
            .max(1.8);
        // Decay parameters are calibrated to -60 dB; voices idle at -80 dB.
        (secs * (80.0 / 60.0) * self.sample_rate).ceil() as u32
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        self.params.copy_from_slice(&params[..PARAMS.len()]);
        let p = self.params;
        let drive = 1.0 + p[DRIVE] * 5.0;
        let level = db_to_gain(p[LEVEL]) * 0.8;
        let sr = self.sample_rate;
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let (mut sum_l, mut sum_r) = (0.0, 0.0);
            for voice in self.voices.iter_mut().filter(|voice| voice.active) {
                let pan = voice.piece.pan();
                let sample = Self::render_voice(voice, &mut self.noise, &p, sr);
                sum_l += sample * (1.0 - pan.max(0.0));
                sum_r += sample * (1.0 + pan.min(0.0));
            }
            *l = (sum_l * drive).tanh() / drive.sqrt() * level;
            *r = (sum_r * drive).tanh() / drive.sqrt() * level;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_hat_smoothly_chokes_open_hat() {
        let mut drums = Drums::new(48_000.0, 512);
        let params: Vec<f32> = PARAMS.iter().map(|spec| spec.default as f32).collect();
        drums.note_on(46, 1.0); // open hat
        let (mut left, mut right) = (vec![0.0; 512], vec![0.0; 512]);
        drums.render(&params, &mut left, &mut right);
        drums.note_on(42, 1.0); // closed hat chokes it
        let open = &drums.voices[Piece::OpenHat.index()];
        assert!(open.active, "choke is a fade, not a hard cut");
        assert!(open.choke_coef < 1.0, "choke decay engaged");
        // ~8 ms time constant: after 100 ms the choked voice is gone.
        for _ in 0..10 {
            drums.render(&params, &mut left, &mut right);
        }
        assert!(
            !drums.voices[Piece::OpenHat.index()].active,
            "choked open hat must stop within ~100 ms"
        );
    }

    #[test]
    fn tick_zero_hit_uses_synced_preset_params() {
        // A preset load followed by a hit at sample 0 (no preceding render)
        // must trigger with the preset's Kick Tune/Decay, not defaults.
        // `sync_params` is what the processor calls before the event loop.
        let mut drums = Drums::new(48_000.0, 512);
        let mut params: Vec<f32> = PARAMS.iter().map(|spec| spec.default as f32).collect();
        params[KICK_TUNE] = 42.0; // "Punchy 808"
        params[KICK_DECAY] = 0.9;
        drums.sync_params(&params);
        drums.note_on(36, 1.0);
        let kick = &drums.voices[0];
        assert!(kick.piece == Piece::Kick);
        assert_eq!(kick.freq, 42.0);
        assert_eq!(kick.amp_coef, decay_coefficient(0.9, 48_000.0));
    }
}
