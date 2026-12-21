use daw_core::{AdsrParams, ClapPluginConfig, FilterParams, SynthPatch, Track, Waveform};
use daw_plugins::Kernel as _;

use daw_engine::clap_host::BUILTIN_BUNDLE_PATH;
use daw_engine::fft::fft_magnitudes;
use daw_engine::loudness::LoudnessMeter;

use super::{AudioBuffer, StemKind, TranscribedNote};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StemProfile {
    pub integrated_lufs: f32,
    pub rms_db: f32,
    pub pan: f32,
    pub stereo_width: f32,
    pub brightness_hz: f32,
    pub noisiness: f32,
    pub attack_sharpness: f32,
    pub low_energy_ratio: f32,
    pub sustain_ratio: f32,
    pub polyphony: f32,
    pub median_pitch: u8,
}

impl Default for StemProfile {
    fn default() -> Self {
        Self {
            integrated_lufs: -18.0,
            rms_db: -18.0,
            pan: 0.0,
            stereo_width: 1.0,
            brightness_hz: 1_500.0,
            noisiness: 0.15,
            attack_sharpness: 0.5,
            low_energy_ratio: 0.1,
            sustain_ratio: 0.5,
            polyphony: 1.0,
            median_pitch: 60,
        }
    }
}

impl StemProfile {
    #[must_use]
    pub fn analyze(audio: &AudioBuffer, notes: &[TranscribedNote]) -> Self {
        let frames = audio.frames();
        if frames == 0 || audio.sample_rate == 0 || audio.channels.is_empty() {
            return Self::default();
        }
        let sample_rate = audio.sample_rate;
        let left = &audio.channels[0];
        let right = audio.channels.get(1).unwrap_or(left);

        let mut meter = LoudnessMeter::new(sample_rate);
        let mut sum_l2 = 0.0_f64;
        let mut sum_r2 = 0.0_f64;
        let mut sum_mid2 = 0.0_f64;
        let mut sum_side2 = 0.0_f64;
        for (&l, &r) in left.iter().zip(right) {
            meter.push_frame(l, r);
            let lf = f64::from(l);
            let rf = f64::from(r);
            sum_l2 += lf * lf;
            sum_r2 += rf * rf;
            let mid = 0.5 * (lf + rf);
            let side = 0.5 * (lf - rf);
            sum_mid2 += mid * mid;
            sum_side2 += side * side;
        }
        let rms = (((sum_l2 + sum_r2) / (2.0 * frames as f64)).sqrt()).max(1e-9);
        let rms_db = (20.0 * rms.log10()) as f32;
        let lufs = meter.integrated_lufs();
        let integrated_lufs = if lufs.is_finite() { lufs } else { rms_db };

        let l_rms = (sum_l2 / frames as f64).sqrt();
        let r_rms = (sum_r2 / frames as f64).sqrt();
        let pan = if l_rms + r_rms > 1e-9 {
            (((r_rms - l_rms) / (r_rms + l_rms)) as f32).clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let stereo_width = if sum_mid2 > 1e-12 {
            let ratio = (sum_side2 / sum_mid2).sqrt() as f32;
            (0.4 + ratio * 1.1).clamp(0.25, 1.65)
        } else {
            1.0
        };

        let mono = audio.mono();
        // Per-channel spectra averaged (power-domain features must never be
        // computed on a waveform mono sum, which cancels stereo content).
        let (brightness_hz, noisiness, low_energy_ratio) = {
            let mut acc = (0.0_f32, 0.0_f32, 0.0_f32);
            let mut n = 0.0_f32;
            for channel in &audio.channels {
                let (b, nz, lo) = spectral_features(channel, sample_rate);
                acc.0 += b;
                acc.1 += nz;
                acc.2 += lo;
                n += 1.0;
            }
            if n > 0.0 {
                (acc.0 / n, acc.1 / n, acc.2 / n)
            } else {
                spectral_features(&mono, sample_rate)
            }
        };
        let attack_sharpness = envelope_attack_sharpness(&mono, sample_rate);
        let (sustain_ratio, polyphony, median_pitch) = note_features(notes);

        Self {
            integrated_lufs,
            rms_db,
            pan,
            stereo_width,
            brightness_hz,
            noisiness,
            attack_sharpness,
            low_energy_ratio,
            sustain_ratio,
            polyphony,
            median_pitch,
        }
    }
}

impl StemProfile {
    /// Neutral audio features with real note-derived features — for
    /// multi-instrument tracks, where analyzing the full mix per track
    /// would assign every track the mix's loudness/brightness.
    #[cfg(feature = "onnx")]
    #[must_use]
    pub(crate) fn from_notes(notes: &[TranscribedNote]) -> Self {
        let (sustain_ratio, polyphony, median_pitch) = note_features(notes);
        Self {
            sustain_ratio,
            polyphony,
            median_pitch,
            ..Self::default()
        }
    }
}

fn spectral_features(mono: &[f32], sample_rate: u32) -> (f32, f32, f32) {
    const FFT_N: usize = 2_048;
    if mono.len() < FFT_N {
        return (1_500.0, 0.15, 0.1);
    }
    let window: Vec<f32> = (0..FFT_N)
        .map(|i| {
            let phase = 2.0 * std::f32::consts::PI * i as f32 / (FFT_N - 1) as f32;
            0.5 - 0.5 * phase.cos()
        })
        .collect();
    let stride = (mono.len() / 4000).max(FFT_N);
    let bin_hz = sample_rate as f32 / FFT_N as f32;
    let mut buf = vec![0.0_f32; FFT_N];
    let mut mags = vec![0.0_f32; FFT_N / 2];

    let mut weighted_centroid = 0.0_f64;
    let mut weighted_flatness = 0.0_f64;
    let mut low_power = 0.0_f64;
    let mut total_power = 0.0_f64;
    let mut frame_weight = 0.0_f64;

    let mut pos = 0_usize;
    while pos + FFT_N <= mono.len() {
        let mut energy = 0.0_f64;
        for i in 0..FFT_N {
            let s = mono[pos + i];
            buf[i] = s * window[i];
            energy += f64::from(s * s);
        }
        if energy > 1e-6 {
            fft_magnitudes(&buf, &mut mags);
            let mut mag_sum = 0.0_f64;
            let mut freq_sum = 0.0_f64;
            let mut band_mag_sum = 0.0_f64;
            let mut log_sum = 0.0_f64;
            let mut flat_bins = 0_usize;
            for (bin, &mag) in mags.iter().enumerate().skip(1) {
                let freq = bin as f32 * bin_hz;
                let m = f64::from(mag);
                let p = m * m;
                mag_sum += m;
                freq_sum += m * f64::from(freq);
                total_power += p;
                if freq <= 95.0 {
                    low_power += p;
                }
                if (200.0..=8_000.0).contains(&freq) {
                    band_mag_sum += m;
                    log_sum += (m.max(1e-9)).ln();
                    flat_bins += 1;
                }
            }
            if mag_sum > 1e-9 && flat_bins > 0 {
                let centroid = freq_sum / mag_sum;
                let arith = band_mag_sum / flat_bins as f64;
                let geom = (log_sum / flat_bins as f64).exp();
                let flatness = (geom / arith.max(1e-9)).clamp(0.0, 1.0);
                weighted_centroid += centroid * energy;
                weighted_flatness += flatness * energy;
                frame_weight += energy;
            }
        }
        pos += stride;
    }

    if frame_weight <= 0.0 || total_power <= 0.0 {
        return (1_500.0, 0.15, 0.1);
    }
    (
        (weighted_centroid / frame_weight) as f32,
        (weighted_flatness / frame_weight) as f32,
        (low_power / total_power) as f32,
    )
}

fn envelope_attack_sharpness(mono: &[f32], sample_rate: u32) -> f32 {
    let hop = (sample_rate / 100).max(1) as usize;
    let blocks = mono.len() / hop;
    if blocks < 4 {
        return 0.5;
    }
    let mut env = Vec::with_capacity(blocks);
    let mut peak_rms = 0.0_f32;
    for b in 0..blocks {
        let slice = &mono[b * hop..(b + 1) * hop];
        let rms = (slice.iter().map(|s| s * s).sum::<f32>() / slice.len() as f32).sqrt();
        peak_rms = peak_rms.max(rms);
        env.push(rms);
    }
    if peak_rms <= 1e-6 {
        return 0.5;
    }
    let mut rises = Vec::new();
    for pair in env.windows(2) {
        let diff = (pair[1] - pair[0]) / peak_rms;
        if diff > 0.04 {
            rises.push(diff);
        }
    }
    if rises.is_empty() {
        return 0.15;
    }
    rises.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p75 = rises[rises.len() * 3 / 4];
    (p75 * 2.4).clamp(0.0, 1.0)
}

fn note_features(notes: &[TranscribedNote]) -> (f32, f32, u8) {
    if notes.is_empty() {
        return (0.5, 1.0, 60);
    }
    let mut pitches: Vec<u8> = notes.iter().map(|n| n.pitch).collect();
    pitches.sort_unstable();
    let median_pitch = pitches[pitches.len() / 2];

    let mut durs: Vec<f64> = notes.iter().map(|n| n.duration_secs()).collect();
    durs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let median_dur = durs[durs.len() / 2];
    let sustain_ratio = (median_dur / 0.8).clamp(0.0, 1.0) as f32;

    let mut starts: Vec<f64> = notes.iter().map(|n| n.start_secs).collect();
    let mut ends: Vec<f64> = notes.iter().map(|n| n.end_secs).collect();
    starts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    ends.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut overlap_sum = 0_usize;
    for note in notes {
        let mid = 0.5 * (note.start_secs + note.end_secs);
        let started = starts.partition_point(|&t| t <= mid);
        let ended = ends.partition_point(|&t| t < mid);
        overlap_sum += started.saturating_sub(ended).max(1);
    }
    let polyphony = overlap_sum as f32 / notes.len() as f32;
    (sustain_ratio, polyphony, median_pitch)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InstrumentRole {
    AcousticKit,
    Electronic808Kit,
    CrispDanceKit,
    LoFiKit,
    Sub808Bass,
    WarmElectricBass,
    SynthBass,
    AcousticGuitar,
    CleanElectricGuitar,
    DistortedGuitar,
    AcousticPiano,
    ElectricPiano,
    BrightKeys,
    StringsPad,
    SynthLead,
    SynthPluck,
    OrganBrass,
    LeadVocal,
    VocalHarmony,
}

impl InstrumentRole {
    pub const ALL: [Self; 19] = [
        Self::AcousticKit,
        Self::Electronic808Kit,
        Self::CrispDanceKit,
        Self::LoFiKit,
        Self::Sub808Bass,
        Self::WarmElectricBass,
        Self::SynthBass,
        Self::AcousticGuitar,
        Self::CleanElectricGuitar,
        Self::DistortedGuitar,
        Self::AcousticPiano,
        Self::ElectricPiano,
        Self::BrightKeys,
        Self::StringsPad,
        Self::SynthLead,
        Self::SynthPluck,
        Self::OrganBrass,
        Self::LeadVocal,
        Self::VocalHarmony,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::AcousticKit => "Acoustic Drum Kit",
            Self::Electronic808Kit => "808 / Trap Drums",
            Self::CrispDanceKit => "Crisp Electronic Drums",
            Self::LoFiKit => "Lo-Fi Crunchy Drums",
            Self::Sub808Bass => "Sub / 808 Bass",
            Self::WarmElectricBass => "Warm Electric Bass",
            Self::SynthBass => "Bright Synth Bass",
            Self::AcousticGuitar => "Acoustic Guitar",
            Self::CleanElectricGuitar => "Clean Electric Guitar",
            Self::DistortedGuitar => "Overdriven / Rock Guitar",
            Self::AcousticPiano => "Acoustic Piano",
            Self::ElectricPiano => "Electric Piano (Rhodes)",
            Self::BrightKeys => "Bright Keys / Bell",
            Self::StringsPad => "Strings / Warm Pad",
            Self::SynthLead => "Synth Lead",
            Self::SynthPluck => "Pluck / Arp Synth",
            Self::OrganBrass => "Organ / Brass",
            Self::LeadVocal => "Lead Vocal Synth",
            Self::VocalHarmony => "Choir / Vocal Pad",
        }
    }

    #[must_use]
    pub const fn track_name(self) -> &'static str {
        match self {
            Self::AcousticKit | Self::Electronic808Kit | Self::CrispDanceKit | Self::LoFiKit => {
                "Drums"
            }
            Self::Sub808Bass => "Sub Bass",
            Self::WarmElectricBass => "Bass",
            Self::SynthBass => "Synth Bass",
            Self::AcousticGuitar => "Acoustic Guitar",
            Self::CleanElectricGuitar => "Electric Guitar",
            Self::DistortedGuitar => "Rock Guitar",
            Self::AcousticPiano => "Piano",
            Self::ElectricPiano => "Electric Piano",
            Self::BrightKeys => "Keys",
            Self::StringsPad => "Strings / Pad",
            Self::SynthLead => "Synth Lead",
            Self::SynthPluck => "Pluck Synth",
            Self::OrganBrass => "Organ / Brass",
            Self::LeadVocal => "Vocals",
            Self::VocalHarmony => "Vocal Pad",
        }
    }

    /// General MIDI Program number (0..=127), ready for the SoundFont2 GM Player.
    #[must_use]
    pub const fn gm_program(self) -> u8 {
        match self {
            Self::AcousticKit | Self::LoFiKit => 0,
            // Matches the review UI's "GM Drum Kit (808 / Electronic)"
            // choice (bank 128, program 25); melodic program 25 is a
            // different bank, so there is no collision.
            Self::Electronic808Kit | Self::CrispDanceKit => 25,
            Self::Sub808Bass => 38,
            Self::WarmElectricBass => 33,
            Self::SynthBass => 39,
            Self::AcousticGuitar => 25,
            Self::CleanElectricGuitar => 27,
            Self::DistortedGuitar => 30,
            Self::AcousticPiano => 0,
            Self::ElectricPiano => 4,
            Self::BrightKeys => 1,
            Self::StringsPad => 48,
            Self::SynthLead => 81,
            Self::SynthPluck => 80,
            Self::OrganBrass => 18,
            Self::LeadVocal => 53,
            Self::VocalHarmony => 52,
        }
    }

    #[must_use]
    pub const fn is_drum(self) -> bool {
        matches!(
            self,
            Self::AcousticKit | Self::Electronic808Kit | Self::CrispDanceKit | Self::LoFiKit
        )
    }

    #[must_use]
    pub fn classify(kind: StemKind, p: &StemProfile) -> Self {
        match kind {
            StemKind::Drums => {
                if p.low_energy_ratio > 0.38 {
                    Self::Electronic808Kit
                } else if p.noisiness > 0.36 && p.brightness_hz < 2_200.0 {
                    Self::LoFiKit
                } else if p.attack_sharpness > 0.72 && p.brightness_hz > 2_800.0 {
                    Self::CrispDanceKit
                } else {
                    Self::AcousticKit
                }
            }
            StemKind::Bass => {
                // Sub-808 requires ALL of: low register, sub-heavy spectrum,
                // and sustained notes. Low-energy alone fires for nearly
                // every real bass (fundamentals sit under 95 Hz).
                if p.low_energy_ratio > 0.55 && p.median_pitch <= 40 && p.sustain_ratio >= 0.45 {
                    Self::Sub808Bass
                } else if p.brightness_hz > 650.0 || p.noisiness > 0.18 {
                    Self::SynthBass
                } else {
                    Self::WarmElectricBass
                }
            }
            StemKind::Guitar => {
                if p.noisiness > 0.24 || (p.sustain_ratio > 0.55 && p.brightness_hz > 1_900.0) {
                    Self::DistortedGuitar
                } else if p.brightness_hz > 2_100.0 && p.attack_sharpness > 0.55 {
                    Self::AcousticGuitar
                } else {
                    Self::CleanElectricGuitar
                }
            }
            StemKind::Piano => {
                if p.brightness_hz < 1_100.0 {
                    Self::ElectricPiano
                } else if p.brightness_hz > 2_600.0 && p.sustain_ratio < 0.45 {
                    Self::BrightKeys
                } else {
                    Self::AcousticPiano
                }
            }
            StemKind::Other => {
                if p.attack_sharpness < 0.34 && (p.polyphony >= 1.6 || p.sustain_ratio >= 0.6) {
                    Self::StringsPad
                } else if p.polyphony < 1.35 && p.median_pitch >= 60 {
                    if p.sustain_ratio < 0.32 && p.attack_sharpness > 0.5 {
                        Self::SynthPluck
                    } else {
                        Self::SynthLead
                    }
                } else if p.brightness_hz > 1_800.0 && p.sustain_ratio >= 0.45 {
                    Self::OrganBrass
                } else {
                    Self::StringsPad
                }
            }
            StemKind::Vocals => {
                if p.polyphony >= 1.75 {
                    Self::VocalHarmony
                } else {
                    Self::LeadVocal
                }
            }
        }
    }
}

fn builtin_plugin(plugin_id: &str, name: &str, params: &[(u32, f64)]) -> ClapPluginConfig {
    let state_blob = daw_plugins::preset_state(plugin_id, params)
        .unwrap_or_default()
        .into();
    ClapPluginConfig {
        bundle_path: BUILTIN_BUNDLE_PATH.to_owned(),
        plugin_id: plugin_id.to_owned(),
        plugin_name: name.to_owned(),
        state_blob,
        ..Default::default()
    }
}

fn fm_keys(params: &[(u32, f64)]) -> ClapPluginConfig {
    builtin_plugin(daw_plugins::FmKeys::INFO.id, "OverDAW FM Keys", params)
}

fn chorus(params: &[(u32, f64)]) -> ClapPluginConfig {
    builtin_plugin(daw_plugins::Chorus::INFO.id, "OverDAW Chorus", params)
}

fn eq(params: &[(u32, f64)]) -> ClapPluginConfig {
    builtin_plugin(daw_plugins::EQ_ID, "OverDAW EQ", params)
}

fn compressor(params: &[(u32, f64)]) -> ClapPluginConfig {
    builtin_plugin(daw_plugins::COMPRESSOR_ID, "OverDAW Compressor", params)
}

fn saturator(params: &[(u32, f64)]) -> ClapPluginConfig {
    builtin_plugin(daw_plugins::SATURATOR_ID, "OverDAW Saturator", params)
}

fn reverb(params: &[(u32, f64)]) -> ClapPluginConfig {
    builtin_plugin(daw_plugins::REVERB_ID, "OverDAW Reverb", params)
}

fn drums_preset(preset_name: &str) -> ClapPluginConfig {
    let params = daw_plugins::presets::factory_presets_for(daw_plugins::DRUMS_ID)
        .into_iter()
        .find(|p| p.name == preset_name)
        .map_or(&[][..], |p| p.params);
    builtin_plugin(daw_plugins::DRUMS_ID, "OverDAW Drums", params)
}

/// Applies detailed built-in instrument, filter, insert FX, and mix balance to `track`.
pub fn configure_track_for_role(
    track: &mut Track,
    role: InstrumentRole,
    profile: &StemProfile,
    reference_lufs: f32,
    match_mix_levels: bool,
) {
    track.clap_instrument = None;
    track.clap_effects.clear();
    track.filter = FilterParams::default();

    let cutoff_hint = (profile.brightness_hz * 1.9).clamp(320.0, 14_000.0);

    match role {
        InstrumentRole::AcousticKit => {
            track.clap_instrument = Some(drums_preset("Studio Kit"));
            track.clap_effects.push(compressor(&[
                (0, -16.0),
                (1, 2.5),
                (2, 20.0),
                (3, 140.0),
                (4, 6.0),
                (5, 1.5),
            ]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.25), (1, 0.6), (2, 6.0), (4, 0.12)]));
        }
        InstrumentRole::Electronic808Kit => {
            track.clap_instrument = Some(drums_preset("Punchy 808"));
            track
                .clap_effects
                .push(saturator(&[(0, 4.0), (1, 0.45), (2, 0.8), (3, -1.5)]));
        }
        InstrumentRole::CrispDanceKit => {
            track.clap_instrument = Some(drums_preset("Crisp House"));
            track.clap_effects.push(compressor(&[
                (0, -14.0),
                (1, 3.0),
                (2, 12.0),
                (3, 90.0),
                (5, 1.5),
            ]));
        }
        InstrumentRole::LoFiKit => {
            track.clap_instrument = Some(drums_preset("Lo-Fi Crunchy"));
            track.clap_effects.push(eq(&[(12, 1.0), (13, 9_500.0)]));
        }
        InstrumentRole::Sub808Bass => {
            track.clap_instrument = Some(fm_keys(&[
                (0, 1.0),
                (1, 0.12),
                (2, 0.35),
                (3, 4.0),
                (4, 1.1),
                (5, 0.72),
                (6, 160.0),
                (8, 1.5),
                (9, 1.0),
            ]));
            track.clap_effects.push(compressor(&[
                (0, -18.0),
                (1, 4.0),
                (2, 10.0),
                (3, 120.0),
                (5, 2.0),
            ]));
        }
        InstrumentRole::WarmElectricBass => {
            track.patch = SynthPatch {
                mpe: track.patch.mpe,
                waveform: Waveform::Sine,
                adsr: AdsrParams {
                    attack_secs: 0.006,
                    decay_secs: 0.24,
                    sustain_level: 0.58,
                    release_secs: 0.09,
                },
                gain: 0.34,
            };
            track.filter = FilterParams {
                enabled: true,
                cutoff_hz: cutoff_hint.clamp(700.0, 1_100.0),
                resonance: 0.18,
                ..FilterParams::DEFAULT
            };
            track
                .clap_effects
                .push(saturator(&[(0, 5.0), (1, 0.4), (2, 0.45), (3, -1.5)]));
            track.clap_effects.push(compressor(&[
                (0, -18.0),
                (1, 3.5),
                (2, 15.0),
                (3, 130.0),
                (5, 2.0),
            ]));
        }
        InstrumentRole::SynthBass => {
            track.patch = SynthPatch {
                mpe: track.patch.mpe,
                waveform: Waveform::Saw,
                adsr: AdsrParams {
                    attack_secs: 0.004,
                    decay_secs: 0.18,
                    sustain_level: 0.68,
                    release_secs: 0.08,
                },
                gain: 0.30,
            };
            track.filter = FilterParams {
                enabled: true,
                cutoff_hz: cutoff_hint.clamp(550.0, 2_400.0),
                resonance: 0.32,
                ..FilterParams::DEFAULT
            };
            track
                .clap_effects
                .push(saturator(&[(0, 7.0), (1, 0.5), (2, 0.65), (3, -2.0)]));
        }
        InstrumentRole::AcousticGuitar => {
            track.clap_instrument = Some(fm_keys(&[
                (0, 2.0),
                (1, 0.42),
                (2, 0.28),
                (3, 2.0),
                (4, 0.95),
                (5, 0.30),
                (6, 220.0),
                (7, 0.8),
                (8, 3.0),
                (9, -3.0),
            ]));
            track
                .clap_effects
                .push(eq(&[(0, 1.0), (1, 95.0), (8, 2.5), (7, 3_200.0)]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.35), (1, 0.55), (2, 10.0), (4, 0.18)]));
        }
        InstrumentRole::CleanElectricGuitar => {
            track.clap_instrument = Some(fm_keys(&[
                (0, 1.0),
                (1, 0.35),
                (2, 0.45),
                (3, 3.0),
                (4, 1.3),
                (5, 0.40),
                (6, 260.0),
                (7, 0.75),
                (8, 4.0),
                (9, -3.0),
            ]));
            track
                .clap_effects
                .push(chorus(&[(0, 0.45), (1, 2.2), (2, 12.0), (5, 0.32)]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.45), (1, 0.5), (2, 14.0), (4, 0.22)]));
        }
        InstrumentRole::DistortedGuitar => {
            track.patch = SynthPatch {
                mpe: track.patch.mpe,
                waveform: Waveform::Saw,
                adsr: AdsrParams {
                    attack_secs: 0.005,
                    decay_secs: 0.32,
                    sustain_level: 0.62,
                    release_secs: 0.14,
                },
                gain: 0.24,
            };
            track.filter = FilterParams {
                enabled: true,
                cutoff_hz: cutoff_hint.clamp(1_800.0, 4_200.0),
                resonance: 0.22,
                ..FilterParams::DEFAULT
            };
            track
                .clap_effects
                .push(saturator(&[(0, 16.0), (1, 0.85), (2, 0.55), (3, -5.0)]));
            track.clap_effects.push(eq(&[
                (0, 1.0),
                (1, 110.0),
                (8, 2.0),
                (7, 2_400.0),
                (12, 1.0),
                (13, 6_500.0),
            ]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.32), (1, 0.6), (2, 8.0), (4, 0.15)]));
        }
        InstrumentRole::AcousticPiano => {
            track.clap_instrument = Some(fm_keys(&[
                (0, 1.0),
                (1, 0.52),
                (2, 0.65),
                (3, 2.0),
                (4, 2.1),
                (5, 0.45),
                (6, 360.0),
                (7, 0.85),
                (8, 4.0),
                (9, -2.5),
            ]));
            track.clap_effects.push(eq(&[(0, 1.0), (1, 55.0)]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.45), (1, 0.5), (2, 14.0), (4, 0.22)]));
        }
        InstrumentRole::ElectricPiano => {
            track.clap_instrument = Some(fm_keys(&[
                (0, 2.0),
                (1, 0.28),
                (2, 0.55),
                (3, 3.0),
                (4, 1.5),
                (5, 0.4),
                (6, 380.0),
                (7, 0.72),
                (8, 6.0),
                (9, -3.0),
            ]));
            track
                .clap_effects
                .push(chorus(&[(0, 0.35), (1, 2.4), (2, 13.0), (5, 0.35)]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.42), (1, 0.5), (2, 12.0), (4, 0.20)]));
        }
        InstrumentRole::BrightKeys => {
            track.clap_instrument = Some(fm_keys(&[
                (0, 3.0),
                (1, 0.62),
                (2, 0.9),
                (3, 2.0),
                (4, 1.8),
                (5, 0.18),
                (6, 450.0),
                (7, 0.78),
                (8, 6.0),
                (9, -4.0),
            ]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.55), (1, 0.45), (2, 18.0), (4, 0.26)]));
        }
        InstrumentRole::StringsPad => {
            track.patch = SynthPatch {
                mpe: track.patch.mpe,
                waveform: Waveform::Saw,
                adsr: AdsrParams {
                    attack_secs: 0.28,
                    decay_secs: 0.45,
                    sustain_level: 0.75,
                    release_secs: 0.65,
                },
                gain: 0.18,
            };
            track.filter = FilterParams {
                enabled: true,
                cutoff_hz: cutoff_hint.clamp(1_200.0, 4_200.0),
                resonance: 0.14,
                ..FilterParams::DEFAULT
            };
            track.clap_effects.push(chorus(&[
                (0, 0.35),
                (1, 3.2),
                (2, 15.0),
                (3, 0.9),
                (5, 0.65),
            ]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.75), (1, 0.4), (2, 22.0), (4, 0.36)]));
        }
        InstrumentRole::SynthLead => {
            track.patch = SynthPatch {
                mpe: track.patch.mpe,
                waveform: Waveform::Saw,
                adsr: AdsrParams {
                    attack_secs: 0.012,
                    decay_secs: 0.22,
                    sustain_level: 0.72,
                    release_secs: 0.18,
                },
                gain: 0.22,
            };
            track.filter = FilterParams {
                enabled: true,
                cutoff_hz: cutoff_hint.clamp(1_600.0, 6_500.0),
                resonance: 0.28,
                ..FilterParams::DEFAULT
            };
            track
                .clap_effects
                .push(chorus(&[(0, 0.6), (1, 2.0), (2, 10.0), (5, 0.30)]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.5), (1, 0.45), (2, 16.0), (4, 0.24)]));
        }
        InstrumentRole::SynthPluck => {
            track.patch = SynthPatch {
                mpe: track.patch.mpe,
                waveform: Waveform::Square,
                adsr: AdsrParams {
                    attack_secs: 0.003,
                    decay_secs: 0.18,
                    sustain_level: 0.12,
                    release_secs: 0.14,
                },
                gain: 0.24,
            };
            track.filter = FilterParams {
                enabled: true,
                cutoff_hz: cutoff_hint.clamp(1_400.0, 5_500.0),
                resonance: 0.26,
                ..FilterParams::DEFAULT
            };
            track
                .clap_effects
                .push(reverb(&[(0, 0.45), (1, 0.5), (2, 12.0), (4, 0.24)]));
        }
        InstrumentRole::OrganBrass => {
            track.clap_instrument = Some(fm_keys(&[
                (0, 1.0),
                (1, 0.55),
                (2, 3.0),
                (3, 18.0),
                (4, 4.0),
                (5, 0.85),
                (6, 160.0),
                (7, 0.4),
                (8, 8.0),
                (9, -3.5),
            ]));
            track
                .clap_effects
                .push(chorus(&[(0, 0.8), (1, 2.5), (2, 11.0), (5, 0.35)]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.45), (1, 0.5), (2, 14.0), (4, 0.22)]));
        }
        InstrumentRole::LeadVocal => {
            track.patch = SynthPatch {
                mpe: track.patch.mpe,
                waveform: Waveform::Saw,
                adsr: AdsrParams {
                    attack_secs: 0.035,
                    decay_secs: 0.22,
                    sustain_level: 0.78,
                    release_secs: 0.18,
                },
                gain: 0.22,
            };
            track.filter = FilterParams {
                enabled: true,
                cutoff_hz: cutoff_hint.clamp(1_100.0, 6_000.0),
                resonance: 0.16,
                ..FilterParams::DEFAULT
            };
            track
                .clap_effects
                .push(eq(&[(0, 1.0), (1, 120.0), (8, 2.5), (7, 2_800.0)]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.55), (1, 0.45), (2, 20.0), (4, 0.28)]));
        }
        InstrumentRole::VocalHarmony => {
            track.patch = SynthPatch {
                mpe: track.patch.mpe,
                waveform: Waveform::Sine,
                adsr: AdsrParams {
                    attack_secs: 0.16,
                    decay_secs: 0.35,
                    sustain_level: 0.76,
                    release_secs: 0.42,
                },
                gain: 0.17,
            };
            track.filter = FilterParams {
                enabled: true,
                cutoff_hz: cutoff_hint.clamp(1_000.0, 5_000.0),
                resonance: 0.12,
                ..FilterParams::DEFAULT
            };
            track
                .clap_effects
                .push(chorus(&[(0, 0.4), (1, 3.0), (2, 14.0), (5, 0.55)]));
            track
                .clap_effects
                .push(reverb(&[(0, 0.7), (1, 0.4), (2, 24.0), (4, 0.38)]));
        }
    }

    if match_mix_levels {
        let rel_db = if profile.integrated_lufs.is_finite() && reference_lufs.is_finite() {
            (profile.integrated_lufs - reference_lufs).clamp(-14.0, 4.0)
        } else {
            0.0
        };
        let gain = 1.0 * 10.0_f32.powf(rel_db / 20.0);
        track.volume = gain.clamp(0.1, 1.5);
        // Keep kick/bass centered; preserve stereo placement on melodic stems.
        let pan_scale = match role {
            InstrumentRole::AcousticKit
            | InstrumentRole::Electronic808Kit
            | InstrumentRole::CrispDanceKit
            | InstrumentRole::LoFiKit
            | InstrumentRole::Sub808Bass
            | InstrumentRole::WarmElectricBass
            | InstrumentRole::SynthBass => 0.15,
            _ => 0.75,
        };
        track.pan = (profile.pan * pan_scale).clamp(-0.85, 0.85);
        track.stereo_width = profile.stereo_width.clamp(0.4, 1.5);
    }
}
