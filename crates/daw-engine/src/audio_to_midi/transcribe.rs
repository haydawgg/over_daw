//! Audio-to-MIDI transcription.
//!
//! Melodic stems go through Spotify's Basic Pitch ONNX model when the
//! `onnx` feature is compiled in (windowed exactly as upstream's
//! `inference.py`: 22.05 kHz mono, 43844-sample windows, 256-sample hop,
//! 30-frame overlap), with a pure-Rust spectral-pitch tracker as the
//! always-available fallback. Both paths converge on the same
//! activation-to-notes post-processing ([`activations_to_notes`]), so the
//! onset/frame thresholds and minimum-note-length the user sets in the DAW
//! behave identically either way.
//!
//! The drum stem never touches melodic transcription: [`transcribe_drums`]
//! is a multi-band spectral-flux onset detector mapping low/mid/high
//! transients to General MIDI notes 36 (kick), 38 (snare), and 42 (hi-hat).

use std::sync::atomic::AtomicBool;

use daw_core::{PPQ, clamp_bpm, snap_tick};

use super::{AudioBuffer, Result, StemKind, check_cancelled, msg};
#[cfg(feature = "onnx")]
use crate::audio_to_midi::stems::ensure_model;

/// One transcribed note in seconds (the DAW's tick space is assigned later,
/// at the project tempo — see [`notes_to_midi_notes`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TranscribedNote {
    /// MIDI pitch `0..=127` (GM drum notes for the drum stem).
    pub pitch: u8,
    /// Velocity `1..=127`.
    pub velocity: u8,
    /// Note start in seconds from the clip start.
    pub start_secs: f64,
    /// Note end in seconds from the clip start.
    pub end_secs: f64,
    /// Optional pitch bend (`-8192..=8191`) shaping this note.
    pub pitch_bend: Option<i16>,
}

impl TranscribedNote {
    #[must_use]
    pub fn duration_secs(self) -> f64 {
        (self.end_secs - self.start_secs).max(0.0)
    }
}

/// User-tunable transcription sensitivity (the import panel's sliders).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TranscriptionConfig {
    /// Minimum onset activation to start a note (`0.0..=1.0`).
    pub onset_threshold: f32,
    /// Minimum frame activation to sustain a note (`0.0..=1.0`).
    pub frame_threshold: f32,
    /// Notes shorter than this (seconds) are dropped as clicks/noise.
    pub min_note_secs: f64,
}

impl Default for TranscriptionConfig {
    fn default() -> Self {
        Self {
            onset_threshold: 0.5,
            frame_threshold: 0.3,
            min_note_secs: 0.08,
        }
    }
}

impl TranscriptionConfig {
    /// Clamps the config into sane ranges (non-finite → defaults).
    #[must_use]
    pub fn sanitized(self) -> Self {
        let defaults = Self::default();
        let unit = |value: f32, fallback: f32| {
            if value.is_finite() {
                value.clamp(0.0, 1.0)
            } else {
                fallback
            }
        };
        Self {
            onset_threshold: unit(self.onset_threshold, defaults.onset_threshold),
            frame_threshold: unit(self.frame_threshold, defaults.frame_threshold),
            min_note_secs: if self.min_note_secs.is_finite() {
                self.min_note_secs.clamp(0.01, 1.0)
            } else {
                defaults.min_note_secs
            },
        }
    }
}

/// Converts a time in seconds to a DAW tick at `bpm` (960 PPQ, rounded to
/// the nearest tick — [`daw_core::sample_to_tick`]'s time-domain twin).
#[must_use]
pub fn seconds_to_tick(secs: f64, bpm: f64) -> u64 {
    if !secs.is_finite() || secs <= 0.0 {
        return 0;
    }
    (secs * clamp_bpm(bpm) * f64::from(PPQ) / 60.0).round() as u64
}

/// Sixteenth-note step used when quantizing transcribed notes.
const QUANTIZE_STEP_TICKS: u64 = 240;

/// Converts transcribed notes (seconds) into `(pitch, velocity, start_tick,
/// duration_ticks)` tuples at `bpm`. With `quantize`, starts and ends snap
/// to the 16th-note grid (minimum duration one 32nd).
#[must_use]
pub fn notes_to_midi_notes(
    notes: &[TranscribedNote],
    bpm: f64,
    quantize: bool,
) -> Vec<(u8, u8, u64, u64)> {
    notes_to_midi_notes_with_tempo(notes, &daw_core::TempoMap::constant(bpm), quantize)
}

/// Like [`notes_to_midi_notes`], but converts seconds through the project's
/// `TempoMap` so notes after a tempo change land on the right tick.
#[must_use]
pub fn notes_to_midi_notes_with_tempo(
    notes: &[TranscribedNote],
    tempo: &daw_core::TempoMap,
    quantize: bool,
) -> Vec<(u8, u8, u64, u64)> {
    let mut out: Vec<(u8, u8, u64, u64)> = Vec::with_capacity(notes.len());
    for note in notes {
        let mut start = tempo.seconds_to_tick(note.start_secs.max(0.0));
        let mut end = tempo.seconds_to_tick(note.end_secs.max(0.0));
        if end <= start {
            // A degenerate transcription span still becomes a valid 32nd.
            end = start.saturating_add(120);
        }
        if quantize {
            start = snap_tick(start, QUANTIZE_STEP_TICKS);
            end = snap_tick(end, QUANTIZE_STEP_TICKS);
        }
        if end <= start {
            end = start.saturating_add(120).max(1);
        }
        out.push((
            note.pitch.min(127),
            note.velocity.clamp(1, 127),
            start,
            end - start,
        ));
    }
    out.sort_by_key(|&(pitch, _, start, _)| (start, pitch));
    out
}

/// Estimates a tempo from note-onset times by voting with consecutive
/// inter-onset intervals folded into `60..=180` BPM (so hat 16ths at
/// double-time still vote for the beat). `None` with fewer than 3 onsets.
#[must_use]
pub fn estimate_bpm(onsets_secs: &[f64]) -> Option<f64> {
    let mut onsets: Vec<f64> = onsets_secs
        .iter()
        .copied()
        .filter(|secs| secs.is_finite() && *secs >= 0.0)
        .collect();
    onsets.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    onsets.dedup_by(|later, earlier| (*later - *earlier).abs() < 1e-6);
    if onsets.len() < 3 {
        return None;
    }
    let mut votes: Vec<f64> = Vec::new();
    for pair in onsets.windows(2) {
        let interval = pair[1] - pair[0];
        if !(0.2..=4.0).contains(&interval) {
            continue;
        }
        let mut bpm = 60.0 / interval;
        while bpm > 180.0 {
            bpm /= 2.0;
        }
        while bpm < 60.0 {
            bpm *= 2.0;
        }
        votes.push(bpm);
    }
    if votes.len() < 2 {
        return None;
    }
    votes.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let median = votes[votes.len() / 2];
    Some(clamp_bpm(median))
}

/// Converts per-frame note/onset activations into notes.
///
/// `note_frames` and `onset_frames` are row-major `[frame][pitch]` matrices
/// (`frame_secs` each); pitches are offset by `midi_offset` (Basic Pitch
/// uses 21 for its 88 piano keys). A note starts when onset ≥ threshold and
/// frame ≥ frame threshold (or the frame activation is near-certain), is
/// sustained while frame activation stays above 80% of the frame threshold
/// (hysteresis), and is dropped when shorter than `min_note_secs`. Velocity
/// scales with the peak activation reached during the note.
#[must_use]
pub fn activations_to_notes(
    note_frames: &[f32],
    onset_frames: &[f32],
    n_frames: usize,
    pitches_per_frame: usize,
    frame_secs: f64,
    midi_offset: u8,
    config: &TranscriptionConfig,
) -> Vec<TranscribedNote> {
    let config = config.sanitized();
    if n_frames == 0 || pitches_per_frame == 0 || frame_secs <= 0.0 {
        return Vec::new();
    }
    let at = |frames: &[f32], frame: usize, pitch: usize| -> f32 {
        frames
            .get(frame * pitches_per_frame + pitch)
            .copied()
            .unwrap_or(0.0)
    };
    let mut notes = Vec::new();
    for pitch_index in 0..pitches_per_frame {
        let mut active: Option<(usize, f32)> = None; // (start frame, peak)
        for frame in 0..n_frames {
            let note_act = at(note_frames, frame, pitch_index);
            let onset_act = if onset_frames.is_empty() {
                note_act
            } else {
                at(onset_frames, frame, pitch_index)
            };
            match active {
                None => {
                    let strong_onset =
                        onset_act >= config.onset_threshold && note_act >= config.frame_threshold;
                    let certain = note_act >= 0.95 && onset_act >= config.onset_threshold * 0.6;
                    if strong_onset || certain {
                        active = Some((frame, note_act));
                    }
                }
                Some((start, peak)) => {
                    let peak = peak.max(note_act);
                    if note_act < config.frame_threshold * 0.8 {
                        push_note(
                            &mut notes,
                            pitch_for(midi_offset, pitch_index),
                            start,
                            frame,
                            frame_secs,
                            peak,
                            &config,
                        );
                        active = None;
                        // The same frame may already be a new onset (retrigger).
                        if onset_act >= config.onset_threshold && note_act >= config.frame_threshold
                        {
                            active = Some((frame, note_act));
                        }
                    } else {
                        active = Some((start, peak));
                    }
                }
            }
        }
        if let Some((start, peak)) = active {
            push_note(
                &mut notes,
                pitch_for(midi_offset, pitch_index),
                start,
                n_frames,
                frame_secs,
                peak,
                &config,
            );
        }
    }
    notes.sort_by(|a, b| {
        a.start_secs
            .partial_cmp(&b.start_secs)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.pitch.cmp(&b.pitch))
    });
    notes
}

/// Maps a pitch-bin index to MIDI, saturating at 127 (a malformed model or
/// caller cannot overflow the `u8`).
fn pitch_for(midi_offset: u8, pitch_index: usize) -> u8 {
    let pitch = u16::from(midi_offset).saturating_add(pitch_index as u16);
    pitch.min(127) as u8
}

fn push_note(
    notes: &mut Vec<TranscribedNote>,
    pitch: u8,
    start_frame: usize,
    end_frame: usize,
    frame_secs: f64,
    peak: f32,
    config: &TranscriptionConfig,
) {
    let start_secs = start_frame as f64 * frame_secs;
    let end_secs = end_frame as f64 * frame_secs;
    if end_secs - start_secs < config.min_note_secs {
        return;
    }
    let peak = if peak.is_finite() {
        peak.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let velocity = (1.0 + 126.0 * peak).round().clamp(1.0, 127.0) as u8;
    notes.push(TranscribedNote {
        pitch: pitch.min(127),
        velocity,
        start_secs,
        end_secs,
        pitch_bend: None,
    });
}

/// Melodic transcription backend (Basic Pitch ONNX or the spectral tracker).
pub trait MelodicTranscriber: Send + Sync {
    fn label(&self) -> &'static str;
    fn effective_label(&self) -> String {
        self.label().to_owned()
    }
    fn transcribe_melodic(
        &self,
        audio: &AudioBuffer,
        config: &TranscriptionConfig,
        cancel: &AtomicBool,
        progress: &dyn Fn(f32),
    ) -> Result<Vec<TranscribedNote>>;
}

/// Routes one stem to the right transcriber: drums get the transient
/// detector, melodic stems get `melodic`.
pub fn transcribe_stem(
    kind: StemKind,
    audio: &AudioBuffer,
    melodic: &dyn MelodicTranscriber,
    config: &TranscriptionConfig,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<Vec<TranscribedNote>> {
    match kind {
        StemKind::Drums => transcribe_drums(audio, config, cancel, progress),
        _ => melodic.transcribe_melodic(audio, config, cancel, progress),
    }
}

/// Pure-Rust spectral-pitch melodic transcriber: STFT magnitude peaks mapped
/// to piano pitches, fed through the same [`activations_to_notes`] gate as
/// Basic Pitch. Polyphonic on paper (every pitch bin tracked separately),
/// with light sub-octave suppression for harmonic-heavy instruments.
pub struct SpectralMelodicTranscriber;

const FFT_SIZE: usize = 4096;
const FFT_HOP: usize = 512;
const LOWEST_PITCH: u8 = 21;
const PITCH_COUNT: usize = 88;

impl MelodicTranscriber for SpectralMelodicTranscriber {
    fn label(&self) -> &'static str {
        "Built-in spectral transcription"
    }

    fn transcribe_melodic(
        &self,
        audio: &AudioBuffer,
        config: &TranscriptionConfig,
        cancel: &AtomicBool,
        progress: &dyn Fn(f32),
    ) -> Result<Vec<TranscribedNote>> {
        let mono = audio.mono();
        if audio.sample_rate == 0 || mono.is_empty() {
            return Err(msg("cannot transcribe empty audio"));
        }
        let frame_secs = FFT_HOP as f64 / f64::from(audio.sample_rate);
        let n_frames = mono.len().div_ceil(FFT_HOP);
        let mut note_frames = vec![0.0_f32; n_frames * PITCH_COUNT];
        let mut onset_frames = vec![0.0_f32; n_frames * PITCH_COUNT];

        // Hann window + FFT scratch buffers, reused per frame.
        let window: Vec<f32> = (0..FFT_SIZE)
            .map(|i| {
                let phase = 2.0 * std::f32::consts::PI * i as f32 / (FFT_SIZE - 1) as f32;
                0.5 - 0.5 * phase.cos()
            })
            .collect();
        let mut spectrum = vec![0.0_f32; FFT_SIZE / 2];
        let mut prev_activation = vec![0.0_f32; PITCH_COUNT];
        let mut global_peak = 0.0_f32;

        // First pass: per-frame pitch activations (unnormalized magnitudes).
        let mut raw: Vec<Vec<f32>> = Vec::with_capacity(n_frames);
        let mut last_progress = -1.0_f32;
        for frame in 0..n_frames {
            check_cancelled(cancel)?;
            let start = frame * FFT_HOP;
            let mut buffer = vec![0.0_f32; FFT_SIZE];
            let mut rms = 0.0_f32;
            for (i, slot) in buffer.iter_mut().enumerate() {
                let sample = mono.get(start + i).copied().unwrap_or(0.0);
                *slot = sample * window[i];
                rms += sample * sample;
            }
            rms = (rms / FFT_SIZE as f32).sqrt();
            fft_magnitudes(&buffer, &mut spectrum);
            let mut activation = vec![0.0_f32; PITCH_COUNT];
            if rms > 1e-5 {
                for (pitch_index, slot) in activation.iter_mut().enumerate() {
                    let pitch = LOWEST_PITCH + pitch_index as u8;
                    let freq = 440.0 * 2.0_f32.powf((f32::from(pitch) - 69.0) / 12.0);
                    let bin = freq * FFT_SIZE as f32 / audio.sample_rate as f32;
                    let lo = ((bin * 0.97) as usize).saturating_sub(1);
                    let hi = (((bin * 1.03) as usize) + 1).min(FFT_SIZE / 2 - 1);
                    let magnitude = (lo..=hi).fold(0.0_f32, |acc, b| acc.max(spectrum[b]));
                    *slot = magnitude;
                    global_peak = global_peak.max(magnitude);
                }
            }
            raw.push(activation);
            // Coalesce: one event per 1% keeps the channel cheap on long
            // stems without changing the visible progress.
            let value = frame as f32 / n_frames.max(1) as f32 * 0.7;
            if last_progress < 0.0 || value - last_progress >= 0.01 {
                progress(value);
                last_progress = value;
            }
        }
        if global_peak <= 0.0 {
            return Ok(Vec::new());
        }
        let scale = 1.0 / global_peak;
        for (frame, activation) in raw.iter_mut().enumerate() {
            for value in activation.iter_mut() {
                *value *= scale;
            }
            // Sub-octave suppression: a pitch whose octave-below is active
            // is likely that note's harmonic.
            let snapshot = activation.clone();
            for pitch_index in 12..PITCH_COUNT {
                if snapshot[pitch_index - 12] > snapshot[pitch_index] * 1.5 {
                    activation[pitch_index] *= 0.45;
                }
            }
            for (pitch_index, &value) in activation.iter().enumerate() {
                note_frames[frame * PITCH_COUNT + pitch_index] = value;
                let rise = value - prev_activation[pitch_index];
                onset_frames[frame * PITCH_COUNT + pitch_index] = (rise * 3.0).clamp(0.0, 1.0);
                prev_activation[pitch_index] = value;
            }
        }
        progress(1.0);
        Ok(activations_to_notes(
            &note_frames,
            &onset_frames,
            n_frames,
            PITCH_COUNT,
            frame_secs,
            LOWEST_PITCH,
            config,
        ))
    }
}

/// Iterative radix-2 FFT magnitudes (bins `0..len/2`) of a real signal.
fn fft_magnitudes(input: &[f32], magnitudes: &mut [f32]) {
    let n = input.len();
    assert!(n.is_power_of_two());
    let mut re: Vec<f32> = input.to_vec();
    let mut im = vec![0.0_f32; n];
    // Bit-reversal permutation.
    let bits = n.trailing_zeros();
    for i in 0..n {
        let reversed = (i as u32).reverse_bits() >> (32 - bits);
        let reversed = reversed as usize;
        if reversed > i {
            re.swap(i, reversed);
            im.swap(i, reversed);
        }
    }
    let mut len = 2_usize;
    while len <= n {
        let angle = -2.0 * std::f32::consts::PI / len as f32;
        let (wlen_re, wlen_im) = (angle.cos(), angle.sin());
        let mut i = 0;
        while i < n {
            let mut w_re = 1.0_f32;
            let mut w_im = 0.0_f32;
            for j in 0..len / 2 {
                let u_re = re[i + j];
                let u_im = im[i + j];
                let v_re = re[i + j + len / 2] * w_re - im[i + j + len / 2] * w_im;
                let v_im = re[i + j + len / 2] * w_im + im[i + j + len / 2] * w_re;
                re[i + j] = u_re + v_re;
                im[i + j] = u_im - v_im;
                re[i + j + len / 2] = u_re - v_re;
                im[i + j + len / 2] = u_im + v_im;
                let next_re = w_re * wlen_re - w_im * wlen_im;
                w_im = w_re * wlen_im + w_im * wlen_re;
                w_re = next_re;
            }
            i += len;
        }
        len *= 2;
    }
    for (bin, slot) in magnitudes.iter_mut().enumerate() {
        *slot = (re[bin] * re[bin] + im[bin] * im[bin]).sqrt();
    }
}

/// Multi-band transient (drum) transcription.
///
/// The mono mix is split by one-pole filters into low (<150 Hz), mid
/// (150 Hz–1.2 kHz), and high (>6 kHz) bands; per-band energy flux per hop
/// is thresholded, and the dominant band at each onset maps to GM notes
/// 36/38/42 with velocity from transient strength.
pub fn transcribe_drums(
    audio: &AudioBuffer,
    config: &TranscriptionConfig,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<Vec<TranscribedNote>> {
    let config = config.sanitized();
    let mono = audio.mono();
    let sample_rate = audio.sample_rate.max(1);
    if mono.is_empty() {
        return Ok(Vec::new());
    }
    const HOP: usize = 256;
    let n_blocks = mono.len().div_ceil(HOP);
    // Band energies per block.
    let mut low_lp = OnePoleState::new(sample_rate, 150.0);
    let mut mid_lp = OnePoleState::new(sample_rate, 1_200.0);
    let mut high_lp = OnePoleState::new(sample_rate, 6_000.0);
    let mut energies = vec![[0.0_f32; 3]; n_blocks];
    for (index, &sample) in mono.iter().enumerate() {
        check_cancelled(cancel)?;
        let low = low_lp.step(sample);
        let mid = mid_lp.step(sample);
        let high = sample - high_lp.step(sample);
        let block = &mut energies[index / HOP];
        block[0] += low * low;
        block[1] += (mid - low) * (mid - low);
        block[2] += high * high;
    }
    // Per-band flux and its peak (for normalization/thresholding).
    let flux: Vec<[f32; 3]> = energies
        .iter()
        .enumerate()
        .map(|(block, energy)| {
            // Block 0 has no predecessor: comparing against silence makes
            // any tonal intro look like a transient at t = 0.
            let prev = if block == 0 {
                *energy
            } else {
                energies[block - 1]
            };
            [
                (energy[0] - prev[0]).max(0.0),
                (energy[1] - prev[1]).max(0.0),
                (energy[2] - prev[2]).max(0.0),
            ]
        })
        .collect();
    let mut peaks = [0.0_f32; 3];
    for entry in &flux {
        for band in 0..3 {
            peaks[band] = peaks[band].max(entry[band]);
        }
    }
    if peaks.iter().all(|&peak| peak <= 1e-12) {
        return Ok(Vec::new());
    }
    // Noise floor: a steady tone's hop-energy wobble must not be normalized
    // up to full scale. A real transient exceeds its band's mean flux by a
    // wide margin; ordinary fluctuation does not.
    let mut mean_flux = [0.0_f32; 3];
    for entry in &flux {
        for band in 0..3 {
            mean_flux[band] += entry[band];
        }
    }
    for mean in &mut mean_flux {
        *mean /= n_blocks.max(1) as f32;
    }
    // UI onset threshold → gate: higher threshold, fewer (stronger) hits.
    // (Frame threshold is a sustain control and only applies to melodic
    // transcription; a drum hit has no sustain to gate.)
    let threshold_fraction = 0.12 + 0.36 * config.onset_threshold;
    // Min note length doubles as the per-band retrigger gate.
    let min_gap_secs = config.min_note_secs.max(0.04);
    let refractory_blocks = (((min_gap_secs * f64::from(sample_rate)) as usize) / HOP).max(1);
    let mut last_hit: [Option<usize>; 3] = [None; 3];
    let mut notes = Vec::new();
    for block in 1..n_blocks {
        if block % 32 == 0 {
            progress(block as f32 / n_blocks.max(1) as f32);
        }
        // Normalized fluxes; classify by the strongest normalized band.
        let mut best_band = 0_usize;
        let mut best_ratio = 0.0_f32;
        for band in 0..3 {
            // Square-root compression: a hat following a loud snare should
            // still register in its own (high) band even when its absolute
            // flux is well below the loudest transient of the whole file.
            let ratio = if peaks[band] > 0.0 {
                (flux[block][band] / peaks[band]).sqrt()
            } else {
                0.0
            };
            if ratio > best_ratio {
                best_ratio = ratio;
                best_band = band;
            }
        }
        if best_ratio < threshold_fraction || flux[block][best_band] <= mean_flux[best_band] * 2.0 {
            continue;
        }
        let is_peak = flux[block][best_band] >= flux[block - 1][best_band]
            && (block + 1 >= n_blocks || flux[block][best_band] >= flux[block + 1][best_band]);
        if !is_peak {
            continue;
        }
        // Filter warm-up/codec lead-in is not a drum hit (checked before the
        // refractory state so it cannot shadow a real hit a few ms later).
        let start_secs = block as f64 * HOP as f64 / f64::from(sample_rate);
        if start_secs < 0.02 {
            continue;
        }
        // Classify by the strongest peak-normalized band flux (`best_band`
        // above): each band is scaled by its own loudest transient, so a
        // kick's low thump, a snare's mid-band body+ snap, and a hat's
        // bright top each win their own band despite very different
        // absolute levels.
        if last_hit[best_band].is_some_and(|last| block - last < refractory_blocks) {
            continue;
        }
        last_hit[best_band] = Some(block);
        let pitch = [36_u8, 38, 42][best_band];
        let velocity = (40.0 + 87.0 * best_ratio).clamp(1.0, 127.0) as u8;
        notes.push(TranscribedNote {
            pitch,
            velocity,
            start_secs,
            end_secs: start_secs + 0.12,
            pitch_bend: None,
        });
    }
    progress(1.0);
    Ok(notes)
}

struct OnePoleState {
    state: f32,
    coeff: f32,
}

impl OnePoleState {
    fn new(sample_rate: u32, cutoff_hz: f32) -> Self {
        let coeff = (-2.0 * std::f32::consts::PI * cutoff_hz / sample_rate.max(1) as f32).exp();
        Self { state: 0.0, coeff }
    }

    fn step(&mut self, input: f32) -> f32 {
        self.state = self.coeff * self.state + (1.0 - self.coeff) * input;
        self.state
    }
}

/// Default Basic Pitch model location (Spotify's official repo, the
/// `icassp_2022/nmp.onnx` export). Override with `OVERDAW_BASIC_PITCH_URL`.
pub const BASIC_PITCH_MODEL_URL: &str = "https://raw.githubusercontent.com/spotify/basic-pitch/v0.4.0/basic_pitch/saved_models/icassp_2022/nmp.onnx";
/// File name the Basic Pitch weights are cached under.
pub const BASIC_PITCH_MODEL_FILE: &str = "nmp.onnx";
/// SHA-256 of the v0.4.0 `nmp.onnx` above (verified at implementation time).
pub const BASIC_PITCH_MODEL_SHA256: &str =
    "2c3c1d144bfa61ad236e92e169c13535c880469a12a047d4e73451f2c059a0ec";

#[cfg(feature = "onnx")]
mod basic_pitch_impl {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Mutex;

    // Upstream Basic Pitch windowing constants (basic_pitch/constants.py).
    // Basic Pitch's FFT hop is 256 — distinct from the spectral fallback's
    // 512 — so the window math must not reuse the module-level FFT_HOP.
    const BP_FFT_HOP: usize = 256;
    pub(super) const WINDOW_SAMPLES: usize = 22_050 * 2 - BP_FFT_HOP; // 43844
    pub(super) const OVERLAP_FRAMES: usize = 30;
    pub(super) const OVERLAP_SAMPLES: usize = OVERLAP_FRAMES * BP_FFT_HOP; // 7680
    pub(super) const HOP_SAMPLES: usize = WINDOW_SAMPLES - OVERLAP_SAMPLES; // 36164

    /// Number of annotation frames Basic Pitch emits for `samples` of source
    /// audio: `floor(samples * ANNOTATIONS_FPS / SAMPLE_RATE)` with
    /// `ANNOTATIONS_FPS = 22050 / 256 = 86`.
    pub(super) fn source_frame_count(samples: usize) -> usize {
        samples * (22_050 / BP_FFT_HOP) / 22_050
    }

    /// Spotify Basic Pitch ONNX transcriber with spectral fallback.
    ///
    /// Inference follows upstream `inference.py` exactly: the 22.05 kHz mono
    /// stem is padded with half the overlap at the front, cut into
    /// 43844-sample windows every 36164 samples, and run through `nmp.onnx`
    /// (input `serving_default_input_2:0`, outputs note/onset/contour). The
    /// 15-frame overlap strips are dropped at interior joins and the result
    /// goes through the shared [`activations_to_notes`] gate.
    pub struct BasicPitchTranscriber {
        last_note: Mutex<Option<String>>,
    }

    impl Default for BasicPitchTranscriber {
        fn default() -> Self {
            Self {
                last_note: Mutex::new(None),
            }
        }
    }

    impl BasicPitchTranscriber {
        #[must_use]
        pub fn new() -> Self {
            Self::default()
        }

        fn transcribe_onnx(
            &self,
            audio: &AudioBuffer,
            config: &TranscriptionConfig,
            cancel: &AtomicBool,
            progress: &dyn Fn(f32),
        ) -> Result<Vec<TranscribedNote>> {
            if audio.sample_rate != 22_050 || audio.channel_count() != 1 {
                return Err(msg(format!(
                    "Basic Pitch expects 22.05 kHz mono, got {} Hz / {} channel(s)",
                    audio.sample_rate,
                    audio.channel_count()
                )));
            }
            let model_path: PathBuf = ensure_model(
                BASIC_PITCH_MODEL_FILE,
                BASIC_PITCH_MODEL_URL,
                Some("OVERDAW_BASIC_PITCH_URL"),
                Some(BASIC_PITCH_MODEL_SHA256),
                cancel,
                &|frac| progress(frac * 0.3),
            )?;
            let mut session = super::super::stems::load_onnx_session(&model_path)?;
            let input_name = session.inputs().first().map_or_else(
                || "serving_default_input_2:0".to_owned(),
                |input| input.name().to_owned(),
            );
            let mono = &audio.channels[0];
            let padded: Vec<f32> = std::iter::once(vec![0.0; OVERLAP_SAMPLES / 2])
                .chain(std::iter::once(mono.clone()))
                .flatten()
                .collect();
            let mut note_all: Vec<f32> = Vec::new();
            let mut onset_all: Vec<f32> = Vec::new();
            let mut total_frames = 0_usize;
            let mut window_start = 0_usize;
            loop {
                check_cancelled(cancel)?;
                if window_start >= padded.len() {
                    break;
                }
                let end = (window_start + WINDOW_SAMPLES).min(padded.len());
                let mut window = vec![0.0_f32; WINDOW_SAMPLES];
                window[..end - window_start].copy_from_slice(&padded[window_start..end]);
                let tensor = ort::value::TensorRef::from_array_view((
                    vec![1_i64, WINDOW_SAMPLES as i64, 1],
                    window.as_slice(),
                ))
                .map_err(|err| msg(format!("Basic Pitch input tensor failed: {err}")))?;
                let outputs = session
                    .run(ort::inputs![input_name.as_str() => tensor])
                    .map_err(|err| msg(format!("Basic Pitch inference failed: {err}")))?;
                let (note, onset) = extract_note_onset(&outputs)?;
                // note/onset are [frames, 88]. Upstream `unwrap_output`
                // strips 15 frames from BOTH ends of EVERY window (the front
                // strip also removes the half-overlap leading pad).
                let frames_here = note.len() / 88;
                if frames_here <= OVERLAP_FRAMES {
                    return Err(msg(format!(
                        "Basic Pitch returned only {frames_here} frames (need more than \
                         {OVERLAP_FRAMES}); the model output is too short"
                    )));
                }
                let strip = OVERLAP_FRAMES / 2;
                for frame in strip..frames_here - strip {
                    note_all.extend_from_slice(&note[frame * 88..(frame + 1) * 88]);
                    onset_all.extend_from_slice(&onset[frame * 88..(frame + 1) * 88]);
                    total_frames += 1;
                }
                progress(0.3 + 0.7 * end as f32 / padded.len().max(1) as f32);
                if end >= padded.len() {
                    break;
                }
                window_start += HOP_SAMPLES;
            }
            // Trim to the source length exactly as upstream does:
            // floor(original_samples * ANNOTATIONS_FPS / SAMPLE_RATE), with
            // ANNOTATIONS_FPS = 22050 / 256 = 86.
            let source_frames = source_frame_count(mono.len());
            let keep = source_frames.min(total_frames);
            note_all.truncate(keep * 88);
            onset_all.truncate(keep * 88);
            total_frames = keep;
            Ok(activations_to_notes(
                &note_all,
                &onset_all,
                total_frames,
                88,
                BP_FFT_HOP as f64 / 22_050.0,
                LOWEST_PITCH,
                config,
            ))
        }
    }

    /// Outputs arrive as note / onset / contour (upstream order for the
    /// `StatefulPartitionedCall:*` outputs); pick by name when possible.
    fn extract_note_onset(
        outputs: &ort::session::SessionOutputs<'_>,
    ) -> Result<(Vec<f32>, Vec<f32>)> {
        let by_name = |needle_a: &str, needle_b: &str| -> Option<usize> {
            outputs.iter().position(|(name, _)| {
                let lower = name.to_ascii_lowercase();
                lower.contains(needle_a) && !lower.contains(needle_b)
            })
        };
        let note_index = by_name("statefulpartitionedcall:1", "contour")
            .or_else(|| by_name("note", "onset"))
            .unwrap_or(0);
        let onset_index = by_name("statefulpartitionedcall:2", "contour")
            .or_else(|| by_name("onset", "note"))
            .unwrap_or(1);
        if outputs.len() < 2 || note_index >= outputs.len() || onset_index >= outputs.len() {
            return Err(msg(format!(
                "Basic Pitch returned {} outputs (need note and onset)",
                outputs.len()
            )));
        }
        let take = |index: usize| -> Result<Vec<f32>> {
            let (_, data) = outputs[index]
                .try_extract_tensor::<f32>()
                .map_err(|err| msg(format!("Basic Pitch output {index} is not float: {err}")))?;
            Ok(data.to_vec())
        };
        let note = take(note_index)?;
        let onset = take(onset_index)?;
        if note.is_empty() || onset.is_empty() || note.len() % 88 != 0 || onset.len() != note.len()
        {
            return Err(msg(format!(
                "unexpected Basic Pitch output sizes (note {}, onset {}); \
                 expected equal multiples of 88",
                note.len(),
                onset.len()
            )));
        }
        Ok((note, onset))
    }

    impl MelodicTranscriber for BasicPitchTranscriber {
        fn label(&self) -> &'static str {
            "Spotify Basic Pitch (local ONNX)"
        }

        fn effective_label(&self) -> String {
            let note = self
                .last_note
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            match note {
                Some(note) => format!("{} — {note}", self.label()),
                None => self.label().to_owned(),
            }
        }

        fn transcribe_melodic(
            &self,
            audio: &AudioBuffer,
            config: &TranscriptionConfig,
            cancel: &AtomicBool,
            progress: &dyn Fn(f32),
        ) -> Result<Vec<TranscribedNote>> {
            match self.transcribe_onnx(audio, config, cancel, progress) {
                Ok(notes) => {
                    // Clear any note from an earlier fallback run.
                    *self
                        .last_note
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                    Ok(notes)
                }
                Err(super::super::AudioToMidiError::Cancelled) => {
                    Err(super::super::AudioToMidiError::Cancelled)
                }
                Err(err) => {
                    *self
                        .last_note
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(format!(
                        "Basic Pitch unavailable ({err}); built-in spectral fallback used"
                    ));
                    SpectralMelodicTranscriber.transcribe_melodic(audio, config, cancel, progress)
                }
            }
        }
    }

    /// The melodic transcriber to use: Basic Pitch under `onnx`, spectral
    /// otherwise.
    pub fn local_melodic_transcriber() -> Box<dyn MelodicTranscriber> {
        Box::new(BasicPitchTranscriber::new())
    }
}

#[cfg(feature = "onnx")]
pub use basic_pitch_impl::local_melodic_transcriber;

/// Builds the local melodic transcriber available in this build.
#[must_use]
pub fn local_melodic_transcriber_box() -> Box<dyn MelodicTranscriber> {
    #[cfg(feature = "onnx")]
    {
        local_melodic_transcriber()
    }
    #[cfg(not(feature = "onnx"))]
    {
        Box::new(SpectralMelodicTranscriber)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    #[test]
    fn activations_become_notes_with_velocity_and_min_duration() {
        // 88 pitches; pitch index 39 = MIDI 60 active on frames 2..8 with a
        // peak of 0.8; a 1-frame blip on MIDI 64 must be filtered out.
        let (frames, pitches) = (12_usize, 88_usize);
        let frame_secs = 0.025;
        let mut note = vec![0.0_f32; frames * pitches];
        let mut onset = vec![0.0_f32; frames * pitches];
        for frame in 2..8 {
            note[frame * pitches + 39] = if frame == 3 { 0.8 } else { 0.6 };
        }
        onset[2 * pitches + 39] = 0.9;
        note[5 * pitches + 43] = 0.9;
        onset[5 * pitches + 43] = 0.9;

        let config = TranscriptionConfig {
            onset_threshold: 0.5,
            frame_threshold: 0.3,
            min_note_secs: 0.08,
        };
        let notes = activations_to_notes(&note, &onset, frames, pitches, frame_secs, 21, &config);
        assert_eq!(notes.len(), 1, "blip filtered, got {notes:?}");
        let n = notes[0];
        assert_eq!(n.pitch, 60);
        assert!((n.start_secs - 0.05).abs() < 1e-9, "start {}", n.start_secs);
        assert!((n.end_secs - 0.2).abs() < 1e-9, "end {}", n.end_secs);
        assert_eq!(n.velocity, (1.0_f32 + 126.0 * 0.8).round() as u8);

        // No onset activation → no note (frame level alone never triggers).
        let silent_onset = vec![0.0_f32; frames * pitches];
        assert!(
            activations_to_notes(
                &note,
                &silent_onset,
                frames,
                pitches,
                frame_secs,
                21,
                &config
            )
            .is_empty()
        );
    }

    #[test]
    fn seconds_convert_to_ticks_and_quantize_to_sixteenths() {
        assert_eq!(seconds_to_tick(1.0, 120.0), 1_920); // 1 s at 120 BPM = 2 beats
        assert_eq!(seconds_to_tick(0.5, 120.0), 960);
        assert_eq!(seconds_to_tick(0.0, 120.0), 0);
        assert_eq!(seconds_to_tick(-1.0, 120.0), 0);
        assert_eq!(seconds_to_tick(f64::NAN, 120.0), 0);

        let notes = vec![TranscribedNote {
            pitch: 60,
            velocity: 100,
            start_secs: 0.51, // 979 ticks → snaps to 960
            end_secs: 0.99,
            pitch_bend: None,
        }];
        let straight = notes_to_midi_notes(&notes, 120.0, false);
        assert_eq!(straight[0].2, 979);
        let quantized = notes_to_midi_notes(&notes, 120.0, true);
        assert_eq!(quantized[0].2, 960, "start snapped to the 16th grid");
        assert!(quantized[0].3 >= 120, "minimum 32nd duration");
        assert_eq!(quantized[0].0, 60);

        // A zero/negative transcription span still gets a valid duration.
        let degenerate = vec![TranscribedNote {
            pitch: 200,  // clamped to 127
            velocity: 0, // clamped to 1
            start_secs: 0.5,
            end_secs: 0.5,
            pitch_bend: None,
        }];
        for quantize in [false, true] {
            let out = notes_to_midi_notes(&degenerate, 120.0, quantize);
            assert_eq!(out[0].0, 127);
            assert_eq!(out[0].1, 1);
            assert!(out[0].3 >= 120, "duration {}", out[0].3);
        }
    }

    #[test]
    fn bpm_estimation_from_regular_onsets() {
        let at_120: Vec<f64> = (0..8).map(|i| i as f64 * 0.5).collect();
        let bpm = estimate_bpm(&at_120).expect("120 bpm");
        assert!((bpm - 120.0).abs() < 2.0, "{bpm}");
        let at_140: Vec<f64> = (0..8).map(|i| i as f64 * 60.0 / 140.0).collect();
        let bpm = estimate_bpm(&at_140).expect("140 bpm");
        assert!((bpm - 140.0).abs() < 2.0, "{bpm}");
        // Double-time hats fold onto the beat.
        let hats: Vec<f64> = (0..16).map(|i| i as f64 * 0.25).collect();
        let bpm = estimate_bpm(&hats).expect("hats");
        assert!((bpm - 120.0).abs() < 2.0, "{bpm}");
        assert!(estimate_bpm(&[0.0, 0.5]).is_none());
        assert!(estimate_bpm(&[]).is_none());
    }

    fn lcg_noise(frames: usize, seed: u32) -> Vec<f32> {
        let mut state = seed;
        (0..frames)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 9) as f32 / (1u32 << 23) as f32 - 1.0
            })
            .collect()
    }

    #[test]
    fn drum_detector_maps_kick_snare_hat_to_gm_notes() {
        let rate = 22_050_u32;
        let frames = rate as usize * 2;
        let mut mono = vec![0.0_f32; frames];
        // Kick at 0.25 s: 55 Hz decaying burst.
        for i in 0..3_000 {
            let at = (0.25 * rate as f32) as usize + i;
            let t = i as f32 / rate as f32;
            mono[at] += 0.9 * (TAU * 55.0 * t).sin() * (-t * 25.0).exp();
        }
        // Snare at 1.0 s: band-passed noise burst (body + snap, like a real
        // snare — raw white noise would be spectrally flat by construction).
        let noise = lcg_noise(3_000, 42);
        let mut lp_a = 0.0_f32;
        let mut lp_b = 0.0_f32;
        for (i, &sample) in noise.iter().enumerate() {
            let at = rate as usize + i;
            let t = i as f32 / rate as f32;
            // Band-pass ≈ 210 Hz–1.2 kHz (snare body) plus snap from the
            // unfiltered residue added below.
            lp_a += 0.35 * (sample - lp_a);
            lp_b += 0.06 * (sample - lp_b);
            mono[at] += (3.0 * (lp_a - lp_b) + 0.35 * sample) * (-t * 28.0).exp();
        }
        // Hat at 1.6 s: differenced (bright) noise, short.
        let hat_noise = lcg_noise(1_500, 7);
        let mut prev = 0.0_f32;
        for (i, &sample) in hat_noise.iter().enumerate() {
            let bright = sample - prev;
            prev = sample;
            let at = (1.6 * rate as f32) as usize + i;
            let t = i as f32 / rate as f32;
            mono[at] += 0.6 * bright * (-t * 90.0).exp();
        }
        let audio = AudioBuffer::new(rate, vec![mono]);
        let config = TranscriptionConfig::default();
        let cancel = AtomicBool::new(false);
        let notes = transcribe_drums(&audio, &config, &cancel, &|_| {}).unwrap();
        let near = |pitch: u8, secs: f64| {
            notes
                .iter()
                .any(|n| n.pitch == pitch && (n.start_secs - secs).abs() < 0.08)
        };
        assert!(near(36, 0.25), "kick (36) near 0.25s in {notes:?}");
        assert!(near(38, 1.0), "snare (38) near 1.0s in {notes:?}");
        assert!(near(42, 1.6), "hat (42) near 1.6s in {notes:?}");
        assert!(notes.iter().all(|n| n.velocity >= 40));
        assert!(notes.iter().all(|n| n.duration_secs() > 0.1));
    }

    #[test]
    fn spectral_transcriber_finds_sine_melody_pitches() {
        let rate = 22_050_u32;
        let mut mono = vec![0.0_f32; rate as usize]; // 1 s
        // A4 (69) for 0..0.4 s, C5 (72) for 0.5..0.9 s.
        for (i, sample) in mono.iter_mut().enumerate() {
            let t = i as f32 / rate as f32;
            *sample = if t < 0.4 {
                0.6 * (TAU * 440.0 * t).sin()
            } else if (0.5..0.9).contains(&t) {
                0.6 * (TAU * 523.25 * t).sin()
            } else {
                0.0
            };
        }
        let audio = AudioBuffer::new(rate, vec![mono]);
        let config = TranscriptionConfig {
            onset_threshold: 0.35,
            frame_threshold: 0.25,
            min_note_secs: 0.08,
        };
        let cancel = AtomicBool::new(false);
        let notes = SpectralMelodicTranscriber
            .transcribe_melodic(&audio, &config, &cancel, &|_| {})
            .unwrap();
        let pitches: Vec<u8> = notes.iter().map(|n| n.pitch).collect();
        assert!(pitches.contains(&69), "A4 transcribed, got {notes:?}");
        assert!(pitches.contains(&72), "C5 transcribed, got {notes:?}");
        let a4 = notes.iter().find(|n| n.pitch == 69).unwrap();
        assert!(a4.start_secs < 0.15, "A4 starts early: {}", a4.start_secs);
    }

    /// Windowing math must match upstream exactly; the old shared 512 hop
    /// stretched every note roughly 2x and duplicated window strips.
    #[cfg(feature = "onnx")]
    #[test]
    fn basic_pitch_window_constants_match_upstream() {
        use super::basic_pitch_impl::{
            HOP_SAMPLES, OVERLAP_SAMPLES, WINDOW_SAMPLES, source_frame_count,
        };
        assert_eq!(WINDOW_SAMPLES, 43_844);
        assert_eq!(OVERLAP_SAMPLES, 30 * 256);
        assert_eq!(HOP_SAMPLES, 43_844 - 7_680);
        assert_eq!(HOP_SAMPLES, 36_164);
        assert_eq!(source_frame_count(22_050), 86);
        assert_eq!(source_frame_count(44_100), 172);
        assert_eq!(source_frame_count(0), 0);
    }

    /// Live-inference smoke test against the real Basic Pitch model
    /// (downloaded + checksum-verified into the cache dir on first run).
    /// Ignored by default because it needs the model/network once.
    #[cfg(feature = "onnx")]
    #[test]
    #[ignore = "requires the Basic Pitch ONNX model (downloaded on first use)"]
    fn basic_pitch_onnx_smoke_transcribes_a_tone() {
        let rate = 22_050_u32;
        let mono: Vec<f32> = (0..rate as usize)
            .map(|i| 0.6 * (TAU * 440.0 * i as f32 / rate as f32).sin())
            .collect();
        let audio = AudioBuffer::new(rate, vec![mono]);
        let config = TranscriptionConfig::default();
        let cancel = AtomicBool::new(false);
        let transcriber = super::basic_pitch_impl::BasicPitchTranscriber::new();
        let notes = transcriber
            .transcribe_melodic(&audio, &config, &cancel, &|_| {})
            .expect("basic pitch inference");
        let label = transcriber.effective_label();
        eprintln!("basic pitch label: {label}");
        // The spectral fallback also finds A4; only this label proves the
        // ONNX path actually ran.
        assert!(
            label.starts_with("Spotify Basic Pitch") && !label.contains("unavailable"),
            "expected the real Basic Pitch path, got: {label}"
        );
        let a4 = notes
            .iter()
            .find(|note| note.pitch == 69)
            .unwrap_or_else(|| panic!("expected A4 (69) from the model, got {notes:?}"));
        // A 1 s tone must produce a note inside the source length. The old
        // 512-hop bug stretched it to ~2.4 s.
        assert!(a4.start_secs < 0.2, "A4 starts at {}", a4.start_secs);
        assert!(
            a4.end_secs <= 1.05,
            "A4 ends at {} s for 1 s of audio",
            a4.end_secs
        );
        assert!(
            a4.duration_secs() <= 1.05,
            "A4 duration {} s for 1 s of audio",
            a4.duration_secs()
        );
    }

    #[test]
    fn drum_threshold_is_monotonic_and_ignores_a_steady_intro() {
        let rate = 22_050_u32;
        let frames = rate as usize * 2;
        // Kick at 0.4 s and 1.2 s on a bed of steady 220 Hz tone from t=0.
        let mut mono = vec![0.0_f32; frames];
        for (i, sample) in mono.iter_mut().enumerate() {
            let t = i as f32 / rate as f32;
            *sample += 0.2 * (TAU * 220.0 * t).sin();
            for at in [0.4_f32, 1.2] {
                let kick_t = t - at;
                if kick_t >= 0.0 {
                    *sample += 0.8 * (TAU * 55.0 * t).sin() * (-kick_t * 25.0).exp();
                }
            }
        }
        let audio = AudioBuffer::new(rate, vec![mono]);
        let cancel = AtomicBool::new(false);
        let low = TranscriptionConfig {
            onset_threshold: 0.1,
            ..TranscriptionConfig::default()
        };
        let high = TranscriptionConfig {
            onset_threshold: 0.9,
            ..TranscriptionConfig::default()
        };
        let low_notes = transcribe_drums(&audio, &low, &cancel, &|_| {}).unwrap();
        let high_notes = transcribe_drums(&audio, &high, &cancel, &|_| {}).unwrap();
        assert!(
            high_notes.len() <= low_notes.len(),
            "higher threshold must not add hits: {} vs {}",
            high_notes.len(),
            low_notes.len()
        );
        // A steady tonal intro is not a drum hit at t=0.
        assert!(
            low_notes.iter().all(|note| note.start_secs > 0.05),
            "false hit on the intro: {low_notes:?}"
        );
        assert!(
            low_notes
                .iter()
                .any(|note| note.pitch == 36 && (note.start_secs - 0.4).abs() < 0.1),
            "kick still detected: {low_notes:?}"
        );
    }

    #[test]
    fn tempo_map_conversion_follows_tempo_changes() {
        // 1 beat at 120 BPM, then 1 beat at 60 BPM: the second beat starts at
        // tick 960 but at 1.5 s (0.5 + 1.0), not 1.0 s.
        let tempo = daw_core::TempoMap::new(
            120.0,
            &[daw_core::TempoPoint {
                tick: 960,
                bpm: 60.0,
            }],
        );
        let notes = vec![TranscribedNote {
            pitch: 60,
            velocity: 100,
            start_secs: 1.5,
            end_secs: 2.5,
            pitch_bend: None,
        }];
        let ticks = notes_to_midi_notes_with_tempo(&notes, &tempo, false);
        assert_eq!(
            ticks[0].2, 1_920,
            "1.5 s is beat 3: 0.5 s at 120 BPM then 1 s at 60 BPM"
        );
        assert_eq!(ticks[0].3, 960, "1 s at 60 BPM is one beat");
    }

    #[test]
    fn empty_audio_transcribes_to_nothing() {
        let audio = AudioBuffer::new(22_050, vec![vec![0.0; 4_410]]);
        let cancel = AtomicBool::new(false);
        let config = TranscriptionConfig::default();
        assert!(
            transcribe_drums(&audio, &config, &cancel, &|_| {})
                .unwrap()
                .is_empty()
        );
        assert!(
            SpectralMelodicTranscriber
                .transcribe_melodic(&audio, &config, &cancel, &|_| {})
                .unwrap()
                .is_empty()
        );
    }
}
